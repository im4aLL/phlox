//! Integration tests for PHX-014 built-in phpMyAdmin (`pma.test`) and Adminer (`adminer.test`):
//! - Supervisor & IPC `StartDbWebUi` mount `pma.test` and `adminer.test` alongside running projects.
//! - Compatible PHP version selection picks the highest installed PHP in `7.4-8.4` (skipping `8.5.x`)
//!   and reports a clear missing-runtime error when no compatible PHP is installed.
//! - `config.inc.php` and Adminer's `index.php` wrapper are generated with active DB instances and
//!   refreshed as projects start/stop.
//! - Caddy routes and Apache `httpd.conf` virtual hosts include `pma.test` and `adminer.test`, and
//!   daemon shutdown cleans up all child processes cleanly.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use phlox_core::{
    adminer_entrypoint_path, phpmyadmin_config_path, DbWebUiTool, IpcClient, NewProject,
    ProjectRegistry,
};
use phloxd::{DaemonConfig, DaemonConfigOverrides, DaemonServer, ProcessSupervisor};
use serde_json::Value;

/// Monotonic counter for generating unique temporary test directories.
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated temporary workspace with mock runtimes, SQLite DB, and ephemeral ports.
struct WebUiHarness {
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

impl WebUiHarness {
    /// Creates a new isolated test workspace under `/tmp` with short paths for Unix sockets.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            PathBuf::from("/tmp").join(format!("phx-ui-{label}-{}-{id}", std::process::id()));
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

    /// Installs mock phpMyAdmin and Adminer files into `<runtimes_dir>/phpmyadmin/` and `adminer/`.
    fn install_mock_db_web_uis(&self) {
        let pma_dir = self.runtimes_dir.join("phpmyadmin/5.2.3");
        fs::create_dir_all(&pma_dir).expect("create pma dir");
        fs::write(pma_dir.join("index.php"), "<?php echo 'phpMyAdmin';").expect("write pma index");

        let adminer_dir = self.runtimes_dir.join("adminer/6.3.2");
        fs::create_dir_all(&adminer_dir).expect("create adminer dir");
        fs::write(
            adminer_dir.join("adminer-6.3.2.php"),
            "<?php echo 'Adminer';",
        )
        .expect("write adminer script");
    }

    /// Creates a project directory and registers it in SQLite.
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
            dns_addr: Some(format!("127.0.0.1:{}", self.dns_port)),
        })
        .expect("resolve daemon config")
    }
}

impl Drop for WebUiHarness {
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
        fs::create_dir_all(parent).expect("create parent dir");
    }

    fs::write(path, content).expect("write mock script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

#[test]
fn daemon_ipc_mounts_pma_and_adminer_alongside_projects_and_cleans_up() {
    let harness = WebUiHarness::new("ipc");
    // Install PHP 8.5.8 (incompatible with 7.4-8.4) and 8.3.32 (compatible) to verify selection.
    harness.install_mock_web_runtimes(&["8.5.8", "8.3.32"]);
    harness.install_mock_mysql("8.4.13.1");
    harness.install_mock_postgres("18.7.0");
    harness.install_mock_db_web_uis();

    let mysql_project = harness.add_project(
        "macos-aarch64",
        "shop",
        "8.5.8",
        Some("mysql"),
        Some("8.4.13.1"),
    );
    let pg_project = harness.add_project(
        "macos-aarch64",
        "analytics",
        "8.3.32",
        Some("postgresql"),
        Some("18.7.0"),
    );

    let config = harness.daemon_config();
    let server = DaemonServer::bind_with_config(config.clone()).expect("bind daemon");
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&shutdown_flag);
    let server_thread = thread::spawn(move || server.run(flag_clone));

    let client = IpcClient::new(harness.socket_path.clone());

    // Start both projects so MySQL 8.4.13.1 and PostgreSQL 18.7.0 are actively running.
    client
        .start_project(mysql_project)
        .expect("start mysql project");
    client.start_project(pg_project).expect("start pg project");

    let registry = ProjectRegistry::open_with_target(&harness.db_path, "macos-aarch64")
        .expect("reopen registry");
    let mysql_port = registry
        .get_or_allocate_db_port("mysql", "8.4.13.1")
        .expect("mysql port");
    let pg_port = registry
        .get_or_allocate_db_port("postgresql", "18.7.0")
        .expect("pg port");

    // 1. Start phpMyAdmin for the MySQL project.
    let pma_status = client
        .start_db_web_ui(DbWebUiTool::PhpMyAdmin, Some(mysql_project))
        .expect("start phpmyadmin");

    assert_eq!(pma_status.tool, DbWebUiTool::PhpMyAdmin);
    assert_eq!(pma_status.domain, "pma.test");
    assert_eq!(pma_status.php_version, "8.3.32");
    assert_eq!(pma_status.tool_version, "5.2.3");
    assert_eq!(
        pma_status.url,
        format!("http://pma.test:{}/?server=1&db=shop", harness.http_port)
    );

    // Verify generated phpMyAdmin config.inc.php contains MySQL 8.4.13.1 and excludes PostgreSQL.
    let pma_config_path = phpmyadmin_config_path(&harness.runtimes_dir.join("phpmyadmin/5.2.3"));
    let pma_config = fs::read_to_string(&pma_config_path).expect("read config.inc.php");
    assert!(pma_config.contains("$cfg['Servers'][$i]['verbose'] = 'MySQL 8.4.13.1';"));
    assert!(pma_config.contains(&format!("$cfg['Servers'][$i]['port'] = '{mysql_port}';")));
    assert!(pma_config.contains("$cfg['Servers'][$i]['auth_type'] = 'config';"));
    assert!(pma_config.contains("$cfg['Servers'][$i]['AllowNoPassword'] = true;"));
    assert!(!pma_config.contains("PostgreSQL"));

    // 2. Requesting phpMyAdmin for a PostgreSQL project must return a clear error.
    let pma_pg_err = client
        .start_db_web_ui(DbWebUiTool::PhpMyAdmin, Some(pg_project))
        .expect_err("pma should reject postgres");
    assert!(
        pma_pg_err
            .to_string()
            .contains("phpMyAdmin does not support PostgreSQL"),
        "unexpected error: {pma_pg_err}"
    );

    // 3. Start Adminer for the PostgreSQL project, then for the MySQL project.
    let adminer_pg = client
        .start_db_web_ui(DbWebUiTool::Adminer, Some(pg_project))
        .expect("start adminer for pg");
    assert_eq!(adminer_pg.tool, DbWebUiTool::Adminer);
    assert_eq!(adminer_pg.domain, "adminer.test");
    assert_eq!(adminer_pg.php_version, "8.3.32");
    assert_eq!(adminer_pg.tool_version, "6.3.2");
    assert_eq!(
        adminer_pg.url,
        format!(
            "http://adminer.test:{}/?pgsql=127.0.0.1%3A{pg_port}&username=postgres&db=analytics",
            harness.http_port
        )
    );

    let adminer_mysql = client
        .start_db_web_ui(DbWebUiTool::Adminer, Some(mysql_project))
        .expect("start adminer for mysql");
    assert_eq!(
        adminer_mysql.url,
        format!(
            "http://adminer.test:{}/?server=127.0.0.1%3A{mysql_port}&username=root&db=shop",
            harness.http_port
        )
    );

    // Verify generated Adminer index.php wrapper contains both MySQL and PostgreSQL instances.
    let adminer_entry = adminer_entrypoint_path(&harness.runtimes_dir.join("adminer/6.3.2"));
    let adminer_php = fs::read_to_string(&adminer_entry).expect("read adminer index.php");
    assert!(adminer_php.contains(&format!("'server' => '127.0.0.1:{mysql_port}'")));
    assert!(adminer_php.contains(&format!("'server' => '127.0.0.1:{pg_port}'")));
    assert!(adminer_php.contains("require __DIR__ . '/adminer-6.3.2.php';"));

    // Verify Apache httpd.conf and Caddy JSON both mount pma.test and adminer.test alongside projects.
    let httpd_conf =
        fs::read_to_string(config.config_dir().join("httpd.conf")).expect("read httpd.conf");
    assert!(httpd_conf.contains("ServerName shop.test"));
    assert!(httpd_conf.contains("ServerName analytics.test"));
    assert!(httpd_conf.contains("ServerName pma.test"));
    assert!(httpd_conf.contains("ServerName adminer.test"));

    let caddy_json_text =
        fs::read_to_string(config.config_dir().join("caddy.json")).expect("read caddy.json");
    let caddy_json: Value = serde_json::from_str(&caddy_json_text).expect("parse caddy.json");
    let caddy_serialized = caddy_json.to_string();
    assert!(caddy_serialized.contains("\"shop.test\""));
    assert!(caddy_serialized.contains("\"analytics.test\""));
    assert!(caddy_serialized.contains("\"pma.test\""));
    assert!(caddy_serialized.contains("\"adminer.test\""));

    // Clean shutdown terminates all supervised children cleanly.
    client.shutdown().expect("shutdown daemon");
    server_thread
        .join()
        .expect("join server")
        .expect("server exited cleanly");
    assert!(!harness.socket_path.exists());
}

#[test]
fn supervisor_requires_compatible_php_version_within_7_4_to_8_4() {
    let harness = WebUiHarness::new("no-compat-php");
    // Only PHP 8.5.8 installed (outside 7.4-8.4).
    harness.install_mock_web_runtimes(&["8.5.8"]);
    harness.install_mock_db_web_uis();

    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());
    let err = supervisor
        .start_db_web_ui(DbWebUiTool::PhpMyAdmin, None)
        .expect_err("should fail without compatible PHP 7.4-8.4");

    assert!(
        err.to_string().contains("compatible PHP 7.4-8.4"),
        "unexpected error: {err}"
    );
    assert!(!supervisor.is_db_web_ui_active(DbWebUiTool::PhpMyAdmin));
    assert!(supervisor.caddy_pid().is_none());
    assert!(supervisor.httpd_pid().is_none());
}

/// Mock `php-fpm` script that binds the Unix domain socket specified in its `-y` config.
const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env python3
import os, re, signal, socket, sys, time

conf_path = None
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg == "-y" and i + 1 < len(args):
        conf_path = args[i + 1]

if not conf_path:
    sys.exit(2)

text = open(conf_path, "r", encoding="utf-8").read()
sock_match = re.search(r"^listen\s*=\s*(.+)$", text, re.M)
pid_match = re.search(r"^pid\s*=\s*(.+)$", text, re.M)
sock_path = sock_match.group(1).strip()
pid_path = pid_match.group(1).strip() if pid_match else None

if os.path.exists(sock_path):
    os.unlink(sock_path)

srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(5)

if pid_path:
    with open(pid_path, "w", encoding="utf-8") as f:
        f.write(str(os.getpid()))

running = True
def handle_stop(signum, frame):
    global running
    running = False

signal.signal(signal.SIGTERM, handle_stop)
signal.signal(signal.SIGINT, handle_stop)

while running:
    time.sleep(0.05)

srv.close()
if os.path.exists(sock_path):
    os.unlink(sock_path)
"#;

/// Mock Apache `httpd` script that binds the TCP `Listen` port from `-f <httpd.conf>`.
const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env python3
import os, re, signal, socket, sys, time

conf_path = None
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg == "-f" and i + 1 < len(args):
        conf_path = args[i + 1]

text = open(conf_path, "r", encoding="utf-8").read()
listen_match = re.search(r"^Listen\s+127\.0\.0\.1:(\d+)$", text, re.M)
port = int(listen_match.group(1))

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", port))
srv.listen(5)

running = True
def handle_stop(signum, frame):
    global running
    running = False

signal.signal(signal.SIGTERM, handle_stop)
signal.signal(signal.SIGINT, handle_stop)

while running:
    time.sleep(0.05)

srv.close()
"#;

/// Mock Caddy script that serves `/config/` and `/load` on the admin port in `--config`.
const MOCK_CADDY_SCRIPT: &str = r#"#!/usr/bin/env python3
import http.server, json, signal, socketserver, sys, threading

conf_path = None
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg == "--config" and i + 1 < len(args):
        conf_path = args[i + 1]

cfg = json.load(open(conf_path, "r", encoding="utf-8"))
admin_addr = cfg["admin"]["listen"]
host, port_s = admin_addr.rsplit(":", 1)
port = int(port_s)

state = {"config": cfg}

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass
    def do_GET(self):
        body = json.dumps(state["config"]).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        if self.path == "/load":
            state["config"] = json.loads(raw.decode("utf-8"))
            self.send_response(200)
            self.end_headers()
        else:
            self.send_response(404)
            self.end_headers()

class ReusableTCPServer(socketserver.TCPServer):
    allow_reuse_address = True

httpd = ReusableTCPServer((host, port), Handler)

def handle_stop(signum, frame):
    threading.Thread(target=httpd.shutdown, daemon=True).start()

signal.signal(signal.SIGTERM, handle_stop)
signal.signal(signal.SIGINT, handle_stop)

httpd.serve_forever()
httpd.server_close()
"#;

/// Mock `mysqld` script that handles `--initialize-insecure` and binds TCP + Unix socket.
const MOCK_MYSQLD_SCRIPT: &str = r#"#!/usr/bin/env python3
import os, signal, socket, sys, time

datadir = None
sock_path = None
port = None
init_mode = False

for arg in sys.argv[1:]:
    if arg == "--initialize-insecure":
        init_mode = True
    elif arg.startswith("--datadir="):
        datadir = arg.split("=", 1)[1]
    elif arg.startswith("--socket="):
        sock_path = arg.split("=", 1)[1]
    elif arg.startswith("--port="):
        port = int(arg.split("=", 1)[1])

if init_mode:
    os.makedirs(os.path.join(datadir, "mysql"), exist_ok=True)
    with open(os.path.join(datadir, "mysql", "initialized"), "w", encoding="utf-8") as f:
        f.write("ok\n")
    sys.exit(0)

if os.path.exists(sock_path):
    os.unlink(sock_path)

unix_srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
unix_srv.bind(sock_path)
unix_srv.listen(5)

tcp_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
tcp_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
tcp_srv.bind(("127.0.0.1", port))
tcp_srv.listen(5)

running = True
def handle_stop(signum, frame):
    global running
    running = False

signal.signal(signal.SIGTERM, handle_stop)
signal.signal(signal.SIGINT, handle_stop)

while running:
    time.sleep(0.05)

unix_srv.close()
tcp_srv.close()
if os.path.exists(sock_path):
    os.unlink(sock_path)
"#;

/// Mock `mysql` client script that succeeds on `-e` statements.
const MOCK_MYSQL_CLIENT_SCRIPT: &str = r#"#!/usr/bin/env python3
import sys
sys.exit(0)
"#;

/// Mock `initdb` script that initializes `PG_VERSION` inside `-D <pgdata>`.
const MOCK_INITDB_SCRIPT: &str = r#"#!/usr/bin/env python3
import os, sys

pgdata = None
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg == "-D" and i + 1 < len(args):
        pgdata = args[i + 1]

os.makedirs(pgdata, exist_ok=True)
with open(os.path.join(pgdata, "PG_VERSION"), "w", encoding="utf-8") as f:
    f.write("18\n")
"#;

/// Mock `postgres` script that binds TCP and `.s.PGSQL.<port>` Unix socket.
const MOCK_POSTGRES_SCRIPT: &str = r#"#!/usr/bin/env python3
import os, signal, socket, sys, time

sock_dir = None
port = None
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg == "-k" and i + 1 < len(args):
        sock_dir = args[i + 1]
    elif arg == "-p" and i + 1 < len(args):
        port = int(args[i + 1])

os.makedirs(sock_dir, exist_ok=True)
sock_path = os.path.join(sock_dir, f".s.PGSQL.{port}")
if os.path.exists(sock_path):
    os.unlink(sock_path)

unix_srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
unix_srv.bind(sock_path)
unix_srv.listen(5)

tcp_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
tcp_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
tcp_srv.bind(("127.0.0.1", port))
tcp_srv.listen(5)

running = True
def handle_stop(signum, frame):
    global running
    running = False

signal.signal(signal.SIGTERM, handle_stop)
signal.signal(signal.SIGINT, handle_stop)

while running:
    time.sleep(0.05)

unix_srv.close()
tcp_srv.close()
if os.path.exists(sock_path):
    os.unlink(sock_path)
"#;

/// Mock `psql` client script that succeeds on `-c` queries.
const MOCK_PSQL_SCRIPT: &str = r#"#!/usr/bin/env python3
import sys
sys.exit(0)
"#;
