//! Integration tests for `phlox-core::shim` project resolution, command planning, and installation.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use phlox_core::{
    composer_version_phar_path, db_socket_path, ensure_php_ini, install_shims_for_phlox_dir,
    load_projects_readonly, postgres_socket_dir, resolve_project_for_dir, resolve_shim_execution,
    run_dir_from_phlox_dir, runtime_install_dir, NewProject, ProjectRegistry, ShimContext,
    ShimError, ShimTool,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Creates a unique isolated temporary directory for each integration test.
fn make_temp_dir(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "phlox-core-shim-test-{name}-{}-{id}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Writes an executable mock binary at `path` for shim resolution tests.
fn write_mock_executable(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }

    fs::write(path, "#!/bin/sh\nexit 0\n").expect("write mock binary");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut perms = fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("chmod 755");
    }
}

/// Picks the first available PHP, MySQL, MariaDB, and PostgreSQL versions from `registry`.
fn catalog_versions(registry: &ProjectRegistry) -> (String, String, String, String, String) {
    let php_versions = registry.available_php_versions();
    let php_a = php_versions[0].clone();
    let php_b = php_versions
        .get(1)
        .cloned()
        .unwrap_or_else(|| php_a.clone());
    let mysql_ver = registry.available_mysql_versions()[0].clone();
    let mariadb_ver = registry.available_mariadb_versions()[0].clone();
    let pg_ver = registry.available_postgres_versions()[0].clone();

    (php_a, php_b, mysql_ver, mariadb_ver, pg_ver)
}

#[test]
fn missing_or_empty_db_returns_no_project_without_creating_files() {
    let temp = make_temp_dir("missing-db");
    let missing_db = temp.join("does-not-exist").join("phlox.db");

    assert!(load_projects_readonly(&missing_db)
        .expect("missing db is ok")
        .is_empty());
    assert!(
        !missing_db.exists(),
        "read-only shim lookup must never create a database file"
    );

    let empty_db = temp.join("empty.db");
    fs::write(&empty_db, []).expect("create empty db file");

    assert!(resolve_project_for_dir(&empty_db, &temp)
        .expect("empty db returns None")
        .is_none());

    let _ = fs::remove_dir_all(&temp);
}

#[test]
fn resolves_php_composer_mysql_and_psql_plans_from_sqlite_registry() {
    let temp = make_temp_dir("plans");
    let phlox_dir = temp.join("phlox-home");
    let db_path = phlox_dir.join("phlox.db");
    let runtimes_dir = phlox_dir.join("runtimes");
    let host_bin = temp.join("host-bin");

    let registry =
        ProjectRegistry::open_with_target(&db_path, "linux-x86_64").expect("open registry");
    let (php_a, php_b, mysql_ver, mariadb_ver, pg_ver) = catalog_versions(&registry);

    // Create nested project directories + symlink.
    let outer_root = temp.join("projects").join("outer");
    let nested_mysql_root = outer_root.join("inner-mysql");
    let nested_deep = nested_mysql_root.join("app").join("Http");
    let pg_root = temp.join("projects").join("pg-app");
    let mariadb_root = temp.join("projects").join("maria-app");
    let outside_dir = temp.join("outside");

    fs::create_dir_all(&nested_deep).expect("create nested mysql dirs");
    fs::create_dir_all(pg_root.join("public")).expect("create pg dirs");
    fs::create_dir_all(&mariadb_root).expect("create mariadb dir");
    fs::create_dir_all(&outside_dir).expect("create outside dir");

    let outer_project = registry
        .add_project(NewProject {
            name: Some("Outer".to_string()),
            domain: None,
            protocol: None,
            root_path: outer_root.clone(),
            public_subfolder: None,
            php_version: php_a.clone(),
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
        })
        .expect("add outer");

    let mysql_project = registry
        .add_project(NewProject {
            name: Some("Inner MySQL".to_string()),
            domain: None,
            protocol: None,
            root_path: nested_mysql_root.clone(),
            public_subfolder: None,
            php_version: php_b.clone(),
            composer_version: Some("2.2.34".to_string()),
            web_server: None,
            db_engine: Some("mysql".to_string()),
            db_version: Some(mysql_ver.clone()),
            db_name: Some("inner_mysql_db".to_string()),
            group_id: None,
        })
        .expect("add nested mysql");

    let pg_project = registry
        .add_project(NewProject {
            name: Some("PG App".to_string()),
            domain: None,
            protocol: None,
            root_path: pg_root.clone(),
            public_subfolder: None,
            php_version: php_a.clone(),
            composer_version: None,
            web_server: None,
            db_engine: Some("postgresql".to_string()),
            db_version: Some(pg_ver.clone()),
            db_name: Some("pg_app_db".to_string()),
            group_id: None,
        })
        .expect("add pg");

    let _mariadb_project = registry
        .add_project(NewProject {
            name: Some("Maria App".to_string()),
            domain: None,
            protocol: None,
            root_path: mariadb_root.clone(),
            public_subfolder: None,
            php_version: php_a.clone(),
            composer_version: None,
            web_server: None,
            db_engine: Some("mariadb".to_string()),
            db_version: Some(mariadb_ver.clone()),
            db_name: None,
            group_id: None,
        })
        .expect("add mariadb");

    let mysql_port = registry
        .get_or_allocate_db_port("mysql", &mysql_ver)
        .expect("allocate mysql port");
    let pg_port = registry
        .get_or_allocate_db_port("postgresql", &pg_ver)
        .expect("allocate pg port");

    // Close the write registry connection to simulate daemon/GUI being completely stopped.
    drop(registry);

    // Provision mock runtimes (both bin/php and static-php-cli root php layouts), php.ini, host binaries.
    let php_a_bin = runtime_install_dir(&runtimes_dir, "php", &php_a).join("php");
    let php_b_bin = runtime_install_dir(&runtimes_dir, "php", &php_b)
        .join("bin")
        .join("php");
    let mysql_bin = runtime_install_dir(&runtimes_dir, "mysql", &mysql_ver)
        .join("bin")
        .join("mysql");
    let mariadb_bin = runtime_install_dir(&runtimes_dir, "mariadb", &mariadb_ver)
        .join("bin")
        .join("mariadb");
    let psql_bin = runtime_install_dir(&runtimes_dir, "postgres", &pg_ver)
        .join("bin")
        .join("psql");

    write_mock_executable(&php_a_bin);
    write_mock_executable(&php_b_bin);
    write_mock_executable(&mysql_bin);
    write_mock_executable(&mariadb_bin);
    write_mock_executable(&psql_bin);

    for host_tool in ["php", "composer", "mysql", "psql"] {
        write_mock_executable(&host_bin.join(host_tool));
    }

    let php_b_ini = ensure_php_ini(&phlox_dir, &php_b).expect("provision php.ini");
    let path_env = std::env::join_paths([&phlox_dir.join("bin"), &host_bin]).expect("join PATH");

    let make_ctx = |cwd: &Path, existing_env: BTreeMap<String, OsString>| ShimContext {
        phlox_dir: phlox_dir.clone(),
        db_path: db_path.clone(),
        runtimes_dir: runtimes_dir.clone(),
        cwd: cwd.to_path_buf(),
        path_env: Some(path_env.clone()),
        current_exe: None,
        existing_env,
    };

    // 1. Longest-prefix match inside nested MySQL project (`app/Http`) picks php_b, php.ini, and MySQL sockets.
    let expected_mysql_sock =
        db_socket_path(&run_dir_from_phlox_dir(&phlox_dir), "mysql", &mysql_ver);
    let php_plan = resolve_shim_execution(
        ShimTool::Php,
        &[OsString::from("artisan"), OsString::from("migrate")],
        &make_ctx(&nested_deep, BTreeMap::new()),
    )
    .expect("php plan");

    assert_eq!(php_plan.program, php_b_bin);
    assert_eq!(
        php_plan.args,
        vec![
            OsString::from("-c"),
            php_b_ini.clone().into_os_string(),
            OsString::from("-d"),
            OsString::from(format!(
                "mysqli.default_socket={}",
                expected_mysql_sock.display()
            )),
            OsString::from("-d"),
            OsString::from(format!(
                "pdo_mysql.default_socket={}",
                expected_mysql_sock.display()
            )),
            OsString::from("artisan"),
            OsString::from("migrate"),
        ]
    );

    // 2a. Composer uses host `composer` when project is configured for system default (`None`).
    let composer_default = resolve_shim_execution(
        ShimTool::Composer,
        &[OsString::from("--version")],
        &make_ctx(&outer_root, BTreeMap::new()),
    )
    .expect("composer system default");

    assert_eq!(composer_default.program, host_bin.join("composer"));

    // 2b. Composer returns MissingRuntime when the project selects a managed version not installed yet.
    let composer_missing = resolve_shim_execution(
        ShimTool::Composer,
        &[OsString::from("--version")],
        &make_ctx(&nested_deep, BTreeMap::new()),
    );
    assert!(matches!(composer_missing, Err(ShimError::MissingRuntime { .. })));

    // Once the selected Composer version PHAR is installed, composer runs through project's php + php.ini.
    let phar_path = composer_version_phar_path(&runtimes_dir, "2.2.34");
    fs::create_dir_all(phar_path.parent().expect("phar parent")).expect("create composer dir");
    fs::write(&phar_path, b"mock-phar").expect("write composer.phar");

    let composer_managed = resolve_shim_execution(
        ShimTool::Composer,
        &[OsString::from("install")],
        &make_ctx(&nested_deep, BTreeMap::new()),
    )
    .expect("composer managed");

    assert_eq!(composer_managed.program, php_b_bin);
    assert_eq!(composer_managed.args[0], OsString::from("-c"));
    assert_eq!(composer_managed.args[1], php_b_ini.into_os_string());
    assert!(composer_managed
        .args
        .contains(&phar_path.clone().into_os_string()));
    assert_eq!(
        composer_managed.args.last(),
        Some(&OsString::from("install"))
    );

    // Outer project (system default) still uses host `composer` even when managed PHARs exist.
    let composer_still_default = resolve_shim_execution(
        ShimTool::Composer,
        &[OsString::from("--version")],
        &make_ctx(&outer_root, BTreeMap::new()),
    )
    .expect("composer still system default");
    assert_eq!(composer_still_default.program, host_bin.join("composer"));

    // 3. MySQL uses --host=127.0.0.1 --port=<port> -u root when socket file does not exist yet.
    let mysql_tcp_plan = resolve_shim_execution(
        ShimTool::Mysql,
        &[OsString::from("-e"), OsString::from("SELECT 1")],
        &make_ctx(&nested_mysql_root, BTreeMap::new()),
    )
    .expect("mysql tcp plan");

    assert_eq!(mysql_tcp_plan.program, mysql_bin);
    assert_eq!(
        mysql_tcp_plan.args,
        vec![
            OsString::from("--host=127.0.0.1"),
            OsString::from(format!("--port={mysql_port}")),
            OsString::from("-u"),
            OsString::from("root"),
            OsString::from("-e"),
            OsString::from("SELECT 1"),
        ]
    );

    // When the socket file exists, mysql prefers --socket=<sock>, and respects user overrides.
    fs::create_dir_all(expected_mysql_sock.parent().expect("run dir")).expect("create run dir");
    fs::write(&expected_mysql_sock, b"").expect("create mock socket file");

    let mysql_sock_plan = resolve_shim_execution(
        ShimTool::Mysql,
        &[OsString::from("-u"), OsString::from("custom")],
        &make_ctx(&nested_mysql_root, BTreeMap::new()),
    )
    .expect("mysql socket plan");

    assert_eq!(
        mysql_sock_plan.args,
        vec![
            OsString::from(format!("--socket={}", expected_mysql_sock.display())),
            OsString::from("-u"),
            OsString::from("custom"),
        ]
    );

    // MariaDB project resolves to bundled `bin/mariadb`.
    let mariadb_plan = resolve_shim_execution(
        ShimTool::Mysql,
        &[OsString::from("--version")],
        &make_ctx(&mariadb_root, BTreeMap::new()),
    )
    .expect("mariadb plan");

    assert_eq!(mariadb_plan.program, mariadb_bin);

    // Non-MySQL project (Outer) falls back to host `mysql`.
    let outer_mysql_fallback = resolve_shim_execution(
        ShimTool::Mysql,
        &[OsString::from("--version")],
        &make_ctx(&outer_root, BTreeMap::new()),
    )
    .expect("outer mysql fallback");

    assert_eq!(outer_mysql_fallback.program, host_bin.join("mysql"));
    assert_eq!(outer_project.id, 1);
    assert_eq!(mysql_project.id, 2);

    // 4. PostgreSQL project sets PGHOST, PGPORT, PGUSER, PGDATABASE defaults without clobbering existing env.
    let pg_sock_dir = postgres_socket_dir(&run_dir_from_phlox_dir(&phlox_dir), &pg_ver);
    fs::create_dir_all(&pg_sock_dir).expect("create pg socket dir");

    let mut custom_pg_env = BTreeMap::new();
    custom_pg_env.insert("PGUSER".to_string(), OsString::from("custom_pg"));

    let psql_plan = resolve_shim_execution(
        ShimTool::Psql,
        &[OsString::from("-c"), OsString::from("SELECT 1")],
        &make_ctx(&pg_root.join("public"), custom_pg_env),
    )
    .expect("psql plan");

    assert_eq!(psql_plan.program, psql_bin);
    assert_eq!(
        psql_plan.args,
        vec![OsString::from("-c"), OsString::from("SELECT 1")]
    );
    assert!(psql_plan
        .env
        .contains(&(OsString::from("PGHOST"), pg_sock_dir.into_os_string())));
    assert!(psql_plan.env.contains(&(
        OsString::from("PGPORT"),
        OsString::from(pg_port.to_string())
    )));
    assert!(psql_plan.env.contains(&(
        OsString::from("PGDATABASE"),
        OsString::from(pg_project.effective_db_name().expect("pg db name"))
    )));
    assert!(
        !psql_plan.env.iter().any(|(k, _)| k == "PGUSER"),
        "existing PGUSER env var must not be overwritten"
    );

    // 5. Non-PostgreSQL project falls back to host `psql`.
    let psql_fallback = resolve_shim_execution(
        ShimTool::Psql,
        &[OsString::from("--version")],
        &make_ctx(&nested_mysql_root, BTreeMap::new()),
    )
    .expect("psql fallback");

    assert_eq!(psql_fallback.program, host_bin.join("psql"));

    // 6. Outside any project falls back to host binary, and errors with HostBinaryNotFound if absent.
    let outside_php = resolve_shim_execution(
        ShimTool::Php,
        &[OsString::from("-v")],
        &make_ctx(&outside_dir, BTreeMap::new()),
    )
    .expect("outside php fallback");

    assert_eq!(outside_php.program, host_bin.join("php"));

    let missing_host_ctx = ShimContext {
        phlox_dir: phlox_dir.clone(),
        db_path: db_path.clone(),
        runtimes_dir: runtimes_dir.clone(),
        cwd: outside_dir.clone(),
        path_env: Some(OsString::from(phlox_dir.join("bin"))),
        current_exe: None,
        existing_env: BTreeMap::new(),
    };
    let missing_err = resolve_shim_execution(ShimTool::Php, &[], &missing_host_ctx)
        .expect_err("missing host binary should error");

    assert!(matches!(missing_err, ShimError::HostBinaryNotFound { .. }));

    // 7. Installer creates all 4 symlinks inside tempdir `<phlox_dir>/bin`.
    let fake_shim = temp.join("phlox-shim");
    write_mock_executable(&fake_shim);
    let installed = install_shims_for_phlox_dir(&fake_shim, &phlox_dir).expect("install shims");
    assert_eq!(installed.len(), ShimTool::ALL.len());

    let _ = fs::remove_dir_all(&temp);
}

#[cfg(unix)]
#[test]
fn resolves_symlinked_project_roots_and_nested_subdirectories_with_longest_prefix() {
    let temp = make_temp_dir("symlinks");
    let db_path = temp.join("phlox.db");
    let registry =
        ProjectRegistry::open_with_target(&db_path, "linux-x86_64").expect("open registry");
    let (php_a, php_b, _, _, _) = catalog_versions(&registry);

    let real_outer = temp.join("real-storage").join("workspace");
    let real_inner = real_outer.join("nested-api");
    let real_inner_sub = real_inner.join("src").join("Controllers");
    let outside_dir = temp.join("outside-real");

    fs::create_dir_all(&real_inner_sub).expect("create nested dirs");
    fs::create_dir_all(&outside_dir).expect("create outside dir");

    // Register outer project through a symlink and inner project via its real path.
    let outer_symlink = temp.join("workspace-link");
    std::os::unix::fs::symlink(&real_outer, &outer_symlink).expect("symlink outer project");

    let inner_sub_symlink = temp.join("controllers-link");
    std::os::unix::fs::symlink(&real_inner_sub, &inner_sub_symlink).expect("symlink inner subdir");

    let outside_symlink = temp.join("outside-link");
    std::os::unix::fs::symlink(&outside_dir, &outside_symlink).expect("symlink outside dir");

    let outer = registry
        .add_project(NewProject {
            name: Some("Workspace".to_string()),
            domain: None,
            protocol: None,
            root_path: outer_symlink.clone(),
            public_subfolder: None,
            php_version: php_a,
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
        })
        .expect("add outer project via symlink");

    let inner = registry
        .add_project(NewProject {
            name: Some("Nested API".to_string()),
            domain: None,
            protocol: None,
            root_path: real_inner.clone(),
            public_subfolder: None,
            php_version: php_b,
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
        })
        .expect("add inner project");

    drop(registry);

    // Accessing outer root via symlink resolves to outer project.
    let resolved_outer = resolve_project_for_dir(&db_path, &outer_symlink)
        .expect("resolve outer symlink")
        .expect("should match outer project");
    assert_eq!(resolved_outer.id, outer.id);

    // Accessing nested project through the outer symlink resolves to inner project (longest prefix).
    let resolved_via_outer_link =
        resolve_project_for_dir(&db_path, &outer_symlink.join("nested-api").join("src"))
            .expect("resolve nested via outer symlink")
            .expect("should match inner project");
    assert_eq!(resolved_via_outer_link.id, inner.id);

    // Accessing a deep subdirectory via a direct symlink also resolves to inner project.
    let resolved_via_direct_link = resolve_project_for_dir(&db_path, &inner_sub_symlink)
        .expect("resolve direct subdir symlink")
        .expect("should match inner project");
    assert_eq!(resolved_via_direct_link.id, inner.id);

    // A symlink pointing outside any registered project returns None (host fallback).
    assert!(resolve_project_for_dir(&db_path, &outside_symlink)
        .expect("resolve outside symlink")
        .is_none());

    let _ = fs::remove_dir_all(&temp);
}
