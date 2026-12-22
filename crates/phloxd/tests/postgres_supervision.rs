//! Integration tests for `phloxd` PostgreSQL (`postgres`) supervision:
//! first-time `initdb` trust auth, isolated `PGDATA`/socket dir/port, `psql` auto-DB creation
//! via `pg_database` check, sharing across multiple projects, port persistence across restarts,
//! and clean `SIGINT` fast shutdown with PID/socket cleanup.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use phlox_core::{
    postgres_data_dir, postgres_socket_dir, postgres_socket_file, DbEngine, NewProject,
    ProjectRegistry,
};
use phloxd::{DaemonConfig, DaemonConfigOverrides, ProcessSupervisor};
use serde_json::Value;

/// Monotonic counter for generating unique temporary test directories.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated temporary workspace with mock runtimes, SQLite DB, and ephemeral non-privileged ports.
struct PgTestHarness {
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

impl PgTestHarness {
    /// Creates a new isolated test workspace with short paths under `/tmp` for Unix sockets.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            PathBuf::from("/tmp").join(format!("phx-pg-{label}-{}-{id}", std::process::id()));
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

    /// Installs mock PostgreSQL (`bin/initdb`, `bin/postgres`, `bin/psql`) executables for `version`.
    fn install_mock_postgres(&self, version: &str) {
        let dir = self.runtimes_dir.join("postgres").join(version);
        write_executable(&dir.join("bin/initdb"), MOCK_INITDB_SCRIPT);
        write_executable(&dir.join("bin/postgres"), MOCK_POSTGRES_SCRIPT);
        write_executable(&dir.join("bin/psql"), MOCK_PSQL_SCRIPT);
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

impl Drop for PgTestHarness {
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

/// Reads newline-delimited JSON records written by the mock `psql` client.
fn read_psql_calls(socket_dir: &Path) -> Vec<Value> {
    let log_path = socket_dir.join("psql-calls.jsonl");
    let text = fs::read_to_string(&log_path).expect("read psql calls log");

    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("parse psql call record"))
        .collect()
}

#[test]
fn supervises_postgres_versions_shares_instances_creates_dbs_and_persists_ports() {
    let harness = PgTestHarness::new("lifecycle");
    harness.install_mock_web_runtimes(&["8.4.23"]);
    harness.install_mock_postgres("18.7.0");
    harness.install_mock_postgres("17.12.0");

    let app_18_a = harness.add_project(
        "macos-aarch64",
        "pg-alpha",
        "8.4.23",
        Some("postgresql"),
        Some("18.7.0"),
    );
    let app_17 = harness.add_project(
        "macos-aarch64",
        "pg-legacy",
        "8.4.23",
        Some("postgres"),
        Some("17.12.0"),
    );
    let app_18_b = harness.add_project(
        "macos-aarch64",
        "pg-beta",
        "8.4.23",
        Some("postgresql"),
        Some("18.7.0"),
    );

    let run_dir = harness.data_dir.join("run");
    let pgdata_18 = postgres_data_dir(&harness.data_dir, "18.7.0");
    let pgdata_17 = postgres_data_dir(&harness.data_dir, "17.12.0");
    let sock_dir_18 = postgres_socket_dir(&run_dir, "18.7.0");
    let sock_dir_17 = postgres_socket_dir(&run_dir, "17.12.0");

    let (port_18, port_17) = {
        let mut supervisor = ProcessSupervisor::new(harness.daemon_config());

        // Start project 1 (PostgreSQL 18.7.0).
        supervisor.start_project(app_18_a).expect("start pg-alpha");

        let pid_18 = supervisor
            .db_pid(DbEngine::Postgresql, "18.7.0")
            .expect("postgres 18.7.0 running");
        let port_18 = supervisor
            .db_port(DbEngine::Postgresql, "18.7.0")
            .expect("postgres 18.7.0 port");
        let sock_file_18 = postgres_socket_file(&run_dir, "18.7.0", port_18);

        assert!(is_pid_alive(pid_18));
        assert_ne!(port_18, 5432);
        assert_ne!(port_18, 3306);
        assert_eq!(
            supervisor.postgres_socket_dir("18.7.0"),
            Some(sock_dir_18.as_path())
        );
        assert!(sock_file_18.exists());
        assert!(pgdata_18.join("postmaster.pid").exists());

        // Verify initdb ran once with trust auth and postgres superuser on empty PGDATA.
        let init_log_18 =
            fs::read_to_string(pgdata_18.join("initdb-calls.log")).expect("read pg 18 initdb log");
        assert_eq!(init_log_18.lines().count(), 1);
        assert!(init_log_18.contains(&format!("-D {}", pgdata_18.display())));
        assert!(init_log_18.contains("-U postgres"));
        assert!(init_log_18.contains("--auth=trust"));
        assert!(init_log_18.contains("--no-sync"));

        // Verify postgres spawn args (-D PGDATA, -h 127.0.0.1, -p port, -k socket_dir).
        let server_args_18: Vec<String> = serde_json::from_str(
            &fs::read_to_string(pgdata_18.join("server-args.json")).expect("read server args"),
        )
        .expect("parse server args");
        assert!(server_args_18
            .windows(2)
            .any(|w| w == ["-D", &pgdata_18.display().to_string()]));
        assert!(server_args_18.windows(2).any(|w| w == ["-h", "127.0.0.1"]));
        assert!(server_args_18
            .windows(2)
            .any(|w| w == ["-p", &port_18.to_string()]));
        assert!(server_args_18
            .windows(2)
            .any(|w| w == ["-k", &sock_dir_18.display().to_string()]));

        // Start project 2 (PostgreSQL 17.12.0).
        supervisor.start_project(app_17).expect("start pg-legacy");

        let pid_17 = supervisor
            .db_pid(DbEngine::Postgresql, "17.12.0")
            .expect("postgres 17.12.0 running");
        let port_17 = supervisor
            .db_port(DbEngine::Postgresql, "17.12.0")
            .expect("postgres 17.12.0 port");
        let sock_file_17 = postgres_socket_file(&run_dir, "17.12.0", port_17);

        assert!(is_pid_alive(pid_17));
        assert_ne!(pid_17, pid_18);
        assert_ne!(port_17, 5432);
        assert_ne!(port_17, port_18);
        assert!(sock_file_17.exists());

        // Start project 3 sharing PostgreSQL 18.7.0: must reuse the SAME postgres PID.
        supervisor.start_project(app_18_b).expect("start pg-beta");
        assert_eq!(
            supervisor.db_pid(DbEngine::Postgresql, "18.7.0"),
            Some(pid_18)
        );

        // Verify psql checked pg_database and auto-created pg_alpha and pg_beta over socket dir.
        let calls_18 = read_psql_calls(&sock_dir_18);
        assert!(calls_18.iter().any(|c| {
            c["user"] == "postgres"
                && c["port"] == port_18
                && c["sql"] == "CREATE DATABASE \"pg_alpha\";"
        }));
        assert!(calls_18.iter().any(|c| {
            c["user"] == "postgres"
                && c["port"] == port_18
                && c["sql"] == "CREATE DATABASE \"pg_beta\";"
        }));

        let calls_17 = read_psql_calls(&sock_dir_17);
        assert!(calls_17.iter().any(|c| {
            c["user"] == "postgres"
                && c["port"] == port_17
                && c["sql"] == "CREATE DATABASE \"pg_legacy\";"
        }));

        // Restarting pg-alpha must NOT run CREATE DATABASE "pg_alpha" a second time.
        supervisor
            .restart_project(app_18_a)
            .expect("restart pg-alpha");
        let create_alpha_count = read_psql_calls(&sock_dir_18)
            .iter()
            .filter(|c| c["sql"] == "CREATE DATABASE \"pg_alpha\";")
            .count();
        assert_eq!(create_alpha_count, 1);

        // Stopping pg-alpha must keep postgres 18.7.0 alive because pg-beta still uses it.
        supervisor.stop_project(app_18_a).expect("stop pg-alpha");
        assert_eq!(
            supervisor.db_pid(DbEngine::Postgresql, "18.7.0"),
            Some(pid_18)
        );
        assert!(is_pid_alive(pid_18));

        // Stopping pg-beta must stop postgres 18.7.0 cleanly (SIGINT) and clean up socket/PID.
        supervisor.stop_project(app_18_b).expect("stop pg-beta");
        assert_eq!(supervisor.db_pid(DbEngine::Postgresql, "18.7.0"), None);
        assert!(!is_pid_alive(pid_18));
        assert!(!sock_file_18.exists());
        assert!(!pgdata_18.join("postmaster.pid").exists());
        assert_eq!(
            fs::read_to_string(pgdata_18.join("shutdown-signal.txt"))
                .expect("read shutdown signal")
                .trim(),
            "SIGINT"
        );

        // postgres 17.12.0 must still be running.
        assert_eq!(
            supervisor.db_pid(DbEngine::Postgresql, "17.12.0"),
            Some(pid_17)
        );
        assert!(is_pid_alive(pid_17));

        // shutdown_all cleans up postgres 17.12.0 as well.
        supervisor.shutdown_all();
        assert!(!is_pid_alive(pid_17));
        assert!(!sock_file_17.exists());
        assert!(!pgdata_17.join("postmaster.pid").exists());

        (port_18, port_17)
    };

    // Simulate restarting Phlox: new ProcessSupervisor against the same SQLite DB & PGDATA dirs.
    let mut restarted = ProcessSupervisor::new(harness.daemon_config());
    restarted.start_project(app_18_a).expect("restart pg-alpha");
    restarted.start_project(app_17).expect("restart pg-legacy");

    // Assigned ports must remain identical across restarts.
    assert_eq!(
        restarted.db_port(DbEngine::Postgresql, "18.7.0"),
        Some(port_18)
    );
    assert_eq!(
        restarted.db_port(DbEngine::Postgresql, "17.12.0"),
        Some(port_17)
    );

    // Existing PGDATA directories must NOT be re-initialized on restart.
    let init_log_18_after = fs::read_to_string(pgdata_18.join("initdb-calls.log"))
        .expect("read pg 18 initdb log after restart");
    assert_eq!(init_log_18_after.lines().count(), 1);
    let init_log_17_after = fs::read_to_string(pgdata_17.join("initdb-calls.log"))
        .expect("read pg 17 initdb log after restart");
    assert_eq!(init_log_17_after.lines().count(), 1);

    // Existing databases must NOT be re-created on restart.
    let create_alpha_after = read_psql_calls(&sock_dir_18)
        .iter()
        .filter(|c| c["sql"] == "CREATE DATABASE \"pg_alpha\";")
        .count();
    assert_eq!(create_alpha_after, 1);

    restarted.shutdown_all();
}

/// Mock `initdb` executable written in Node.js for hermetic PostgreSQL init testing.
const MOCK_INITDB_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const path = require("path");

const args = process.argv.slice(2);
let datadir = null;

for (let i = 0; i < args.length; i++) {
  if (args[i] === "-D" && i + 1 < args.length) {
    datadir = args[++i];
  }
}

if (!datadir) {
  console.error("missing -D datadir");
  process.exit(2);
}

fs.mkdirSync(datadir, { recursive: true });
fs.appendFileSync(path.join(datadir, "initdb-calls.log"), args.join(" ") + "\n");
fs.writeFileSync(path.join(datadir, "PG_VERSION"), "18\n");
process.exit(0);
"#;

/// Mock `postgres` server executable written in Node.js for hermetic supervision tests.
const MOCK_POSTGRES_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("fs");
const net = require("net");
const path = require("path");

const args = process.argv.slice(2);
let datadir = null;
let host = "127.0.0.1";
let port = 0;
let socketDir = null;

for (let i = 0; i < args.length; i++) {
  const arg = args[i];
  if (arg === "-D" && i + 1 < args.length) datadir = args[++i];
  else if (arg === "-h" && i + 1 < args.length) host = args[++i];
  else if (arg === "-p" && i + 1 < args.length) port = parseInt(args[++i], 10);
  else if (arg === "-k" && i + 1 < args.length) socketDir = args[++i];
}

if (!datadir || !socketDir || !port) {
  console.error("missing required postgres args");
  process.exit(2);
}

fs.mkdirSync(datadir, { recursive: true });
fs.mkdirSync(socketDir, { recursive: true });
fs.writeFileSync(path.join(datadir, "server-args.json"), JSON.stringify(args));

const pidFile = path.join(datadir, "postmaster.pid");
const socketFile = path.join(socketDir, `.s.PGSQL.${port}`);
const lockFile = `${socketFile}.lock`;

fs.writeFileSync(pidFile, String(process.pid));
fs.writeFileSync(lockFile, String(process.pid));
try { fs.unlinkSync(socketFile); } catch (_) {}

const unixServer = net.createServer((conn) => { conn.on("error", () => {}); conn.end(); });
const tcpServer = net.createServer((conn) => { conn.on("error", () => {}); conn.end(); });

unixServer.listen(socketFile);
tcpServer.listen(port, host);

function shutdown(signal) {
  fs.writeFileSync(path.join(datadir, "shutdown-signal.txt"), signal);
  unixServer.close(() => {
    tcpServer.close(() => {
      try { fs.unlinkSync(socketFile); } catch (_) {}
      try { fs.unlinkSync(lockFile); } catch (_) {}
      try { fs.unlinkSync(pidFile); } catch (_) {}
      process.exit(0);
    });
  });
}

process.on("SIGTERM", () => shutdown("SIGTERM"));
process.on("SIGINT", () => shutdown("SIGINT"));
"#;

/// Mock `psql` client that verifies Unix socket connectivity, queries `pg_database`, and tracks DBs.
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
  if (arg === "-h" && i + 1 < args.length) socketDir = args[++i];
  else if (arg === "-p" && i + 1 < args.length) port = parseInt(args[++i], 10);
  else if (arg === "-U" && i + 1 < args.length) user = args[++i];
  else if (arg === "-d" && i + 1 < args.length) db = args[++i];
  else if ((arg === "-c" || arg === "-tAc") && i + 1 < args.length) sql = args[++i];
}

if (!socketDir || !port || !sql) {
  console.error("missing -h, -p, or -c/-tAc");
  process.exit(2);
}

const socketFile = path.join(socketDir, `.s.PGSQL.${port}`);
const dbStatePath = path.join(socketDir, "databases.json");

function loadDatabases() {
  try {
    return JSON.parse(fs.readFileSync(dbStatePath, "utf8"));
  } catch (_) {
    return ["postgres"];
  }
}

function saveDatabases(list) {
  fs.writeFileSync(dbStatePath, JSON.stringify(list));
}

const conn = net.createConnection(socketFile, () => {
  fs.appendFileSync(
    path.join(socketDir, "psql-calls.jsonl"),
    JSON.stringify({ socketDir, port, user, db, sql }) + "\n"
  );

  const dbs = loadDatabases();
  const checkMatch = sql.match(/WHERE datname = '([^']+)'/);
  const createMatch = sql.match(/^CREATE DATABASE "([^"]+)";$/);

  if (checkMatch) {
    if (dbs.includes(checkMatch[1])) {
      process.stdout.write("1\n");
    }
  } else if (createMatch) {
    const name = createMatch[1];
    if (dbs.includes(name)) {
      console.error(`database "${name}" already exists`);
      conn.end();
      process.exit(1);
    }
    dbs.push(name);
    saveDatabases(dbs);
  }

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
