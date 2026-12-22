//! End-to-end supervision tests for the global Memcached auxiliary service.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use phlox_core::{
    memcached_log_path, memcached_pid_path, AuxiliaryServiceConfig, AuxiliaryServiceId,
    AuxiliaryServiceState, ProjectRegistry,
};
use phloxd::config::DaemonConfig;
use phloxd::recovery::{recover_orphaned_state, tracked_pid_path};
use phloxd::supervisor::ProcessSupervisor;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "phlox-memcached-sup-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn daemon_config(root: &Path) -> DaemonConfig {
    let phlox_dir = root.join(".phlox");
    DaemonConfig {
        socket_path: phlox_dir.join("run/phloxd.sock"),
        db_path: phlox_dir.join("phlox.db"),
        runtimes_dir: phlox_dir.join("runtimes"),
        phlox_dir,
        dns_addr: "127.0.0.1:0".to_string(),
        http_port: 0,
        https_port: 0,
        apache_port: 0,
        nginx_port: 18081,
        caddy_admin_addr: "127.0.0.1:0".to_string(),
    }
}

/// Installs a fake `memcached` executable backed by Python's `socket` module that accepts TCP
/// connections on `-l <host> -p <port>`, logs `-m <memory_mb>`, and exits cleanly on SIGTERM.
fn install_fake_memcached(runtimes_dir: &Path, version: &str) -> PathBuf {
    let bin_dir = runtimes_dir.join("memcached").join(version).join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake memcached bin dir");
    let binary = bin_dir.join("memcached");
    let script = r#"#!/usr/bin/env python3
import signal, socket, sys

host = "127.0.0.1"
port = 11211
memory_mb = 64
args = sys.argv[1:]
i = 0
while i < len(args):
    if args[i] == "-l" and i + 1 < len(args):
        host = args[i + 1]
        i += 2
    elif args[i] == "-p" and i + 1 < len(args):
        port = int(args[i + 1])
        i += 2
    elif args[i] == "-m" and i + 1 < len(args):
        memory_mb = int(args[i + 1])
        i += 2
    else:
        i += 1

running = True
def handle_term(_signum, _frame):
    global running
    running = False

signal.signal(signal.SIGTERM, handle_term)
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind((host, port))
srv.listen(8)
srv.settimeout(0.05)
print(f"fake-memcached starting on {host}:{port} limit={memory_mb}MB", flush=True)
while running:
    try:
        conn, _ = srv.accept()
        conn.close()
    except socket.timeout:
        continue
    except OSError:
        break
srv.close()
print("fake-memcached stopped cleanly", flush=True)
"#;
    fs::write(&binary, script).expect("write fake memcached");
    let mut perms = fs::metadata(&binary).expect("stat").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&binary, perms).expect("chmod");
    binary
}

#[test]
fn memcached_starts_restarts_with_updated_settings_and_stops_cleanly() {
    let temp = TempDir::new("lifecycle");
    let cfg = daemon_config(&temp.path);
    install_fake_memcached(&cfg.runtimes_dir, "1.6.38");

    let port1 = free_port();
    let port2 = free_port();

    let registry = ProjectRegistry::open(&cfg.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Memcached,
            enabled: false,
            autostart: false,
            primary_port: port1,
            secondary_port: None,
            expose_https: false,
            memory_mb: Some(64),
        })
        .expect("save initial memcached config");

    let mut supervisor = ProcessSupervisor::new(cfg.clone());
    let started = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Memcached)
        .expect("start memcached");

    assert_eq!(started.state, AuxiliaryServiceState::Running);
    assert_eq!(started.version.as_deref(), Some("1.6.38"));
    assert_eq!(started.primary_port, port1);
    assert_eq!(started.memory_mb, Some(64));
    assert!(started.pid.is_some());
    assert!(memcached_pid_path(&cfg.run_dir()).is_file());
    assert!(tracked_pid_path(&cfg.run_dir(), "memcached").is_file());

    assert!(supervisor.total_stack_memory_bytes(std::process::id()).is_some());

    // Change port and memory limit and restart.
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Memcached,
            enabled: true,
            autostart: false,
            primary_port: port2,
            secondary_port: None,
            expose_https: false,
            memory_mb: Some(128),
        })
        .expect("update memcached settings");

    let restarted = supervisor
        .restart_auxiliary_service(AuxiliaryServiceId::Memcached)
        .expect("restart memcached");
    assert_eq!(restarted.state, AuxiliaryServiceState::Running);
    assert_eq!(restarted.primary_port, port2);
    assert_eq!(restarted.memory_mb, Some(128));

    let stopped = supervisor
        .stop_auxiliary_service(AuxiliaryServiceId::Memcached)
        .expect("stop memcached");
    assert_eq!(stopped.state, AuxiliaryServiceState::Stopped);
    assert!(stopped.pid.is_none());
    assert!(!memcached_pid_path(&cfg.run_dir()).exists());
    assert!(!tracked_pid_path(&cfg.run_dir(), "memcached").exists());

    let rebound = TcpListener::bind(("127.0.0.1", port2)).expect("port2 released");
    drop(rebound);

    let log = fs::read_to_string(memcached_log_path(&cfg.phlox_dir)).expect("read memcached.log");
    assert!(log.contains(&format!("127.0.0.1:{port1} limit=64MB")));
    assert!(log.contains(&format!("127.0.0.1:{port2} limit=128MB")));
    assert!(log.contains("fake-memcached stopped cleanly"));
}

#[test]
fn memcached_start_rejects_port_conflict() {
    let temp = TempDir::new("conflict");
    let cfg = daemon_config(&temp.path);
    install_fake_memcached(&cfg.runtimes_dir, "1.6.38");

    let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
    let occupied_port = blocker.local_addr().unwrap().port();

    let registry = ProjectRegistry::open(&cfg.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Memcached,
            enabled: false,
            autostart: false,
            primary_port: occupied_port,
            secondary_port: None,
            expose_https: false,
            memory_mb: Some(64),
        })
        .expect("save conflicting port");

    let mut supervisor = ProcessSupervisor::new(cfg);
    let err = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Memcached)
        .expect_err("must reject occupied port");
    assert!(err.to_string().contains(&occupied_port.to_string()));
    assert!(err.to_string().contains("Memcached"));

    drop(blocker);
}

#[test]
fn memcached_autostart_survives_stop_project_and_recovers_orphan() {
    let temp = TempDir::new("autostart-recovery");
    let cfg = daemon_config(&temp.path);
    install_fake_memcached(&cfg.runtimes_dir, "1.6.38");

    let port = free_port();
    let registry = ProjectRegistry::open(&cfg.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Memcached,
            enabled: false,
            autostart: true,
            primary_port: port,
            secondary_port: None,
            expose_https: false,
            memory_mb: Some(64),
        })
        .expect("save autostart memcached config");

    let mut supervisor = ProcessSupervisor::new(cfg.clone());
    supervisor.autostart_auxiliary_services();

    let states = supervisor.list_auxiliary_service_states();
    let mc = states
        .iter()
        .find(|s| s.service_id == AuxiliaryServiceId::Memcached)
        .expect("memcached status");
    assert_eq!(mc.state, AuxiliaryServiceState::Running);

    let _ = supervisor.stop_project(999_999);
    assert!(supervisor.list_auxiliary_service_states().iter().any(|s| {
        s.service_id == AuxiliaryServiceId::Memcached && s.state == AuxiliaryServiceState::Running
    }));

    let tracked = tracked_pid_path(&cfg.run_dir(), "memcached");
    let pid_file = memcached_pid_path(&cfg.run_dir());
    assert!(tracked.is_file());
    assert!(pid_file.is_file());

    let summary = recover_orphaned_state(&cfg.phlox_dir, &cfg.run_dir());
    assert_eq!(summary.terminated_orphans, 1);
    assert!(!tracked.exists());
    assert!(!pid_file.exists());

    supervisor.shutdown_all();
}
