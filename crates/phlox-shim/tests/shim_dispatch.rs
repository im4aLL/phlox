//! End-to-end integration tests executing the compiled `phlox-shim` binary via installed symlinks.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use phlox_core::{
    bin_dir_from_phlox_dir, composer_version_phar_path, db_socket_path, ensure_php_ini,
    install_shims_for_phlox_dir, run_dir_from_phlox_dir, runtime_install_dir, NewProject,
    ProjectRegistry,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Creates a unique isolated temporary directory for an end-to-end shim test.
fn make_temp_dir(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("phlox-shim-e2e-{name}-{}-{id}", std::process::id()));

    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Writes an executable shell script at `path`.
fn write_script(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create script parent dir");
    }

    fs::write(path, body).expect("write script");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut perms = fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("chmod 755");
    }
}

#[test]
fn end_to_end_shims_resolve_projects_propagate_exit_codes_and_fall_back_safely() {
    let shim_bin = PathBuf::from(env!("CARGO_BIN_EXE_phlox-shim"));
    let temp = make_temp_dir("e2e");
    let phlox_home = temp.join("phlox-home");
    let db_path = phlox_home.join("phlox.db");
    let runtimes_dir = phlox_home.join("runtimes");
    let phlox_bin = bin_dir_from_phlox_dir(&phlox_home);
    let host_bin = temp.join("host-bin");

    // Install php, composer, mysql, psql symlinks into tempdir `<phlox_home>/bin`.
    let installed = install_shims_for_phlox_dir(&shim_bin, &phlox_home).expect("install shims");
    assert_eq!(installed.len(), phlox_core::ShimTool::ALL.len());

    // Populate SQLite project registry and immediately close it (no daemon/GUI running).
    let registry = ProjectRegistry::open(&db_path).expect("open registry");
    let php_versions = registry.available_php_versions().to_vec();
    let php_ver_mysql = php_versions[0].clone();
    let php_ver_pg = php_versions
        .get(1)
        .cloned()
        .unwrap_or_else(|| php_ver_mysql.clone());
    let mysql_ver = registry.available_mysql_versions()[0].clone();
    let pg_ver = registry.available_postgres_versions()[0].clone();

    let mysql_proj_root = temp.join("sites").join("laravel-app");
    let mysql_nested_dir = mysql_proj_root.join("app").join("Http");
    let mysql_symlink = temp.join("laravel-link");
    let pg_proj_root = temp.join("sites").join("pg-app");
    let outside_dir = temp.join("outside");

    fs::create_dir_all(&mysql_nested_dir).expect("create mysql project");
    fs::create_dir_all(&pg_proj_root).expect("create pg project");
    fs::create_dir_all(&outside_dir).expect("create outside dir");

    #[cfg(unix)]
    std::os::unix::fs::symlink(&mysql_proj_root, &mysql_symlink).expect("symlink project");

    registry
        .add_project(NewProject {
            name: Some("Laravel App".to_string()),
            domain: None,
            protocol: None,
            root_path: mysql_proj_root.clone(),
            public_subfolder: None,
            php_version: php_ver_mysql.clone(),
            composer_version: Some("2.2.34".to_string()),
            web_server: None,
            db_engine: Some("mysql".to_string()),
            db_version: Some(mysql_ver.clone()),
            db_name: Some("laravel_app".to_string()),
            group_id: None,
        })
        .expect("add mysql project");

    registry
        .add_project(NewProject {
            name: Some("PG App".to_string()),
            domain: None,
            protocol: None,
            root_path: pg_proj_root.clone(),
            public_subfolder: None,
            php_version: php_ver_pg.clone(),
            composer_version: None,
            web_server: None,
            db_engine: Some("postgresql".to_string()),
            db_version: Some(pg_ver.clone()),
            db_name: Some("pg_app".to_string()),
            group_id: None,
        })
        .expect("add pg project");

    let mysql_port = registry
        .get_or_allocate_db_port("mysql", &mysql_ver)
        .expect("allocate mysql port");
    let pg_port = registry
        .get_or_allocate_db_port("postgresql", &pg_ver)
        .expect("allocate pg port");

    drop(registry);

    // Provision shared php.ini and mock Phlox runtime binaries.
    let php_ini = ensure_php_ini(&phlox_home, &php_ver_mysql).expect("provision php.ini");
    let mock_php_mysql = runtime_install_dir(&runtimes_dir, "php", &php_ver_mysql)
        .join("bin")
        .join("php");
    let mock_mysql = runtime_install_dir(&runtimes_dir, "mysql", &mysql_ver)
        .join("bin")
        .join("mysql");
    let mock_psql = runtime_install_dir(&runtimes_dir, "postgres", &pg_ver)
        .join("bin")
        .join("psql");

    write_script(
        &mock_php_mysql,
        "#!/bin/sh\necho \"PHLOX_PHP:$*\"\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"--exit-42\" ]; then exit 42; fi\ndone\n",
    );
    write_script(&mock_mysql, "#!/bin/sh\necho \"PHLOX_MYSQL:$*\"\n");
    write_script(
        &mock_psql,
        "#!/bin/sh\necho \"PHLOX_PSQL:host=$PGHOST port=$PGPORT user=$PGUSER db=$PGDATABASE args=$*\"\n",
    );

    // Provision mock host binaries.
    write_script(&host_bin.join("php"), "#!/bin/sh\necho \"HOST_PHP:$*\"\n");
    write_script(
        &host_bin.join("composer"),
        "#!/bin/sh\necho \"HOST_COMPOSER:$*\"\n",
    );
    write_script(
        &host_bin.join("mysql"),
        "#!/bin/sh\necho \"HOST_MYSQL:$*\"\n",
    );
    write_script(&host_bin.join("psql"), "#!/bin/sh\necho \"HOST_PSQL:$*\"\n");

    let combined_path = std::env::join_paths([&phlox_bin, &host_bin]).expect("join PATH");

    // 1. `php` via installed symlink inside nested folder (`app/Http`) resolves project PHP, php.ini, and MySQL sockets.
    let php_out = Command::new(phlox_bin.join("php"))
        .arg("-v")
        .current_dir(&mysql_nested_dir)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run php shim");

    assert!(php_out.status.success());
    let php_stdout = String::from_utf8_lossy(&php_out.stdout);
    let expected_sock = db_socket_path(&run_dir_from_phlox_dir(&phlox_home), "mysql", &mysql_ver);
    assert!(php_stdout.contains("PHLOX_PHP:"), "stdout: {php_stdout}");
    assert!(
        php_stdout.contains(&format!("-c {}", php_ini.display())),
        "stdout: {php_stdout}"
    );
    assert!(
        php_stdout.contains(&format!(
            "mysqli.default_socket={}",
            expected_sock.display()
        )),
        "stdout: {php_stdout}"
    );
    assert!(
        php_stdout.contains(&format!(
            "pdo_mysql.default_socket={}",
            expected_sock.display()
        )),
        "stdout: {php_stdout}"
    );

    // 2. Exit code propagation + symlinked cwd resolution.
    #[cfg(unix)]
    {
        let exit_out = Command::new(phlox_bin.join("php"))
            .arg("--exit-42")
            .current_dir(&mysql_symlink)
            .env_clear()
            .env("PHLOX_HOME", &phlox_home)
            .env("PATH", &combined_path)
            .output()
            .expect("run php shim with exit code 42");

        assert_eq!(exit_out.status.code(), Some(42));
    }

    // 3. `composer` uses host default for projects with `composer_version: None` (PG App),
    // and uses the project's managed Composer version PHAR via project PHP for Laravel App.
    let composer_host_out = Command::new(phlox_bin.join("composer"))
        .arg("--version")
        .current_dir(&pg_proj_root)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run composer host fallback");

    assert!(composer_host_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&composer_host_out.stdout).trim(),
        "HOST_COMPOSER:--version"
    );

    let phar = composer_version_phar_path(&runtimes_dir, "2.2.34");
    fs::create_dir_all(phar.parent().expect("phar dir")).expect("create composer dir");
    fs::write(&phar, b"mock-phar").expect("write composer.phar");

    let composer_managed_out = Command::new(phlox_bin.join("composer"))
        .arg("--version")
        .current_dir(&mysql_nested_dir)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run managed composer");

    assert!(composer_managed_out.status.success());
    let composer_stdout = String::from_utf8_lossy(&composer_managed_out.stdout);
    assert!(composer_stdout.contains("PHLOX_PHP:"));
    assert!(composer_stdout.contains(&phar.display().to_string()));
    assert!(composer_stdout.contains("--version"));

    // 4. `mysql` inside MySQL project uses bundled client with host/port + `-u root`; inside PG project falls back to host.
    let mysql_out = Command::new(phlox_bin.join("mysql"))
        .arg("--version")
        .current_dir(&mysql_proj_root)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run mysql shim");

    assert!(mysql_out.status.success());
    let mysql_stdout = String::from_utf8_lossy(&mysql_out.stdout);
    assert!(
        mysql_stdout.contains(&format!(
            "PHLOX_MYSQL:--host=127.0.0.1 --port={mysql_port} -u root --version"
        )),
        "stdout: {mysql_stdout}"
    );

    let mysql_pg_fallback = Command::new(phlox_bin.join("mysql"))
        .arg("--version")
        .current_dir(&pg_proj_root)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run mysql fallback in pg project");

    assert!(mysql_pg_fallback.status.success());
    assert_eq!(
        String::from_utf8_lossy(&mysql_pg_fallback.stdout).trim(),
        "HOST_MYSQL:--version"
    );

    // 5. `psql` inside PG project sets PGHOST/PGPORT/PGUSER/PGDATABASE defaults and respects env overrides.
    let psql_out = Command::new(phlox_bin.join("psql"))
        .arg("--version")
        .current_dir(&pg_proj_root)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run psql shim");

    assert!(psql_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&psql_out.stdout).trim(),
        format!("PHLOX_PSQL:host=127.0.0.1 port={pg_port} user=postgres db=pg_app args=--version")
    );

    // 6. Outside any project falls back transparently to host binary even when `<phlox_home>/bin` is first in PATH.
    let outside_php = Command::new(phlox_bin.join("php"))
        .arg("-v")
        .current_dir(&outside_dir)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run php outside project");

    assert!(outside_php.status.success());
    assert_eq!(
        String::from_utf8_lossy(&outside_php.stdout).trim(),
        "HOST_PHP:-v"
    );

    // 7. Missing host binary outside project (with only `<phlox_home>/bin` in PATH) exits with status 127 without recursion.
    let no_host_out = Command::new(phlox_bin.join("php"))
        .arg("-v")
        .current_dir(&outside_dir)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &phlox_bin)
        .output()
        .expect("run php with no host binary");

    assert_eq!(no_host_out.status.code(), Some(127));
    assert!(
        String::from_utf8_lossy(&no_host_out.stderr).contains("not found on host PATH"),
        "stderr: {}",
        String::from_utf8_lossy(&no_host_out.stderr)
    );

    // 8. Testing overrides `--phlox-shim-tool=<tool>` and `PHLOX_SHIM_TOOL=<tool>` work when invoking `phlox-shim` directly.
    let flag_override = Command::new(&shim_bin)
        .arg("--phlox-shim-tool=php")
        .arg("-v")
        .current_dir(&outside_dir)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PATH", &combined_path)
        .output()
        .expect("run with --phlox-shim-tool");

    assert!(flag_override.status.success());
    assert_eq!(
        String::from_utf8_lossy(&flag_override.stdout).trim(),
        "HOST_PHP:-v"
    );

    let env_override = Command::new(&shim_bin)
        .arg("--version")
        .current_dir(&outside_dir)
        .env_clear()
        .env("PHLOX_HOME", &phlox_home)
        .env("PHLOX_SHIM_TOOL", "psql")
        .env("PATH", &combined_path)
        .output()
        .expect("run with PHLOX_SHIM_TOOL");

    assert!(env_override.status.success());
    assert_eq!(
        String::from_utf8_lossy(&env_override.stdout).trim(),
        "HOST_PSQL:--version"
    );

    let _ = fs::remove_dir_all(&temp);
}
