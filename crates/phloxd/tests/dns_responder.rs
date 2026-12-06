//! Integration tests for the embedded `*.test` UDP DNS responder and `phloxd` lifecycle.

use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::IpcClient;
use phloxd::{DnsResponder, QCLASS_IN, QTYPE_A, QTYPE_AAAA, RCODE_NOERROR, RCODE_REFUSED};

/// Counter used to generate unique short socket filenames per test.
static SOCKET_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Creates a short unique socket path inside `/tmp`.
fn unique_socket_path(label: &str) -> PathBuf {
    let id = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    std::env::temp_dir().join(format!("phloxd-dns-{label}-{pid}-{id}.sock"))
}

/// Encodes a standard UDP DNS query packet for `domain` and `qtype`.
fn encode_dns_query(id: u16, domain: &str, qtype: u16) -> Vec<u8> {
    let mut packet = Vec::new();
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&0x0100u16.to_be_bytes()); // Standard query, RD=1
    packet.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    packet.extend_from_slice(&0u16.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes());

    for label in domain.split('.').filter(|segment| !segment.is_empty()) {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }

    packet.push(0);
    packet.extend_from_slice(&qtype.to_be_bytes());
    packet.extend_from_slice(&QCLASS_IN.to_be_bytes());
    packet
}

/// Sends a raw UDP DNS query to `server_addr` and returns the raw response bytes.
fn send_udp_query(server_addr: SocketAddr, query: &[u8]) -> Vec<u8> {
    let client = UdpSocket::bind("127.0.0.1:0").expect("bind UDP test client");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");

    client
        .send_to(query, server_addr)
        .expect("send DNS query packet");

    let mut buf = [0u8; 512];
    let (len, _) = client.recv_from(&mut buf).expect("receive DNS response");
    buf[..len].to_vec()
}

/// Spawns `phloxd` bound to `socket_path` with an ephemeral DNS port (`127.0.0.1:0`).
fn spawn_phloxd(socket_path: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_phloxd"))
        .arg("--socket")
        .arg(socket_path)
        .arg("--dns-addr")
        .arg("127.0.0.1:0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to spawn phloxd")
}

/// Waits until `client.status()` succeeds or panics on timeout / premature child exit.
fn wait_for_status(child: &mut Child, client: &IpcClient) -> phlox_core::DaemonStatus {
    let deadline = Instant::now() + Duration::from_secs(5);

    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("check child status") {
            panic!("phloxd exited early: {status}");
        }

        if let Ok(status) = client.status() {
            return status;
        }

        thread::sleep(Duration::from_millis(20));
    }

    let _ = child.kill();
    let _ = child.wait();
    panic!("timed out waiting for phloxd status");
}

#[test]
fn udp_responder_answers_test_a_aaaa_refuses_other_domains_and_survives_malformed_packets() {
    let mut responder = DnsResponder::start("127.0.0.1:0").expect("start DNS responder");
    let addr = responder.listen_addr();

    // 1. Standard *.test A query -> 127.0.0.1
    let resp_app = send_udp_query(addr, &encode_dns_query(0x1001, "app.test", QTYPE_A));
    assert_eq!(u16::from_be_bytes([resp_app[0], resp_app[1]]), 0x1001);
    assert_eq!(
        u16::from_be_bytes([resp_app[2], resp_app[3]]) & 0x000F,
        RCODE_NOERROR
    );
    assert_eq!(u16::from_be_bytes([resp_app[6], resp_app[7]]), 1);
    let ipv4 = Ipv4Addr::from(<[u8; 4]>::try_from(&resp_app[resp_app.len() - 4..]).unwrap());
    assert_eq!(ipv4, Ipv4Addr::LOCALHOST);

    // 2. Nested subdomain + mixed case A query -> 127.0.0.1
    let resp_nested = send_udp_query(addr, &encode_dns_query(0x1002, "API.App.TEST", QTYPE_A));
    assert_eq!(u16::from_be_bytes([resp_nested[0], resp_nested[1]]), 0x1002);
    assert_eq!(
        u16::from_be_bytes([resp_nested[2], resp_nested[3]]) & 0x000F,
        RCODE_NOERROR
    );
    assert_eq!(u16::from_be_bytes([resp_nested[6], resp_nested[7]]), 1);
    let ipv4_nested =
        Ipv4Addr::from(<[u8; 4]>::try_from(&resp_nested[resp_nested.len() - 4..]).unwrap());
    assert_eq!(ipv4_nested, Ipv4Addr::LOCALHOST);

    // 3. AAAA query for *.test -> ::1
    let resp_aaaa = send_udp_query(addr, &encode_dns_query(0x1003, "api.app.test", QTYPE_AAAA));
    assert_eq!(u16::from_be_bytes([resp_aaaa[0], resp_aaaa[1]]), 0x1003);
    assert_eq!(
        u16::from_be_bytes([resp_aaaa[2], resp_aaaa[3]]) & 0x000F,
        RCODE_NOERROR
    );
    assert_eq!(u16::from_be_bytes([resp_aaaa[6], resp_aaaa[7]]), 1);
    let ipv6 = Ipv6Addr::from(<[u8; 16]>::try_from(&resp_aaaa[resp_aaaa.len() - 16..]).unwrap());
    assert_eq!(ipv6, Ipv6Addr::LOCALHOST);

    // 4. Non-.test domain -> REFUSED with 0 answers
    let resp_com = send_udp_query(addr, &encode_dns_query(0x1004, "example.com", QTYPE_A));
    assert_eq!(u16::from_be_bytes([resp_com[0], resp_com[1]]), 0x1004);
    assert_eq!(
        u16::from_be_bytes([resp_com[2], resp_com[3]]) & 0x000F,
        RCODE_REFUSED
    );
    assert_eq!(u16::from_be_bytes([resp_com[6], resp_com[7]]), 0);

    // 5. Malformed packet should not crash the responder; subsequent valid query still succeeds
    let raw_client = UdpSocket::bind("127.0.0.1:0").expect("bind raw client");
    raw_client
        .send_to(&[0xFF, 0x00, 0x01], addr)
        .expect("send truncated packet");
    raw_client
        .send_to(
            &[0, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xC0, 0x0C, 0, 1, 0, 1],
            addr,
        )
        .expect("send looping pointer packet");

    let resp_after = send_udp_query(addr, &encode_dns_query(0x1005, "still-alive.test", QTYPE_A));
    assert_eq!(u16::from_be_bytes([resp_after[0], resp_after[1]]), 0x1005);
    assert_eq!(u16::from_be_bytes([resp_after[6], resp_after[7]]), 1);

    responder.stop();
    assert!(!responder.status().running);
}

#[test]
fn phloxd_starts_embedded_dns_responder_and_stops_it_on_shutdown() {
    let socket_path = unique_socket_path("lifecycle");
    let _ = fs::remove_file(&socket_path);

    let mut child = spawn_phloxd(&socket_path);
    let client = IpcClient::new(socket_path.clone());

    let status = wait_for_status(&mut child, &client);
    assert!(status.dns.running, "DNS responder should be active");
    assert!(status.dns.error.is_none());

    let dns_addr_str = status
        .dns
        .listen_addr
        .expect("DNS listen address should be reported in DaemonStatus");
    let dns_addr: SocketAddr = dns_addr_str.parse().expect("valid SocketAddr");

    let resp = send_udp_query(dns_addr, &encode_dns_query(0x2026, "api.app.test", QTYPE_A));
    assert_eq!(u16::from_be_bytes([resp[0], resp[1]]), 0x2026);
    assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 1);
    let ipv4 = Ipv4Addr::from(<[u8; 4]>::try_from(&resp[resp.len() - 4..]).unwrap());
    assert_eq!(ipv4, Ipv4Addr::LOCALHOST);

    client.shutdown().expect("daemon shutdown should succeed");
    let exit_status = child.wait().expect("wait for daemon exit");
    assert!(exit_status.success());

    // After daemon shutdown, the previously bound UDP port should be released and re-bindable.
    let rebind = UdpSocket::bind(dns_addr);
    assert!(
        rebind.is_ok(),
        "DNS UDP socket on {dns_addr} should be released after phloxd shuts down"
    );
}
