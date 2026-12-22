//! Integration tests for the Phlox Diagnostics / Doctor engine across clean and deliberately
//! broken setups without modifying any host OS files or invoking `sudo`.

use std::ffi::OsString;
use std::fs;
use std::net::{TcpListener, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use phlox_core::{
    apply_ca_trust_plan_to_root, apply_setup_plan_to_root, bin_dir_from_phlox_dir,
    build_ca_trust_plan, build_setup_plan, caddy_local_ca_cert_path, install_shims_for_phlox_dir,
    parse_dns_addr, run_doctor, service_log_path, CaTrustConfig, CaTrustPlatform, CommandRunner,
    DaemonStatus, DiagnosticStatus, DnsResponderStatus, DoctorContext, LinuxCaStore,
    LinuxDnsBackend, NewProject, ProjectRegistry, SetupConfig, SetupError, SetupPlatform,
    StartupRecoverySummary, CHECK_ID_CA_TRUST, CHECK_ID_DAEMON_SERVICES, CHECK_ID_PATH_SHIMS,
    CHECK_ID_PORTS, CHECK_ID_WILDCARD_DNS,
};

/// Lightweight RAII temporary directory for isolated integration tests.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory inside `std::env::temp_dir()`.
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "phlox-doctor-int-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    /// Returns the filesystem path of this temporary directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Configurable fake [`CommandRunner`] for CA trust verification in integration tests.
struct FakeRunner {
    succeed: bool,
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, _args: &[String]) -> Result<(), SetupError> {
        if self.succeed {
            return Ok(());
        }

        Err(SetupError::CommandFailed {
            program: program.to_string(),
            code: Some(1),
            stderr: "mock failure".to_string(),
        })
    }
}

/// Writes an executable placeholder script at `path`.
fn write_executable(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }

    fs::write(path, "#!/bin/sh\nexit 0\n").expect("write executable");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x");
}

/// Returns a currently free local ephemeral TCP port.
fn free_ephemeral_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

/// Starts a lightweight ephemeral UDP DNS responder answering `*.test` `A` queries.
fn spawn_test_dns_server() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind UDP socket");
    socket
        .set_read_timeout(Some(Duration::from_millis(25)))
        .expect("set read timeout");
    let addr = socket.local_addr().expect("local addr").to_string();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        let mut buf = [0u8; 512];

        while !worker_stop.load(Ordering::SeqCst) {
            if let Ok((len, peer)) = socket.recv_from(&mut buf) {
                if len < 12 {
                    continue;
                }

                let mut reply = Vec::with_capacity(len + 16);
                reply.extend_from_slice(&buf[0..2]);
                reply.extend_from_slice(&0x8180u16.to_be_bytes());
                reply.extend_from_slice(&1u16.to_be_bytes());
                reply.extend_from_slice(&1u16.to_be_bytes());
                reply.extend_from_slice(&0u16.to_be_bytes());
                reply.extend_from_slice(&0u16.to_be_bytes());
                reply.extend_from_slice(&buf[12..len]);
                reply.extend_from_slice(&[0xC0, 0x0C]);
                reply.extend_from_slice(&1u16.to_be_bytes());
                reply.extend_from_slice(&1u16.to_be_bytes());
                reply.extend_from_slice(&60u32.to_be_bytes());
                reply.extend_from_slice(&4u16.to_be_bytes());
                reply.extend_from_slice(&[127, 0, 0, 1]);
                let _ = socket.send_to(&reply, peer);
            }
        }
    });

    (addr, stop, handle)
}

#[test]
fn doctor_reports_all_pass_for_clean_linux_setup_with_real_registry_shims_and_ca_plan() {
    let temp = TempDir::new("clean-linux");
    let phlox_dir = temp.path().join(".phlox");
    let system_root = temp.path().join("sysroot");
    let home_dir = temp.path().join("home");
    let host_bin = temp.path().join("usr-bin");
    let project_dir = temp.path().join("projects/shop");

    fs::create_dir_all(&phlox_dir).expect("phlox dir");
    fs::create_dir_all(&system_root).expect("sysroot");
    fs::create_dir_all(&home_dir).expect("home");
    fs::create_dir_all(&project_dir).expect("project dir");

    // Register a real project in SQLite.
    let registry = ProjectRegistry::open(&phlox_dir.join("phlox.db")).expect("open registry");
    registry
        .add_project(NewProject {
            name: Some("Shop".to_string()),
            root_path: project_dir.clone(),
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
            domain: Some("shop.test".to_string()),
            protocol: Some("https".to_string()),
        })
        .expect("add project");
    let projects = registry.list_projects().expect("list projects");

    // Install real symlink shims into `<temp>/.phlox/bin`.
    let fake_shim_exe = temp.path().join("phlox-shim");
    write_executable(&fake_shim_exe);
    install_shims_for_phlox_dir(&fake_shim_exe, &phlox_dir).expect("install shims");

    // Host `php` exists in `host_bin`, placed AFTER `~/.phlox/bin` in PATH.
    write_executable(&host_bin.join("php"));
    let bin_dir = bin_dir_from_phlox_dir(&phlox_dir);
    let path_env = std::env::join_paths([&bin_dir, &host_bin]).expect("join PATH");

    // Start mock embedded DNS responder and apply Linux systemd-resolved setup plan.
    let (dns_addr, stop_dns, dns_handle) = spawn_test_dns_server();
    let (dns_host, dns_port) = parse_dns_addr(&dns_addr).expect("parse dns addr");
    let setup_platform = SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved);
    let setup_config = SetupConfig {
        dns_host,
        dns_port,
        ..SetupConfig::default()
    };
    let setup_plan = build_setup_plan(setup_platform, &setup_config);
    apply_setup_plan_to_root(&system_root, &setup_plan, &FakeRunner { succeed: true })
        .expect("apply setup plan");

    // Provision Caddy CA cert + Firefox profile and apply Linux Debian/Ubuntu CA trust plan.
    let ca_cert_path = caddy_local_ca_cert_path(&phlox_dir);
    fs::create_dir_all(ca_cert_path.parent().unwrap()).expect("ca dir");
    fs::write(
        &ca_cert_path,
        "-----BEGIN CERTIFICATE-----\nPHLOXINTEGRATIONCA\n-----END CERTIFICATE-----\n",
    )
    .expect("write ca cert");

    let firefox_profile = home_dir.join(".mozilla/firefox/default.release");
    fs::create_dir_all(&firefox_profile).expect("firefox profile");
    fs::write(firefox_profile.join("cert9.db"), b"sqlite").expect("cert9.db");

    let ca_platform = CaTrustPlatform::Linux(LinuxCaStore::DebianUbuntu);
    let ca_config = CaTrustConfig {
        ca_cert_path,
        home_dir,
        certutil_available: true,
    };
    let ca_plan = build_ca_trust_plan(ca_platform, &ca_config).expect("build ca plan");
    apply_ca_trust_plan_to_root(&system_root, &ca_plan, &FakeRunner { succeed: true })
        .expect("apply ca plan");

    let ctx = DoctorContext {
        phlox_dir: phlox_dir.clone(),
        runtimes_dir: None,
        system_root,
        setup_platform,
        setup_config,
        ca_platform,
        ca_config,
        http_port: free_ephemeral_port(),
        https_port: free_ephemeral_port(),
        caddy_admin_addr: format!("127.0.0.1:{}", free_ephemeral_port()),
        caddy_managed_running: false,
        daemon_connected: true,
        daemon_status: Some(DaemonStatus {
            pid: 9001,
            uptime_secs: 600,
            version: "0.1.0".to_string(),
            socket_path: phlox_dir.join("run/phloxd.sock").display().to_string(),
            dns: DnsResponderStatus {
                running: true,
                listen_addr: Some(dns_addr),
                error: None,
            },
            port_conflicts: Vec::new(),
            startup_recovery: StartupRecoverySummary::default(),
            memory_bytes: None,
            auxiliary_services: Vec::new(),
        }),
        daemon_error: None,
        running_project_count: 1,
        projects,
        path_env: Some(path_env),
        probe_dns_udp: true,
        dns_probe_timeout: Duration::from_millis(250),
    };

    let report = run_doctor(&ctx, &FakeRunner { succeed: true });

    stop_dns.store(true, Ordering::SeqCst);
    let _ = dns_handle.join();

    assert_eq!(report.overall_status(), DiagnosticStatus::Pass);
    assert_eq!(report.pass_count, 5, "report: {report:#?}");
    assert_eq!(report.warn_count, 0);
    assert_eq!(report.fail_count, 0);
}

#[test]
fn doctor_surfaces_all_broken_setups_with_actionable_fix_hints_and_markdown_report() {
    let temp = TempDir::new("broken-multi");
    let phlox_dir = temp.path().join(".phlox");
    let system_root = temp.path().join("sysroot");
    let home_dir = temp.path().join("home");
    let host_bin = temp.path().join("host-bin");
    let bin_dir = bin_dir_from_phlox_dir(&phlox_dir);

    fs::create_dir_all(&phlox_dir).expect("phlox dir");
    fs::create_dir_all(&system_root).expect("sysroot");
    fs::create_dir_all(&home_dir).expect("home");

    // 1. Occupy configured HTTP port.
    let port_blocker = TcpListener::bind("127.0.0.1:0").expect("bind port blocker");
    let blocked_http_port = port_blocker.local_addr().unwrap().port();

    // 2. Host `php` placed BEFORE `~/.phlox/bin` in PATH.
    write_executable(&host_bin.join("php"));
    let fake_shim = temp.path().join("phlox-shim");
    write_executable(&fake_shim);
    install_shims_for_phlox_dir(&fake_shim, &phlox_dir).expect("install shims");
    let shadowed_path: OsString =
        std::env::join_paths([&host_bin, &bin_dir]).expect("join shadowed PATH");

    // 3. Provision CA cert on disk, but DO NOT trust it in OS store.
    let ca_cert_path = caddy_local_ca_cert_path(&phlox_dir);
    fs::create_dir_all(ca_cert_path.parent().unwrap()).expect("ca dir");
    fs::write(
        &ca_cert_path,
        "-----BEGIN CERTIFICATE-----\nUNTRUSTEDCA\n-----END CERTIFICATE-----\n",
    )
    .expect("write untrusted ca");

    // 4. Write a service log error in `phloxd.log`.
    let phloxd_log = service_log_path(&phlox_dir, "phloxd");
    fs::create_dir_all(phloxd_log.parent().unwrap()).expect("logs dir");
    fs::write(&phloxd_log, "2026-12-06 FATAL failed to start caddy\n").expect("write error log");

    let ctx = DoctorContext {
        phlox_dir,
        runtimes_dir: None,
        system_root,
        setup_platform: SetupPlatform::MacOs,
        setup_config: SetupConfig::default(),
        ca_platform: CaTrustPlatform::MacOs,
        ca_config: CaTrustConfig {
            ca_cert_path,
            home_dir,
            certutil_available: false,
        },
        http_port: blocked_http_port,
        https_port: free_ephemeral_port(),
        caddy_admin_addr: format!("127.0.0.1:{}", free_ephemeral_port()),
        caddy_managed_running: false,
        daemon_connected: false,
        daemon_status: None,
        daemon_error: Some("socket not found".to_string()),
        running_project_count: 0,
        projects: Vec::new(),
        path_env: Some(shadowed_path),
        probe_dns_udp: false,
        dns_probe_timeout: Duration::from_millis(100),
    };

    let report = run_doctor(&ctx, &FakeRunner { succeed: false });
    drop(port_blocker);

    assert_eq!(report.overall_status(), DiagnosticStatus::Fail);
    assert_eq!(report.pass_count, 0);
    assert_eq!(report.warn_count, 1);
    assert_eq!(report.fail_count, 4);

    assert_eq!(
        report.check_by_id(CHECK_ID_PORTS).unwrap().status,
        DiagnosticStatus::Fail
    );
    assert_eq!(
        report.check_by_id(CHECK_ID_WILDCARD_DNS).unwrap().status,
        DiagnosticStatus::Fail
    );
    assert_eq!(
        report.check_by_id(CHECK_ID_CA_TRUST).unwrap().status,
        DiagnosticStatus::Fail
    );
    assert_eq!(
        report.check_by_id(CHECK_ID_PATH_SHIMS).unwrap().status,
        DiagnosticStatus::Warn
    );
    assert_eq!(
        report.check_by_id(CHECK_ID_DAEMON_SERVICES).unwrap().status,
        DiagnosticStatus::Fail
    );

    for check in &report.checks {
        assert!(
            check.fix_hint.is_some(),
            "expected fix_hint for non-passing check {}",
            check.id
        );
    }

    let markdown = report.to_markdown();
    assert!(markdown.contains("**Overall:** Fail (0 pass, 1 warn, 4 fail)"));
    assert!(markdown.contains("phloxd.log: 2026-12-06 FATAL failed to start caddy"));
    assert!(markdown.contains(&blocked_http_port.to_string()));
}
