//! End-to-end supervision tests for the global Valkey auxiliary service.

#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use phlox_core::{
    valkey_conf_path, valkey_data_dir, valkey_log_path, valkey_pid_path, AuxiliaryServiceConfig,
    AuxiliaryServiceId, AuxiliaryServiceState, ProjectRegistry,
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
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "phlox-valkey-sup-{label}-{}-{nanos}",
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
        nginx_port: 0,
        caddy_admin_addr: "127.0.0.1:0".to_string(),
    }
}

/// Installs a fake `valkey-server` script that reads `port <N>` from `valkey.conf` and listens on it.
fn install_fake_valkey(runtimes_dir: &Path, version: &str) {
    let bin = runtimes_dir
        .join("valkey")
        .join(version)
        .join("bin/valkey-server");
    fs::create_dir_all(bin.parent().unwrap()).expect("create valkey bin dir");

    let script = r#"#!/usr/bin/env python3
import signal, socket, sys

conf_path = sys.argv[1]
port = 6379
with open(conf_path, "r", encoding="utf-8") as fh:
    for line in fh:
        stripped = line.strip()
        if stripped.startswith("port "):
            port = int(stripped.split()[1])

print(f"fake-valkey starting on 127.0.0.1:{port} using {conf_path}", flush=True)

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", port))
srv.listen(8)

running = True
def stop(_sig, _frame):
    global running
    running = False
    try:
        srv.close()
    except OSError:
        pass

signal.signal(signal.SIGTERM, stop)
while running:
    try:
        conn, _ = srv.accept()
        conn.close()
    except OSError:
        break
print("fake-valkey stopped cleanly", flush=True)
"#;

    fs::write(&bin, script).expect("write fake valkey-server");
    let mut perms = fs::metadata(&bin).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).expect("chmod +x");
}

#[test]
fn valkey_supervision_start_restart_stop_and_cleanup() {
    let temp = TempDir::new("lifecycle");
    let cfg = daemon_config(&temp.path);
    install_fake_valkey(&cfg.runtimes_dir, "8.1.1");

    let port1 = free_port();
    let port2 = free_port();

    let registry = ProjectRegistry::open(&cfg.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Valkey,
            enabled: false,
            autostart: false,
            primary_port: port1,
            secondary_port: None,
            expose_https: false,
            memory_mb: None,
        })
        .expect("save initial valkey config");

    let mut supervisor = ProcessSupervisor::new(cfg.clone());
    let started = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Valkey)
        .expect("start valkey");

    assert_eq!(started.state, AuxiliaryServiceState::Running);
    assert_eq!(started.version.as_deref(), Some("8.1.1"));
    assert_eq!(started.primary_port, port1);
    assert!(started.pid.is_some());
    assert!(valkey_conf_path(&cfg.phlox_dir).is_file());
    assert!(valkey_data_dir(&cfg.phlox_dir).is_dir());
    assert!(valkey_pid_path(&cfg.run_dir()).is_file());
    assert!(tracked_pid_path(&cfg.run_dir(), "valkey").is_file());

    let conf = fs::read_to_string(valkey_conf_path(&cfg.phlox_dir)).expect("read valkey.conf");
    assert!(conf.contains(&format!("port {port1}")));
    assert!(conf.contains("bind 127.0.0.1"));

    assert!(supervisor.total_stack_memory_bytes(std::process::id()).is_some());

    // Change port and restart.
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Valkey,
            enabled: true,
            autostart: false,
            primary_port: port2,
            secondary_port: None,
            expose_https: false,
            memory_mb: None,
        })
        .expect("update valkey port");

    let restarted = supervisor
        .restart_auxiliary_service(AuxiliaryServiceId::Valkey)
        .expect("restart valkey on new port");
    assert_eq!(restarted.state, AuxiliaryServiceState::Running);
    assert_eq!(restarted.primary_port, port2);

    // Stop cleanly and verify port and PID artifacts are released.
    let stopped = supervisor
        .stop_auxiliary_service(AuxiliaryServiceId::Valkey)
        .expect("stop valkey");
    assert_eq!(stopped.state, AuxiliaryServiceState::Stopped);
    assert!(stopped.pid.is_none());
    assert!(!valkey_pid_path(&cfg.run_dir()).exists());
    assert!(!tracked_pid_path(&cfg.run_dir(), "valkey").exists());

    // Rebind succeeds immediately after clean stop.
    let rebound = TcpListener::bind(("127.0.0.1", port2)).expect("port2 released");
    drop(rebound);

    let log = fs::read_to_string(valkey_log_path(&cfg.phlox_dir)).expect("read valkey.log");
    assert!(log.contains("fake-valkey starting"));
    assert!(log.contains("fake-valkey stopped cleanly"));
}

#[test]
fn valkey_start_rejects_port_conflict() {
    let temp = TempDir::new("conflict");
    let cfg = daemon_config(&temp.path);
    install_fake_valkey(&cfg.runtimes_dir, "8.1.1");

    let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
    let occupied_port = blocker.local_addr().unwrap().port();

    let registry = ProjectRegistry::open(&cfg.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Valkey,
            enabled: false,
            autostart: false,
            primary_port: occupied_port,
            secondary_port: None,
            expose_https: false,
            memory_mb: None,
        })
        .expect("save conflicting port");

    let mut supervisor = ProcessSupervisor::new(cfg);
    let err = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Valkey)
        .expect_err("must reject occupied port");
    assert!(err.to_string().contains(&occupied_port.to_string()));
    assert!(err.to_string().contains("Valkey"));

    drop(blocker);
}

#[test]
fn valkey_autostart_survives_stop_project_and_recovers_orphan() {
    let temp = TempDir::new("autostart-recovery");
    let cfg = daemon_config(&temp.path);
    install_fake_valkey(&cfg.runtimes_dir, "8.1.1");

    let port = free_port();
    let registry = ProjectRegistry::open(&cfg.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Valkey,
            enabled: false,
            autostart: true,
            primary_port: port,
            secondary_port: None,
            expose_https: false,
            memory_mb: None,
        })
        .expect("save autostart valkey config");

    let mut supervisor = ProcessSupervisor::new(cfg.clone());
    supervisor.autostart_auxiliary_services();

    let states = supervisor.list_auxiliary_service_states();
    let valkey = states
        .iter()
        .find(|s| s.service_id == AuxiliaryServiceId::Valkey)
        .expect("valkey state");
    assert_eq!(valkey.state, AuxiliaryServiceState::Running);
    assert_eq!(valkey.primary_port, port);

    // Stopping a project (even when no projects are running) leaves Valkey alive.
    let project_root = temp.path.join("site");
    fs::create_dir_all(&project_root).expect("create project root");
    let project = registry
        .add_project(phlox_core::NewProject {
            name: Some("Demo".to_string()),
            root_path: project_root,
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            db_engine: Some("sqlite".to_string()),
            db_version: None,
            db_name: None,
            composer_version: None,
            web_server: None,
            domain: None,
            protocol: None,
            group_id: None,
        })
        .expect("add project");
    let stop_state = supervisor
        .stop_project(project.id)
        .expect("stop project succeeds");
    assert_eq!(stop_state.state, phlox_core::ProjectRunState::Stopped);

    let after_stop = supervisor.list_auxiliary_service_states();
    let valkey_after = after_stop
        .iter()
        .find(|s| s.service_id == AuxiliaryServiceId::Valkey)
        .expect("valkey state after stop_project");
    assert_eq!(valkey_after.state, AuxiliaryServiceState::Running);

    // Orphan recovery terminates the live tracked Valkey process and removes PID files.
    let tracked = tracked_pid_path(&cfg.run_dir(), "valkey");
    let pid_file = valkey_pid_path(&cfg.run_dir());
    assert!(tracked.is_file());
    assert!(pid_file.is_file());

    let summary = recover_orphaned_state(&cfg.phlox_dir, &cfg.run_dir());
    assert_eq!(summary.terminated_orphans, 1);
    assert!(!tracked.exists());
    assert!(!pid_file.exists());

    supervisor.shutdown_all();
}
