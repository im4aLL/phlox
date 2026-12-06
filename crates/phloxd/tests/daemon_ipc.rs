//! Integration tests for the `phloxd` binary IPC handshake and graceful shutdown.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{IpcClient, IpcResponse};

/// Counter used to generate unique short socket filenames per test.
static SOCKET_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary directory removed automatically when dropped.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates an isolated temporary directory for a single daemon IPC test.
    fn new(label: &str) -> Self {
        let id = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("phloxd-ipc-{label}-{pid}-{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp ipc test dir");
        Self { path }
    }

    /// Returns the root path of this temporary directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Creates a short unique socket path inside `/tmp` to stay within Unix socket path limits.
fn unique_socket_path(label: &str) -> PathBuf {
    let id = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    std::env::temp_dir().join(format!("phloxd-{label}-{pid}-{id}.sock"))
}

/// Spawns the compiled `phloxd` binary bound to `socket_path` with an isolated data dir and ephemeral DNS port.
fn spawn_phloxd(socket_path: &Path, data_dir: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_phloxd"))
        .arg("--socket")
        .arg(socket_path)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--db")
        .arg(data_dir.join("phlox.db"))
        .arg("--runtimes-dir")
        .arg(data_dir.join("runtimes"))
        .arg("--dns-addr")
        .arg("127.0.0.1:0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to spawn phloxd binary")
}

/// Waits until `client.ping()` succeeds or fails the test on timeout or early child exit.
fn wait_for_daemon_ready(child: &mut Child, client: &IpcClient) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);

    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("check child status") {
            panic!("phloxd exited prematurely before becoming ready: {status}");
        }

        if let Ok(pid) = client.ping() {
            return pid;
        }

        thread::sleep(Duration::from_millis(20));
    }

    let _ = child.kill();
    let _ = child.wait();
    panic!(
        "timed out waiting for phloxd to listen on {}",
        client.socket_path().display()
    );
}

#[test]
fn daemon_starts_serves_ping_and_status_and_shuts_down_cleanly() {
    let temp = TempDir::new("handshake");
    let socket_path = unique_socket_path("handshake");
    let _ = fs::remove_file(&socket_path);

    let mut child = spawn_phloxd(&socket_path, temp.path());
    let child_pid = child.id();
    let client = IpcClient::new(socket_path.clone());

    let ping_pid = wait_for_daemon_ready(&mut child, &client);
    assert_eq!(ping_pid, child_pid);

    let status = client.status().expect("status handshake should succeed");
    assert_eq!(status.pid, child_pid);
    assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.socket_path, socket_path.display().to_string());
    assert!(
        status.dns.running,
        "embedded DNS responder should be running"
    );
    assert!(
        status.dns.listen_addr.is_some(),
        "embedded DNS responder should report bound listen address"
    );

    client
        .shutdown()
        .expect("shutdown request should be acknowledged");

    let exit_status = child.wait().expect("wait for phloxd exit");
    assert!(
        exit_status.success(),
        "phloxd should exit cleanly, got {exit_status}"
    );
    assert!(
        !socket_path.exists(),
        "socket file should be removed on graceful shutdown"
    );
}

#[test]
fn daemon_cleans_up_stale_socket_file_on_startup() {
    let temp = TempDir::new("stale");
    let socket_path = unique_socket_path("stale");
    fs::write(&socket_path, b"stale-socket-placeholder").expect("write stale file");
    assert!(socket_path.exists());

    let mut child = spawn_phloxd(&socket_path, temp.path());
    let child_pid = child.id();
    let client = IpcClient::new(socket_path.clone());

    let ping_pid = wait_for_daemon_ready(&mut child, &client);
    assert_eq!(ping_pid, child_pid);

    client.shutdown().expect("shutdown should succeed");
    let exit_status = child.wait().expect("wait for phloxd exit");
    assert!(exit_status.success());
    assert!(!socket_path.exists());
}

#[test]
fn daemon_returns_error_for_malformed_request_and_stays_alive() {
    let temp = TempDir::new("malformed");
    let socket_path = unique_socket_path("malformed");
    let _ = fs::remove_file(&socket_path);

    let mut child = spawn_phloxd(&socket_path, temp.path());
    let child_pid = child.id();
    let client = IpcClient::new(socket_path.clone());

    let _ = wait_for_daemon_ready(&mut child, &client);

    let mut stream = UnixStream::connect(&socket_path).expect("connect raw stream");
    stream
        .write_all(b"{invalid-json\n")
        .expect("write malformed payload");
    stream.flush().expect("flush malformed payload");

    let mut response_line = String::new();
    let mut reader = BufReader::new(stream);
    reader
        .read_line(&mut response_line)
        .expect("read error response");

    let response: IpcResponse =
        serde_json::from_str(response_line.trim_end()).expect("parse error response");
    assert!(matches!(response, IpcResponse::Error { .. }));

    let ping_pid = client.ping().expect("daemon should remain responsive");
    assert_eq!(ping_pid, child_pid);

    client.shutdown().expect("shutdown should succeed");
    let exit_status = child.wait().expect("wait for phloxd exit");
    assert!(exit_status.success());
    assert!(!socket_path.exists());
}

#[test]
fn daemon_handles_concurrent_ipc_requests_without_errors() {
    let temp = TempDir::new("concurrent");
    let socket_path = unique_socket_path("concurrent");
    let _ = fs::remove_file(&socket_path);

    let mut child = spawn_phloxd(&socket_path, temp.path());
    let child_pid = child.id();
    let client = IpcClient::new(socket_path.clone());

    let _ = wait_for_daemon_ready(&mut child, &client);

    let worker_count = 8;
    let requests_per_worker = 4;
    let mut handles = Vec::with_capacity(worker_count);

    for worker_idx in 0..worker_count {
        let worker_client = IpcClient::new(socket_path.clone());

        handles.push(thread::spawn(move || {
            for req_idx in 0..requests_per_worker {
                match (worker_idx + req_idx) % 3 {
                    0 => {
                        let pid = worker_client.ping().expect("concurrent ping");
                        assert_eq!(pid, child_pid);
                    }
                    1 => {
                        let status = worker_client.status().expect("concurrent status");
                        assert_eq!(status.pid, child_pid);
                        assert!(status.dns.running);
                    }
                    _ => {
                        let states = worker_client
                            .list_project_states()
                            .expect("concurrent list_project_states");
                        assert!(states.is_empty());
                    }
                }
            }
        }));
    }

    for handle in handles {
        handle.join().expect("IPC worker thread should not panic");
    }

    client.shutdown().expect("shutdown should succeed");
    let exit_status = child.wait().expect("wait for phloxd exit");
    assert!(exit_status.success());
    assert!(!socket_path.exists());
}
