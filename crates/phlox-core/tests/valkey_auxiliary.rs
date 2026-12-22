//! Integration tests for Valkey catalog, config, registry, diagnostics, and CLI shims.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use phlox_core::doctor::HostRuntimeSnapshot;
use phlox_core::{
    check_ports, check_valkey_ports, list_log_sources, render_valkey_conf, resolve_shim_execution,
    valkey_conf_path, valkey_pid_path, AuxiliaryServiceConfig, AuxiliaryServiceId,
    AuxiliaryServiceState, AuxiliaryServiceStatus, DaemonStatus, DiagnosticStatus, DoctorContext,
    LogCategory, ProjectRegistry, RuntimeCatalog, RuntimeKind, ShimContext, ShimTool,
    StartupRecoverySummary, ValkeyConfig, DEFAULT_VALKEY_PORT,
};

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
            "phlox-valkey-core-{label}-{}-{nanos}",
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

#[cfg(unix)]
fn write_executable(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write executable");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x");
}

#[test]
fn catalog_exposes_valkey_across_all_four_targets() {
    let catalog = RuntimeCatalog::embedded().expect("embedded catalog parses");

    for target in [
        "linux-x86_64",
        "linux-aarch64",
        "macos-x86_64",
        "macos-aarch64",
    ] {
        let versions = catalog.available_versions(RuntimeKind::Valkey, target);
        assert!(
            versions.contains(&"8.1.1".to_string()),
            "missing Valkey 8.1.1 for {target}: {versions:?}"
        );

        let plan = catalog
            .resolve_download_plan(RuntimeKind::Valkey, "8.1.1", target)
            .expect("resolve valkey download plan");
        assert_eq!(plan.artifacts.len(), 1);
        assert!(plan.artifacts[0].url.contains(target));
        assert_eq!(
            plan.artifacts[0].expected_binaries,
            vec!["bin/valkey-cli", "bin/valkey-server"]
        );
    }
}

#[test]
fn render_valkey_conf_binds_loopback_and_toggles_persistence() {
    let conf_persistent = render_valkey_conf(&ValkeyConfig {
        port: 6380,
        data_dir: PathBuf::from("/tmp/phlox/data/valkey"),
        pid_path: PathBuf::from("/tmp/phlox/run/valkey.pid"),
        persistence: true,
    });

    assert!(conf_persistent.contains("bind 127.0.0.1 -::1"));
    assert!(conf_persistent.contains("protected-mode yes"));
    assert!(conf_persistent.contains("port 6380"));
    assert!(conf_persistent.contains("daemonize no"));
    assert!(conf_persistent.contains("dir \"/tmp/phlox/data/valkey\""));
    assert!(conf_persistent.contains("pidfile \"/tmp/phlox/run/valkey.pid\""));
    assert!(conf_persistent.contains("save 900 1"));
    assert!(conf_persistent.contains("dbfilename dump.rdb"));

    let conf_ephemeral = render_valkey_conf(&ValkeyConfig {
        port: DEFAULT_VALKEY_PORT,
        data_dir: PathBuf::from("/tmp/phlox/data/valkey"),
        pid_path: PathBuf::from("/tmp/phlox/run/valkey.pid"),
        persistence: false,
    });

    assert!(conf_ephemeral.contains("port 6379"));
    assert!(conf_ephemeral.contains("save \"\""));
}

#[test]
fn registry_persists_valkey_config_and_reserves_port_6379() {
    let temp = TempDir::new("registry");
    let db_path = temp.path.join("phlox.db");
    let registry = ProjectRegistry::open(&db_path).expect("open registry");

    let defaults = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Valkey)
        .expect("default valkey config");
    assert_eq!(defaults.primary_port, DEFAULT_VALKEY_PORT);
    assert!(!defaults.enabled);
    assert!(!defaults.autostart);
    assert_eq!(defaults.secondary_port, None);

    let updated = AuxiliaryServiceConfig {
        service_id: AuxiliaryServiceId::Valkey,
        enabled: true,
        autostart: true,
        primary_port: 6389,
        secondary_port: None,
        expose_https: false,
        memory_mb: None,
    };
    registry
        .upsert_auxiliary_service_config(&updated)
        .expect("save valkey config");

    let reloaded = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Valkey)
        .expect("reload valkey config");
    assert_eq!(reloaded, updated);

    let err = registry
        .set_db_port("mysql", "8.4.13.1", 6379)
        .expect_err("port 6379 must be reserved for Valkey");
    assert!(err.to_string().contains("6379"));
}

#[test]
fn valkey_port_conflict_and_doctor_integration() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind dummy port");
    let port = listener.local_addr().unwrap().port();

    let conflicts = check_valkey_ports(port);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].service, "Valkey");
    assert!(conflicts[0].summary().contains(&port.to_string()));
    assert!(conflicts[0].guidance.contains("Services"));

    let temp = TempDir::new("doctor");
    let db_path = temp.path.join("phlox.db");
    let registry = ProjectRegistry::open(&db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Valkey,
            enabled: true,
            autostart: false,
            primary_port: port,
            secondary_port: None,
            expose_https: false,
            memory_mb: None,
        })
        .expect("save valkey cfg");

    // Pick free ports for Caddy so only Valkey conflicts.
    let mut ctx = DoctorContext::from_host_runtime(HostRuntimeSnapshot {
        phlox_dir: temp.path.clone(),
        home_dir: temp.path.clone(),
        daemon_connected: false,
        daemon_status: None,
        daemon_error: None,
        running_project_count: 0,
        projects: Vec::new(),
        certutil_available: false,
    });
    ctx.http_port = 0;
    ctx.https_port = 0;
    ctx.caddy_admin_addr = "127.0.0.1:0".to_string();

    let check = check_ports(&ctx);
    assert_eq!(check.status, DiagnosticStatus::Fail);
    assert!(check.details.iter().any(|d| d.contains("Valkey")));

    // When daemon reports Valkey running on that port, it is owned by Phlox (no conflict).
    ctx.daemon_connected = true;
    ctx.daemon_status = Some(DaemonStatus {
        pid: std::process::id(),
        version: "test".to_string(),
        socket_path: temp.path.join("run/phloxd.sock").display().to_string(),
        uptime_secs: 0,
        dns: phlox_core::DnsResponderStatus::default(),
        port_conflicts: Vec::new(),
        startup_recovery: StartupRecoverySummary::default(),
        memory_bytes: None,
        auxiliary_services: vec![AuxiliaryServiceStatus {
            service_id: AuxiliaryServiceId::Valkey,
            state: AuxiliaryServiceState::Running,
            version: Some("8.1.1".to_string()),
            pid: Some(std::process::id()),
            primary_port: port,
            secondary_port: None,
            web_ui_url: None,
            https_url: None,
            expose_https: false,
            enabled: true,
            autostart: false,
            memory_mb: None,
            memory_bytes: None,
            last_error: None,
        }],
    });

    let owned_check = check_ports(&ctx);
    assert_eq!(owned_check.status, DiagnosticStatus::Pass);
    assert!(owned_check
        .details
        .iter()
        .any(|d| d.contains("Phlox managed Valkey active")));

    let sources = list_log_sources(&temp.path, &[]);
    assert!(sources
        .iter()
        .any(|src| src.category == LogCategory::Service && src.id == "valkey"));
}

#[cfg(unix)]
#[test]
fn valkey_and_redis_cli_shims_target_active_port_and_fall_back_when_stopped() {
    let temp = TempDir::new("shims");
    let phlox_dir = temp.path.join(".phlox");
    let runtimes_dir = phlox_dir.join("runtimes");
    let host_bin = temp.path.join("host-bin");
    fs::create_dir_all(&host_bin).expect("create host bin");

    let managed_cli = runtimes_dir.join("valkey/8.1.1/bin/valkey-cli");
    let host_valkey_cli = host_bin.join("valkey-cli");
    let host_redis_cli = host_bin.join("redis-cli");
    write_executable(&managed_cli, "#!/bin/sh\necho managed\n");
    write_executable(&host_valkey_cli, "#!/bin/sh\necho host-valkey\n");
    write_executable(&host_redis_cli, "#!/bin/sh\necho host-redis\n");

    let conf = valkey_conf_path(&phlox_dir);
    fs::create_dir_all(conf.parent().unwrap()).expect("create conf dir");
    fs::write(&conf, "port 6391\n").expect("write valkey.conf");

    let ctx = ShimContext {
        phlox_dir: phlox_dir.clone(),
        db_path: phlox_dir.join("phlox.db"),
        runtimes_dir,
        cwd: temp.path.clone(),
        path_env: Some(OsString::from(host_bin.as_os_str())),
        current_exe: None,
        existing_env: BTreeMap::new(),
    };

    // Stopped -> transparent fallback to system valkey-cli and redis-cli.
    let valkey_fallback =
        resolve_shim_execution(ShimTool::ValkeyCli, &[OsString::from("ping")], &ctx)
            .expect("host valkey-cli fallback");
    assert_eq!(valkey_fallback.program, host_valkey_cli);
    assert_eq!(valkey_fallback.args, vec![OsString::from("ping")]);

    let redis_fallback =
        resolve_shim_execution(ShimTool::RedisCli, &[OsString::from("ping")], &ctx)
            .expect("host redis-cli fallback");
    assert_eq!(redis_fallback.program, host_redis_cli);
    assert_eq!(redis_fallback.args, vec![OsString::from("ping")]);

    // Running -> targets managed valkey-cli with active port 6391.
    let mut sleeper = Command::new("sleep")
        .arg("10")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleeper");
    let pid_path = valkey_pid_path(&phlox_dir.join("run"));
    fs::create_dir_all(pid_path.parent().unwrap()).expect("create run dir");
    fs::write(&pid_path, format!("{}\n", sleeper.id())).expect("write pid");

    let valkey_managed =
        resolve_shim_execution(ShimTool::ValkeyCli, &[OsString::from("ping")], &ctx)
            .expect("managed valkey-cli");
    assert_eq!(valkey_managed.program, managed_cli);
    assert_eq!(
        valkey_managed.args,
        vec![
            OsString::from("-h"),
            OsString::from("127.0.0.1"),
            OsString::from("-p"),
            OsString::from("6391"),
            OsString::from("ping"),
        ]
    );

    let redis_compat =
        resolve_shim_execution(ShimTool::RedisCli, &[OsString::from("--help")], &ctx)
            .expect("managed redis-cli compat");
    assert_eq!(redis_compat.program, managed_cli);
    assert_eq!(
        redis_compat.args,
        vec![
            OsString::from("-h"),
            OsString::from("127.0.0.1"),
            OsString::from("-p"),
            OsString::from("6391"),
            OsString::from("--help"),
        ]
    );

    // Explicit host/port flags are not duplicated.
    let explicit = resolve_shim_execution(
        ShimTool::ValkeyCli,
        &[
            OsString::from("-p"),
            OsString::from("6380"),
            OsString::from("ping"),
        ],
        &ctx,
    )
    .expect("explicit port preserved");
    assert_eq!(
        explicit.args,
        vec![
            OsString::from("-p"),
            OsString::from("6380"),
            OsString::from("ping"),
        ]
    );

    // Command arguments or option values starting with -h/-p/-u/-s must not suppress -h/-p injection.
    for args in [
        vec![
            OsString::from("SET"),
            OsString::from("mykey"),
            OsString::from("-hello"),
        ],
        vec![
            OsString::from("-a"),
            OsString::from("-secret"),
            OsString::from("PING"),
        ],
        vec![OsString::from("--"), OsString::from("-h")],
    ] {
        let plan = resolve_shim_execution(ShimTool::ValkeyCli, &args, &ctx)
            .expect("inject endpoint for non-endpoint flags");
        assert_eq!(plan.args[0], OsString::from("-h"));
        assert_eq!(plan.args[1], OsString::from("127.0.0.1"));
        assert_eq!(plan.args[2], OsString::from("-p"));
        assert_eq!(plan.args[3], OsString::from("6391"));
        assert_eq!(&plan.args[4..], args.as_slice());
    }

    let _ = sleeper.kill();
    let _ = sleeper.wait();
}
