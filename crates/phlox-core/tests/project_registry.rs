//! Integration tests for the SQLite project registry, auto-detection, and validation.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use phlox_core::{
    default_project_name, detect_public_subfolder, NewProject, ProjectRegistry, RegistryError,
    UpdateProject,
};

/// Monotonic counter used to give each test its own isolated temporary workspace.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// Temporary directory guard that cleans up its contents when dropped.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique empty temporary directory for a single test.
    fn new(prefix: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("phlox-test-{prefix}-{pid}-{id}"));

        fs::create_dir_all(&path).expect("create temp dir");

        Self { path }
    }

    /// Returns the filesystem path of this temporary directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Picks the first available PHP version from `registry` for test fixtures.
fn default_php_version(registry: &ProjectRegistry) -> String {
    registry
        .available_php_versions()
        .first()
        .expect("at least one PHP version in catalog")
        .clone()
}

/// Picks a second distinct PHP version from `registry` for update tests.
fn alternate_php_version(registry: &ProjectRegistry) -> String {
    registry
        .available_php_versions()
        .get(1)
        .expect("at least two PHP versions in catalog")
        .clone()
}

#[test]
fn crud_persists_across_reopened_database() {
    let temp = TempDir::new("crud");
    let db_path = temp.path().join("state").join("phlox.db");
    let project_dir = temp.path().join("laravel-app");
    let updated_dir = temp.path().join("symfony-app");

    fs::create_dir_all(project_dir.join("public")).expect("create project public dir");
    fs::create_dir_all(updated_dir.join("web")).expect("create updated web dir");

    let canonical_initial = fs::canonicalize(&project_dir).expect("canonicalize initial dir");
    let canonical_updated = fs::canonicalize(&updated_dir).expect("canonicalize updated dir");

    let (project_id, php_first, php_second) = {
        let registry = ProjectRegistry::open(&db_path).expect("open registry");
        let php_first = default_php_version(&registry);
        let php_second = alternate_php_version(&registry);

        let created = registry
            .add_project(NewProject {
                name: None,
                domain: None,
                protocol: None,
                root_path: project_dir.clone(),
                public_subfolder: detect_public_subfolder(&project_dir),
                php_version: php_first.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            })
            .expect("add project");

        assert_eq!(created.name, "laravel-app");
        assert_eq!(created.slug, "laravel-app");
        assert_eq!(created.domain, "laravel-app.test");
        assert_eq!(created.protocol, "http");
        assert_eq!(created.root_path, canonical_initial);
        assert_eq!(created.public_subfolder.as_deref(), Some("public"));
        assert_eq!(created.document_root(), canonical_initial.join("public"));
        assert_eq!(created.php_version, php_first);
        assert!(created.created_at > 0);
        assert!(created.updated_at >= created.created_at);

        (created.id, php_first, php_second)
    };

    // Reopen the database to verify creation persisted.
    {
        let registry = ProjectRegistry::open(&db_path).expect("reopen registry");
        let projects = registry.list_projects().expect("list projects");

        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, project_id);
        assert_eq!(projects[0].name, "laravel-app");
        assert_eq!(projects[0].php_version, php_first);

        let updated = registry
            .update_project(
                project_id,
                UpdateProject {
                    name: "Symfony Portal".to_string(),
                    domain: "api.symfony-portal.test".to_string(),
                    protocol: "https".to_string(),
                    root_path: updated_dir.clone(),
                    public_subfolder: Some("/web/".to_string()),
                    php_version: php_second.clone(),
                    db_engine: None,
                    db_version: None,
                    db_name: None,
                },
            )
            .expect("update project");

        assert_eq!(updated.name, "Symfony Portal");
        assert_eq!(updated.slug, "laravel-app");
        assert_eq!(updated.domain, "api.symfony-portal.test");
        assert_eq!(updated.protocol, "https");
        assert!(updated.is_https());
        assert_eq!(updated.root_path, canonical_updated);
        assert_eq!(updated.public_subfolder.as_deref(), Some("web"));
        assert_eq!(updated.document_root(), canonical_updated.join("web"));
        assert_eq!(updated.php_version, php_second);
    }

    // Reopen again to verify update persisted, then remove.
    {
        let registry = ProjectRegistry::open(&db_path).expect("reopen registry after update");
        let fetched = registry
            .get_project(project_id)
            .expect("get project")
            .expect("project exists");

        assert_eq!(fetched.name, "Symfony Portal");
        assert_eq!(fetched.domain, "api.symfony-portal.test");
        assert_eq!(fetched.protocol, "https");
        assert_eq!(fetched.root_path, canonical_updated);
        assert_eq!(fetched.public_subfolder.as_deref(), Some("web"));
        assert_eq!(fetched.php_version, php_second);

        assert!(registry.remove_project(project_id).expect("remove project"));
        assert!(!registry
            .remove_project(project_id)
            .expect("remove missing project"));
    }

    // Reopen final time to confirm removal persisted.
    let registry = ProjectRegistry::open(&db_path).expect("reopen registry after remove");
    assert!(registry
        .list_projects()
        .expect("list after remove")
        .is_empty());
}

#[test]
fn detects_public_and_web_subfolders_correctly() {
    let temp = TempDir::new("detect");

    let laravel = temp.path().join("laravel");
    fs::create_dir_all(laravel.join("public")).expect("create public");
    assert_eq!(detect_public_subfolder(&laravel).as_deref(), Some("public"));

    let bedrock = temp.path().join("bedrock");
    fs::create_dir_all(bedrock.join("web")).expect("create web");
    assert_eq!(detect_public_subfolder(&bedrock).as_deref(), Some("web"));

    let both = temp.path().join("both");
    fs::create_dir_all(both.join("public")).expect("create public");
    fs::create_dir_all(both.join("web")).expect("create web");
    assert_eq!(detect_public_subfolder(&both).as_deref(), Some("public"));

    let plain = temp.path().join("plain");
    fs::create_dir_all(&plain).expect("create plain");
    fs::write(plain.join("public"), "not a directory").expect("write public file");
    assert_eq!(detect_public_subfolder(&plain), None);
}

#[test]
fn removing_project_never_deletes_files_on_disk() {
    let temp = TempDir::new("remove-safe");
    let db_path = temp.path().join("phlox.db");
    let project_dir = temp.path().join("client-site");
    let public_dir = project_dir.join("public");
    let index_php = public_dir.join("index.php");
    let env_file = project_dir.join(".env");

    fs::create_dir_all(&public_dir).expect("create project dirs");
    fs::write(&index_php, "<?php echo 'hello';").expect("write index.php");
    fs::write(&env_file, "APP_ENV=local\n").expect("write .env");

    let registry = ProjectRegistry::open(&db_path).expect("open registry");
    let php_version = default_php_version(&registry);

    let project = registry
        .add_project(NewProject {
            name: Some(default_project_name(&project_dir)),
            domain: None,
            protocol: None,
            root_path: project_dir.clone(),
            public_subfolder: Some("public".to_string()),
            php_version,
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add project");

    let removed = registry.remove_project(project.id).expect("remove project");

    assert!(removed);
    assert!(registry.list_projects().expect("list projects").is_empty());
    assert!(project_dir.is_dir());
    assert!(public_dir.is_dir());
    assert_eq!(
        fs::read_to_string(&index_php).expect("read index.php"),
        "<?php echo 'hello';"
    );
    assert_eq!(
        fs::read_to_string(&env_file).expect("read .env"),
        "APP_ENV=local\n"
    );
}

#[test]
fn rejects_duplicate_and_invalid_paths_subfolders_and_php_versions() {
    let temp = TempDir::new("validation");
    let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
    let valid_php = default_php_version(&registry);

    let dir_a = temp.path().join("site-a");
    let dir_b = temp.path().join("site-b");
    let regular_file = temp.path().join("not-a-dir.txt");

    fs::create_dir_all(&dir_a).expect("create dir_a");
    fs::create_dir_all(&dir_b).expect("create dir_b");
    fs::write(&regular_file, "file").expect("write regular file");

    // Non-existent path.
    let err = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: temp.path().join("does-not-exist"),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("missing path should fail");
    assert!(matches!(err, RegistryError::InvalidRootPath { .. }));

    // File path instead of directory.
    let err = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: regular_file,
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("file path should fail");
    assert!(matches!(err, RegistryError::InvalidRootPath { .. }));

    // Unsupported PHP version.
    let err = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: dir_a.clone(),
            public_subfolder: None,
            php_version: "5.6.40".to_string(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("unsupported PHP version should fail");
    assert!(matches!(err, RegistryError::UnsupportedPhpVersion { .. }));

    // Unsafe public subfolder.
    let err = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: dir_a.clone(),
            public_subfolder: Some("../etc".to_string()),
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("traversal subfolder should fail");
    assert!(matches!(err, RegistryError::InvalidPublicSubfolder { .. }));

    // Valid add for dir_a and dir_b.
    let first = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: dir_a.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add site-a");

    let second = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: dir_b.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add site-b");

    // Duplicate path on add (even with `.` segment).
    let err = registry
        .add_project(NewProject {
            name: Some("Duplicate".to_string()),
            domain: None,
            protocol: None,
            root_path: dir_a.join("."),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("duplicate path should fail");
    assert!(matches!(err, RegistryError::DuplicateRootPath(_)));

    // Duplicate path on update colliding with another project.
    let err = registry
        .update_project(
            second.id,
            UpdateProject {
                name: "Site B".to_string(),
                domain: second.domain.clone(),
                protocol: second.protocol.clone(),
                root_path: dir_a.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            },
        )
        .expect_err("updating to another project's path should fail");
    assert!(matches!(err, RegistryError::DuplicateRootPath(_)));

    // Empty name on update.
    let err = registry
        .update_project(
            first.id,
            UpdateProject {
                name: "   ".to_string(),
                domain: first.domain.clone(),
                protocol: first.protocol.clone(),
                root_path: dir_a,
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            },
        )
        .expect_err("empty name should fail");
    assert!(matches!(err, RegistryError::EmptyProjectName));

    // Non-existent project ID on update.
    let err = registry
        .update_project(
            999_999,
            UpdateProject {
                name: "Ghost".to_string(),
                domain: "ghost.test".to_string(),
                protocol: "http".to_string(),
                root_path: dir_b,
                public_subfolder: None,
                php_version: valid_php,
                db_engine: None,
                db_version: None,
                db_name: None,
            },
        )
        .expect_err("missing ID should fail");
    assert!(matches!(err, RegistryError::ProjectNotFound(999_999)));
}

#[test]
fn disambiguates_slug_and_domain_for_same_folder_name() {
    let temp = TempDir::new("slug-dedup");
    let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
    let valid_php = default_php_version(&registry);

    let first_dir = temp.path().join("client-a").join("app");
    let second_dir = temp.path().join("client-b").join("app");

    fs::create_dir_all(&first_dir).expect("create first app dir");
    fs::create_dir_all(&second_dir).expect("create second app dir");

    let first = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: first_dir,
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add first app");

    let second = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: second_dir,
            public_subfolder: None,
            php_version: valid_php,
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add second app");

    assert_eq!(first.slug, "app");
    assert_eq!(first.domain, "app.test");
    assert_eq!(second.slug, "app-2");
    assert_eq!(second.domain, "app-2.test");
}

#[test]
fn validates_custom_domains_prevents_duplicates_and_rejects_reserved_domains() {
    let temp = TempDir::new("custom-domains");
    let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
    let valid_php = default_php_version(&registry);

    let dir_a = temp.path().join("api-service");
    let dir_b = temp.path().join("portal");
    let dir_pma = temp.path().join("pma");

    fs::create_dir_all(&dir_a).expect("create dir_a");
    fs::create_dir_all(&dir_b).expect("create dir_b");
    fs::create_dir_all(&dir_pma).expect("create dir_pma");

    // Reserved domains are rejected explicitly on add.
    let err = registry
        .add_project(NewProject {
            name: Some("Tools".to_string()),
            domain: Some("PMA.TEST".to_string()),
            protocol: None,
            root_path: dir_a.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("pma.test should be rejected");
    assert!(matches!(err, RegistryError::ReservedDomain(ref d) if d == "pma.test"));

    let err = registry
        .add_project(NewProject {
            name: Some("Tools".to_string()),
            domain: Some("adminer.test".to_string()),
            protocol: None,
            root_path: dir_a.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("adminer.test should be rejected");
    assert!(matches!(err, RegistryError::ReservedDomain(ref d) if d == "adminer.test"));

    // Custom subdomain is normalized to lowercase.
    let first = registry
        .add_project(NewProject {
            name: Some("API".to_string()),
            domain: Some("  API.MyApp.TEST ".to_string()),
            protocol: None,
            root_path: dir_a.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add custom domain project");
    assert_eq!(first.domain, "api.myapp.test");

    // Duplicate domain (case-insensitive) is rejected on add.
    let err = registry
        .add_project(NewProject {
            name: Some("Portal".to_string()),
            domain: Some("api.myapp.test".to_string()),
            protocol: None,
            root_path: dir_b.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect_err("duplicate domain on add should fail");
    assert!(matches!(err, RegistryError::DuplicateDomain(ref d) if d == "api.myapp.test"));

    // Non-.test custom TLD is accepted.
    let second = registry
        .add_project(NewProject {
            name: Some("Portal".to_string()),
            domain: Some("Portal.Local".to_string()),
            protocol: None,
            root_path: dir_b.clone(),
            public_subfolder: None,
            php_version: valid_php.clone(),
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("add custom TLD project");
    assert_eq!(second.domain, "portal.local");

    // Duplicate domain is rejected on update.
    let err = registry
        .update_project(
            second.id,
            UpdateProject {
                name: second.name.clone(),
                domain: "API.MYAPP.TEST".to_string(),
                protocol: second.protocol.clone(),
                root_path: dir_b.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            },
        )
        .expect_err("duplicate domain on update should fail");
    assert!(matches!(err, RegistryError::DuplicateDomain(ref d) if d == "api.myapp.test"));

    // Updating a project to keep its own domain or switch to a new custom TLD succeeds.
    let updated = registry
        .update_project(
            second.id,
            UpdateProject {
                name: second.name.clone(),
                domain: "portal.dev".to_string(),
                protocol: second.protocol.clone(),
                root_path: dir_b,
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            },
        )
        .expect("update domain to portal.dev");
    assert_eq!(updated.domain, "portal.dev");

    // Auto-allocation for a folder named "pma" skips the reserved "pma.test" domain.
    let pma_folder = registry
        .add_project(NewProject {
            name: None,
            domain: None,
            protocol: None,
            root_path: dir_pma,
            public_subfolder: None,
            php_version: valid_php,
            db_engine: None,
            db_version: None,
            db_name: None,
        })
        .expect("auto-allocate non-reserved domain for pma folder");
    assert_ne!(pma_folder.domain, "pma.test");
    assert_eq!(pma_folder.domain, "pma-2.test");
}

#[test]
fn persists_and_toggles_project_protocol_across_reopened_database() {
    let temp = TempDir::new("protocol");
    let db_path = temp.path().join("phlox.db");
    let secure_dir = temp.path().join("secure-app");
    let plain_dir = temp.path().join("plain-app");

    fs::create_dir_all(&secure_dir).expect("create secure_dir");
    fs::create_dir_all(&plain_dir).expect("create plain_dir");

    let (secure_id, plain_id) = {
        let registry = ProjectRegistry::open(&db_path).expect("open registry");
        let valid_php = default_php_version(&registry);

        // Explicit HTTPS on add is normalized and persisted.
        let secure = registry
            .add_project(NewProject {
                name: Some("Secure App".to_string()),
                domain: None,
                protocol: Some("  HTTPS ".to_string()),
                root_path: secure_dir.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            })
            .expect("add HTTPS project");
        assert_eq!(secure.protocol, "https");
        assert!(secure.is_https());

        // Invalid protocol is rejected cleanly on add.
        let err = registry
            .add_project(NewProject {
                name: Some("Bad Proto".to_string()),
                domain: None,
                protocol: Some("ftp".to_string()),
                root_path: plain_dir.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            })
            .expect_err("invalid protocol should fail");
        assert!(matches!(err, RegistryError::InvalidProtocol(_)));

        // Omitted protocol defaults to "http".
        let plain = registry
            .add_project(NewProject {
                name: Some("Plain App".to_string()),
                domain: None,
                protocol: None,
                root_path: plain_dir,
                public_subfolder: None,
                php_version: valid_php,
                db_engine: None,
                db_version: None,
                db_name: None,
            })
            .expect("add default HTTP project");
        assert_eq!(plain.protocol, "http");
        assert!(!plain.is_https());

        // Toggle plain app from http -> https and reject invalid set_project_protocol.
        assert!(matches!(
            registry.set_project_protocol(plain.id, "ws"),
            Err(RegistryError::InvalidProtocol(_))
        ));

        let toggled = registry
            .toggle_project_protocol(plain.id)
            .expect("toggle http -> https");
        assert_eq!(toggled.protocol, "https");

        // Toggle secure app from https -> http.
        let toggled_back = registry
            .toggle_project_protocol(secure.id)
            .expect("toggle https -> http");
        assert_eq!(toggled_back.protocol, "http");

        (secure.id, plain.id)
    };

    // Reopen SQLite database and verify toggled protocols persisted.
    let reopened = ProjectRegistry::open(&db_path).expect("reopen registry");
    let secure_after = reopened
        .get_project(secure_id)
        .expect("get secure")
        .expect("secure exists");
    let plain_after = reopened
        .get_project(plain_id)
        .expect("get plain")
        .expect("plain exists");

    assert_eq!(secure_after.protocol, "http");
    assert_eq!(plain_after.protocol, "https");
}

#[test]
fn persists_project_db_config_and_validates_versions_across_reopen() {
    let temp = TempDir::new("db-config");
    let db_path = temp.path().join("phlox.db");
    let mysql_dir = temp.path().join("my-laravel-shop");
    let mariadb_dir = temp.path().join("maria-blog");
    let sqlite_dir = temp.path().join("sqlite-app");

    fs::create_dir_all(&mysql_dir).expect("create mysql_dir");
    fs::create_dir_all(&mariadb_dir).expect("create mariadb_dir");
    fs::create_dir_all(&sqlite_dir).expect("create sqlite_dir");

    let (mysql_id, mariadb_id) = {
        let registry =
            ProjectRegistry::open_with_target(&db_path, "linux-x86_64").expect("open registry");
        let valid_php = default_php_version(&registry);

        // MySQL project derives db_name cleanly from slug.
        let mysql_proj = registry
            .add_project(NewProject {
                name: Some("My Laravel Shop".to_string()),
                domain: None,
                protocol: None,
                root_path: mysql_dir.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: Some("mysql".to_string()),
                db_version: Some("8.4.13.1".to_string()),
                db_name: None,
            })
            .expect("add mysql project");

        assert_eq!(mysql_proj.db_engine.as_deref(), Some("mysql"));
        assert_eq!(mysql_proj.db_version.as_deref(), Some("8.4.13.1"));
        assert_eq!(mysql_proj.db_name.as_deref(), Some("my_laravel_shop"));

        // MariaDB project on linux-x86_64 with custom db_name.
        let mariadb_proj = registry
            .add_project(NewProject {
                name: Some("Maria Blog".to_string()),
                domain: None,
                protocol: None,
                root_path: mariadb_dir.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: Some("MariaDB".to_string()),
                db_version: Some("11.8.10".to_string()),
                db_name: Some("custom_maria_db".to_string()),
            })
            .expect("add mariadb project");

        assert_eq!(mariadb_proj.db_engine.as_deref(), Some("mariadb"));
        assert_eq!(mariadb_proj.db_version.as_deref(), Some("11.8.10"));
        assert_eq!(mariadb_proj.db_name.as_deref(), Some("custom_maria_db"));

        // SQLite / None normalizes to (None, None, None).
        let sqlite_proj = registry
            .add_project(NewProject {
                name: Some("SQLite App".to_string()),
                domain: None,
                protocol: None,
                root_path: sqlite_dir.clone(),
                public_subfolder: None,
                php_version: valid_php.clone(),
                db_engine: Some("sqlite".to_string()),
                db_version: None,
                db_name: None,
            })
            .expect("add sqlite project");

        assert_eq!(sqlite_proj.db_engine, None);
        assert_eq!(sqlite_proj.db_version, None);
        assert_eq!(sqlite_proj.db_name, None);

        // Missing db_version for managed engine is rejected.
        let err = registry
            .update_project(
                sqlite_proj.id,
                UpdateProject {
                    name: sqlite_proj.name.clone(),
                    domain: sqlite_proj.domain.clone(),
                    protocol: sqlite_proj.protocol.clone(),
                    root_path: sqlite_dir.clone(),
                    public_subfolder: None,
                    php_version: valid_php.clone(),
                    db_engine: Some("mysql".to_string()),
                    db_version: None,
                    db_name: None,
                },
            )
            .expect_err("missing db_version should fail");
        assert!(matches!(err, RegistryError::MissingDbVersion(_)));

        // Unsupported MySQL version is rejected.
        let err = registry
            .update_project(
                sqlite_proj.id,
                UpdateProject {
                    name: sqlite_proj.name,
                    domain: sqlite_proj.domain,
                    protocol: sqlite_proj.protocol,
                    root_path: sqlite_dir,
                    public_subfolder: None,
                    php_version: valid_php,
                    db_engine: Some("mysql".to_string()),
                    db_version: Some("5.5.0".to_string()),
                    db_name: None,
                },
            )
            .expect_err("unsupported mysql version should fail");
        assert!(matches!(err, RegistryError::UnsupportedDbVersion { .. }));

        (mysql_proj.id, mariadb_proj.id)
    };

    // Reopen database and confirm DB fields survived.
    let reopened =
        ProjectRegistry::open_with_target(&db_path, "linux-x86_64").expect("reopen registry");
    let mysql_after = reopened
        .get_project(mysql_id)
        .expect("get mysql")
        .expect("mysql exists");
    let mariadb_after = reopened
        .get_project(mariadb_id)
        .expect("get mariadb")
        .expect("mariadb exists");

    assert_eq!(mysql_after.db_engine.as_deref(), Some("mysql"));
    assert_eq!(mysql_after.db_version.as_deref(), Some("8.4.13.1"));
    assert_eq!(mysql_after.db_name.as_deref(), Some("my_laravel_shop"));
    assert_eq!(mariadb_after.db_engine.as_deref(), Some("mariadb"));
    assert_eq!(mariadb_after.db_version.as_deref(), Some("11.8.10"));
    assert_eq!(mariadb_after.db_name.as_deref(), Some("custom_maria_db"));
}

#[test]
fn persistent_db_port_allocation_prefers_3306_when_free_and_survives_reopen() {
    let temp = TempDir::new("db-ports");
    let db_path = temp.path().join("phlox.db");
    let host_3306_free = std::net::TcpListener::bind(("127.0.0.1", 3306)).is_ok()
        && std::net::TcpListener::bind(("0.0.0.0", 3306)).is_ok();

    let (port_84, port_80, port_maria, port_pg) = {
        let registry = ProjectRegistry::open(&db_path).expect("open registry");

        let p84 = registry
            .get_or_allocate_db_port("mysql", "8.4.13.1")
            .expect("allocate mysql 8.4 port");
        let p80 = registry
            .get_or_allocate_db_port("mysql", "8.0.46")
            .expect("allocate mysql 8.0 port");
        let pmaria = registry
            .get_or_allocate_db_port("mariadb", "11.8.10")
            .expect("allocate mariadb 11.8 port");
        let ppg = registry
            .get_or_allocate_db_port("postgresql", "18.7.0")
            .expect("allocate postgres 18.7 port");

        if host_3306_free {
            assert_eq!(p84, 3306);
        } else {
            assert_ne!(p84, 3306);
        }

        // Subsequent instances must never collide with 3306 (if taken), 33060, or 5432.
        for port in [p80, pmaria, ppg] {
            assert_ne!(port, 3306);
            assert_ne!(port, 33060);
            assert_ne!(port, 5432);
            assert!(port > 0);
        }

        // All allocated ports must be distinct.
        assert_ne!(p84, p80);
        assert_ne!(p84, pmaria);
        assert_ne!(p80, pmaria);
        assert_ne!(p84, ppg);

        // Idempotent within same connection.
        assert_eq!(
            registry
                .get_or_allocate_db_port("mysql", "8.4.13.1")
                .expect("re-read mysql 8.4 port"),
            p84
        );

        (p84, p80, pmaria, ppg)
    };

    // Reopen SQLite DB (simulating Phlox restart) and verify ports remain unchanged.
    let reopened = ProjectRegistry::open(&db_path).expect("reopen registry");

    assert_eq!(
        reopened
            .get_or_allocate_db_port("mysql", "8.4.13.1")
            .expect("reopen mysql 8.4 port"),
        port_84
    );
    assert_eq!(
        reopened
            .get_or_allocate_db_port("mysql", "8.0.46")
            .expect("reopen mysql 8.0 port"),
        port_80
    );
    assert_eq!(
        reopened
            .get_or_allocate_db_port("mariadb", "11.8.10")
            .expect("reopen mariadb 11.8 port"),
        port_maria
    );
    assert_eq!(
        reopened
            .get_or_allocate_db_port("postgresql", "18.7.0")
            .expect("reopen postgres 18.7 port"),
        port_pg
    );

    let instances = reopened.list_db_instances().expect("list db instances");
    assert_eq!(instances.len(), 4);
}

#[test]
fn migrates_v1_database_without_db_name_or_database_instances() {
    let temp = TempDir::new("v1-migration");
    let db_path = temp.path().join("phlox.db");
    let site_dir = temp.path().join("legacy-site");
    fs::create_dir_all(&site_dir).expect("create site_dir");
    let canonical = fs::canonicalize(&site_dir).expect("canonicalize site_dir");

    // Seed a v1 SQLite database lacking `db_name` and `database_instances`.
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        conn.execute_batch(
            "CREATE TABLE projects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                domain TEXT NOT NULL UNIQUE,
                protocol TEXT NOT NULL DEFAULT 'http',
                root_path TEXT NOT NULL UNIQUE,
                public_subfolder TEXT,
                php_version TEXT NOT NULL,
                db_engine TEXT,
                db_version TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            PRAGMA user_version = 1;",
        )
        .expect("create v1 schema");

        conn.execute(
            "INSERT INTO projects (
                name, slug, domain, protocol, root_path, public_subfolder,
                php_version, db_engine, db_version, created_at, updated_at
            ) VALUES ('Legacy', 'legacy', 'legacy.test', 'http', ?1, NULL, '8.4.23', NULL, NULL, 100, 100)",
            rusqlite::params![canonical.to_str().unwrap()],
        )
        .expect("insert v1 project");
    }

    let registry = ProjectRegistry::open(&db_path).expect("open migrated registry");
    let projects = registry.list_projects().expect("list migrated projects");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].slug, "legacy");
    assert_eq!(projects[0].db_name, None);

    let port = registry
        .get_or_allocate_db_port("mysql", "8.4.13.1")
        .expect("allocate port on migrated db");
    assert!(port > 0);

    // Explicit custom port update and reset to default.
    let custom_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind custom port");
    let custom_port = custom_listener.local_addr().expect("addr").port();
    drop(custom_listener);

    let updated = registry
        .set_db_port("mysql", "8.4.13.1", custom_port)
        .expect("set custom mysql port");
    assert_eq!(updated, custom_port);
    assert_eq!(
        registry
            .get_or_allocate_db_port("mysql", "8.4.13.1")
            .expect("read custom mysql port"),
        custom_port
    );

    // Reject reserved Phlox infra ports (e.g. 80).
    assert!(registry.set_db_port("mysql", "8.4.13.1", 80).is_err());

    let reset_port = registry
        .reset_db_port_to_default("mysql", "8.4.13.1")
        .expect("reset mysql port to default");
    assert!(reset_port > 0);
}

#[test]
fn validates_postgres_versions_and_persists_ports_avoiding_5432() {
    let temp = TempDir::new("pg-registry");
    let db_path = temp.path().join("phlox.db");
    let pg_site = temp.path().join("pg-app");
    let bad_site = temp.path().join("pg-bad");

    fs::create_dir_all(&pg_site).expect("create pg site");
    fs::create_dir_all(&bad_site).expect("create bad site");

    let (project_id, port_18, port_17) = {
        let registry =
            ProjectRegistry::open_with_target(&db_path, "macos-aarch64").expect("open registry");

        assert_eq!(
            registry.available_postgres_versions(),
            &["18.7.0", "17.12.0"]
        );

        let created = registry
            .add_project(NewProject {
                name: Some("Analytics API".to_string()),
                domain: None,
                protocol: None,
                root_path: pg_site.clone(),
                public_subfolder: None,
                php_version: "8.4.23".to_string(),
                db_engine: Some("postgres".to_string()),
                db_version: Some("18.7.0".to_string()),
                db_name: None,
            })
            .expect("add postgres project");

        assert_eq!(created.db_engine.as_deref(), Some("postgresql"));
        assert_eq!(created.db_version.as_deref(), Some("18.7.0"));
        assert_eq!(created.db_name.as_deref(), Some("analytics_api"));

        let unsupported = registry.add_project(NewProject {
            name: Some("Unsupported PG".to_string()),
            domain: None,
            protocol: None,
            root_path: bad_site.clone(),
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            db_engine: Some("postgresql".to_string()),
            db_version: Some("12.0.0".to_string()),
            db_name: None,
        });
        assert!(matches!(
            unsupported,
            Err(RegistryError::UnsupportedDbVersion { .. })
        ));

        let p18 = registry
            .get_or_allocate_db_port("postgresql", "18.7.0")
            .expect("allocate pg 18.7.0 port");
        let p18_alias = registry
            .get_or_allocate_db_port("postgres", "18.7.0")
            .expect("allocate pg 18.7.0 port via alias");
        let p17 = registry
            .get_or_allocate_db_port("postgresql", "17.12.0")
            .expect("allocate pg 17.12.0 port");

        assert_eq!(p18, p18_alias);
        assert_ne!(p18, 5432);
        assert_ne!(p18, 3306);
        assert_ne!(p17, 5432);
        assert_ne!(p17, 3306);
        assert_ne!(p18, p17);

        (created.id, p18, p17)
    };

    let reopened =
        ProjectRegistry::open_with_target(&db_path, "macos-aarch64").expect("reopen registry");
    let loaded = reopened
        .get_project(project_id)
        .expect("get postgres project")
        .expect("postgres project exists");

    assert_eq!(loaded.db_engine.as_deref(), Some("postgresql"));
    assert_eq!(loaded.db_version.as_deref(), Some("18.7.0"));
    assert_eq!(loaded.db_name.as_deref(), Some("analytics_api"));
    assert_eq!(
        reopened
            .get_or_allocate_db_port("postgresql", "18.7.0")
            .expect("persisted pg 18.7.0 port"),
        port_18
    );
    assert_eq!(
        reopened
            .get_or_allocate_db_port("postgresql", "17.12.0")
            .expect("persisted pg 17.12.0 port"),
        port_17
    );
}
