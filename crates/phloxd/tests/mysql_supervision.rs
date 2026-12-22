//! Integration tests for `phloxd` MySQL (`mysqld`) and MariaDB (`mariadbd`) supervision:
//! first-time insecure init, isolated datadir/socket/port, auto-DB creation, sharing across
//! projects, per-project Apache FastCGI `PHP_VALUE` socket binding, port stability across
//! restarts, and clean shutdown.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use phlox_core::{db_data_dir, db_pid_path, db_socket_path, DbEngine, NewProject, ProjectRegistry};
use phloxd::{DaemonConfig, DaemonConfigOverrides, ProcessSupervisor};
use serde_json::Value;

/// Monotonic counter for generating unique temporary test directories.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Serializes tests in this file that may bind default port `3306`.
static TEST_PORT_LOCK: Mutex<()> = Mutex::new(());

/// Isolated temporary workspace with mock runtimes, SQLite DB, and ephemeral non-privileged ports.
struct DbTestHarness {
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

impl DbTestHarness {
    /// Creates a new isolated test workspace with short paths under `/tmp` for Unix sockets.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            PathBuf::from("/tmp").join(format!("phx-db-{label}-{}-{id}", std::process::id()));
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

    /// Installs mock web runtimes (`php-fpm`, `httpd`, `caddy`) for `php_versions`.
    fn install_mock_web_runtimes(&self, php_versions: &[&str]) {
        for version in php_versions {
            let php_dir = self.runtimes_dir.join("php").join(version);
            write_executable(&php_dir.join("php-fpm"), MOCK_PHP_FPM_SCRIPT);
        }

        let httpd_dir = self.runtimes_dir.join("httpd").join("2.4.43");
        write_executable(&httpd_dir.join("bin/httpd"), MOCK_HTTPD_SCRIPT);

        let caddy_dir = self.runtimes_dir.join("caddy").join("2.11.9");
        write_executable(&caddy_dir.join("caddy"), MOCK_CADDY_SCRIPT);
    }

    /// Installs mock MySQL (`bin/mysqld` and `bin/mysql`) executables for `version`.
    fn install_mock_mysql(&self, version: &str) {
        let dir = self.runtimes_dir.join("mysql").join(version);
        write_executable(&dir.join("bin/mysqld"), MOCK_MYSQLD_SCRIPT);
        write_executable(&dir.join("bin/mysql"), MOCK_MYSQL_CLIENT_SCRIPT);
    }

    /// Installs mock MariaDB (`bin/mariadbd`, `bin/mariadb`, `scripts/mariadb-install-db`) executables.
    fn install_mock_mariadb(&self, version: &str) {
        let dir = self.runtimes_dir.join("mariadb").join(version);
        write_executable(&dir.join("bin/mariadbd"), MOCK_MYSQLD_SCRIPT);
        write_executable(&dir.join("bin/mariadb"), MOCK_MYSQL_CLIENT_SCRIPT);
        write_executable(
            &dir.join("scripts/mariadb-install-db"),
            MOCK_MARIADB_INSTALL_DB_SCRIPT,
        );
    }

    /// Creates a project directory on disk and registers it in SQLite with the given DB config.
    fn add_project(
        &self,
        target: &str,
        name: &str,
        php_version: &str,
        db_engine: Option<&str>,
        db_version: Option<&str>,
    ) -> i64 {
        let project_dir = self.root.join("sites").join(name);
        fs::create_dir_all(&project_dir).expect("create project dir");
        fs::write(project_dir.join("index.php"), "<?php echo 'ok';").expect("write index.php");

        let registry =
            ProjectRegistry::open_with_target(&self.db_path, target).expect("open registry");
        let created = registry
            .add_project(NewProject {
                name: Some(name.to_string()),
                domain: None,
                protocol: None,
                root_path: project_dir,
                public_subfolder: None,
                php_version: php_version.to_string(),
                composer_version: None,
                web_server: None,
                db_engine: db_engine.map(str::to_string),
                db_version: db_version.map(str::to_string),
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
}

impl Drop for DbTestHarness {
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

/// Reads newline-delimited JSON records written by the mock `mysql`/`mariadb` client.
fn read_client_queries(socket_path: &Path) -> Vec<Value> {
    let log_path = PathBuf::from(format!("{}.queries.jsonl", socket_path.display()));
    let text = fs::read_to_string(&log_path).expect("read client queries log");

    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse query record"))
        .collect()
}

#[test]
fn supervises_mysql_versions_shares_instances_binds_vhost_sockets_and_persists_ports() {
    let _guard = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let harness = DbTestHarness::new("mysql");
    harness.install_mock_web_runtimes(&["8.4.23"]);
    harness.install_mock_mysql("8.4.13.1");
    harness.install_mock_mysql("8.0.46");

    // Two projects on the SAME PHP 8.4.23 using DIFFERENT MySQL versions, plus a third project
    // sharing MySQL 8.4.13.1.
    let app_84_a = harness.add_project(
        "macos-aarch64",
        "shop-alpha",
        "8.4.23",
        Some("mysql"),
        Some("8.4.13.1"),
    );
    let app_80 = harness.add_project(
        "macos-aarch64",
        "legacy-crm",
        "8.4.23",
        Some("mysql"),
        Some("8.0.46"),
    );
    let app_84_b = harness.add_project(
        "macos-aarch64",
        "shop-beta",
        "8.4.23",
        Some("mysql"),
        Some("8.4.13.1"),
    );

    let run_dir = harness.data_dir.join("run");
    let sock_84 = db_socket_path(&run_dir, "mysql", "8.4.13.1");
    let sock_80 = db_socket_path(&run_dir, "mysql", "8.0.46");
    let pid_file_84 = db_pid_path(&run_dir, "mysql", "8.4.13.1");
    let datadir_84 = db_data_dir(&harness.data_dir, "mysql", "8.4.13.1");
    let datadir_80 = db_data_dir(&harness.data_dir, "mysql", "8.0.46");

    let (port_84, port_80) = {
        let mut supervisor = ProcessSupervisor::new(harness.daemon_config());

        // Start project 1 (MySQL 8.4.13.1).
        supervisor
            .start_project(app_84_a)
            .expect("start shop-alpha");

        let pid_84 = supervisor
            .db_pid(DbEngine::Mysql, "8.4.13.1")
            .expect("mysqld 8.4 running");
        let port_84 = supervisor
            .db_port(DbEngine::Mysql, "8.4.13.1")
            .expect("mysqld 8.4 port");

        assert!(is_pid_alive(pid_84));
        assert!(port_84 > 0);
        assert!(sock_84.exists());
        assert!(pid_file_84.exists());

        // Verify first-time --initialize-insecure ran on empty datadir.
        let init_log_84 =
            fs::read_to_string(datadir_84.join("init-calls.log")).expect("read mysql 8.4 init log");
        assert_eq!(init_log_84.lines().count(), 1);
        assert!(init_log_84.contains("--initialize-insecure"));

        // Verify mysqld spawn args (isolated datadir, socket, loopback bind, persisted port, mysqlx=0).
        let server_args_84: Vec<String> = serde_json::from_str(
            &fs::read_to_string(datadir_84.join("server-args.json")).expect("read server args"),
        )
        .expect("parse server args");
        assert!(server_args_84.contains(&format!("--datadir={}", datadir_84.display())));
        assert!(server_args_84.contains(&format!("--socket={}", sock_84.display())));
        assert!(server_args_84.contains(&"--bind-address=127.0.0.1".to_string()));
        assert!(server_args_84.contains(&format!("--port={port_84}")));
        assert!(server_args_84.contains(&"--mysqlx=0".to_string()));

        // Start project 2 (same PHP 8.4.23, different MySQL 8.0.46).
        supervisor.start_project(app_80).expect("start legacy-crm");

        let pid_80 = supervisor
            .db_pid(DbEngine::Mysql, "8.0.46")
            .expect("mysqld 8.0 running");
        let port_80 = supervisor
            .db_port(DbEngine::Mysql, "8.0.46")
            .expect("mysqld 8.0 port");

        assert!(is_pid_alive(pid_80));
        assert_ne!(pid_80, pid_84);
        assert!(port_80 > 0);
        assert_ne!(port_80, port_84);
        assert!(sock_80.exists());

        // Verify Apache httpd.conf binds distinct PHP_VALUE sockets for the two projects sharing PHP 8.4.23.
        let httpd_conf = fs::read_to_string(harness.data_dir.join("config/httpd.conf"))
            .expect("read generated httpd.conf");
        assert!(httpd_conf.contains(&format!(
            "mysqli.default_socket={}\\npdo_mysql.default_socket={}",
            sock_84.display(),
            sock_84.display()
        )));
        assert!(httpd_conf.contains(&format!(
            "mysqli.default_socket={}\\npdo_mysql.default_socket={}",
            sock_80.display(),
            sock_80.display()
        )));

        // Start project 3 sharing MySQL 8.4.13.1: must reuse the SAME mysqld PID and create its DB.
        supervisor.start_project(app_84_b).expect("start shop-beta");
        assert_eq!(supervisor.db_pid(DbEngine::Mysql, "8.4.13.1"), Some(pid_84));

        // Verify auto-created databases over the Unix socket for both 8.4 projects and the 8.0 project.
        let queries_84 = read_client_queries(&sock_84);
        assert!(queries_84.iter().any(|q| {
            q["user"] == "root" && q["sql"] == "CREATE DATABASE IF NOT EXISTS `shop_alpha`;"
        }));
        assert!(queries_84.iter().any(|q| {
            q["user"] == "root" && q["sql"] == "CREATE DATABASE IF NOT EXISTS `shop_beta`;"
        }));

        let queries_80 = read_client_queries(&sock_80);
        assert!(queries_80.iter().any(|q| {
            q["user"] == "root" && q["sql"] == "CREATE DATABASE IF NOT EXISTS `legacy_crm`;"
        }));

        // Stopping shop-alpha must keep mysqld 8.4 alive because shop-beta still needs it.
        supervisor.stop_project(app_84_a).expect("stop shop-alpha");
        assert_eq!(supervisor.db_pid(DbEngine::Mysql, "8.4.13.1"), Some(pid_84));
        assert!(is_pid_alive(pid_84));

        // Stopping shop-beta must stop mysqld 8.4 and clean up its socket, while keeping mysqld 8.0 alive.
        supervisor.stop_project(app_84_b).expect("stop shop-beta");
        assert_eq!(supervisor.db_pid(DbEngine::Mysql, "8.4.13.1"), None);
        assert!(!is_pid_alive(pid_84));
        assert!(!sock_84.exists());
        assert_eq!(supervisor.db_pid(DbEngine::Mysql, "8.0.46"), Some(pid_80));
        assert!(is_pid_alive(pid_80));

        // Shutdown all cleans up mysqld 8.0 as well.
        supervisor.shutdown_all();
        assert!(!is_pid_alive(pid_80));
        assert!(!sock_80.exists());

        (port_84, port_80)
    };

    // Simulate restarting Phlox: new ProcessSupervisor instance against the same SQLite DB & datadirs.
    let mut restarted = ProcessSupervisor::new(harness.daemon_config());
    restarted
        .start_project(app_84_a)
        .expect("restart shop-alpha");
    restarted.start_project(app_80).expect("restart legacy-crm");

    // Assigned ports must remain identical across restarts.
    assert_eq!(
        restarted.db_port(DbEngine::Mysql, "8.4.13.1"),
        Some(port_84)
    );
    assert_eq!(restarted.db_port(DbEngine::Mysql, "8.0.46"), Some(port_80));

    // Existing datadirs must NOT be re-initialized on restart.
    let init_log_84_after = fs::read_to_string(datadir_84.join("init-calls.log"))
        .expect("read mysql 8.4 init log after restart");
    assert_eq!(init_log_84_after.lines().count(), 1);
    let init_log_80_after = fs::read_to_string(datadir_80.join("init-calls.log"))
        .expect("read mysql 8.0 init log after restart");
    assert_eq!(init_log_80_after.lines().count(), 1);

    restarted.shutdown_all();
}

#[test]
fn supervises_mariadb_with_install_db_init_socket_and_clean_shutdown() {
    let _guard = TEST_PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let harness = DbTestHarness::new("mariadb");
    harness.install_mock_web_runtimes(&["8.4.23"]);
    harness.install_mock_mariadb("11.8.10");

    let maria_project = harness.add_project(
        "linux-x86_64",
        "maria-store",
        "8.4.23",
        Some("mariadb"),
        Some("11.8.10"),
    );

    let run_dir = harness.data_dir.join("run");
    let sock_maria = db_socket_path(&run_dir, "mariadb", "11.8.10");
    let datadir_maria = db_data_dir(&harness.data_dir, "mariadb", "11.8.10");

    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());
    supervisor
        .start_project(maria_project)
        .expect("start maria-store");

    let pid = supervisor
        .db_pid(DbEngine::Mariadb, "11.8.10")
        .expect("mariadbd running");
    let port = supervisor
        .db_port(DbEngine::Mariadb, "11.8.10")
        .expect("mariadbd port");

    assert!(is_pid_alive(pid));
    assert!(port > 0);
    assert!(sock_maria.exists());

    // Confirm mariadb-install-db initialized the empty datadir.
    let init_record: Value = serde_json::from_str(
        &fs::read_to_string(datadir_maria.join("initialized.json")).expect("read mariadb init"),
    )
    .expect("parse mariadb init json");
    assert_eq!(init_record["tool"], "mariadb-install-db");

    // Confirm mariadbd was NOT passed --mysqlx=0 (MySQL-only flag).
    let server_args: Vec<String> = serde_json::from_str(
        &fs::read_to_string(datadir_maria.join("server-args.json")).expect("read mariadbd args"),
    )
    .expect("parse mariadbd args");
    assert!(!server_args.iter().any(|arg| arg.starts_with("--mysqlx")));
    assert!(server_args.contains(&format!("--socket={}", sock_maria.display())));

    // Confirm mariadb client auto-created `maria_store` over the Unix socket.
    let queries = read_client_queries(&sock_maria);
    assert!(queries.iter().any(|q| {
        q["user"] == "root" && q["sql"] == "CREATE DATABASE IF NOT EXISTS `maria_store`;"
    }));

    // Clean stop terminates mariadbd and removes socket.
    supervisor
        .stop_project(maria_project)
        .expect("stop maria-store");
    assert_eq!(supervisor.db_pid(DbEngine::Mariadb, "11.8.10"), None);
    assert!(!is_pid_alive(pid));
    assert!(!sock_maria.exists());

    // Restarting MariaDB against the already-initialized datadir must NOT re-run mariadb-install-db
    // and must reuse the persisted port.
    let mut restarted = ProcessSupervisor::new(harness.daemon_config());
    restarted
        .start_project(maria_project)
        .expect("restart maria-store");
    assert_eq!(restarted.db_port(DbEngine::Mariadb, "11.8.10"), Some(port));
    let init_log = fs::read_to_string(datadir_maria.join("init-calls.log"))
        .expect("read mariadb init-calls.log");
    assert_eq!(
        init_log.lines().count(),
        1,
        "mariadb-install-db should not be re-run when datadir is already initialized"
    );
    restarted.shutdown_all();
}

/// Mock `mysqld` / `mariadbd` executable written in Node.js for hermetic supervision tests.
const MOCK_MYSQLD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");
const path = require("path");

const args = process.argv.slice(2);
let isInit = false;
let datadir = null;
let socketPath = null;
let pidFile = null;
let port = 0;

for (const arg of args) {
  if (arg === "--initialize-insecure") isInit = true;
  else if (arg.startsWith("--datadir=")) datadir = arg.slice("--datadir=".length);
  else if (arg.startsWith("--socket=")) socketPath = arg.slice("--socket=".length);
  else if (arg.startsWith("--pid-file=")) pidFile = arg.slice("--pid-file=".length);
  else if (arg.startsWith("--port=")) port = parseInt(arg.slice("--port=".length), 10);
}

if (isInit) {
  if (!datadir) process.exit(2);
  fs.mkdirSync(datadir, { recursive: true });
  fs.appendFileSync(path.join(datadir, "init-calls.log"), args.join(" ") + "\n");
  fs.writeFileSync(path.join(datadir, "initialized.json"), JSON.stringify({ tool: "mysqld", args }));
  process.exit(0);
}

if (!datadir || !socketPath || !port) {
  console.error("missing required mysqld args");
  process.exit(2);
}

fs.mkdirSync(datadir, { recursive: true });
fs.writeFileSync(path.join(datadir, "server-args.json"), JSON.stringify(args));

if (pidFile) {
  fs.writeFileSync(pidFile, String(process.pid));
}

try { fs.unlinkSync(socketPath); } catch (_) {}

const unixServer = net.createServer((conn) => { conn.on("error", () => {}); conn.end(); });
const tcpServer = net.createServer((conn) => { conn.on("error", () => {}); conn.end(); });

unixServer.listen(socketPath);
tcpServer.listen(port, "127.0.0.1");

function shutdown() {
  unixServer.close(() => {
    tcpServer.close(() => {
      try { fs.unlinkSync(socketPath); } catch (_) {}
      if (pidFile) { try { fs.unlinkSync(pidFile); } catch (_) {} }
      process.exit(0);
    });
  });
}

process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Mock `mariadb-install-db` executable written in Node.js for MariaDB init testing.
const MOCK_MARIADB_INSTALL_DB_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const path = require("path");

const args = process.argv.slice(2);
let datadir = null;
for (const arg of args) {
  if (arg.startsWith("--datadir=")) datadir = arg.slice("--datadir=".length);
}
if (!datadir) process.exit(2);
fs.mkdirSync(datadir, { recursive: true });
fs.appendFileSync(path.join(datadir, "init-calls.log"), "mariadb-install-db\n");
fs.writeFileSync(
  path.join(datadir, "initialized.json"),
  JSON.stringify({ tool: "mariadb-install-db", args })
);
process.exit(0);
"#;

/// Mock `mysql` / `mariadb` client that verifies Unix socket connectivity and logs SQL statements.
const MOCK_MYSQL_CLIENT_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");

const args = process.argv.slice(2);
let socketPath = null;
let user = null;
let sql = null;

for (let i = 0; i < args.length; i++) {
  const arg = args[i];
  if (arg.startsWith("--socket=")) socketPath = arg.slice("--socket=".length);
  else if (arg === "-u" && i + 1 < args.length) user = args[++i];
  else if (arg === "-e" && i + 1 < args.length) sql = args[++i];
}

if (!socketPath || !sql) {
  console.error("missing --socket or -e");
  process.exit(2);
}

const conn = net.createConnection(socketPath, () => {
  fs.appendFileSync(
    socketPath + ".queries.jsonl",
    JSON.stringify({ socket: socketPath, user, sql }) + "\n"
  );
  conn.end();
  process.exit(0);
});

conn.on("error", (err) => {
  console.error("socket connect failed:", err.message);
  process.exit(1);
});
"#;

/// Minimal mock `php-fpm` script that binds its configured Unix socket.
const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");

const args = process.argv.slice(2);
const confPath = args[args.indexOf("-y") + 1];
const conf = fs.readFileSync(confPath, "utf8");
const listenMatch = conf.match(/^listen\s*=\s*(.+)$/m);
const pidMatch = conf.match(/^pid\s*=\s*(.+)$/m);
const socketPath = listenMatch[1].trim();
const pidPath = pidMatch ? pidMatch[1].trim() : null;

if (pidPath) fs.writeFileSync(pidPath, String(process.pid));
try { fs.unlinkSync(socketPath); } catch (_) {}

const server = net.createServer((conn) => conn.end());
server.listen(socketPath);

function shutdown() {
  server.close(() => {
    try { fs.unlinkSync(socketPath); } catch (_) {}
    if (pidPath) { try { fs.unlinkSync(pidPath); } catch (_) {} }
    process.exit(0);
  });
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Minimal mock Apache `httpd` script that binds its configured loopback port.
const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");

const args = process.argv.slice(2);
const confPath = args[args.indexOf("-f") + 1];
const conf = fs.readFileSync(confPath, "utf8");
const listenMatch = conf.match(/^Listen\s+127\.0\.0\.1:(\d+)$/m);
const pidMatch = conf.match(/^PidFile\s+"([^"]+)"$/m);
const port = parseInt(listenMatch[1], 10);
const pidPath = pidMatch ? pidMatch[1] : null;

if (pidPath) fs.writeFileSync(pidPath, String(process.pid));

const server = net.createServer((conn) => conn.end());
server.listen(port, "127.0.0.1");

function shutdown() {
  server.close(() => {
    if (pidPath) { try { fs.unlinkSync(pidPath); } catch (_) {} }
    process.exit(0);
  });
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Minimal mock Caddy script serving the local Admin API (`/config/` and `/load`).
const MOCK_CADDY_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const http = require("http");

const args = process.argv.slice(2);
const confPath = args[args.indexOf("--config") + 1];
let currentConfig = JSON.parse(fs.readFileSync(confPath, "utf8"));
const [host, portStr] = currentConfig.admin.listen.split(":");
const port = parseInt(portStr, 10);

const server = http.createServer((req, res) => {
  if (req.method === "GET" && req.url === "/config/") {
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify(currentConfig));
    return;
  }
  if (req.method === "POST" && req.url === "/load") {
    let body = "";
    req.on("data", (chunk) => { body += chunk; });
    req.on("end", () => {
      currentConfig = JSON.parse(body);
      res.writeHead(200);
      res.end("ok");
    });
    return;
  }
  res.writeHead(404);
  res.end();
});

server.listen(port, host);
process.on("SIGTERM", () => server.close(() => process.exit(0)));
process.on("SIGINT", () => server.close(() => process.exit(0)));
"#;
