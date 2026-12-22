//! Integration tests for Memcached catalog, registry, ports, diagnostics, `ext-memcached`, and uninstall.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use phlox_core::doctor::HostRuntimeSnapshot;
use phlox_core::{
    check_daemon_and_services, check_memcached_ports, check_ports, inspect_php_memcached_support,
    parse_php_modules_has_memcached, AuxiliaryServiceConfig, AuxiliaryServiceId,
    AuxiliaryServiceState, AuxiliaryServiceStatus, DaemonStatus, DbEngine, DiagnosticStatus,
    DoctorContext, ProjectRegistry, RegistryError, RuntimeCatalog, RuntimeKind,
    StartupRecoverySummary, DEFAULT_MEMCACHED_MEMORY_MB, DEFAULT_MEMCACHED_PORT,
};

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
            "phlox-memcached-core-{label}-{}-{nanos}",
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

fn repo_catalog() -> RuntimeCatalog {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let catalog_path = manifest_dir.join("../../feeds/catalog.json");
    let raw = fs::read_to_string(&catalog_path).expect("read feeds/catalog.json");
    RuntimeCatalog::from_json(&raw).expect("parse feeds/catalog.json")
}

fn install_fake_php(runtimes_dir: &Path, version: &str, modules: &str) {
    let bin_dir = runtimes_dir.join("php").join(version).join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake php bin dir");
    let php_bin = bin_dir.join("php");
    let script = format!("#!/bin/sh\nif [ \"$1\" = \"-m\" ]; then\ncat <<'EOF'\n{modules}\nEOF\nexit 0\nfi\nexit 1\n");
    fs::write(&php_bin, script).expect("write fake php");
    let mut perms = fs::metadata(&php_bin).expect("stat").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&php_bin, perms).expect("chmod");
}

#[test]
fn catalog_resolves_memcached_for_all_four_targets() {
    let catalog = repo_catalog();

    for target in [
        "linux-x86_64",
        "linux-aarch64",
        "macos-x86_64",
        "macos-aarch64",
    ] {
        let versions = catalog.available_versions(RuntimeKind::Memcached, target);
        assert!(
            versions.contains(&"1.6.38".to_string()),
            "missing Memcached 1.6.38 for {target}: {versions:?}"
        );

        let plan = catalog
            .resolve_download_plan(RuntimeKind::Memcached, "1.6.38", target)
            .expect("resolve memcached download plan");
        assert_eq!(plan.artifacts.len(), 1);
        assert!(plan.artifacts[0].url.contains(target));
        assert!(plan.artifacts[0].sha256_url.is_some());
    }
}

#[test]
fn registry_persists_memcached_port_and_memory_and_reserves_11211() {
    let temp = TempDir::new("registry");
    let db_path = temp.path.join("phlox.db");
    let registry = ProjectRegistry::open(&db_path).expect("open registry");

    let defaults = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Memcached)
        .expect("default memcached config");
    assert_eq!(defaults.primary_port, DEFAULT_MEMCACHED_PORT);
    assert_eq!(defaults.memory_mb, Some(DEFAULT_MEMCACHED_MEMORY_MB));
    assert!(!defaults.enabled);
    assert!(!defaults.autostart);
    assert_eq!(defaults.secondary_port, None);

    let updated = AuxiliaryServiceConfig {
        service_id: AuxiliaryServiceId::Memcached,
        enabled: true,
        autostart: true,
        primary_port: 11222,
        secondary_port: None,
        expose_https: false,
        memory_mb: Some(128),
    };
    registry
        .upsert_auxiliary_service_config(&updated)
        .expect("save memcached config");

    let reloaded = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Memcached)
        .expect("reload memcached config");
    assert_eq!(reloaded, updated);

    let invalid = AuxiliaryServiceConfig {
        memory_mb: Some(0),
        ..updated
    };
    let err = registry
        .upsert_auxiliary_service_config(&invalid)
        .expect_err("memory_mb == 0 must be rejected");
    assert!(matches!(err, RegistryError::InvalidAuxiliaryConfig { .. }));

    registry
        .set_db_port(DbEngine::Mysql.as_str(), "8.4.13.1", DEFAULT_MEMCACHED_PORT)
        .expect_err("port 11211 must be reserved for Memcached");
}

#[test]
fn port_conflict_probe_and_doctor_check_handle_memcached() {
    let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
    let port = blocker.local_addr().unwrap().port();

    let conflicts = check_memcached_ports(port);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].service, "Memcached");
    assert_eq!(conflicts[0].port, port);

    let temp = TempDir::new("doctor");
    let db_path = temp.path.join("phlox.db");
    let registry = ProjectRegistry::open(&db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Memcached,
            enabled: true,
            autostart: false,
            primary_port: port,
            secondary_port: None,
            expose_https: false,
            memory_mb: Some(96),
        })
        .expect("save memcached cfg");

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
    assert!(check.details.iter().any(|d| d.contains("Memcached")));
    assert!(check.details.iter().any(|d| d.contains("96 MB")));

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
            service_id: AuxiliaryServiceId::Memcached,
            state: AuxiliaryServiceState::Running,
            version: Some("1.6.38".to_string()),
            pid: Some(std::process::id()),
            primary_port: port,
            secondary_port: None,
            web_ui_url: None,
            https_url: None,
            expose_https: false,
            enabled: true,
            autostart: false,
            memory_mb: Some(96),
            memory_bytes: None,
            last_error: None,
        }],
    });

    let owned_check = check_ports(&ctx);
    assert_eq!(owned_check.status, DiagnosticStatus::Pass);
    assert!(owned_check
        .details
        .iter()
        .any(|d| d.contains("Phlox managed Memcached active")));
}

#[test]
fn detects_php_ext_memcached_accurately() {
    assert!(parse_php_modules_has_memcached("[PHP Modules]\ncore\nmemcached\n"));
    assert!(parse_php_modules_has_memcached("Memcached\n"));
    assert!(!parse_php_modules_has_memcached("[PHP Modules]\ncore\nmemcache\nredis\n"));

    let temp = TempDir::new("php-ext");
    let runtimes = temp.path.join("runtimes");
    install_fake_php(&runtimes, "8.3.10", "[PHP Modules]\ncore\nredis\n");
    install_fake_php(&runtimes, "8.4.1", "[PHP Modules]\ncore\nmemcached\n");

    let statuses = inspect_php_memcached_support(&runtimes);
    assert_eq!(statuses.len(), 2);

    let php83 = statuses.iter().find(|s| s.version == "8.3.10").unwrap();
    let php84 = statuses.iter().find(|s| s.version == "8.4.1").unwrap();
    assert!(!php83.has_extension);
    assert!(php84.has_extension);
}

#[test]
fn doctor_daemon_check_reports_ext_memcached_and_warns_when_enabled_without_it() {
    let temp = TempDir::new("doctor-ext");
    let runtimes = temp.path.join("runtimes");
    install_fake_php(&runtimes, "8.3.10", "[PHP Modules]\ncore\nredis\n");

    let mut ctx = DoctorContext::from_host_runtime(HostRuntimeSnapshot {
        phlox_dir: temp.path.clone(),
        home_dir: temp.path.clone(),
        daemon_connected: true,
        daemon_status: None,
        daemon_error: None,
        running_project_count: 0,
        projects: Vec::new(),
        certutil_available: false,
    });
    ctx.runtimes_dir = Some(runtimes.clone());

    // When Memcached is NOT enabled, missing ext-memcached is informational (Pass).
    let pass_check = check_daemon_and_services(&ctx);
    assert_eq!(pass_check.status, DiagnosticStatus::Pass);
    assert!(pass_check
        .details
        .iter()
        .any(|d| d.contains("not loaded in any installed PHP runtime")));

    // When Memcached is enabled in daemon status with no ext-memcached, elevate to Warn.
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
            service_id: AuxiliaryServiceId::Memcached,
            state: AuxiliaryServiceState::Running,
            version: Some("1.6.38".to_string()),
            pid: Some(std::process::id()),
            primary_port: 11211,
            secondary_port: None,
            web_ui_url: None,
            https_url: None,
            expose_https: false,
            enabled: true,
            autostart: false,
            memory_mb: Some(64),
            memory_bytes: None,
            last_error: None,
        }],
    });
    let warn_check = check_daemon_and_services(&ctx);
    assert_eq!(warn_check.status, DiagnosticStatus::Warn);
    assert!(warn_check.fix_hint.is_some());

    // Mixed: add PHP 8.4 with ext-memcached -> Pass with both lists reported.
    install_fake_php(&runtimes, "8.4.1", "[PHP Modules]\ncore\nmemcached\n");
    let mixed_check = check_daemon_and_services(&ctx);
    assert_eq!(mixed_check.status, DiagnosticStatus::Pass);
    assert!(mixed_check
        .details
        .iter()
        .any(|d| d.contains("loaded in [8.4.1], missing in [8.3.10]")));

    // All loaded: remove PHP 8.3 -> Pass reporting all installed runtimes.
    fs::remove_dir_all(runtimes.join("php/8.3.10")).expect("remove php 8.3");
    let all_check = check_daemon_and_services(&ctx);
    assert_eq!(all_check.status, DiagnosticStatus::Pass);
    assert!(all_check
        .details
        .iter()
        .any(|d| d.contains("loaded in all installed PHP runtimes (8.4.1)")));
}
