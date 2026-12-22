//! Integration tests for PHX-019: `phloxd` crash/orphan process recovery and filesystem resilience.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    db_socket_path, phloxd_log_path, php_fpm_socket_path, IpcClient, IpcError, NewProject,
    ProjectRegistry, ProjectRunState,
};
use phloxd::{
    tracked_pid_path, write_tracked_pid_file, TrackedProcessRecord, PHLOX_APACHE_PORT_ENV,
    PHLOX_CADDY_ADMIN_ADDR_ENV, PHLOX_HTTPS_PORT_ENV, PHLOX_HTTP_PORT_ENV,
};

/// Monotonic counter for unique isolated test workspaces.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated temporary workspace with mock native runtimes, SQLite DB, and ephemeral ports.
struct RecoveryHarness {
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

impl RecoveryHarness {
    /// Creates an isolated workspace under `/tmp` with short paths to stay within Unix socket limits.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            PathBuf::from("/tmp").join(format!("phx-rec-{label}-{}-{id}", std::process::id()));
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

    /// Returns `<data_dir>/run`.
    fn run_dir(&self) -> PathBuf {
        self.data_dir.join("run")
    }

    /// Installs mock `php-fpm`, `httpd`, `caddy`, and MySQL (`mysqld`/`mysql`) executables.
    fn install_mock_runtimes(&self, php_version: &str, mysql_version: &str) {
        let php_dir = self.runtimes_dir.join("php").join(php_version);
        write_executable(&php_dir.join("php-fpm"), MOCK_PHP_FPM_SCRIPT);

        let httpd_dir = self.runtimes_dir.join("httpd").join("2.4.43");
        write_executable(&httpd_dir.join("bin/httpd"), MOCK_HTTPD_SCRIPT);

        let caddy_dir = self.runtimes_dir.join("caddy").join("2.11.9");
        write_executable(&caddy_dir.join("caddy"), MOCK_CADDY_SCRIPT);

        let mysql_dir = self.runtimes_dir.join("mysql").join(mysql_version);
        write_executable(&mysql_dir.join("bin/mysqld"), MOCK_MYSQLD_SCRIPT);
        write_executable(&mysql_dir.join("bin/mysql"), MOCK_MYSQL_CLIENT_SCRIPT);
    }

    /// Registers a dummy PHP project on disk and returns `(project_id, root_path)`.
    fn add_project(
        &self,
        name: &str,
        subfolder: Option<&str>,
        php_version: &str,
        mysql_version: Option<&str>,
    ) -> (i64, PathBuf) {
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
                root_path: project_dir.clone(),
                public_subfolder: subfolder.map(str::to_string),
                php_version: php_version.to_string(),
                composer_version: None,
                web_server: None,
                db_engine: mysql_version.map(|_| "mysql".to_string()),
                db_version: mysql_version.map(str::to_string),
                db_name: None,
                group_id: None,
            })
            .expect("register project");

        (created.id, project_dir)
    }

    /// Spawns the real compiled `phloxd` binary targeting this harness's isolated environment.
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

impl Drop for RecoveryHarness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Allocates a free localhost TCP port for hermetic integration tests.
fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("read local addr").port()
}

/// Writes an executable mock script file at `path` with mode `0o755`.
fn write_executable(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create binary parent dir");
    }

    fs::write(path, contents).expect("write mock binary");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x mock binary");
}

/// Returns `true` if `pid` currently exists in the OS process table.
fn is_pid_alive(pid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return false;
    };

    // SAFETY: `kill(pid, 0)` checks process existence without sending a signal.
    unsafe { libc::kill(raw, 0) == 0 }
}

/// Reads and deserializes a structured [`TrackedProcessRecord`] from disk.
fn read_tracked_record(path: &Path) -> TrackedProcessRecord {
    let raw = fs::read_to_string(path).expect("read tracked pid file");
    serde_json::from_str(&raw).expect("parse tracked pid record")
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

#[test]
fn phloxd_sigkill_crash_recovery_terminates_orphans_cleans_files_and_restarts_cleanly() {
    let harness = RecoveryHarness::new("sigkill");
    let registry = ProjectRegistry::open(&harness.db_path).expect("open registry");
    let php_ver = registry.available_php_versions()[0].clone();
    let mysql_ver = registry.available_mysql_versions()[0].clone();
    drop(registry);

    harness.install_mock_runtimes(&php_ver, &mysql_ver);
    let (proj_a, _) = harness.add_project("alpha", Some("public"), &php_ver, Some(&mysql_ver));
    let (proj_b, _) = harness.add_project("beta", None, &php_ver, None);

    let client = IpcClient::new(harness.socket_path.clone());
    let mut first_daemon = harness.spawn_phloxd();
    wait_for_daemon_ready(&mut first_daemon, &client);

    let started = client.start_project(proj_a).expect("start alpha project");
    assert_eq!(started.state, ProjectRunState::Running);

    let run_dir = harness.run_dir();
    let caddy_pid_file = tracked_pid_path(&run_dir, "caddy");
    let httpd_pid_file = tracked_pid_path(&run_dir, "httpd");
    let fpm_pid_file = tracked_pid_path(&run_dir, &format!("php-fpm-{php_ver}"));
    let mysql_pid_file = tracked_pid_path(&run_dir, &format!("mysql-{mysql_ver}"));

    let caddy_pid = read_tracked_record(&caddy_pid_file).pid;
    let httpd_pid = read_tracked_record(&httpd_pid_file).pid;
    let fpm_pid = read_tracked_record(&fpm_pid_file).pid;
    let mysql_pid = read_tracked_record(&mysql_pid_file).pid;

    assert!(is_pid_alive(caddy_pid));
    assert!(is_pid_alive(httpd_pid));
    assert!(is_pid_alive(fpm_pid));
    assert!(is_pid_alive(mysql_pid));
    assert!(php_fpm_socket_path(&run_dir, &php_ver).exists());
    assert!(db_socket_path(&run_dir, "mysql", &mysql_ver).exists());

    // Simulate a sudden crash (SIGKILL) of phloxd, leaving all child services orphaned,
    // plus leftover stale socket files as if a previous child also crashed without unlinking.
    first_daemon.kill().expect("SIGKILL phloxd");
    let _ = first_daemon.wait();

    let stale_fpm_sock = run_dir.join("php-fpm-7.4.33.sock");
    let stale_mariadb_sock = run_dir.join("mariadb-11.8.10.sock");
    fs::write(&stale_fpm_sock, "").expect("create stale fpm socket");
    fs::write(&stale_mariadb_sock, "").expect("create stale mariadb socket");

    assert!(
        is_pid_alive(caddy_pid),
        "caddy should remain orphaned after SIGKILL"
    );
    assert!(
        is_pid_alive(httpd_pid),
        "httpd should remain orphaned after SIGKILL"
    );
    assert!(
        is_pid_alive(fpm_pid),
        "php-fpm should remain orphaned after SIGKILL"
    );
    assert!(
        is_pid_alive(mysql_pid),
        "mysqld should remain orphaned after SIGKILL"
    );

    // Relaunch phloxd: startup recovery must terminate all 4 orphans and clean stale PID/socket files.
    let mut recovered_daemon = harness.spawn_phloxd();
    wait_for_daemon_ready(&mut recovered_daemon, &client);

    let status = client.status().expect("query recovered daemon status");
    assert_eq!(status.startup_recovery.terminated_orphans, 4);
    assert!(status.startup_recovery.removed_stale_pid_files >= 4);
    assert!(status.startup_recovery.removed_stale_sockets >= 2);
    assert_eq!(status.startup_recovery.skipped_unrelated_pids, 0);

    assert!(
        !is_pid_alive(caddy_pid),
        "orphaned caddy must be terminated"
    );
    assert!(
        !is_pid_alive(httpd_pid),
        "orphaned httpd must be terminated"
    );
    assert!(
        !is_pid_alive(fpm_pid),
        "orphaned php-fpm must be terminated"
    );
    assert!(
        !is_pid_alive(mysql_pid),
        "orphaned mysqld must be terminated"
    );

    assert!(!caddy_pid_file.exists());
    assert!(!httpd_pid_file.exists());
    assert!(!fpm_pid_file.exists());
    assert!(!mysql_pid_file.exists());
    assert!(!php_fpm_socket_path(&run_dir, &php_ver).exists());
    assert!(!db_socket_path(&run_dir, "mysql", &mysql_ver).exists());
    assert!(!stale_fpm_sock.exists());
    assert!(!stale_mariadb_sock.exists());

    let daemon_log =
        fs::read_to_string(phloxd_log_path(&harness.data_dir)).expect("read phloxd.log");
    assert!(daemon_log.contains("startup recovery complete"));
    assert!(daemon_log.contains("terminated_orphans=4"));

    // Starting a new project on the recovered daemon succeeds cleanly.
    let started_b = client
        .start_project(proj_b)
        .expect("start beta after recovery");
    assert_eq!(started_b.state, ProjectRunState::Running);

    client.shutdown().expect("clean shutdown");
    let exit = recovered_daemon.wait().expect("wait recovered phloxd");
    assert!(exit.success());
}

#[test]
fn phloxd_startup_recovery_never_kills_unrelated_live_process_on_pid_reuse() {
    let harness = RecoveryHarness::new("unrelated");
    let run_dir = harness.run_dir();
    fs::create_dir_all(&run_dir).expect("create run dir");

    // Spawn an unrelated live process whose PID is written into stale PID files.
    let mut unrelated = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn unrelated sleep");
    let unrelated_pid = unrelated.id();

    let fake_caddy_pid = tracked_pid_path(&run_dir, "caddy");
    let fake_record = TrackedProcessRecord::new(
        unrelated_pid,
        "caddy",
        harness.runtimes_dir.join("caddy/2.11.9/caddy"),
        vec![harness
            .data_dir
            .join("config/caddy-bootstrap.json")
            .display()
            .to_string()],
        libc::SIGTERM,
    );
    write_tracked_pid_file(&fake_caddy_pid, &fake_record).expect("write fake caddy pid");

    let fake_httpd_pid = run_dir.join("httpd.pid");
    fs::write(&fake_httpd_pid, format!("{unrelated_pid}\n")).expect("write fake httpd pid");

    let pg_sock_dir = run_dir.join("postgres-18.7.0");
    fs::create_dir_all(&pg_sock_dir).expect("create pg socket dir");
    let pg_sock = pg_sock_dir.join(".s.PGSQL.55432");
    let pg_lock = pg_sock_dir.join(".s.PGSQL.55432.lock");
    fs::write(&pg_sock, "").expect("write stale pg sock");
    fs::write(&pg_lock, "").expect("write stale pg lock");

    let client = IpcClient::new(harness.socket_path.clone());
    let mut daemon = harness.spawn_phloxd();
    wait_for_daemon_ready(&mut daemon, &client);

    let status = client.status().expect("query daemon status");
    assert_eq!(status.startup_recovery.terminated_orphans, 0);
    assert_eq!(status.startup_recovery.skipped_unrelated_pids, 2);
    assert_eq!(status.startup_recovery.removed_stale_pid_files, 2);
    assert_eq!(status.startup_recovery.removed_stale_sockets, 2);

    assert!(
        matches!(unrelated.try_wait(), Ok(None)),
        "phloxd startup recovery must NEVER kill an unrelated live process"
    );
    assert!(!fake_caddy_pid.exists());
    assert!(!fake_httpd_pid.exists());
    assert!(!pg_sock.exists());
    assert!(!pg_lock.exists());

    client.shutdown().expect("shutdown phloxd");
    let _ = daemon.wait();
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}

#[test]
fn phloxd_refuses_start_when_project_root_or_public_subfolder_missing_and_recovers() {
    let harness = RecoveryHarness::new("fsres");
    let registry = ProjectRegistry::open(&harness.db_path).expect("open registry");
    let php_ver = registry.available_php_versions()[0].clone();
    let mysql_ver = registry.available_mysql_versions()[0].clone();
    drop(registry);

    harness.install_mock_runtimes(&php_ver, &mysql_ver);
    let (project_id, project_root) =
        harness.add_project("resilient", Some("public"), &php_ver, None);
    let public_dir = project_root.join("public");
    let moved_public = project_root.join("public-renamed");
    let moved_root = harness.root.join("sites").join("resilient-unmounted");

    let client = IpcClient::new(harness.socket_path.clone());
    let mut daemon = harness.spawn_phloxd();
    wait_for_daemon_ready(&mut daemon, &client);

    // 1. Missing `public/` subfolder: phloxd returns an actionable error and spawns nothing.
    fs::rename(&public_dir, &moved_public).expect("rename public subfolder");
    let sub_err = client
        .start_project(project_id)
        .expect_err("start should fail when public subfolder is missing");

    match sub_err {
        IpcError::Remote(msg) => {
            assert!(
                msg.contains("/public") && msg.contains("missing"),
                "unexpected error message: {msg}"
            );
        }
        other => panic!("expected Remote IPC error, got {other:?}"),
    }
    assert!(client
        .list_project_states()
        .expect("list states")
        .is_empty());

    // 2. Restore `public/`, then rename root directory (simulating disconnected external drive).
    fs::rename(&moved_public, &public_dir).expect("restore public subfolder");
    fs::rename(&project_root, &moved_root).expect("rename project root");

    let root_err = client
        .start_project(project_id)
        .expect_err("start should fail when project root is missing");

    match root_err {
        IpcError::Remote(msg) => {
            assert!(
                msg.contains("missing") && msg.contains("unmounted"),
                "unexpected error message: {msg}"
            );
        }
        other => panic!("expected Remote IPC error, got {other:?}"),
    }
    assert!(client
        .list_project_states()
        .expect("list states")
        .is_empty());

    // 3. Restore root directory: project now starts cleanly without any metadata loss.
    fs::rename(&moved_root, &project_root).expect("restore project root");
    let started = client
        .start_project(project_id)
        .expect("start should succeed after folder is restored");
    assert_eq!(started.state, ProjectRunState::Running);

    client.shutdown().expect("shutdown phloxd");
    let exit = daemon.wait().expect("wait phloxd");
    assert!(exit.success());
}

/// Mock `php-fpm` script that binds its Unix socket and writes its PID file.
const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');

const args = process.argv.slice(2);
const confIdx = args.indexOf('-y');
if (confIdx === -1 || !args[confIdx + 1]) process.exit(2);
const conf = fs.readFileSync(args[confIdx + 1], 'utf8');
const listenMatch = conf.match(/^listen\s*=\s*(.+)$/m);
const pidMatch = conf.match(/^pid\s*=\s*(.+)$/m);
if (!listenMatch) process.exit(3);

const sockPath = listenMatch[1].trim();
const pidPath = pidMatch ? pidMatch[1].trim() : null;
try { fs.unlinkSync(sockPath); } catch (_) {}
if (pidPath) fs.writeFileSync(pidPath, String(process.pid));

const server = net.createServer((conn) => conn.end());
server.listen(sockPath);

const shutdown = () => {
  server.close(() => {
    try { fs.unlinkSync(sockPath); } catch (_) {}
    if (pidPath) { try { fs.unlinkSync(pidPath); } catch (_) {} }
    process.exit(0);
  });
};
process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

/// Mock Apache `httpd` script that binds its Listen port and writes its PidFile.
const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');

const args = process.argv.slice(2);
const confIdx = args.indexOf('-f');
if (confIdx === -1 || !args[confIdx + 1]) process.exit(2);
const conf = fs.readFileSync(args[confIdx + 1], 'utf8');
const listenMatch = conf.match(/^Listen\s+127\.0\.0\.1:(\d+)$/m);
const pidMatch = conf.match(/^PidFile\s+"([^"]+)"$/m);
if (!listenMatch) process.exit(3);

const port = Number(listenMatch[1]);
const pidPath = pidMatch ? pidMatch[1] : null;
if (pidPath) fs.writeFileSync(pidPath, String(process.pid));

const server = net.createServer((conn) => conn.end());
server.listen(port, '127.0.0.1');

const shutdown = () => {
  server.close(() => {
    if (pidPath) { try { fs.unlinkSync(pidPath); } catch (_) {} }
    process.exit(0);
  });
};
process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

/// Mock Caddy script that serves Admin API `GET /config/` and `POST /load`.
const MOCK_CADDY_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const http = require('http');

const args = process.argv.slice(2);
const cfgIdx = args.indexOf('--config');
if (cfgIdx === -1 || !args[cfgIdx + 1]) process.exit(2);
let activeConfig = JSON.parse(fs.readFileSync(args[cfgIdx + 1], 'utf8'));
const listen = activeConfig.admin.listen;
const [host, portStr] = listen.split(':');

const server = http.createServer((req, res) => {
  if (req.method === 'GET' && req.url === '/config/') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(activeConfig));
    return;
  }
  if (req.method === 'POST' && req.url === '/load') {
    let body = '';
    req.on('data', (chunk) => { body += chunk; });
    req.on('end', () => {
      activeConfig = JSON.parse(body);
      res.writeHead(200);
      res.end('ok');
    });
    return;
  }
  res.writeHead(404);
  res.end('not found');
});
server.listen(Number(portStr), host);

const shutdown = () => server.close(() => process.exit(0));
process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

/// Mock `mysqld` script supporting `--initialize-insecure` and dual Unix socket + TCP serving.
const MOCK_MYSQLD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');
const path = require('path');

const args = process.argv.slice(2);
const getArg = (prefix) => {
  const found = args.find((a) => a.startsWith(prefix));
  return found ? found.slice(prefix.length) : null;
};

if (args.includes('--initialize-insecure')) {
  const datadir = getArg('--datadir=');
  if (!datadir) process.exit(2);
  fs.mkdirSync(datadir, { recursive: true });
  fs.writeFileSync(path.join(datadir, 'initialized.marker'), 'ok');
  process.exit(0);
}

const socketPath = getArg('--socket=');
const pidPath = getArg('--pid-file=');
const port = Number(getArg('--port='));
if (!socketPath || !port) process.exit(3);

try { fs.unlinkSync(socketPath); } catch (_) {}
if (pidPath) fs.writeFileSync(pidPath, String(process.pid));

const unixServer = net.createServer((c) => c.end());
const tcpServer = net.createServer((c) => c.end());
unixServer.listen(socketPath);
tcpServer.listen(port, '127.0.0.1');

const shutdown = () => {
  unixServer.close();
  tcpServer.close();
  try { fs.unlinkSync(socketPath); } catch (_) {}
  if (pidPath) { try { fs.unlinkSync(pidPath); } catch (_) {} }
  process.exit(0);
};
process.on('SIGTERM', shutdown);
process.on('SIGINT', shutdown);
"#;

/// Mock `mysql` client script that succeeds when `--socket=` exists.
const MOCK_MYSQL_CLIENT_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const args = process.argv.slice(2);
const sockArg = args.find((a) => a.startsWith('--socket='));
if (!sockArg) process.exit(2);
const sockPath = sockArg.slice('--socket='.length);
if (!fs.existsSync(sockPath)) process.exit(3);
process.exit(0);
"#;
