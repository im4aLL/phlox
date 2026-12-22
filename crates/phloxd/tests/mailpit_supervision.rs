//! Integration tests for `phloxd` Mailpit auxiliary service supervision, PHP wiring,
//! Caddy HTTPS coexistence, port conflict handling, Doctor integration, and orphan recovery.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use phlox_core::{
    check_ports, php_ini_path_from_phlox_dir, AuxiliaryServiceConfig, AuxiliaryServiceId,
    AuxiliaryServiceState, CaTrustConfig, CaTrustPlatform, DaemonStatus, DiagnosticStatus,
    DnsResponderStatus, DoctorContext, NewProject, ProjectRegistry, ProjectRunState, SetupConfig,
    SetupPlatform, StartupRecoverySummary,
};
use phloxd::{
    recover_orphaned_state, tracked_pid_path, DaemonConfig, ProcessSupervisor, SupervisorError,
};

/// Monotonic counter for generating unique temporary test directories.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Mock Mailpit executable that listens on `--smtp` and `--listen` loopback addresses.
const MOCK_MAILPIT_SCRIPT: &str = r#"#!/usr/bin/env node
const net = require("net");
const args = process.argv.slice(2);
const servers = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--smtp" || args[i] === "--listen") {
    const addr = args[i + 1];
    const [host, portStr] = addr.split(":");
    const server = net.createServer((sock) => sock.end());
    server.listen(Number(portStr), host);
    servers.push(server);
  }
}
function shutdown() {
  for (const s of servers) s.close();
  process.exit(0);
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Mock PHP-FPM executable that opens a Unix socket and logs SIGUSR2 reloads to `<socket>.reloads`.
const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");
const args = process.argv.slice(2);
const confIdx = args.indexOf("-y");
const conf = fs.readFileSync(args[confIdx + 1], "utf8");
const sockPath = conf.match(/^listen\s*=\s*(.+)$/m)[1].trim();
const pidPath = conf.match(/^pid\s*=\s*(.+)$/m)[1].trim();
const reloadLog = sockPath + ".reloads";
if (fs.existsSync(sockPath)) fs.unlinkSync(sockPath);
fs.writeFileSync(pidPath, String(process.pid));
const server = net.createServer();
server.listen(sockPath);
process.on("SIGUSR2", () => {
  fs.appendFileSync(reloadLog, "reload\n");
});
function shutdown() {
  server.close();
  if (fs.existsSync(sockPath)) fs.unlinkSync(sockPath);
  if (fs.existsSync(pidPath)) fs.unlinkSync(pidPath);
  process.exit(0);
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Mock Apache httpd executable that listens on the configured Listen port.
const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");
const args = process.argv.slice(2);
const confIdx = args.indexOf("-f");
const conf = fs.readFileSync(args[confIdx + 1], "utf8");
const listenMatch = conf.match(/^Listen\s+127\.0\.0\.1:(\d+)$/m);
const port = Number(listenMatch[1]);
const pidMatch = conf.match(/^PidFile\s+"?([^"\n]+)"?$/m);
const pidPath = pidMatch[1].trim();
fs.writeFileSync(pidPath, String(process.pid));
const server = net.createServer((sock) => sock.end());
server.listen(port, "127.0.0.1");
function shutdown() {
  server.close();
  if (fs.existsSync(pidPath)) fs.unlinkSync(pidPath);
  process.exit(0);
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Mock Caddy executable that serves `/config/` and `/load` on the admin address.
const MOCK_CADDY_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const http = require("http");
const net = require("net");
const args = process.argv.slice(2);
const confIdx = args.indexOf("--config");
const bootstrap = JSON.parse(fs.readFileSync(args[confIdx + 1], "utf8"));
const [adminHost, adminPortStr] = bootstrap.admin.listen.split(":");
let activeServers = [];
function closeActive() {
  for (const s of activeServers) s.close();
  activeServers = [];
}
const admin = http.createServer((req, res) => {
  if (req.url === "/load" && req.method === "POST") {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      try {
        const cfg = JSON.parse(body);
        closeActive();
        const servers = (cfg.apps && cfg.apps.http && cfg.apps.http.servers) || {};
        const pending = [];
        for (const sCfg of Object.values(servers)) {
          for (const listen of sCfg.listen || []) {
            const port = Number(listen.replace(/^:/, ""));
            pending.push(new Promise((resolve, reject) => {
              const s = net.createServer((sock) => sock.end());
              s.once("error", reject);
              s.listen(port, "127.0.0.1", () => {
                activeServers.push(s);
                resolve();
              });
            }));
          }
        }
        Promise.all(pending)
          .then(() => { res.writeHead(200); res.end("ok"); })
          .catch((err) => { res.writeHead(500); res.end(String(err)); });
      } catch (err) {
        res.writeHead(400);
        res.end(String(err));
      }
    });
    return;
  }
  res.writeHead(200, { "Content-Type": "application/json" });
  res.end("{}");
});
admin.listen(Number(adminPortStr), adminHost);
function shutdown() {
  closeActive();
  admin.close();
  process.exit(0);
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Isolated temporary workspace for Mailpit supervision tests.
struct MailpitHarness {
    root: PathBuf,
    data_dir: PathBuf,
    runtimes_dir: PathBuf,
    db_path: PathBuf,
    socket_path: PathBuf,
    http_port: u16,
    https_port: u16,
    caddy_admin_port: u16,
    apache_port: u16,
    smtp_port: u16,
    ui_port: u16,
}

impl MailpitHarness {
    /// Creates a temporary workspace with unique ephemeral loopback ports.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from("/tmp").join(format!("phx-mp-{label}-{}-{id}", std::process::id()));
        let data_dir = root.join("d");
        let runtimes_dir = root.join("r");
        let db_path = root.join("phlox.db");
        let socket_path = root.join("phloxd.sock");

        fs::create_dir_all(&data_dir).expect("create data_dir");
        fs::create_dir_all(&runtimes_dir).expect("create runtimes_dir");

        Self {
            root,
            data_dir,
            runtimes_dir,
            db_path,
            socket_path,
            http_port: reserve_free_port(),
            https_port: reserve_free_port(),
            caddy_admin_port: reserve_free_port(),
            apache_port: reserve_free_port(),
            smtp_port: reserve_free_port(),
            ui_port: reserve_free_port(),
        }
    }

    /// Builds a [`DaemonConfig`] pointing at this isolated workspace.
    fn config(&self) -> DaemonConfig {
        DaemonConfig {
            socket_path: self.socket_path.clone(),
            db_path: self.db_path.clone(),
            runtimes_dir: self.runtimes_dir.clone(),
            phlox_dir: self.data_dir.clone(),
            http_port: self.http_port,
            https_port: self.https_port,
            caddy_admin_addr: format!("127.0.0.1:{}", self.caddy_admin_port),
            apache_port: self.apache_port,
            nginx_port: 18081,
            dns_addr: "127.0.0.1:0".to_string(),
        }
    }

    /// Installs mock Mailpit binary under `<runtimes_dir>/mailpit/1.35.1/mailpit`.
    fn install_mock_mailpit(&self) -> PathBuf {
        let path = self.runtimes_dir.join("mailpit/1.35.1/mailpit");
        write_executable(&path, MOCK_MAILPIT_SCRIPT);
        path
    }

    /// Installs mock PHP-FPM, Apache httpd, and Caddy binaries.
    fn install_mock_web_stack(&self, php_version: &str) {
        write_executable(
            &self.runtimes_dir.join("php").join(php_version).join("php-fpm"),
            MOCK_PHP_FPM_SCRIPT,
        );
        write_executable(
            &self.runtimes_dir.join("httpd/2.4.43/bin/httpd"),
            MOCK_HTTPD_SCRIPT,
        );
        write_executable(
            &self.runtimes_dir.join("caddy/2.11.9/caddy"),
            MOCK_CADDY_SCRIPT,
        );
    }

    /// Persists Mailpit config with this harness's ephemeral ports.
    fn save_mailpit_config(&self, enabled: bool, autostart: bool, expose_https: bool) {
        let registry = ProjectRegistry::open(&self.db_path).expect("open registry");
        registry
            .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
                service_id: AuxiliaryServiceId::Mailpit,
                enabled,
                autostart,
                primary_port: self.smtp_port,
                secondary_port: Some(self.ui_port),
                expose_https,
                memory_mb: None,
            })
            .expect("save Mailpit config");
    }

    /// Creates and registers a dummy project directory.
    fn add_project(&self, name: &str, php_version: &str) -> i64 {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).expect("create project dir");
        fs::write(dir.join("index.php"), "<?php echo 'ok';").expect("write index.php");

        let registry = ProjectRegistry::open(&self.db_path).expect("open registry");
        registry
            .add_project(NewProject {
                root_path: dir,
                name: Some(name.to_string()),
                domain: None,
                protocol: Some("http".to_string()),
                public_subfolder: None,
                php_version: php_version.to_string(),
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("add project")
            .id
    }
}

impl Drop for MailpitHarness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Reserves an ephemeral free TCP port on `127.0.0.1`.
fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

/// Writes an executable script file, creating parent directories if needed.
fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write script");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod");
}

#[test]
fn mailpit_runs_without_projects_survives_stop_project_and_reloads_php_fpm() {
    let h = MailpitHarness::new("survive");
    h.install_mock_mailpit();
    h.install_mock_web_stack("8.4.23");
    h.save_mailpit_config(false, false, true);

    let project_id = h.add_project("mail-app", "8.4.23");
    let mut supervisor = ProcessSupervisor::new(h.config());

    // Start Mailpit with zero projects running and HTTPS enabled.
    let status = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Mailpit)
        .expect("start Mailpit");
    assert_eq!(status.state, AuxiliaryServiceState::Running);
    assert_eq!(status.primary_port, h.smtp_port);
    assert_eq!(status.secondary_port, Some(h.ui_port));
    assert!(status.https_url.is_some());
    assert!(status.last_error.is_none());

    // Check php.ini sendmail_path was written with quoted binary path.
    let ini_path = php_ini_path_from_phlox_dir(&h.data_dir, "8.4.23");
    let ini_on = fs::read_to_string(&ini_path).expect("read php.ini");
    assert!(ini_on.contains("sendmail_path ="));
    assert!(ini_on.contains(&format!("127.0.0.1:{}", h.smtp_port)));

    // Doctor must NOT report false port conflict for Phlox's own running Mailpit.
    let doctor_ctx = DoctorContext {
        phlox_dir: h.data_dir.clone(),
        runtimes_dir: None,
        system_root: h.root.clone(),
        setup_platform: SetupPlatform::MacOs,
        setup_config: SetupConfig::default(),
        ca_platform: CaTrustPlatform::MacOs,
        ca_config: CaTrustConfig {
            ca_cert_path: h.data_dir.join("root.crt"),
            home_dir: h.root.clone(),
            certutil_available: false,
        },
        http_port: h.http_port,
        https_port: h.https_port,
        caddy_admin_addr: format!("127.0.0.1:{}", h.caddy_admin_port),
        caddy_managed_running: true,
        daemon_connected: true,
        daemon_status: Some(DaemonStatus {
            pid: std::process::id(),
            uptime_secs: 5,
            version: "1.5.0".to_string(),
            socket_path: h.socket_path.display().to_string(),
            dns: DnsResponderStatus::default(),
            port_conflicts: Vec::new(),
            startup_recovery: StartupRecoverySummary::default(),
            memory_bytes: None,
            auxiliary_services: vec![status.clone()],
        }),
        daemon_error: None,
        running_project_count: 0,
        projects: Vec::new(),
        path_env: None,
        probe_dns_udp: false,
        dns_probe_timeout: Duration::from_millis(100),
    };
    let port_check = check_ports(&doctor_ctx);
    assert_eq!(port_check.status, DiagnosticStatus::Pass, "{port_check:?}");

    // Starting a project while Mailpit HTTPS already owns port 80 must succeed cleanly.
    let proj_state = supervisor.start_project(project_id).expect("start project");
    assert_eq!(proj_state.state, ProjectRunState::Running);

    // Stopping Mailpit while php-fpm is active must clear sendmail_path and reload php-fpm.
    let stopped = supervisor
        .stop_auxiliary_service(AuxiliaryServiceId::Mailpit)
        .expect("stop Mailpit");
    assert_eq!(stopped.state, AuxiliaryServiceState::Stopped);
    let ini_off = fs::read_to_string(&ini_path).expect("read php.ini after stop");
    assert!(!ini_off.contains("sendmail_path ="));
    let reload_log = h.data_dir.join("run/php-fpm-8.4.23.sock.reloads");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !reload_log.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(reload_log.exists(), "expected php-fpm SIGUSR2 reload");

    // Start Mailpit again, then stop the last active project: Mailpit MUST stay running!
    let restarted = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Mailpit)
        .expect("restart Mailpit");
    assert_eq!(restarted.state, AuxiliaryServiceState::Running);

    let proj_stopped = supervisor.stop_project(project_id).expect("stop project");
    assert_eq!(proj_stopped.state, ProjectRunState::Stopped);

    let states = supervisor.list_auxiliary_service_states();
    assert_eq!(states[0].state, AuxiliaryServiceState::Running);

    supervisor.shutdown_all();
}

#[test]
fn autostart_runs_even_when_enabled_is_false_and_failed_restart_cleans_up() {
    let h = MailpitHarness::new("autostart");
    h.install_mock_mailpit();
    h.save_mailpit_config(false, true, false);

    let mut supervisor = ProcessSupervisor::new(h.config());
    supervisor.autostart_auxiliary_services();
    let states = supervisor.list_auxiliary_service_states();
    assert_eq!(states[0].state, AuxiliaryServiceState::Running);

    // Occupy a new port and point Mailpit to it -> restart must fail and persist enabled = false.
    let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
    let blocked_port = blocker.local_addr().unwrap().port();
    let registry = ProjectRegistry::open(&h.db_path).expect("open registry");
    registry
        .upsert_auxiliary_service_config(&AuxiliaryServiceConfig {
            service_id: AuxiliaryServiceId::Mailpit,
            enabled: true,
            autostart: false,
            primary_port: blocked_port,
            secondary_port: Some(h.ui_port),
            expose_https: false,
            memory_mb: None,
        })
        .expect("update config to blocked port");

    let err = supervisor
        .restart_auxiliary_service(AuxiliaryServiceId::Mailpit)
        .expect_err("expected port conflict");
    assert!(matches!(err, SupervisorError::PortConflict(_)));

    let after = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Mailpit)
        .expect("reload config");
    assert!(!after.enabled);

    drop(blocker);
    supervisor.shutdown_all();
}

#[test]
fn caddy_sync_failure_omits_https_url_and_surfaces_error() {
    let h = MailpitHarness::new("no-caddy");
    h.install_mock_mailpit();
    // Intentionally do NOT install mock Caddy.
    h.save_mailpit_config(false, false, true);

    let mut supervisor = ProcessSupervisor::new(h.config());
    let status = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Mailpit)
        .expect("Mailpit starts even if Caddy fails");
    assert_eq!(status.state, AuxiliaryServiceState::Running);
    assert!(status.https_url.is_none());
    assert!(status.last_error.is_some());

    supervisor.shutdown_all();
}

#[test]
fn sigkill_orphan_recovery_terminates_leftover_mailpit_with_scoped_marker() {
    let h = MailpitHarness::new("orphan");
    let bin_path = h.install_mock_mailpit();
    h.save_mailpit_config(false, false, false);

    let mut supervisor = ProcessSupervisor::new(h.config());
    let status = supervisor
        .start_auxiliary_service(AuxiliaryServiceId::Mailpit)
        .expect("start Mailpit");
    let pid = status.pid.expect("Mailpit PID");

    let tracked_path = tracked_pid_path(&h.config().run_dir(), "mailpit");
    assert!(tracked_path.is_file());
    let record_json = fs::read_to_string(&tracked_path).expect("read tracked pid");
    assert!(
        record_json.contains(&bin_path.display().to_string()),
        "command_markers must include full Mailpit binary path"
    );

    // Simulate an unclean exit by forgetting supervisor state via recovery directly while process lives.
    let summary = recover_orphaned_state(&h.data_dir, &h.config().run_dir());
    assert_eq!(summary.terminated_orphans, 1);
    assert!(pid > 0);
    assert!(!tracked_path.exists());

    supervisor.shutdown_all();
}
