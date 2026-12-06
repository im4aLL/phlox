//! Embedded lightweight UDP DNS responder for `*.test` local domains inside `phloxd`.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use phlox_core::DnsResponderStatus;
use thiserror::Error;

/// Fixed byte size of an RFC 1035 DNS header.
const DNS_HEADER_LEN: usize = 12;

/// Receive buffer size large enough for standard UDP DNS and EDNS0 queries.
const DNS_RECV_BUF_LEN: usize = 1500;

/// Maximum compression pointer jumps allowed while decoding a DNS name.
const MAX_POINTER_JUMPS: usize = 16;

/// Read timeout used by the UDP responder loop to poll for shutdown cleanly.
const SOCKET_READ_TIMEOUT: Duration = Duration::from_millis(50);

/// DNS query type for IPv4 address (`A`).
pub const QTYPE_A: u16 = 1;

/// DNS query type for IPv6 address (`AAAA`).
pub const QTYPE_AAAA: u16 = 28;

/// DNS query class for Internet (`IN`).
pub const QCLASS_IN: u16 = 1;

/// DNS query class wildcard (`ANY`).
pub const QCLASS_ANY: u16 = 255;

/// DNS response code indicating no error (`NOERROR`).
pub const RCODE_NOERROR: u16 = 0;

/// DNS response code indicating the server refuses to answer for the queried zone (`REFUSED`).
pub const RCODE_REFUSED: u16 = 5;

/// Short TTL (seconds) returned for local loopback `*.test` answers.
const LOCAL_TTL_SECS: u32 = 60;

/// Loopback IPv4 address (`127.0.0.1`) returned for `*.test` `A` queries.
const IPV4_LOOPBACK: [u8; 4] = [127, 0, 0, 1];

/// Loopback IPv6 address (`::1`) returned for `*.test` `AAAA` queries.
const IPV6_LOOPBACK: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// Errors returned while binding or starting [`DnsResponder`].
#[derive(Debug, Error)]
pub enum DnsError {
    /// Binding the UDP socket failed.
    #[error("failed to bind DNS UDP socket on {addr}: {source}")]
    Bind {
        /// Configured `host:port` bind address.
        addr: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Configuring socket options or querying the bound local address failed.
    #[error("failed to configure DNS UDP socket: {0}")]
    SocketIo(#[from] std::io::Error),

    /// Spawning the background DNS responder thread failed.
    #[error("failed to spawn DNS responder thread: {0}")]
    ThreadSpawn(std::io::Error),
}

/// Embedded UDP DNS responder that answers `*.test` queries with loopback addresses.
///
/// Dropping [`DnsResponder`] stops the background thread and releases the UDP socket.
pub struct DnsResponder {
    listen_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl DnsResponder {
    /// Binds a UDP socket on `bind_addr` (e.g. `"127.0.0.1:53535"` or `"127.0.0.1:0"`) and
    /// starts the background responder thread.
    ///
    /// # Errors
    ///
    /// Returns [`DnsError`] if binding the UDP socket, configuring timeouts, or spawning the
    /// responder thread fails.
    pub fn start(bind_addr: &str) -> Result<Self, DnsError> {
        let socket = UdpSocket::bind(bind_addr).map_err(|source| DnsError::Bind {
            addr: bind_addr.to_string(),
            source,
        })?;

        socket.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
        let listen_addr = socket.local_addr()?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);

        let worker = thread::Builder::new()
            .name("phloxd-dns".to_string())
            .spawn(move || run_dns_loop(socket, worker_shutdown))
            .map_err(DnsError::ThreadSpawn)?;

        Ok(Self {
            listen_addr,
            shutdown,
            worker: Some(worker),
        })
    }

    /// Returns the actual bound UDP socket address (useful when binding to port `0`).
    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// Returns a [`DnsResponderStatus`] snapshot describing this responder.
    pub fn status(&self) -> DnsResponderStatus {
        let running = self.worker.is_some() && !self.shutdown.load(Ordering::SeqCst);

        DnsResponderStatus {
            running,
            listen_addr: running.then(|| self.listen_addr.to_string()),
            error: None,
        }
    }

    /// Signals the background responder thread to exit and waits for it to terminate.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);

        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DnsResponder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs the UDP receive/reply loop until `shutdown` becomes `true`.
fn run_dns_loop(socket: UdpSocket, shutdown: Arc<AtomicBool>) {
    let mut buf = [0u8; DNS_RECV_BUF_LEN];

    while !shutdown.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buf) {
            Ok((len, peer)) => {
                if let Some(response) = build_dns_response(&buf[..len]) {
                    let _ = socket.send_to(&response, peer);
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => {
                eprintln!("phloxd: DNS responder socket error: {err}");
                break;
            }
        }
    }
}

/// Decodes a raw UDP DNS query packet and constructs an RFC 1035 wire-format response.
///
/// Returns `None` for malformed, truncated, or non-query packets so callers can safely drop them
/// without panicking or crashing.
pub fn build_dns_response(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.len() < DNS_HEADER_LEN {
        return None;
    }

    let id = u16::from_be_bytes([packet[0], packet[1]]);
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);

    // Ignore packets that already have QR=1 (responses) or no questions.
    if (flags & 0x8000) != 0 || qdcount == 0 {
        return None;
    }

    let (labels, next_offset) = decode_qname(packet, DNS_HEADER_LEN)?;

    if next_offset + 4 > packet.len() {
        return None;
    }

    let qtype = u16::from_be_bytes([packet[next_offset], packet[next_offset + 1]]);
    let qclass = u16::from_be_bytes([packet[next_offset + 2], packet[next_offset + 3]]);

    let opcode_and_rd = flags & 0x7900;
    let is_test = is_wildcard_test_domain(&labels);

    let (response_flags, answer_rdata): (u16, Option<(u16, &[u8])>) = if !is_test {
        (0x8000 | opcode_and_rd | RCODE_REFUSED, None)
    } else if qclass == QCLASS_IN || qclass == QCLASS_ANY {
        let base_flags = 0x8000 | 0x0400 | opcode_and_rd | RCODE_NOERROR;

        match qtype {
            QTYPE_A => (base_flags, Some((QTYPE_A, &IPV4_LOOPBACK[..]))),
            QTYPE_AAAA => (base_flags, Some((QTYPE_AAAA, &IPV6_LOOPBACK[..]))),
            _ => (base_flags, None),
        }
    } else {
        (0x8000 | 0x0400 | opcode_and_rd | RCODE_NOERROR, None)
    };

    let ancount: u16 = if answer_rdata.is_some() { 1 } else { 0 };
    let mut response = Vec::with_capacity(64);

    // Header (12 bytes).
    response.extend_from_slice(&id.to_be_bytes());
    response.extend_from_slice(&response_flags.to_be_bytes());
    response.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    response.extend_from_slice(&ancount.to_be_bytes()); // ANCOUNT
    response.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    response.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    // Re-encoded uncompressed Question section starting at offset 12.
    encode_qname(&labels, &mut response)?;
    response.extend_from_slice(&qtype.to_be_bytes());
    response.extend_from_slice(&qclass.to_be_bytes());

    // Optional Answer section referencing QNAME at offset 12 via pointer 0xC00C.
    if let Some((rr_type, rdata)) = answer_rdata {
        response.extend_from_slice(&[0xC0, 0x0C]);
        response.extend_from_slice(&rr_type.to_be_bytes());
        response.extend_from_slice(&QCLASS_IN.to_be_bytes());
        response.extend_from_slice(&LOCAL_TTL_SECS.to_be_bytes());
        response.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        response.extend_from_slice(rdata);
    }

    Some(response)
}

/// Decodes a DNS QNAME starting at `start_offset`, returning `(labels, offset_after_qname)`.
///
/// Validates label bounds and caps compression pointer jumps to prevent infinite loops on
/// malformed packets.
fn decode_qname(packet: &[u8], start_offset: usize) -> Option<(Vec<String>, usize)> {
    let mut labels = Vec::new();
    let mut pos = start_offset;
    let mut end_offset = None;
    let mut jumps = 0usize;

    loop {
        if pos >= packet.len() {
            return None;
        }

        let len_byte = packet[pos];

        if len_byte == 0 {
            let next = pos + 1;
            return Some((labels, end_offset.unwrap_or(next)));
        }

        // Compression pointer (top two bits set: 0b11xxxxxx).
        if (len_byte & 0xC0) == 0xC0 {
            if pos + 1 >= packet.len() {
                return None;
            }

            jumps += 1;
            if jumps > MAX_POINTER_JUMPS {
                return None;
            }

            if end_offset.is_none() {
                end_offset = Some(pos + 2);
            }

            let pointer = (((len_byte & 0x3F) as usize) << 8) | (packet[pos + 1] as usize);
            if pointer >= packet.len() {
                return None;
            }

            pos = pointer;
            continue;
        }

        // Reserved label type bits (0b01xxxxxx or 0b10xxxxxx) are invalid in standard DNS names.
        if (len_byte & 0xC0) != 0 {
            return None;
        }

        let label_len = len_byte as usize;
        let label_start = pos + 1;
        let label_end = label_start.checked_add(label_len)?;

        if label_end > packet.len() {
            return None;
        }

        let label = std::str::from_utf8(&packet[label_start..label_end]).ok()?;
        labels.push(label.to_string());
        pos = label_end;
    }
}

/// Encodes `labels` into uncompressed DNS wire format terminated by a zero root octet.
fn encode_qname(labels: &[String], out: &mut Vec<u8>) -> Option<()> {
    for label in labels {
        let bytes = label.as_bytes();

        if bytes.is_empty() || bytes.len() > 63 {
            return None;
        }

        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }

    out.push(0);
    Some(())
}

/// Returns `true` when `labels` represent a `*.test` domain (at least two labels ending in `test`).
pub fn is_wildcard_test_domain(labels: &[String]) -> bool {
    labels.len() >= 2
        && labels
            .last()
            .is_some_and(|tld| tld.eq_ignore_ascii_case("test"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to encode a simple standard DNS query packet for `domain` and `qtype`.
    fn build_query(id: u16, domain: &str, qtype: u16) -> Vec<u8> {
        let mut packet = Vec::new();
        packet.extend_from_slice(&id.to_be_bytes());
        packet.extend_from_slice(&0x0100u16.to_be_bytes()); // Standard query, RD=1
        packet.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
        packet.extend_from_slice(&0u16.to_be_bytes());
        packet.extend_from_slice(&0u16.to_be_bytes());
        packet.extend_from_slice(&0u16.to_be_bytes());

        for label in domain.split('.').filter(|s| !s.is_empty()) {
            packet.push(label.len() as u8);
            packet.extend_from_slice(label.as_bytes());
        }

        packet.push(0);
        packet.extend_from_slice(&qtype.to_be_bytes());
        packet.extend_from_slice(&QCLASS_IN.to_be_bytes());
        packet
    }

    #[test]
    fn matches_wildcard_test_domains_case_insensitively() {
        assert!(is_wildcard_test_domain(&[
            "app".to_string(),
            "test".to_string()
        ]));
        assert!(is_wildcard_test_domain(&[
            "API".to_string(),
            "MyApp".to_string(),
            "TEST".to_string()
        ]));
        assert!(!is_wildcard_test_domain(&["test".to_string()]));
        assert!(!is_wildcard_test_domain(&[
            "example".to_string(),
            "com".to_string()
        ]));
        assert!(!is_wildcard_test_domain(&[
            "test".to_string(),
            "com".to_string()
        ]));
    }

    #[test]
    fn answers_a_and_aaaa_queries_for_test_domains() {
        let query_a = build_query(0x1234, "API.MyApp.Test", QTYPE_A);
        let resp_a = build_dns_response(&query_a).expect("A response");

        assert_eq!(u16::from_be_bytes([resp_a[0], resp_a[1]]), 0x1234);
        assert_eq!(
            u16::from_be_bytes([resp_a[2], resp_a[3]]) & 0x000F,
            RCODE_NOERROR
        );
        assert_eq!(u16::from_be_bytes([resp_a[6], resp_a[7]]), 1);
        assert_eq!(&resp_a[resp_a.len() - 4..], &[127, 0, 0, 1]);

        let query_aaaa = build_query(0x5678, "app.test", QTYPE_AAAA);
        let resp_aaaa = build_dns_response(&query_aaaa).expect("AAAA response");

        assert_eq!(u16::from_be_bytes([resp_aaaa[0], resp_aaaa[1]]), 0x5678);
        assert_eq!(
            u16::from_be_bytes([resp_aaaa[2], resp_aaaa[3]]) & 0x000F,
            RCODE_NOERROR
        );
        assert_eq!(u16::from_be_bytes([resp_aaaa[6], resp_aaaa[7]]), 1);
        assert_eq!(&resp_aaaa[resp_aaaa.len() - 16..], &IPV6_LOOPBACK);
    }

    #[test]
    fn refuses_non_test_domains_and_returns_nodata_for_other_qtypes() {
        let query_com = build_query(0x9999, "example.com", QTYPE_A);
        let resp_com = build_dns_response(&query_com).expect("REFUSED response");

        assert_eq!(
            u16::from_be_bytes([resp_com[2], resp_com[3]]) & 0x000F,
            RCODE_REFUSED
        );
        assert_eq!(u16::from_be_bytes([resp_com[6], resp_com[7]]), 0);

        // HTTPS/SVCB record (type 65) for *.test should return NOERROR with 0 answers (NODATA).
        let query_https = build_query(0x4321, "app.test", 65);
        let resp_https = build_dns_response(&query_https).expect("NODATA response");

        assert_eq!(
            u16::from_be_bytes([resp_https[2], resp_https[3]]) & 0x000F,
            RCODE_NOERROR
        );
        assert_eq!(u16::from_be_bytes([resp_https[6], resp_https[7]]), 0);
    }

    #[test]
    fn safely_ignores_malformed_and_looping_packets() {
        assert!(build_dns_response(&[]).is_none());
        assert!(build_dns_response(&[0u8; 5]).is_none());

        // Header claiming 1 question but truncated immediately after header.
        let truncated = [0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        assert!(build_dns_response(&truncated).is_none());

        // Self-referencing compression pointer at offset 12 -> 0xC0 0x0C.
        let looping = [0, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xC0, 0x0C, 0, 1, 0, 1];
        assert!(build_dns_response(&looping).is_none());
    }
}
