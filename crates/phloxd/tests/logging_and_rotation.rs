//! Integration tests for per-project PHP error log configuration, service diagnostic log routing
//! (`caddy`, `httpd`, `php-fpm`, `mysql`, `postgres`, `phloxd`), and startup log rotation.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    caddy_log_path, clear_log, db_service_log_path, httpd_log_path, phloxd_log_path,
    php_fpm_log_path, project_error_log_path, rotated_backup_path, IpcClient, NewProject,
    ProjectRegistry, DEFAULT_LOG_MAX_BYTES,
};
use phloxd::{DaemonConfig, DaemonConfigOverrides, DaemonServer, ProcessSupervisor};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated temp workspace with mock runtimes that emit diagnostic lines to stdout and stderr.
struct LogTestHarness {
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

impl LogTestHarness {
    /// Creates an isolated workspace under `/tmp` with free ephemeral TCP ports.
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            PathBuf::from("/tmp").join(format!("phx-log-{label}-{}-{id}", std::process::id()));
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

    /// Installs mock Node.js executables for `php-fpm`, `httpd`, `caddy`, `mysql`, and `postgres`.
    fn install_mock_runtimes(&self) {
        let php_dir = self.runtimes_dir.join("php/8.4.23");
        write_executable(&php_dir.join("php-fpm"), MOCK_PHP_FPM_SCRIPT);

        let httpd_dir = self.runtimes_dir.join("httpd/2.4.43");
        write_executable(&httpd_dir.join("bin/httpd"), MOCK_HTTPD_SCRIPT);

        let caddy_dir = self.runtimes_dir.join("caddy/2.11.9");
        write_executable(&caddy_dir.join("caddy"), MOCK_CADDY_SCRIPT);

        let mysql_dir = self.runtimes_dir.join("mysql/8.4.13.1");
        write_executable(&mysql_dir.join("bin/mysqld"), MOCK_MYSQLD_SCRIPT);
        write_executable(&mysql_dir.join("bin/mysql"), MOCK_MYSQL_CLIENT_SCRIPT);

        let pg_dir = self.runtimes_dir.join("postgres/18.7.0");
        write_executable(&pg_dir.join("bin/initdb"), MOCK_PG_INITDB_SCRIPT);
        write_executable(&pg_dir.join("bin/postgres"), MOCK_POSTGRES_SCRIPT);
        write_executable(&pg_dir.join("bin/psql"), MOCK_PSQL_SCRIPT);
    }

    /// Creates a project directory on disk and registers it in SQLite.
    fn add_project(&self, name: &str, db_engine: Option<&str>, db_version: Option<&str>) -> i64 {
        let project_dir = self.root.join("sites").join(name);
        fs::create_dir_all(&project_dir).expect("create project dir");
        fs::write(project_dir.join("index.php"), "<?php echo 'ok';").expect("write index.php");

        let registry = ProjectRegistry::open(&self.db_path).expect("open registry");
        let created = registry
            .add_project(NewProject {
                name: Some(name.to_string()),
                domain: None,
                protocol: None,
                root_path: project_dir,
                public_subfolder: None,
                php_version: "8.4.23".to_string(),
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

impl Drop for LogTestHarness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn phloxd_routes_service_output_to_service_logs_and_binds_per_project_php_error_logs() {
    let harness = LogTestHarness::new("services");
    harness.install_mock_runtimes();

    let mysql_project = harness.add_project("shop", Some("mysql"), Some("8.4.13.1"));
    let pg_project = harness.add_project("analytics", Some("postgresql"), Some("18.7.0"));

    let mut supervisor = ProcessSupervisor::new(harness.daemon_config());
    supervisor
        .start_project(mysql_project)
        .expect("start mysql project");
    supervisor
        .start_project(pg_project)
        .expect("start postgres project");

    // Verify per-project PHP_VALUE error_log + log_errors=On + MySQL socket in generated httpd.conf.
    let httpd_conf =
        fs::read_to_string(harness.data_dir.join("config/httpd.conf")).expect("read httpd.conf");
    let shop_log = project_error_log_path(&harness.data_dir, "shop");
    let analytics_log = project_error_log_path(&harness.data_dir, "analytics");
    let service_httpd_log = httpd_log_path(&harness.data_dir);

    assert!(httpd_conf.contains(&format!("ErrorLog \"{}\"", service_httpd_log.display())));
    assert!(httpd_conf.contains(&format!(
        "log_errors=On\\nerror_log={}\\nmysqli.default_socket=",
        shop_log.display()
    )));
    assert!(httpd_conf.contains(&format!(
        "ProxyFCGISetEnvIf \"true\" PHP_VALUE \"log_errors=On\\nerror_log={}\"",
        analytics_log.display()
    )));

    // Verify every spawned service wrote stdout/stderr diagnostics to its dedicated service log.
    wait_for_log_contains(
        &php_fpm_log_path(&harness.data_dir, "8.4.23"),
        "MOCK_PHP_FPM_READY",
    );
    wait_for_log_contains(&service_httpd_log, "MOCK_HTTPD_READY");
    wait_for_log_contains(&caddy_log_path(&harness.data_dir), "MOCK_CADDY_READY");
    wait_for_log_contains(
        &db_service_log_path(&harness.data_dir, "mysql", "8.4.13.1"),
        "MOCK_MYSQLD_READY",
    );
    wait_for_log_contains(
        &db_service_log_path(&harness.data_dir, "postgres", "18.7.0"),
        "MOCK_POSTGRES_READY",
    );
    wait_for_log_contains(&phloxd_log_path(&harness.data_dir), "started project shop");

    // Verify clear_log truncates active service log cleanly.
    let caddy_log = caddy_log_path(&harness.data_dir);
    clear_log(&caddy_log).expect("clear caddy log");
    assert_eq!(fs::metadata(&caddy_log).expect("caddy log meta").len(), 0);

    supervisor.shutdown_all();
}

#[test]
fn daemon_server_logs_lifecycle_to_phloxd_log_and_rotates_oversized_logs_on_startup() {
    let harness = LogTestHarness::new("daemon");
    let oversized_project_log = project_error_log_path(&harness.data_dir, "noisy-app");
    fs::create_dir_all(oversized_project_log.parent().expect("parent")).expect("create logs dir");

    // Seed a log slightly larger than the 5 MiB default cap so DaemonServer rotates it on startup.
    let payload_len = (DEFAULT_LOG_MAX_BYTES as usize) + 1024;
    fs::write(&oversized_project_log, vec![b'E'; payload_len]).expect("seed oversized log");

    let server = DaemonServer::bind_with_config(harness.daemon_config()).expect("bind daemon");
    let shutdown = Arc::new(AtomicBool::new(false));
    let server_shutdown = Arc::clone(&shutdown);

    let handle = thread::spawn(move || server.run(server_shutdown));

    // Startup rotation should have rotated the oversized project log into `.1` and truncated active.
    assert_eq!(
        fs::metadata(&oversized_project_log)
            .expect("active log meta")
            .len(),
        0
    );
    assert!(rotated_backup_path(&oversized_project_log, 1).exists());

    // Confirm phloxd wrote startup diagnostics to phloxd.log.
    let daemon_log = phloxd_log_path(&harness.data_dir);
    wait_for_log_contains(&daemon_log, "daemon started");

    // Trigger clean shutdown over IPC and verify shutdown diagnostic is written.
    let client = IpcClient::new(harness.socket_path.clone());
    client.shutdown().expect("shutdown daemon");
    handle.join().expect("join server").expect("server exit ok");

    wait_for_log_contains(&daemon_log, "daemon stopped cleanly");
}

/// Polls `path` until it contains `needle` or panics after a short timeout.
fn wait_for_log_contains(path: &Path, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);

    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path) {
            if text.contains(needle) {
                return;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }

    let current = fs::read_to_string(path).unwrap_or_else(|e| format!("<unreadable: {e}>"));
    panic!(
        "timed out waiting for `{needle}` in {}; current contents: {current:?}",
        path.display()
    );
}

/// Reserves an available ephemeral loopback TCP port for isolated testing.
fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

/// Writes an executable mock script to `path` with mode `0o755`.
fn write_executable(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }

    fs::write(path, contents).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

const MOCK_PHP_FPM_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');
const args = process.argv.slice(2);
const confPath = args[args.indexOf('-y') + 1];
const conf = fs.readFileSync(confPath, 'utf8');
const listen = conf.match(/^listen\s*=\s*(.+)$/m)[1].trim();
const pidPath = conf.match(/^pid\s*=\s*(.+)$/m)[1].trim();
try { fs.unlinkSync(listen); } catch (_) {}
const server = net.createServer((s) => s.end());
server.listen(listen, () => {
  fs.writeFileSync(pidPath, String(process.pid));
  console.error('MOCK_PHP_FPM_READY ' + listen);
});
const stop = () => { server.close(() => process.exit(0)); };
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
"#;

const MOCK_HTTPD_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');
const args = process.argv.slice(2);
const confPath = args[args.indexOf('-f') + 1];
const conf = fs.readFileSync(confPath, 'utf8');
const port = Number(conf.match(/^Listen\s+127\.0\.0\.1:(\d+)$/m)[1]);
const pidPath = conf.match(/^PidFile\s+"([^"]+)"$/m)[1];
const server = net.createServer((s) => s.end());
server.listen(port, '127.0.0.1', () => {
  fs.writeFileSync(pidPath, String(process.pid));
  console.error('MOCK_HTTPD_READY ' + port);
});
const stop = () => { server.close(() => process.exit(0)); };
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
"#;

const MOCK_CADDY_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const http = require('http');
const args = process.argv.slice(2);
const confPath = args[args.indexOf('--config') + 1];
const conf = JSON.parse(fs.readFileSync(confPath, 'utf8'));
const [host, portStr] = conf.admin.listen.split(':');
const server = http.createServer((req, res) => {
  req.resume();
  req.on('end', () => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('{}');
  });
});
server.listen(Number(portStr), host, () => {
  console.log('MOCK_CADDY_READY ' + conf.admin.listen);
});
const stop = () => { server.close(() => process.exit(0)); };
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
"#;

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
  fs.writeFileSync(path.join(datadir, 'initialized'), 'ok');
  process.exit(0);
}
const socketPath = getArg('--socket=');
const pidFile = getArg('--pid-file=');
const port = Number(getArg('--port='));
try { fs.unlinkSync(socketPath); } catch (_) {}
const unixServer = net.createServer((s) => s.end());
const tcpServer = net.createServer((s) => s.end());
unixServer.listen(socketPath, () => {
  tcpServer.listen(port, '127.0.0.1', () => {
    fs.writeFileSync(pidFile, String(process.pid));
    console.error('MOCK_MYSQLD_READY ' + port);
  });
});
const stop = () => {
  unixServer.close(() => tcpServer.close(() => process.exit(0)));
};
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
"#;

const MOCK_MYSQL_CLIENT_SCRIPT: &str = r#"#!/usr/bin/env node
process.exit(0);
"#;

const MOCK_PG_INITDB_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const path = require('path');
const args = process.argv.slice(2);
const dataDir = args[args.indexOf('-D') + 1];
fs.writeFileSync(path.join(dataDir, 'PG_VERSION'), '18\n');
process.exit(0);
"#;

const MOCK_POSTGRES_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require('fs');
const net = require('net');
const path = require('path');
const args = process.argv.slice(2);
const dataDir = args[args.indexOf('-D') + 1];
const port = Number(args[args.indexOf('-p') + 1]);
const socketDir = args[args.indexOf('-k') + 1];
const socketPath = path.join(socketDir, `.s.PGSQL.${port}`);
try { fs.unlinkSync(socketPath); } catch (_) {}
const unixServer = net.createServer((s) => s.end());
const tcpServer = net.createServer((s) => s.end());
unixServer.listen(socketPath, () => {
  tcpServer.listen(port, '127.0.0.1', () => {
    fs.writeFileSync(path.join(dataDir, 'postmaster.pid'), String(process.pid));
    console.error('MOCK_POSTGRES_READY ' + port);
  });
});
const stop = () => {
  unixServer.close(() => tcpServer.close(() => process.exit(0)));
};
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
"#;

const MOCK_PSQL_SCRIPT: &str = r#"#!/usr/bin/env node
process.exit(0);
"#;
