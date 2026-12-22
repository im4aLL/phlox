//! Integration tests for PHX-013 database lifecycle safety:
//! - `None / SQLite` projects start cleanly with zero DB daemons spawned.
//! - `DropProjectDatabase` IPC command drops MySQL and PostgreSQL databases via `mysql`/`psql`
//!   clients (both while running and when stopped with an initialized data directory), cleans up
//!   any temporarily started DB server, and never deletes project files on disk.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use phlox_core::{
    db_socket_path, postgres_socket_dir, DbEngine, IpcClient, NewProject, ProjectRegistry,
    ProjectRunState,
};
use phloxd::{DaemonConfig, DaemonConfigOverrides, DaemonServer, ProcessSupervisor};
use serde_json::Value;

/// Monotonic counter for generating unique temporary test directories.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated temporary workspace with mock runtimes, SQLite DB, and ephemeral non-privileged ports.
struct LifecycleHarness {
    root: PathBuf,
    data_dir: PathBuf,
    runtimes_dir: PathBuf,
    db_path: PathBuf,
    socket_path: PathBuf,
    http_port: u16,
    https_port: u16,
    caddy_admin_port: u16,
    apache_port: u16,
    dns_port: u16,
}

impl LifecycleHarness {
    /// Creates a new isolated test workspace with short paths under `/tmp` for Unix sockets.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            PathBuf::from("/tmp").join(format!("phx-lc-{label}-{}-{id}", std::process::id()));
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
            dns_port: reserve_free_port(),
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

    /// Installs mock MySQL (`bin/mysqld`, `bin/mysql`) executables for `version`.
    fn install_mock_mysql(&self, version: &str) {
        let dir = self.runtimes_dir.join("mysql").join(version);
        write_executable(&dir.join("bin/mysqld"), MOCK_MYSQLD_SCRIPT);
        write_executable(&dir.join("bin/mysql"), MOCK_MYSQL_CLIENT_SCRIPT);
    }

    /// Installs mock PostgreSQL (`bin/initdb`, `bin/postgres`, `bin/psql`) executables for `version`.
    fn install_mock_postgres(&self, version: &str) {
        let dir = self.runtimes_dir.join("postgres").join(version);
        write_executable(&dir.join("bin/initdb"), MOCK_INITDB_SCRIPT);
        write_executable(&dir.join("bin/postgres"), MOCK_POSTGRES_SCRIPT);
        write_executable(&dir.join("bin/psql"), MOCK_PSQL_SCRIPT);
    }

    /// Creates a project directory with a sentinel file and registers it in SQLite.
    fn add_project(
        &self,
        target: &str,
        name: &str,
        php_version: &str,
        db_engine: Option<&str>,
        db_version: Option<&str>,
    ) -> (i64, PathBuf) {
        let project_dir = self.root.join("sites").join(name);
        fs::create_dir_all(&project_dir).expect("create project dir");
        let sentinel = project_dir.join("index.php");
        fs::write(&sentinel, "<?php echo 'ok';").expect("write index.php");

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

        (created.id, sentinel)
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
            dns_addr: Some(format!("127.0.0.1:{}", self.dns_port)),
        })
        .expect("resolve daemon config")
    }
}

impl Drop for LifecycleHarness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Reserves a free ephemeral loopback port from the OS.
fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

/// Writes an executable mock script to `path`, creating parent directories as needed.
fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create mock parent dir");
    }

    fs::write(path, content).expect("write mock script");
    let mut perms = fs::metadata(path).expect("stat mock script").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x mock script");
}

/// Reads a JSON-lines log file into parsed [`Value`] records.
fn read_jsonl(path: &Path) -> Vec<Value> {
    let content = fs::read_to_string(path).expect("read jsonl log");

    content
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse jsonl entry"))
        .collect()
}

#[test]
fn sqlite_project_starts_without_spawning_any_database_daemon() {
    let target = phlox_core::current_target().expect("current target");
    let registry_probe = ProjectRegistry::open_in_memory().expect("in-memory registry");
    let php_version = registry_probe.available_php_versions()[0].clone();

    let harness = LifecycleHarness::new("sqlite");
    harness.install_mock_web_runtimes(&[&php_version]);

    let (project_id, sentinel) =
        harness.add_project(target, "sqlite-app", &php_version, None, None);
    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());

    let state = supervisor
        .start_project(project_id)
        .expect("start None/SQLite project");
    assert_eq!(state.state, ProjectRunState::Running);
    assert!(supervisor.php_fpm_pid(&php_version).is_some());
    assert!(supervisor.httpd_pid().is_some());
    assert!(supervisor.caddy_pid().is_some());

    // Zero database daemons should be running and no data/ subdirectories should be initialized.
    for ver in registry_probe.available_mysql_versions() {
        assert!(supervisor.db_pid(DbEngine::Mysql, ver).is_none());
    }
    for ver in registry_probe.available_mariadb_versions() {
        assert!(supervisor.db_pid(DbEngine::Mariadb, ver).is_none());
    }
    for ver in registry_probe.available_postgres_versions() {
        assert!(supervisor.db_pid(DbEngine::Postgresql, ver).is_none());
    }

    let db_data_root = harness.data_dir.join("data");
    if db_data_root.exists() {
        assert_eq!(
            fs::read_dir(&db_data_root).expect("read data dir").count(),
            0,
            "None/SQLite project must not initialize any DB data directory"
        );
    }

    // DropProjectDatabase on a None/SQLite project is a clean no-op.
    let drop_status = supervisor
        .drop_project_database(project_id)
        .expect("drop on sqlite project succeeds cleanly");
    assert!(!drop_status.dropped);
    assert!(drop_status.engine.is_none());
    assert!(sentinel.is_file());

    supervisor.shutdown_all();
}

#[test]
fn drop_project_database_ipc_drops_mysql_and_postgres_and_preserves_project_files() {
    let target = phlox_core::current_target().expect("current target");
    let registry_probe = ProjectRegistry::open_in_memory().expect("in-memory registry");
    let php_version = registry_probe.available_php_versions()[0].clone();
    let mysql_version = registry_probe.available_mysql_versions()[0].clone();
    let pg_version = registry_probe.available_postgres_versions()[0].clone();

    let harness = LifecycleHarness::new("drop-ipc");
    harness.install_mock_web_runtimes(&[&php_version]);
    harness.install_mock_mysql(&mysql_version);
    harness.install_mock_postgres(&pg_version);

    let (mysql_project_id, mysql_sentinel) = harness.add_project(
        target,
        "mysql-shop",
        &php_version,
        Some("mysql"),
        Some(&mysql_version),
    );
    let (pg_project_id, pg_sentinel) = harness.add_project(
        target,
        "pg-blog",
        &php_version,
        Some("postgresql"),
        Some(&pg_version),
    );

    let config = harness.daemon_config();
    let server = DaemonServer::bind_with_config(config).expect("bind daemon server");
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let server_shutdown = Arc::clone(&shutdown_flag);

    let server_thread = thread::spawn(move || server.run(server_shutdown));
    let client = IpcClient::new(harness.socket_path.clone());

    // 1. Start MySQL project (initializes datadir & creates `mysql_shop`), then stop it.
    let started_mysql = client
        .start_project(mysql_project_id)
        .expect("start mysql project");
    assert_eq!(started_mysql.state, ProjectRunState::Running);

    let stopped_mysql = client
        .stop_project(mysql_project_id)
        .expect("stop mysql project");
    assert_eq!(stopped_mysql.state, ProjectRunState::Stopped);

    // 2. Drop MySQL project database via IPC while stopped: temporarily starts mysqld, drops DB, stops mysqld.
    let mysql_drop = client
        .drop_project_database(mysql_project_id)
        .expect("drop mysql database via IPC");
    assert!(mysql_drop.dropped);
    assert_eq!(mysql_drop.engine.as_deref(), Some("mysql"));
    assert_eq!(mysql_drop.db_name.as_deref(), Some("mysql_shop"));
    assert!(
        mysql_sentinel.is_file(),
        "dropping database must NEVER delete project files on disk"
    );

    let run_dir = harness.data_dir.join("run");
    let mysql_socket = db_socket_path(&run_dir, "mysql", &mysql_version);
    assert!(
        !mysql_socket.exists(),
        "temporarily started mysqld should be pruned and its socket removed after drop"
    );

    let mysql_queries = read_jsonl(&PathBuf::from(format!(
        "{}.queries.jsonl",
        mysql_socket.display()
    )));
    assert!(
        mysql_queries.iter().any(|entry| {
            entry["sql"].as_str() == Some("DROP DATABASE IF EXISTS `mysql_shop`;")
                && entry["user"].as_str() == Some("root")
        }),
        "expected DROP DATABASE IF EXISTS `mysql_shop`; in {mysql_queries:?}"
    );

    // 3. Start PostgreSQL project and drop its database while running via IPC.
    let started_pg = client
        .start_project(pg_project_id)
        .expect("start postgres project");
    assert_eq!(started_pg.state, ProjectRunState::Running);

    let pg_drop = client
        .drop_project_database(pg_project_id)
        .expect("drop postgres database via IPC");
    assert!(pg_drop.dropped);
    assert_eq!(pg_drop.engine.as_deref(), Some("postgresql"));
    assert_eq!(pg_drop.db_name.as_deref(), Some("pg_blog"));
    assert!(
        pg_sentinel.is_file(),
        "dropping PostgreSQL database must NEVER delete project files on disk"
    );

    let pg_socket_dir = postgres_socket_dir(&run_dir, &pg_version);
    let psql_calls = read_jsonl(&pg_socket_dir.join("psql-calls.jsonl"));
    assert!(
        psql_calls.iter().any(|entry| {
            entry["sql"].as_str() == Some("DROP DATABASE IF EXISTS \"pg_blog\";")
                && entry["user"].as_str() == Some("postgres")
        }),
        "expected DROP DATABASE IF EXISTS \"pg_blog\"; in {psql_calls:?}"
    );

    client.shutdown().expect("shutdown daemon");
    server_thread
        .join()
        .expect("join daemon thread")
        .expect("daemon run clean");
}

/// Mock `mysqld` server supporting `--initialize-insecure` and socket/TCP listening.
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
  fs.mkdirSync(datadir, { recursive: true });
  fs.writeFileSync(path.join(datadir, "initialized.json"), JSON.stringify({ ok: true }));
  process.exit(0);
}

if (pidFile) fs.writeFileSync(pidFile, String(process.pid));
try { fs.unlinkSync(socketPath); } catch (_) {}

const unixServer = net.createServer((c) => c.end());
const tcpServer = net.createServer((c) => c.end());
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

/// Mock `mysql` client that connects to the Unix socket and logs SQL statements.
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

const conn = net.createConnection(socketPath, () => {
  fs.appendFileSync(
    socketPath + ".queries.jsonl",
    JSON.stringify({ socket: socketPath, user, sql }) + "\n"
  );
  conn.end();
  process.exit(0);
});
conn.on("error", (err) => {
  console.error(err.message);
  process.exit(1);
});
"#;

/// Mock `initdb` script for PostgreSQL cluster initialization.
const MOCK_INITDB_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const path = require("path");

const args = process.argv.slice(2);
const idx = args.indexOf("-D");
const dataDir = args[idx + 1];
fs.mkdirSync(dataDir, { recursive: true });
fs.writeFileSync(path.join(dataDir, "PG_VERSION"), "18\n");
process.exit(0);
"#;

/// Mock `postgres` server listening on Unix socket and loopback TCP port.
const MOCK_POSTGRES_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");
const path = require("path");

const args = process.argv.slice(2);
let dataDir = null;
let socketDir = null;
let port = 0;

for (let i = 0; i < args.length; i++) {
  if (args[i] === "-D") dataDir = args[++i];
  else if (args[i] === "-k") socketDir = args[++i];
  else if (args[i] === "-p") port = parseInt(args[++i], 10);
}

fs.mkdirSync(socketDir, { recursive: true });
const socketFile = path.join(socketDir, `.s.PGSQL.${port}`);
const pidFile = path.join(dataDir, "postmaster.pid");
fs.writeFileSync(pidFile, String(process.pid));
try { fs.unlinkSync(socketFile); } catch (_) {}

const unixServer = net.createServer((c) => c.end());
const tcpServer = net.createServer((c) => c.end());
unixServer.listen(socketFile);
tcpServer.listen(port, "127.0.0.1");

function shutdown() {
  unixServer.close(() => {
    tcpServer.close(() => {
      try { fs.unlinkSync(socketFile); } catch (_) {}
      try { fs.unlinkSync(pidFile); } catch (_) {}
      process.exit(0);
    });
  });
}
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
"#;

/// Mock `psql` client that logs SQL calls and handles check/create/drop statements.
const MOCK_PSQL_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");
const path = require("path");

const args = process.argv.slice(2);
let socketDir = null;
let port = 0;
let user = null;
let db = null;
let sql = null;

for (let i = 0; i < args.length; i++) {
  const arg = args[i];
  if (arg === "-h") socketDir = args[++i];
  else if (arg === "-p") port = parseInt(args[++i], 10);
  else if (arg === "-U") user = args[++i];
  else if (arg === "-d") db = args[++i];
  else if (arg === "-c" || arg === "-tAc") sql = args[++i];
}

const socketFile = path.join(socketDir, `.s.PGSQL.${port}`);
const conn = net.createConnection(socketFile, () => {
  fs.appendFileSync(
    path.join(socketDir, "psql-calls.jsonl"),
    JSON.stringify({ socketDir, port, user, db, sql }) + "\n"
  );
  conn.end();
  process.exit(0);
});
conn.on("error", (err) => {
  console.error(err.message);
  process.exit(1);
});
"#;

/// Minimal mock `php-fpm` script.
const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");

const args = process.argv.slice(2);
const confPath = args[args.indexOf("-y") + 1];
const conf = fs.readFileSync(confPath, "utf8");
const socketPath = conf.match(/^listen\s*=\s*(.+)$/m)[1].trim();
const pidMatch = conf.match(/^pid\s*=\s*(.+)$/m);
const pidPath = pidMatch ? pidMatch[1].trim() : null;

if (pidPath) fs.writeFileSync(pidPath, String(process.pid));
try { fs.unlinkSync(socketPath); } catch (_) {}

const server = net.createServer((c) => c.end());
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

/// Minimal mock Apache `httpd` script.
const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");

const args = process.argv.slice(2);
const confPath = args[args.indexOf("-f") + 1];
const conf = fs.readFileSync(confPath, "utf8");
const port = parseInt(conf.match(/^Listen\s+127\.0\.0\.1:(\d+)$/m)[1], 10);
const pidMatch = conf.match(/^PidFile\s+"([^"]+)"$/m);
const pidPath = pidMatch ? pidMatch[1] : null;

if (pidPath) fs.writeFileSync(pidPath, String(process.pid));

const server = net.createServer((c) => c.end());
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

/// Minimal mock Caddy script.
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
