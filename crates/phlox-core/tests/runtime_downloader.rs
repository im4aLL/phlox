//! Integration tests for on-demand runtime downloading, SHA-256 verification, and atomic extraction.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use flate2::write::GzEncoder;
use flate2::Compression;
use phlox_core::{
    ArchiveFormat, ChecksumPolicy, DownloadArtifact, DownloadPhase, DownloadProgress,
    RuntimeCatalog, RuntimeDownloadPlan, RuntimeError, RuntimeKind, RuntimeManager,
};
use sha2::{Digest, Sha256};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// HTTP route response definition served by [`TestHttpServer`].
#[derive(Clone)]
enum RouteResponse {
    /// Returns HTTP `200 OK` with `body` and an exact `Content-Length` header.
    Ok(Vec<u8>),
    /// Returns HTTP `302 Found` redirecting to `location`.
    Redirect(String),
}

/// Minimal local HTTP/1.1 test server running on an ephemeral loopback port.
struct TestHttpServer {
    base_url: String,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestHttpServer {
    /// Starts a local HTTP server serving `routes` keyed by request path (e.g. `"/php-cli.tar.gz"`).
    fn start(routes: HashMap<String, RouteResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
        let addr = listener.local_addr().expect("read local addr");
        listener
            .set_nonblocking(true)
            .expect("set listener non-blocking");

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);
        let routes = Arc::new(routes);

        let handle = thread::spawn(move || {
            while !shutdown_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        handle_http_connection(&mut stream, &routes);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            shutdown,
            handle: Some(handle),
        }
    }

    /// Returns the full HTTP URL for `path` (which should start with `'/'`).
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Handles a single HTTP/1.1 GET request on `stream`.
fn handle_http_connection(
    stream: &mut std::net::TcpStream,
    routes: &HashMap<String, RouteResponse>,
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone tcp stream"));
    let mut request_line = String::new();

    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }

    // Drain request headers until blank line.
    let mut header_line = String::new();
    while reader.read_line(&mut header_line).unwrap_or(0) > 0 {
        if header_line == "\r\n" || header_line == "\n" {
            break;
        }
        header_line.clear();
    }

    let path = request_line.split_whitespace().nth(1).unwrap_or("/");

    match routes.get(path) {
        Some(RouteResponse::Ok(body)) => {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
        Some(RouteResponse::Redirect(location)) => {
            let header = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.flush();
        }
        None => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
            );
            let _ = stream.flush();
        }
    }
}

/// Creates a unique temporary runtimes root directory for an integration test.
fn create_temp_root(label: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "phlox-runtime-int-{}-{}-{label}",
        std::process::id(),
        id
    ));

    fs::create_dir_all(&root).expect("create temp root");
    root
}

/// Computes the lowercase hex SHA-256 digest of `data`.
fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);

    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }

    out
}

/// Builds an in-memory `.tar.gz` archive containing `(path, content, mode)` file entries.
fn build_tar_gz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let tar_bytes = build_tar(entries);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&tar_bytes).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

/// Builds an in-memory `.tar.xz` archive containing `(path, content, mode)` file entries.
fn build_tar_xz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let tar_bytes = build_tar(entries);
    let mut xz_bytes = Vec::new();
    lzma_rs::xz_compress(&mut Cursor::new(&tar_bytes), &mut xz_bytes).expect("xz compress");
    xz_bytes
}

/// Builds an in-memory `.zip` archive containing `(path, content, mode)` file entries.
fn build_zip(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);

    for (path, content, mode) in entries {
        let options = zip::write::SimpleFileOptions::default().unix_permissions(*mode);
        writer.start_file(*path, options).expect("start zip file");
        writer.write_all(content).expect("write zip file");
    }

    writer.finish().expect("finish zip").into_inner()
}

/// Builds an uncompressed tar buffer from `(path, content, mode)` entries.
fn build_tar(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());

    for (path, content, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(*mode);
        header.set_cksum();

        builder
            .append_data(&mut header, path, *content)
            .expect("append tar entry");
    }

    builder.into_inner().expect("finish tar")
}

/// Returns `true` if any `.staging-*` temporary directory exists beneath `dir`.
fn has_leftover_staging_dirs(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };

    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".staging-"))
    })
}

#[test]
fn downloads_verifies_and_extracts_php_caddy_and_httpd_from_catalog() {
    let php_cli_archive = build_tar_gz(&[("./php", b"#!/bin/sh\necho PHP-8.4.23-cli\n", 0o755)]);
    let php_fpm_archive =
        build_tar_gz(&[("./php-fpm", b"#!/bin/sh\necho PHP-8.4.23-fpm\n", 0o755)]);
    let caddy_archive = build_tar_gz(&[
        ("caddy", b"#!/bin/sh\necho caddy-2.11.9\n", 0o755),
        ("LICENSE", b"Apache-2.0", 0o644),
    ]);
    let httpd_archive = build_tar_gz(&[
        ("bin/httpd", b"#!/bin/sh\necho httpd-2.4.43\n", 0o755),
        ("modules/mod_proxy_fcgi.so", b"fake-so", 0o644),
    ]);

    let mut routes = HashMap::new();
    // Simulate static-php-cli's 302 redirect behavior for PHP CLI.
    routes.insert(
        "/php-cli-redirect.tar.gz".to_string(),
        RouteResponse::Redirect("/down/php-cli.tar.gz".to_string()),
    );
    routes.insert(
        "/down/php-cli.tar.gz".to_string(),
        RouteResponse::Ok(php_cli_archive.clone()),
    );
    routes.insert(
        "/php-fpm.tar.gz".to_string(),
        RouteResponse::Ok(php_fpm_archive.clone()),
    );
    routes.insert(
        "/caddy.tar.gz".to_string(),
        RouteResponse::Ok(caddy_archive.clone()),
    );
    routes.insert(
        "/httpd.tar.gz".to_string(),
        RouteResponse::Ok(httpd_archive.clone()),
    );

    let server = TestHttpServer::start(routes);

    let catalog_json = serde_json::json!({
        "schema_version": 1,
        "targets": ["macos-aarch64"],
        "runtimes": {
            "php": {
                "archive_format": "tar.gz",
                "strip_components": 0,
                "versions": {
                    "8.4.23": {
                        "cli": {
                            "macos-aarch64": {
                                "url": server.url("/php-cli-redirect.tar.gz"),
                                "sha256": sha256_hex(&php_cli_archive),
                                "binary": "php"
                            }
                        },
                        "fpm": {
                            "macos-aarch64": {
                                "url": server.url("/php-fpm.tar.gz"),
                                "sha256": sha256_hex(&php_fpm_archive),
                                "binary": "php-fpm"
                            }
                        }
                    }
                }
            },
            "caddy": {
                "archive_format": "tar.gz",
                "strip_components": 0,
                "versions": {
                    "2.11.9": {
                        "targets": {
                            "macos-aarch64": {
                                "url": server.url("/caddy.tar.gz"),
                                "sha256": sha256_hex(&caddy_archive),
                                "binary": "caddy"
                            }
                        }
                    }
                }
            },
            "httpd": {
                "archive_format": "tar.gz",
                "strip_components": 0,
                "versions": {
                    "2.4.43": {
                        "targets": {
                            "macos-aarch64": {
                                "url": server.url("/httpd.tar.gz"),
                                "sha256": sha256_hex(&httpd_archive),
                                "binary": "bin/httpd"
                            }
                        }
                    }
                }
            }
        }
    })
    .to_string();

    let catalog = RuntimeCatalog::from_json(&catalog_json).expect("parse test catalog");
    let runtimes_root = create_temp_root("all-three");
    let manager = RuntimeManager::new(runtimes_root.clone(), catalog);

    // 1. Install PHP (CLI + FPM) and verify progress sequence.
    assert!(!manager.is_installed(RuntimeKind::Php, "8.4.23", "macos-aarch64"));

    let mut php_events: Vec<DownloadProgress> = Vec::new();
    let installed_php = manager
        .install(RuntimeKind::Php, "8.4.23", "macos-aarch64", |ev| {
            php_events.push(ev);
        })
        .expect("install php");

    assert_eq!(installed_php.install_dir, runtimes_root.join("php/8.4.23"));
    assert!(installed_php.binaries["php"].is_file());
    assert!(installed_php.binaries["php-fpm"].is_file());
    assert!(manager.is_installed(RuntimeKind::Php, "8.4.23", "macos-aarch64"));
    assert!(!has_leftover_staging_dirs(&runtimes_root.join("php")));

    let phases: Vec<DownloadPhase> = php_events.iter().map(|ev| ev.phase).collect();
    assert!(phases.contains(&DownloadPhase::Downloading));
    assert!(phases.contains(&DownloadPhase::Verifying));
    assert!(phases.contains(&DownloadPhase::Extracting));
    assert_eq!(phases.last(), Some(&DownloadPhase::Ready));
    assert!(php_events.iter().any(|ev| {
        ev.artifact_label == "php-cli"
            && ev.phase == DownloadPhase::Downloading
            && ev.bytes_downloaded == php_cli_archive.len() as u64
            && ev.total_bytes == Some(php_cli_archive.len() as u64)
    }));

    // Verify extracted binary actually executes on Unix.
    #[cfg(unix)]
    {
        let output = std::process::Command::new(&installed_php.binaries["php"])
            .output()
            .expect("execute extracted php script");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "PHP-8.4.23-cli");
    }

    // Re-installing an already-installed runtime short-circuits directly to Ready.
    let mut cached_events = Vec::new();
    manager
        .install(RuntimeKind::Php, "8.4.23", "macos-aarch64", |ev| {
            cached_events.push(ev);
        })
        .expect("cached php install");
    assert_eq!(cached_events.len(), 1);
    assert_eq!(cached_events[0].phase, DownloadPhase::Ready);

    // 2. Install Caddy.
    let installed_caddy = manager
        .install(RuntimeKind::Caddy, "2.11.9", "macos-aarch64", |_| {})
        .expect("install caddy");
    assert_eq!(
        installed_caddy.install_dir,
        runtimes_root.join("caddy/2.11.9")
    );
    assert!(installed_caddy.binaries["caddy"].is_file());
    assert!(installed_caddy.install_dir.join("LICENSE").is_file());

    // 3. Install Apache httpd.
    let installed_httpd = manager
        .install(RuntimeKind::Httpd, "2.4.43", "macos-aarch64", |_| {})
        .expect("install httpd");
    assert_eq!(
        installed_httpd.install_dir,
        runtimes_root.join("httpd/2.4.43")
    );
    assert!(installed_httpd.binaries["bin/httpd"].is_file());
    assert!(installed_httpd
        .install_dir
        .join("modules/mod_proxy_fcgi.so")
        .is_file());

    let _ = fs::remove_dir_all(&runtimes_root);
}

#[test]
fn rejects_bad_checksum_and_cleans_up_staging_atomically() {
    let archive = build_tar_gz(&[("caddy", b"corrupted-caddy-bytes", 0o755)]);
    let wrong_sha256 = "0".repeat(64);

    let mut routes = HashMap::new();
    routes.insert("/caddy.tar.gz".to_string(), RouteResponse::Ok(archive));

    let server = TestHttpServer::start(routes);
    let runtimes_root = create_temp_root("bad-checksum");
    let catalog = RuntimeCatalog::embedded().expect("embedded catalog");
    let manager = RuntimeManager::new(runtimes_root.clone(), catalog);

    let plan = RuntimeDownloadPlan {
        runtime: RuntimeKind::Caddy,
        version: "2.11.9".to_string(),
        target: "macos-aarch64".to_string(),
        artifacts: vec![DownloadArtifact {
            label: "caddy".to_string(),
            url: server.url("/caddy.tar.gz"),
            sha256: Some(wrong_sha256.clone()),
            sha256_url: None,
            archive_format: ArchiveFormat::TarGz,
            strip_components: 0,
            expected_binaries: vec!["caddy".to_string()],
        }],
    };

    let mut events = Vec::new();
    let result = manager.install_plan(&plan, &mut |ev| events.push(ev));

    match result {
        Err(RuntimeError::ChecksumMismatch {
            artifact, expected, ..
        }) => {
            assert_eq!(artifact, "caddy");
            assert_eq!(expected, wrong_sha256);
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }

    // Final install directory must NOT exist and no staging dir may be left behind.
    assert!(!runtimes_root.join("caddy/2.11.9").exists());
    assert!(!has_leftover_staging_dirs(&runtimes_root.join("caddy")));
    assert_eq!(
        events.last().map(|ev| ev.phase),
        Some(DownloadPhase::Failed)
    );

    let _ = fs::remove_dir_all(&runtimes_root);
}

#[test]
fn verifies_upstream_sha256_url_and_supports_tar_xz_and_zip_archives() {
    let tar_xz_archive = build_tar_xz(&[("caddy-2.11.9/caddy", b"caddy-xz", 0o755)]);
    let tar_xz_sha = sha256_hex(&tar_xz_archive);
    let sidecar_text = format!("{tar_xz_sha}  caddy-2.11.9.tar.xz\n");

    let zip_archive = build_zip(&[("httpd-2.4.43/bin/httpd", b"httpd-zip", 0o755)]);
    let zip_sha = sha256_hex(&zip_archive);

    let mut routes = HashMap::new();
    routes.insert(
        "/caddy-2.11.9.tar.xz".to_string(),
        RouteResponse::Ok(tar_xz_archive),
    );
    routes.insert(
        "/caddy-2.11.9.tar.xz.sha256".to_string(),
        RouteResponse::Ok(sidecar_text.into_bytes()),
    );
    routes.insert(
        "/httpd-2.4.43.zip".to_string(),
        RouteResponse::Ok(zip_archive),
    );

    let server = TestHttpServer::start(routes);
    let runtimes_root = create_temp_root("formats-and-sidecar");
    let catalog = RuntimeCatalog::embedded().expect("embedded catalog");
    let manager = RuntimeManager::new(runtimes_root.clone(), catalog);

    let xz_plan = RuntimeDownloadPlan {
        runtime: RuntimeKind::Caddy,
        version: "2.11.9-xz".to_string(),
        target: "linux-x86_64".to_string(),
        artifacts: vec![DownloadArtifact {
            label: "caddy".to_string(),
            url: server.url("/caddy-2.11.9.tar.xz"),
            sha256: None,
            sha256_url: Some(server.url("/caddy-2.11.9.tar.xz.sha256")),
            archive_format: ArchiveFormat::TarXz,
            strip_components: 1,
            expected_binaries: vec!["caddy".to_string()],
        }],
    };

    let installed_xz = manager
        .install_plan(&xz_plan, &mut |_| {})
        .expect("install tar.xz with upstream sha256_url");
    assert_eq!(
        fs::read(&installed_xz.binaries["caddy"]).expect("read caddy"),
        b"caddy-xz"
    );

    let zip_plan = RuntimeDownloadPlan {
        runtime: RuntimeKind::Httpd,
        version: "2.4.43-zip".to_string(),
        target: "macos-aarch64".to_string(),
        artifacts: vec![DownloadArtifact {
            label: "httpd".to_string(),
            url: server.url("/httpd-2.4.43.zip"),
            sha256: Some(zip_sha),
            sha256_url: None,
            archive_format: ArchiveFormat::Zip,
            strip_components: 1,
            expected_binaries: vec!["bin/httpd".to_string()],
        }],
    };

    let installed_zip = manager
        .install_plan(&zip_plan, &mut |_| {})
        .expect("install zip archive");
    assert_eq!(
        fs::read(&installed_zip.binaries["bin/httpd"]).expect("read httpd"),
        b"httpd-zip"
    );

    let _ = fs::remove_dir_all(&runtimes_root);
}

#[test]
fn enforces_checksum_policy_for_unpinned_artifacts() {
    let archive = build_tar_gz(&[("caddy", b"unpinned-caddy", 0o755)]);
    let mut routes = HashMap::new();
    routes.insert("/caddy.tar.gz".to_string(), RouteResponse::Ok(archive));

    let server = TestHttpServer::start(routes);
    let runtimes_root = create_temp_root("checksum-policy");
    let catalog = RuntimeCatalog::embedded().expect("embedded catalog");

    let plan = RuntimeDownloadPlan {
        runtime: RuntimeKind::Caddy,
        version: "2.11.9-unpinned".to_string(),
        target: "macos-aarch64".to_string(),
        artifacts: vec![DownloadArtifact {
            label: "caddy".to_string(),
            url: server.url("/caddy.tar.gz"),
            sha256: None,
            sha256_url: None,
            archive_format: ArchiveFormat::TarGz,
            strip_components: 0,
            expected_binaries: vec!["caddy".to_string()],
        }],
    };

    // Strict default rejects unpinned artifacts.
    let strict_manager = RuntimeManager::new(runtimes_root.clone(), catalog.clone());
    assert!(matches!(
        strict_manager.install_plan(&plan, &mut |_| {}),
        Err(RuntimeError::MissingChecksum { .. })
    ));
    assert!(!runtimes_root.join("caddy/2.11.9-unpinned").exists());

    // Explicit VerifyIfPresent allows unpinned artifacts.
    let permissive_manager = RuntimeManager::new(runtimes_root.clone(), catalog)
        .with_checksum_policy(ChecksumPolicy::VerifyIfPresent);
    let installed = permissive_manager
        .install_plan(&plan, &mut |_| {})
        .expect("install unpinned with VerifyIfPresent");
    assert!(installed.binaries["caddy"].is_file());

    let _ = fs::remove_dir_all(&runtimes_root);
}

#[test]
fn downloads_verifies_and_extracts_mysql_and_mariadb_from_catalog() {
    let mysql_archive = build_tar_gz(&[
        ("mysql-8.4.13.1-macos15-arm64/bin/mysqld", b"#!/bin/sh\necho mysqld\n", 0o755),
        ("mysql-8.4.13.1-macos15-arm64/bin/mysql", b"#!/bin/sh\necho mysql\n", 0o755),
    ]);
    let mariadb_archive = build_tar_gz(&[
        ("mariadb-11.8.10-linux-x86_64/bin/mariadbd", b"#!/bin/sh\necho mariadbd\n", 0o755),
        ("mariadb-11.8.10-linux-x86_64/bin/mysqld", b"#!/bin/sh\necho mysqld\n", 0o755),
        ("mariadb-11.8.10-linux-x86_64/bin/mariadb", b"#!/bin/sh\necho mariadb\n", 0o755),
        ("mariadb-11.8.10-linux-x86_64/bin/mysql", b"#!/bin/sh\necho mysql\n", 0o755),
    ]);

    let mysql_sha = sha256_hex(&mysql_archive);
    let mariadb_sha = sha256_hex(&mariadb_archive);

    let mut routes = HashMap::new();
    routes.insert(
        "/mysql-8.4.13.1.tar.gz".to_string(),
        RouteResponse::Ok(mysql_archive),
    );
    routes.insert(
        "/mariadb-11.8.10.tar.gz".to_string(),
        RouteResponse::Ok(mariadb_archive),
    );

    let server = TestHttpServer::start(routes);
    let catalog_json = format!(
        r#"{{
          "schema_version": 1,
          "targets": ["macos-aarch64", "linux-x86_64"],
          "runtimes": {{
            "php": {{ "versions": {{}} }},
            "caddy": {{ "versions": {{}} }},
            "httpd": {{ "versions": {{}} }},
            "mysql": {{
              "strip_components": 1,
              "versions": {{
                "8.4.13.1": {{
                  "targets": {{
                    "macos-aarch64": {{
                      "url": "{mysql_url}",
                      "sha256": "{mysql_sha}",
                      "archive_format": "tar.gz",
                      "binaries": {{ "server": "bin/mysqld", "client": "bin/mysql" }}
                    }}
                  }}
                }}
              }}
            }},
            "mariadb": {{
              "archive_format": "tar.gz",
              "strip_components": 1,
              "versions": {{
                "11.8.10": {{
                  "targets": {{
                    "linux-x86_64": {{
                      "url": "{mariadb_url}",
                      "sha256": "{mariadb_sha}",
                      "binaries": {{
                        "server": "bin/mariadbd",
                        "server_compat": "bin/mysqld",
                        "client": "bin/mariadb",
                        "client_compat": "bin/mysql"
                      }}
                    }}
                  }}
                }}
              }}
            }}
          }}
        }}"#,
        mysql_url = server.url("/mysql-8.4.13.1.tar.gz"),
        mariadb_url = server.url("/mariadb-11.8.10.tar.gz"),
    );

    let catalog = RuntimeCatalog::from_json(&catalog_json).expect("parse db catalog");
    let runtimes_root = create_temp_root("mysql-mariadb");
    let manager = RuntimeManager::new(runtimes_root.clone(), catalog);

    let installed_mysql = manager
        .install(RuntimeKind::Mysql, "8.4.13.1", "macos-aarch64", |_| {})
        .expect("install mysql");
    assert_eq!(
        installed_mysql.install_dir,
        runtimes_root.join("mysql/8.4.13.1")
    );
    assert!(installed_mysql.binaries["bin/mysqld"].is_file());
    assert!(installed_mysql.binaries["bin/mysql"].is_file());
    assert!(manager.is_installed(RuntimeKind::Mysql, "8.4.13.1", "macos-aarch64"));

    let installed_mariadb = manager
        .install(RuntimeKind::Mariadb, "11.8.10", "linux-x86_64", |_| {})
        .expect("install mariadb");
    assert_eq!(
        installed_mariadb.install_dir,
        runtimes_root.join("mariadb/11.8.10")
    );
    assert!(installed_mariadb.binaries["bin/mariadbd"].is_file());
    assert!(installed_mariadb.binaries["bin/mariadb"].is_file());
    assert!(manager.is_installed(RuntimeKind::Mariadb, "11.8.10", "linux-x86_64"));

    let _ = fs::remove_dir_all(&runtimes_root);
}

#[test]
fn downloads_verifies_and_extracts_postgres_from_catalog() {
    let pg_archive = build_tar_gz(&[
        (
            "postgresql-18.7.0-aarch64-apple-darwin/bin/postgres",
            b"#!/bin/sh\necho postgres\n",
            0o755,
        ),
        (
            "postgresql-18.7.0-aarch64-apple-darwin/bin/psql",
            b"#!/bin/sh\necho psql\n",
            0o755,
        ),
        (
            "postgresql-18.7.0-aarch64-apple-darwin/bin/initdb",
            b"#!/bin/sh\necho initdb\n",
            0o755,
        ),
        (
            "postgresql-18.7.0-aarch64-apple-darwin/bin/pg_ctl",
            b"#!/bin/sh\necho pg_ctl\n",
            0o755,
        ),
    ]);

    let pg_sha = sha256_hex(&pg_archive);
    let sha_sidecar = format!("{pg_sha}  postgresql-18.7.0.tar.gz\n");

    let mut routes = HashMap::new();
    routes.insert(
        "/postgresql-18.7.0.tar.gz".to_string(),
        RouteResponse::Ok(pg_archive),
    );
    routes.insert(
        "/postgresql-18.7.0.tar.gz.sha256".to_string(),
        RouteResponse::Ok(sha_sidecar.into_bytes()),
    );

    let server = TestHttpServer::start(routes);
    let catalog_json = format!(
        r#"{{
          "schema_version": 1,
          "targets": ["macos-aarch64"],
          "runtimes": {{
            "php": {{ "versions": {{}} }},
            "caddy": {{ "versions": {{}} }},
            "httpd": {{ "versions": {{}} }},
            "postgresql": {{
              "archive_format": "tar.gz",
              "strip_components": 1,
              "versions": {{
                "18.7.0": {{
                  "targets": {{
                    "macos-aarch64": {{
                      "url": "{pg_url}",
                      "sha256_url": "{pg_sha_url}",
                      "binaries": {{
                        "server": "bin/postgres",
                        "client": "bin/psql",
                        "initdb": "bin/initdb",
                        "pg_ctl": "bin/pg_ctl"
                      }}
                    }}
                  }}
                }}
              }}
            }}
          }}
        }}"#,
        pg_url = server.url("/postgresql-18.7.0.tar.gz"),
        pg_sha_url = server.url("/postgresql-18.7.0.tar.gz.sha256"),
    );

    let catalog = RuntimeCatalog::from_json(&catalog_json).expect("parse postgres catalog");
    let runtimes_root = create_temp_root("postgres");
    let manager = RuntimeManager::new(runtimes_root.clone(), catalog);

    let installed = manager
        .install(RuntimeKind::Postgres, "18.7.0", "macos-aarch64", |_| {})
        .expect("install postgres");

    assert_eq!(installed.install_dir, runtimes_root.join("postgres/18.7.0"));
    assert!(installed.binaries["bin/postgres"].is_file());
    assert!(installed.binaries["bin/psql"].is_file());
    assert!(installed.binaries["bin/initdb"].is_file());
    assert!(installed.binaries["bin/pg_ctl"].is_file());
    assert!(manager.is_installed(RuntimeKind::Postgres, "18.7.0", "macos-aarch64"));

    let _ = fs::remove_dir_all(&runtimes_root);
}

#[test]
fn downloads_verifies_and_extracts_phpmyadmin_and_adminer_from_catalog() {
    let pma_archive = build_tar_gz(&[
        (
            "phpMyAdmin-5.2.3-all-languages/index.php",
            b"<?php echo 'phpMyAdmin 5.2.3';",
            0o644,
        ),
        (
            "phpMyAdmin-5.2.3-all-languages/config.sample.inc.php",
            b"<?php // sample",
            0o644,
        ),
    ]);
    let pma_sha = sha256_hex(&pma_archive);
    let adminer_script = b"<?php // Adminer 6.3.2\necho 'Adminer';\n".to_vec();
    let adminer_sha = sha256_hex(&adminer_script);

    let mut routes = HashMap::new();
    routes.insert(
        "/phpMyAdmin-5.2.3-all-languages.tar.gz".to_string(),
        RouteResponse::Ok(pma_archive),
    );
    routes.insert(
        "/adminer-6.3.2.php".to_string(),
        RouteResponse::Ok(adminer_script.clone()),
    );

    let server = TestHttpServer::start(routes);
    let catalog_json = format!(
        r#"{{
          "schema_version": 1,
          "targets": ["macos-aarch64", "linux-x86_64"],
          "runtimes": {{
            "php": {{ "versions": {{}} }},
            "caddy": {{ "versions": {{}} }},
            "httpd": {{ "versions": {{}} }},
            "phpmyadmin": {{
              "archive_format": "tar.gz",
              "strip_components": 1,
              "platform_independent": true,
              "versions": {{
                "5.2.3": {{
                  "url": "{pma_url}",
                  "sha256": "{pma_sha}",
                  "entrypoint": "index.php"
                }}
              }}
            }},
            "adminer": {{
              "archive_format": "php",
              "platform_independent": true,
              "versions": {{
                "6.3.2": {{
                  "url": "{adminer_url}",
                  "sha256": "{adminer_sha}",
                  "filename": "adminer-6.3.2.php",
                  "entrypoint": "index.php"
                }}
              }}
            }}
          }}
        }}"#,
        pma_url = server.url("/phpMyAdmin-5.2.3-all-languages.tar.gz"),
        pma_sha = pma_sha,
        adminer_url = server.url("/adminer-6.3.2.php"),
        adminer_sha = adminer_sha,
    );

    let catalog = RuntimeCatalog::from_json(&catalog_json).expect("parse db webui catalog");
    let runtimes_root = create_temp_root("db-webui");
    let manager = RuntimeManager::new(runtimes_root.clone(), catalog);

    let installed_pma = manager
        .install(RuntimeKind::PhpMyAdmin, "5.2.3", "macos-aarch64", |_| {})
        .expect("install phpmyadmin");
    assert_eq!(
        installed_pma.install_dir,
        runtimes_root.join("phpmyadmin/5.2.3")
    );
    assert!(installed_pma.binaries["index.php"].is_file());
    assert!(installed_pma.install_dir.join("config.sample.inc.php").is_file());
    assert!(manager.is_installed(RuntimeKind::PhpMyAdmin, "5.2.3", "linux-x86_64"));

    let installed_adminer = manager
        .install(RuntimeKind::Adminer, "6.3.2", "linux-x86_64", |_| {})
        .expect("install adminer");
    assert_eq!(
        installed_adminer.install_dir,
        runtimes_root.join("adminer/6.3.2")
    );
    assert_eq!(
        fs::read(&installed_adminer.binaries["adminer-6.3.2.php"]).expect("read adminer script"),
        adminer_script
    );
    let wrapper_path = installed_adminer.install_dir.join("index.php");
    assert!(wrapper_path.is_file());
    let wrapper_text = fs::read_to_string(&wrapper_path).expect("read adminer wrapper");
    assert!(wrapper_text.contains("require __DIR__ . '/adminer-6.3.2.php';"));
    assert!(manager.is_installed(RuntimeKind::Adminer, "6.3.2", "macos-aarch64"));

    let _ = fs::remove_dir_all(&runtimes_root);
}
