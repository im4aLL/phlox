//! Integration tests for `phloxd` process supervision (`php-fpm`, Apache `httpd`, Caddy)
//! and IPC lifecycle commands (`start_project`, `stop_project`, `restart_project`, `shutdown`).

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    httpd_pid_path, php_fpm_pid_path, php_fpm_socket_path, php_ini_path_from_phlox_dir, IpcClient,
    IpcError, NewProject, ProjectRegistry, ProjectRunState, UpdateProject,
};
use phloxd::{
    DaemonConfig, DaemonConfigOverrides, ProcessSupervisor, SupervisorError, PHLOX_APACHE_PORT_ENV,
    PHLOX_CADDY_ADMIN_ADDR_ENV, PHLOX_HTTPS_PORT_ENV, PHLOX_HTTP_PORT_ENV,
};
use serde_json::Value;

/// Monotonic counter for generating unique temporary test directories.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated temp workspace with mock runtimes, SQLite DB, and ephemeral non-privileged ports.
struct TestHarness {
    root: PathBuf,
    data_dir: PathBuf,
    runtimes_dir: PathBuf,
    db_path: PathBuf,
    socket_path: PathBuf,
    http_port: u16,
    https_port: u16,
    caddy_admin_port: u16,
    apache_port: u16,
}

impl TestHarness {
    /// Creates a new isolated test workspace with short paths under `/tmp` to stay within Unix
    /// domain socket (`sun_path`) length limits on macOS.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from("/tmp").join(format!("phx-{label}-{}-{id}", std::process::id()));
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
        }
    }

    /// Installs mock Node.js executables for PHP versions, Apache `httpd`, and Caddy.
    fn install_mock_runtimes(&self, php_versions: &[&str]) {
        for version in php_versions {
            let php_dir = self.runtimes_dir.join("php").join(version);
            write_executable(&php_dir.join("php-fpm"), MOCK_PHP_FPM_SCRIPT);
        }

        let httpd_dir = self.runtimes_dir.join("httpd").join("2.4.43");
        write_executable(&httpd_dir.join("bin/httpd"), MOCK_HTTPD_SCRIPT);

        let caddy_dir = self.runtimes_dir.join("caddy").join("2.11.9");
        write_executable(&caddy_dir.join("caddy"), MOCK_CADDY_SCRIPT);
    }

    /// Creates a dummy PHP project directory on disk (with optional subfolder) and registers it.
    fn add_project(&self, name: &str, subfolder: Option<&str>, php_version: &str) -> i64 {
        let project_dir = self.root.join("sites").join(name);
        let doc_root = match subfolder {
            Some(sub) => project_dir.join(sub),
            None => project_dir.clone(),
        };

        fs::create_dir_all(&doc_root).expect("create project dir");
        fs::write(doc_root.join("index.php"), "<?php echo 'ok';").expect("write index.php");

        let registry = ProjectRegistry::open(&self.db_path).expect("open registry");
        let created = registry
            .add_project(NewProject {
                name: Some(name.to_string()),
                domain: None,
                protocol: None,
                root_path: project_dir,
                public_subfolder: subfolder.map(str::to_string),
                php_version: php_version.to_string(),
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("register project");

        created.id
    }

    /// Builds a [`DaemonConfig`] bound to this harness's isolated directories and ports.
    fn daemon_config(&self) -> DaemonConfig {
        DaemonConfig::resolve(DaemonConfigOverrides {
            socket_path: Some(self.socket_path.clone()),
            phlox_dir: Some(self.data_dir.clone()),
            db_path: Some(self.db_path.clone()),
            runtimes_dir: Some(self.runtimes_dir.clone()),
            http_port: Some(self.http_port),
            https_port: Some(self.https_port),
            caddy_admin_addr: Some(format!("127.0.0.1:{}", self.caddy_admin_port)),
            apache_port: Some(self.apache_port),
            nginx_port: Some(0),
            dns_addr: Some("127.0.0.1:0".to_string()),
        })
        .expect("resolve daemon config")
    }

    /// Queries the mock Caddy Admin API `GET /config/` and parses the active JSON config.
    fn fetch_caddy_config(&self) -> Value {
        let url = format!("http://127.0.0.1:{}/config/", self.caddy_admin_port);
        let body = ureq::get(&url)
            .call()
            .expect("GET Caddy Admin API /config/")
            .into_string()
            .expect("read Caddy config body");

        serde_json::from_str(&body).expect("parse Caddy config JSON")
    }

    /// Spawns the compiled `phloxd` binary configured via env vars for this harness.
    fn spawn_phloxd(&self) -> Child {
        Command::new(env!("CARGO_BIN_EXE_phloxd"))
            .arg("--socket")
            .arg(&self.socket_path)
            .env("PHLOX_DATA_DIR", &self.data_dir)
            .env("PHLOX_DB_PATH", &self.db_path)
            .env("PHLOX_RUNTIMES_DIR", &self.runtimes_dir)
            .env(PHLOX_HTTP_PORT_ENV, self.http_port.to_string())
            .env(PHLOX_HTTPS_PORT_ENV, self.https_port.to_string())
            .env(
                PHLOX_CADDY_ADMIN_ADDR_ENV,
                format!("127.0.0.1:{}", self.caddy_admin_port),
            )
            .env(PHLOX_APACHE_PORT_ENV, self.apache_port.to_string())
            .env("PHLOX_DNS_ADDR", "127.0.0.1:0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn phloxd")
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Allocates an available localhost TCP port for hermetic test execution.
fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("read local addr").port()
}

/// Writes an executable script file at `path` with mode `0o755`.
fn write_executable(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create binary parent dir");
    }

    fs::write(path, contents).expect("write mock binary");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x mock binary");
}

/// Checks whether a Unix process ID is currently alive using `kill(pid, 0)`.
fn is_pid_alive(pid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return false;
    };

    // SAFETY: `kill(pid, 0)` checks process existence without delivering a signal.
    unsafe { libc::kill(raw, 0) == 0 }
}

/// Reads an integer PID from a PID file on disk.
fn read_pid_file(path: &Path) -> u32 {
    fs::read_to_string(path)
        .expect("read pid file")
        .trim()
        .parse::<u32>()
        .expect("parse pid")
}

/// Waits until `phloxd` responds to `ping()` or fails the test.
fn wait_for_daemon_ready(child: &mut Child, client: &IpcClient) {
    let deadline = Instant::now() + Duration::from_secs(5);

    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("check phloxd status") {
            panic!("phloxd exited prematurely: {status}");
        }

        if client.ping().is_ok() {
            return;
        }

        thread::sleep(Duration::from_millis(20));
    }

    let _ = child.kill();
    let _ = child.wait();
    panic!("timed out waiting for phloxd to become ready");
}

/// Mock `php-fpm` executable that parses `-y <conf>` and `-c <php.ini>`, writes PID + active
/// `php.ini` state, binds its Unix socket, and reloads `php.ini` on `SIGUSR2`.
const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');

const args = process.argv.slice(2);
const confIdx = args.indexOf('-y');
if (confIdx === -1 || !args[confIdx + 1]) {
  process.exit(2);
}

const iniIdx = args.indexOf('-c');
if (iniIdx === -1 || !args[iniIdx + 1] || !fs.existsSync(args[iniIdx + 1])) {
  process.exit(4);
}

const iniPath = args[iniIdx + 1];
const conf = fs.readFileSync(args[confIdx + 1], 'utf8');
const listenMatch = conf.match(/^listen\s*=\s*(.+)$/m);
const pidMatch = conf.match(/^pid\s*=\s*(.+)$/m);

if (!listenMatch) {
  process.exit(3);
}

const sockPath = listenMatch[1].trim();
const pidPath = pidMatch ? pidMatch[1].trim() : null;
const statePath = pidPath ? `${pidPath}.ini-state.json` : null;
let reloadCount = 0;

function syncIniState() {
  if (!statePath) {
    return;
  }

  const iniBody = fs.readFileSync(iniPath, 'utf8');
  const memMatch = iniBody.match(/^\s*memory_limit\s*=\s*(.+)$/m);
  const payload = {
    pid: process.pid,
    ini_path: iniPath,
    reload_count: reloadCount,
    memory_limit: memMatch ? memMatch[1].trim() : null,
  };
  fs.writeFileSync(statePath, JSON.stringify(payload));
}

if (pidPath) {
  fs.writeFileSync(pidPath, String(process.pid));
}

syncIniState();

try { fs.unlinkSync(sockPath); } catch (_) {}

const server = net.createServer((socket) => socket.end());
server.listen(sockPath);

process.on('SIGUSR2', () => {
  reloadCount += 1;
  syncIniState();
});

function shutdown() {
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 200).unref();
}

process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

/// Mock Apache `httpd` executable that parses `-f <conf>`, writes PID, and binds its TCP port.
const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');

const args = process.argv.slice(2);
const confIdx = args.indexOf('-f');
if (confIdx === -1 || !args[confIdx + 1]) {
  process.exit(2);
}

const conf = fs.readFileSync(args[confIdx + 1], 'utf8');
const listenMatch = conf.match(/^Listen\s+127\.0\.0\.1:(\d+)$/m);
const pidMatch = conf.match(/^PidFile\s+"([^"]+)"$/m);

if (!listenMatch) {
  process.exit(3);
}

const port = Number(listenMatch[1]);
const pidPath = pidMatch ? pidMatch[1] : null;

if (pidPath) {
  fs.writeFileSync(pidPath, String(process.pid));
}

const server = net.createServer((socket) => socket.end());
server.listen(port, '127.0.0.1');

function shutdown() {
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 200).unref();
}

process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

/// Mock Caddy executable implementing `GET /config/` and `POST /load` on its configured Admin API.
const MOCK_CADDY_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const http = require('http');

const args = process.argv.slice(2);
const confIdx = args.indexOf('--config');
if (confIdx === -1 || !args[confIdx + 1]) {
  process.exit(2);
}

let currentConfig = JSON.parse(fs.readFileSync(args[confIdx + 1], 'utf8'));
const adminListen = currentConfig.admin.listen;
const lastColon = adminListen.lastIndexOf(':');
const host = adminListen.slice(0, lastColon);
const port = Number(adminListen.slice(lastColon + 1));

const server = http.createServer((req, res) => {
  if (req.method === 'GET' && req.url === '/config/') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(currentConfig));
    return;
  }

  if (req.method === 'POST' && req.url === '/load') {
    let body = '';
    req.on('data', (chunk) => { body += chunk; });
    req.on('end', () => {
      try {
        currentConfig = JSON.parse(body);
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end('{}');
      } catch (err) {
        res.writeHead(400, { 'Content-Type': 'text/plain' });
        res.end(String(err));
      }
    });
    return;
  }

  res.writeHead(404);
  res.end();
});

server.listen(port, host);

function shutdown() {
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 200).unref();
}

process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

#[test]
fn supervisor_shares_php_fpm_per_version_updates_httpd_and_caddy_and_cleans_up() {
    let harness = TestHarness::new("shared-fpm");
    harness.install_mock_runtimes(&["8.4.23", "8.3.32"]);

    let blog_id = harness.add_project("blog", Some("public"), "8.4.23");
    let shop_id = harness.add_project("shop", None, "8.4.23");
    let legacy_id = harness.add_project("legacy", None, "8.3.32");

    let config = harness.daemon_config();
    let run_dir = config.run_dir();
    let config_dir = config.config_dir();
    let mut supervisor = ProcessSupervisor::new(config);

    // Projects must never auto-start.
    assert_eq!(supervisor.active_project_count(), 0);
    assert!(supervisor.httpd_pid().is_none());
    assert!(supervisor.caddy_pid().is_none());

    // 1. Start Project A (PHP 8.4.23).
    let blog_state = supervisor.start_project(blog_id).expect("start blog");
    assert_eq!(blog_state.state, ProjectRunState::Running);
    assert_eq!(blog_state.domain, "blog.test");
    assert_eq!(
        blog_state.url,
        format!("http://blog.test:{}", harness.http_port)
    );

    let fpm_84_pid = supervisor
        .php_fpm_pid("8.4.23")
        .expect("php-fpm 8.4 running");
    let caddy_pid = supervisor.caddy_pid().expect("caddy running");
    assert!(supervisor.httpd_pid().is_some());
    assert!(php_fpm_socket_path(&run_dir, "8.4.23").exists());
    assert!(php_fpm_pid_path(&run_dir, "8.4.23").exists());
    assert!(httpd_pid_path(&run_dir).exists());

    let httpd_conf = fs::read_to_string(config_dir.join("httpd.conf")).expect("read httpd.conf");
    assert!(httpd_conf.contains("ServerName blog.test"));
    assert!(httpd_conf.contains("AllowOverride All"));
    assert!(httpd_conf.contains("php-fpm-8.4.23.sock"));

    let caddy_cfg = harness.fetch_caddy_config();
    let routes = caddy_cfg["apps"]["http"]["servers"]["phlox_http"]["routes"]
        .as_array()
        .expect("caddy routes");
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0]["match"][0]["host"][0], "blog.test");

    // 2. Start Project B (same PHP 8.4.23) -> must share php-fpm 8.4.23 master & Caddy process.
    supervisor.start_project(shop_id).expect("start shop");
    assert_eq!(supervisor.php_fpm_pid("8.4.23"), Some(fpm_84_pid));
    assert_eq!(supervisor.caddy_pid(), Some(caddy_pid));

    let caddy_cfg = harness.fetch_caddy_config();
    let routes = caddy_cfg["apps"]["http"]["servers"]["phlox_http"]["routes"]
        .as_array()
        .expect("caddy routes");
    assert_eq!(routes.len(), 2);

    // 3. Start Project C (PHP 8.3.32) -> spawns second php-fpm master.
    supervisor.start_project(legacy_id).expect("start legacy");
    let fpm_83_pid = supervisor
        .php_fpm_pid("8.3.32")
        .expect("php-fpm 8.3 running");
    assert_ne!(fpm_83_pid, fpm_84_pid);
    assert!(php_fpm_socket_path(&run_dir, "8.3.32").exists());

    // 4. Stop Project C -> stops php-fpm 8.3.32 and cleans its socket/PID, keeps 8.4.23 alive.
    let stopped_legacy = supervisor.stop_project(legacy_id).expect("stop legacy");
    assert_eq!(stopped_legacy.state, ProjectRunState::Stopped);
    assert!(supervisor.php_fpm_pid("8.3.32").is_none());
    assert!(!is_pid_alive(fpm_83_pid));
    assert!(!php_fpm_socket_path(&run_dir, "8.3.32").exists());
    assert!(!php_fpm_pid_path(&run_dir, "8.3.32").exists());
    assert_eq!(supervisor.php_fpm_pid("8.4.23"), Some(fpm_84_pid));

    // 5. Restart Project A -> stays running cleanly.
    let restarted_blog = supervisor.restart_project(blog_id).expect("restart blog");
    assert_eq!(restarted_blog.state, ProjectRunState::Running);

    // 6. Stop remaining projects -> all child processes stop and all sockets/PID files are removed.
    let last_httpd_pid = supervisor.httpd_pid().expect("httpd still running");
    supervisor.stop_project(blog_id).expect("stop blog");
    supervisor.stop_project(shop_id).expect("stop shop");

    assert_eq!(supervisor.active_project_count(), 0);
    assert!(supervisor.php_fpm_pid("8.4.23").is_none());
    assert!(supervisor.httpd_pid().is_none());
    assert!(supervisor.caddy_pid().is_none());
    assert!(!is_pid_alive(fpm_84_pid));
    assert!(!is_pid_alive(last_httpd_pid));
    assert!(!is_pid_alive(caddy_pid));
    assert!(!php_fpm_socket_path(&run_dir, "8.4.23").exists());
    assert!(!php_fpm_pid_path(&run_dir, "8.4.23").exists());
    assert!(!httpd_pid_path(&run_dir).exists());
}

#[test]
fn daemon_ipc_start_stop_restart_and_clean_shutdown_kills_children() {
    let harness = TestHarness::new("ipc-lifecycle");
    harness.install_mock_runtimes(&["8.4.23"]);

    let project_id = harness.add_project("myapp", Some("public"), "8.4.23");
    let run_dir = harness.data_dir.join("run");

    let mut child = harness.spawn_phloxd();
    let client = IpcClient::new(harness.socket_path.clone());
    wait_for_daemon_ready(&mut child, &client);

    // Projects MUST NOT auto-start on daemon launch.
    let initial_states = client
        .list_project_states()
        .expect("list initial project states");
    assert!(initial_states.is_empty());

    // Start project via IPC.
    let started = client
        .start_project(project_id)
        .expect("start project over IPC");
    assert_eq!(started.project_id, project_id);
    assert_eq!(started.state, ProjectRunState::Running);
    assert_eq!(started.domain, "myapp.test");
    assert_eq!(
        started.url,
        format!("http://myapp.test:{}", harness.http_port)
    );

    let active_states = client
        .list_project_states()
        .expect("list active project states");
    assert_eq!(active_states.len(), 1);
    let mut listed = active_states[0].clone();
    // `list_project_states` samples live process RSS memory, while `start_project` does not.
    listed.memory_bytes = started.memory_bytes;
    assert_eq!(listed, started);

    // Restart project via IPC.
    let restarted = client
        .restart_project(project_id)
        .expect("restart project over IPC");
    assert_eq!(restarted.state, ProjectRunState::Running);

    let fpm_pid = read_pid_file(&php_fpm_pid_path(&run_dir, "8.4.23"));
    let httpd_pid = read_pid_file(&httpd_pid_path(&run_dir));
    assert!(is_pid_alive(fpm_pid));
    assert!(is_pid_alive(httpd_pid));

    // Shut down phloxd while the project is still running -> all children & sockets/PIDs must clean up.
    client.shutdown().expect("shutdown phloxd");

    let exit_status = child.wait().expect("wait for phloxd exit");
    assert!(exit_status.success(), "phloxd should exit cleanly");
    assert!(!harness.socket_path.exists());
    assert!(!is_pid_alive(fpm_pid));
    assert!(!is_pid_alive(httpd_pid));
    assert!(!php_fpm_socket_path(&run_dir, "8.4.23").exists());
    assert!(!php_fpm_pid_path(&run_dir, "8.4.23").exists());
    assert!(!httpd_pid_path(&run_dir).exists());
}

#[test]
fn supervisor_rolls_back_cleanly_when_runtime_binary_is_missing() {
    let harness = TestHarness::new("missing-runtime");
    // Intentionally do not install php-fpm, httpd, or caddy.
    let project_id = harness.add_project("broken", None, "8.4.23");

    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());
    let err = supervisor
        .start_project(project_id)
        .expect_err("starting without installed runtime must fail");

    assert!(matches!(err, SupervisorError::MissingRuntime { .. }));
    assert_eq!(supervisor.active_project_count(), 0);
    assert!(supervisor.httpd_pid().is_none());
    assert!(supervisor.caddy_pid().is_none());
}

#[test]
fn daemon_ipc_reload_php_reloads_running_master_and_handles_inactive_versions() {
    let harness = TestHarness::new("reload-php");
    harness.install_mock_runtimes(&["8.4.23", "8.3.32"]);

    let project_id = harness.add_project("blog", Some("public"), "8.4.23");
    let run_dir = harness.data_dir.join("run");
    let ini_84 = php_ini_path_from_phlox_dir(&harness.data_dir, "8.4.23");
    let ini_83 = php_ini_path_from_phlox_dir(&harness.data_dir, "8.3.32");

    let mut child = harness.spawn_phloxd();
    let client = IpcClient::new(harness.socket_path.clone());
    wait_for_daemon_ready(&mut child, &client);

    // 1. Reloading a non-running PHP version succeeds gracefully with reloaded = false
    //    and provisions its default php.ini.
    let idle_reload = client
        .reload_php("8.3.32")
        .expect("reload inactive PHP version");
    assert_eq!(idle_reload.php_version, "8.3.32");
    assert!(!idle_reload.reloaded);
    assert!(ini_83.is_file(), "default php.ini should be provisioned");

    // 2. Starting a project provisions php.ini and passes `-c <php.ini>` to php-fpm.
    client.start_project(project_id).expect("start project");
    assert!(ini_84.is_file(), "php.ini for 8.4.23 should be provisioned");

    let pid_path = php_fpm_pid_path(&run_dir, "8.4.23");
    let state_path = PathBuf::from(format!("{}.ini-state.json", pid_path.display()));
    let initial_state: Value =
        serde_json::from_str(&fs::read_to_string(&state_path).expect("read initial ini state"))
            .expect("parse initial ini state");
    let initial_pid = initial_state["pid"].as_u64().expect("initial pid") as u32;

    assert_eq!(initial_state["ini_path"], ini_84.display().to_string());
    assert_eq!(initial_state["memory_limit"], "256M");
    assert_eq!(initial_state["reload_count"], 0);

    // 3. Edit php.ini and send ReloadPhp over IPC -> SIGUSR2 reloads php-fpm in place.
    let updated_ini = fs::read_to_string(&ini_84)
        .expect("read php.ini")
        .replace("memory_limit = 256M", "memory_limit = 512M");
    fs::write(&ini_84, &updated_ini).expect("write updated php.ini");

    let reloaded = client
        .reload_php("8.4.23")
        .expect("reload running PHP 8.4.23");
    assert_eq!(reloaded.php_version, "8.4.23");
    assert!(reloaded.reloaded);

    let after_state: Value =
        serde_json::from_str(&fs::read_to_string(&state_path).expect("read reloaded ini state"))
            .expect("parse reloaded ini state");
    assert_eq!(
        after_state["pid"].as_u64().expect("after pid") as u32,
        initial_pid
    );
    assert_eq!(after_state["memory_limit"], "512M");
    assert_eq!(after_state["reload_count"], 1);
    assert!(is_pid_alive(initial_pid));

    // 4. Empty PHP version is rejected cleanly.
    assert!(client.reload_php("   ").is_err());

    // 5. Clean shutdown.
    client.shutdown().expect("shutdown phloxd");
    let status = child.wait().expect("wait for phloxd exit");
    assert!(status.success());
}

#[test]
fn supervisor_and_daemon_report_actionable_port_conflicts_for_http_https_and_admin() {
    let harness = TestHarness::new("port-conflicts");
    harness.install_mock_runtimes(&["8.4.23"]);

    let project_id = harness.add_project("conflict-app", Some("public"), "8.4.23");

    // 1. Occupy configured HTTP port with a dummy TcpListener.
    let http_blocker =
        TcpListener::bind(("127.0.0.1", harness.http_port)).expect("occupy HTTP port");

    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());
    let err = supervisor
        .start_project(project_id)
        .expect_err("occupied HTTP port must fail with actionable conflict");

    assert!(matches!(
        err,
        SupervisorError::PortConflict(ref conflict)
            if conflict.service == "Caddy HTTP" && conflict.port == harness.http_port
    ));
    assert!(err.to_string().contains(&harness.http_port.to_string()));
    assert_eq!(supervisor.active_project_count(), 0);
    assert!(supervisor.caddy_pid().is_none());

    drop(http_blocker);

    // 2. Occupy configured Caddy Admin API port with a dummy TcpListener.
    let admin_blocker =
        TcpListener::bind(("127.0.0.1", harness.caddy_admin_port)).expect("occupy Admin port");

    let err = supervisor
        .start_project(project_id)
        .expect_err("occupied Admin API port must fail with actionable conflict");

    assert!(matches!(
        err,
        SupervisorError::PortConflict(ref conflict)
            if conflict.service == "Caddy Admin API" && conflict.port == harness.caddy_admin_port
    ));
    assert!(err
        .to_string()
        .contains(&harness.caddy_admin_port.to_string()));
    assert_eq!(supervisor.active_project_count(), 0);

    // 3. Occupy HTTPS port as well and verify DaemonStatus over IPC reports both conflicts.
    let https_blocker =
        TcpListener::bind(("127.0.0.1", harness.https_port)).expect("occupy HTTPS port");

    let mut child = harness.spawn_phloxd();
    let client = IpcClient::new(harness.socket_path.clone());
    wait_for_daemon_ready(&mut child, &client);

    let daemon_status = client.status().expect("query daemon status");
    assert!(daemon_status
        .port_conflicts
        .iter()
        .any(|c| c.service == "Caddy HTTPS" && c.port == harness.https_port));
    assert!(daemon_status
        .port_conflicts
        .iter()
        .any(|c| c.service == "Caddy Admin API" && c.port == harness.caddy_admin_port));

    let ipc_err = client
        .start_project(project_id)
        .expect_err("IPC start_project must report Admin API port conflict");
    assert!(matches!(
        ipc_err,
        IpcError::Remote(ref message)
            if message.contains(&harness.caddy_admin_port.to_string())
    ));

    drop(admin_blocker);
    drop(https_blocker);

    // Once blockers are released, daemon status clears conflicts and start succeeds.
    let cleared_status = client.status().expect("query cleared status");
    assert!(cleared_status.port_conflicts.is_empty());

    let started = client
        .start_project(project_id)
        .expect("start project after clearing conflicts");
    assert_eq!(started.state, ProjectRunState::Running);

    client.shutdown().expect("shutdown phloxd");
    let exit = child.wait().expect("wait for phloxd exit");
    assert!(exit.success());
}

#[test]
fn editing_running_project_domain_updates_caddy_routes_with_zero_downtime() {
    let harness = TestHarness::new("domain-edit-reload");
    harness.install_mock_runtimes(&["8.4.23"]);

    let project_id = harness.add_project("shop", Some("public"), "8.4.23");
    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());

    let initial = supervisor
        .start_project(project_id)
        .expect("start initial project");
    assert_eq!(initial.domain, "shop.test");

    let caddy_pid_before = supervisor.caddy_pid().expect("caddy running");
    let fpm_pid_before = supervisor.php_fpm_pid("8.4.23").expect("php-fpm running");

    let initial_caddy = harness.fetch_caddy_config();
    assert_eq!(
        initial_caddy["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["match"][0]["host"],
        serde_json::json!(["shop.test"])
    );

    // Edit the project's domain in SQLite to a custom subdomain and reload via restart_project.
    let registry = ProjectRegistry::open(&harness.db_path).expect("open registry");
    let existing = registry
        .get_project(project_id)
        .expect("get project")
        .expect("project exists");

    registry
        .update_project(
            project_id,
            UpdateProject {
                name: existing.name,
                domain: "api.shop.local".to_string(),
                protocol: existing.protocol,
                root_path: existing.root_path,
                public_subfolder: existing.public_subfolder,
                php_version: existing.php_version,
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: existing.db_engine,
                db_version: existing.db_version,
                db_name: existing.db_name,
                group_id: existing.group_id,
            },
        )
        .expect("update project domain");

    let reloaded = supervisor
        .restart_project(project_id)
        .expect("reload running project after domain edit");

    assert_eq!(reloaded.state, ProjectRunState::Running);
    assert_eq!(reloaded.domain, "api.shop.local");
    assert_eq!(
        reloaded.url,
        format!("http://api.shop.local:{}", harness.http_port)
    );

    // Zero-downtime check: Caddy and php-fpm stayed alive with the same PIDs.
    assert_eq!(supervisor.caddy_pid(), Some(caddy_pid_before));
    assert_eq!(supervisor.php_fpm_pid("8.4.23"), Some(fpm_pid_before));

    // Caddy routes and Apache httpd.conf now serve the updated domain.
    let updated_caddy = harness.fetch_caddy_config();
    assert_eq!(
        updated_caddy["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["match"][0]["host"],
        serde_json::json!(["api.shop.local"])
    );

    let httpd_conf =
        fs::read_to_string(harness.data_dir.join("config/httpd.conf")).expect("read httpd.conf");
    assert!(httpd_conf.contains("ServerName api.shop.local"));
    assert!(!httpd_conf.contains("ServerName shop.test"));

    supervisor.shutdown_all();
}

#[test]
fn toggling_running_project_http_https_updates_caddy_with_zero_downtime() {
    let harness = TestHarness::new("http-https-toggle");
    harness.install_mock_runtimes(&["8.4.23"]);

    let project_id = harness.add_project("portal", Some("public"), "8.4.23");
    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());

    let started = supervisor
        .start_project(project_id)
        .expect("start HTTP project");
    assert_eq!(started.state, ProjectRunState::Running);
    assert_eq!(
        started.url,
        format!("http://portal.test:{}", harness.http_port)
    );

    let caddy_pid_before = supervisor.caddy_pid().expect("caddy running");
    let fpm_pid_before = supervisor.php_fpm_pid("8.4.23").expect("php-fpm running");

    let initial_caddy = harness.fetch_caddy_config();
    assert_eq!(
        initial_caddy["storage"]["root"],
        harness.data_dir.join("caddy").display().to_string()
    );
    assert!(initial_caddy["apps"]["http"]["servers"]
        .get("phlox_https")
        .is_none());
    assert!(initial_caddy["apps"].get("tls").is_none());

    // Toggle project from HTTP -> HTTPS and reload with zero downtime.
    let registry = ProjectRegistry::open(&harness.db_path).expect("open registry");
    let toggled_https = registry
        .toggle_project_protocol(project_id)
        .expect("toggle project to https");
    assert_eq!(toggled_https.protocol, "https");

    let https_state = supervisor
        .restart_project(project_id)
        .expect("reload project as HTTPS");
    assert_eq!(https_state.state, ProjectRunState::Running);
    assert_eq!(
        https_state.url,
        format!("https://portal.test:{}", harness.https_port)
    );
    assert_eq!(supervisor.caddy_pid(), Some(caddy_pid_before));
    assert_eq!(supervisor.php_fpm_pid("8.4.23"), Some(fpm_pid_before));

    let https_caddy = harness.fetch_caddy_config();
    assert_eq!(
        https_caddy["apps"]["http"]["servers"]["phlox_https"]["listen"],
        serde_json::json!([format!(":{}", harness.https_port)])
    );
    assert_eq!(
        https_caddy["apps"]["http"]["servers"]["phlox_https"]["routes"][0]["match"][0]["host"],
        serde_json::json!(["portal.test"])
    );
    assert_eq!(
        https_caddy["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["handle"][0]["handler"],
        serde_json::json!("static_response")
    );
    assert_eq!(
        https_caddy["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["handle"][0]
            ["status_code"],
        serde_json::json!(308)
    );
    assert_eq!(
        https_caddy["apps"]["tls"]["automation"]["policies"][0]["subjects"],
        serde_json::json!(["portal.test"])
    );
    assert_eq!(
        https_caddy["apps"]["tls"]["automation"]["policies"][0]["issuers"],
        serde_json::json!([{ "module": "internal" }])
    );

    // Toggle project back from HTTPS -> HTTP and verify zero-downtime revert.
    let toggled_http = registry
        .toggle_project_protocol(project_id)
        .expect("toggle project back to http");
    assert_eq!(toggled_http.protocol, "http");

    let http_state = supervisor
        .restart_project(project_id)
        .expect("reload project back as HTTP");
    assert_eq!(
        http_state.url,
        format!("http://portal.test:{}", harness.http_port)
    );
    assert_eq!(supervisor.caddy_pid(), Some(caddy_pid_before));
    assert_eq!(supervisor.php_fpm_pid("8.4.23"), Some(fpm_pid_before));

    let reverted_caddy = harness.fetch_caddy_config();
    assert!(reverted_caddy["apps"]["http"]["servers"]
        .get("phlox_https")
        .is_none());
    assert!(reverted_caddy["apps"].get("tls").is_none());
    assert_eq!(
        reverted_caddy["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["handle"][0]
            ["handler"],
        serde_json::json!("reverse_proxy")
    );

    supervisor.shutdown_all();
}
