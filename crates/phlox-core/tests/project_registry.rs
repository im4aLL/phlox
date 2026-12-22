//! Integration tests for the SQLite project registry, auto-detection, and validation.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use phlox_core::{
    default_project_name, detect_public_subfolder, load_projects_ui_state, resolve_ui_state_path,
    save_projects_ui_state, ui_state_path_from_phlox_dir, NewProject, ProjectListFilter,
    ProjectRegistry, ProjectSortMode, ProjectsUiState, RegistryError, UpdateProject,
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
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                    composer_version: None,
                    web_server: phlox_core::WebServer::Apache,
                    db_engine: None,
                    db_version: None,
                    db_name: None,
                    group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: Some("mysql".to_string()),
                db_version: Some("8.4.13.1".to_string()),
                db_name: None,
                group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: Some("MariaDB".to_string()),
                db_version: Some("11.8.10".to_string()),
                db_name: Some("custom_maria_db".to_string()),
                group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: Some("sqlite".to_string()),
                db_version: None,
                db_name: None,
                group_id: None,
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
                    composer_version: None,
                    web_server: phlox_core::WebServer::Apache,
                    db_engine: Some("mysql".to_string()),
                    db_version: None,
                    db_name: None,
                    group_id: None,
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
                    composer_version: None,
                    web_server: phlox_core::WebServer::Apache,
                    db_engine: Some("mysql".to_string()),
                    db_version: Some("5.5.0".to_string()),
                    db_name: None,
                    group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: Some("postgres".to_string()),
                db_version: Some("18.7.0".to_string()),
                db_name: None,
                group_id: None,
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
            composer_version: None,
            web_server: None,
            db_engine: Some("postgresql".to_string()),
            db_version: Some("12.0.0".to_string()),
            db_name: None,
            group_id: None,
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

#[test]
fn migrates_v2_database_to_v3_with_groups_and_ordering_columns() {
    let temp = TempDir::new("v2-migration");
    let db_path = temp.path().join("phlox.db");
    let site_dir = temp.path().join("v2-site");
    fs::create_dir_all(&site_dir).expect("create site_dir");
    let canonical = fs::canonicalize(&site_dir).expect("canonicalize site_dir");

    // Seed a v2 SQLite database lacking `project_groups` and the v3 project columns.
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        conn.execute_batch(
            "CREATE TABLE projects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                domain TEXT NOT NULL UNIQUE,
                protocol TEXT NOT NULL DEFAULT 'http' CHECK (protocol IN ('http', 'https')),
                root_path TEXT NOT NULL UNIQUE,
                public_subfolder TEXT,
                php_version TEXT NOT NULL,
                db_engine TEXT,
                db_version TEXT,
                db_name TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE database_instances (
                engine TEXT NOT NULL,
                version TEXT NOT NULL,
                port INTEGER NOT NULL UNIQUE CHECK (port > 0 AND port <= 65535),
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (engine, version)
            );
            PRAGMA user_version = 2;",
        )
        .expect("create v2 schema");

        conn.execute(
            "INSERT INTO projects (
                name, slug, domain, protocol, root_path, public_subfolder,
                php_version, db_engine, db_version, db_name, created_at, updated_at
            ) VALUES ('V2 App', 'v2-app', 'v2-app.test', 'http', ?1, NULL, '8.4.23', NULL, NULL, NULL, 200, 200)",
            rusqlite::params![canonical.to_str().unwrap()],
        )
        .expect("insert v2 project");
    }

    let registry = ProjectRegistry::open(&db_path).expect("open migrated v3 registry");
    let projects = registry.list_projects().expect("list migrated projects");

    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].slug, "v2-app");
    assert_eq!(projects[0].group_id, None);
    assert_eq!(projects[0].sort_order, 0);
    assert!(!projects[0].is_pinned);
    assert_eq!(projects[0].last_started_at, None);

    assert!(registry.list_groups().expect("list groups").is_empty());
    let group = registry
        .create_group("Client Work")
        .expect("create group on migrated db");
    assert_eq!(group.name, "Client Work");

    // Assign migrated project to the group, then delete the group and verify ON DELETE SET NULL.
    let assigned = registry
        .set_project_group(projects[0].id, Some(group.id))
        .expect("assign migrated project to group");
    assert_eq!(assigned.group_id, Some(group.id));

    assert!(registry.delete_group(group.id).expect("delete migrated group"));

    let after_delete = registry
        .get_project(projects[0].id)
        .expect("get migrated project after group delete")
        .expect("migrated project still exists");
    assert_eq!(after_delete.group_id, None);
    assert_eq!(after_delete.composer_version, None);

    drop(registry);

    let conn = rusqlite::Connection::open(&db_path).expect("reopen raw sqlite");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read user_version");
    assert_eq!(version, 7);
}

#[test]
fn group_crud_validation_reordering_and_delete_ungroups_projects() {
    let temp = TempDir::new("group-crud");
    let db_path = temp.path().join("phlox.db");
    let site_dir = temp.path().join("client-site");
    fs::create_dir_all(&site_dir).expect("create site_dir");

    let (alpha_id, beta_id, project_id) = {
        let registry = ProjectRegistry::open(&db_path).expect("open registry");
        let php_ver = default_php_version(&registry);

        assert!(matches!(
            registry.create_group("   "),
            Err(RegistryError::EmptyGroupName)
        ));

        let alpha = registry.create_group("  Clients  ").expect("create Clients");
        let beta = registry.create_group("Personal").expect("create Personal");
        let gamma = registry.create_group("Experiments").expect("create Experiments");

        assert_eq!(alpha.name, "Clients");
        assert_eq!(alpha.sort_order, 0);
        assert_eq!(beta.sort_order, 1);
        assert_eq!(gamma.sort_order, 2);

        // Case-insensitive duplicate rejection.
        assert!(matches!(
            registry.create_group("clients"),
            Err(RegistryError::DuplicateGroupName(_))
        ));

        // Rename validations.
        assert!(matches!(
            registry.rename_group(9999, "Missing"),
            Err(RegistryError::GroupNotFound(9999))
        ));
        assert!(matches!(
            registry.rename_group(alpha.id, "  "),
            Err(RegistryError::EmptyGroupName)
        ));
        assert!(matches!(
            registry.rename_group(alpha.id, "personal"),
            Err(RegistryError::DuplicateGroupName(_))
        ));

        // Renaming to same name with different casing succeeds.
        let renamed = registry
            .rename_group(alpha.id, "Client Sites")
            .expect("rename group");
        assert_eq!(renamed.name, "Client Sites");

        // Reorder groups: gamma, beta, alpha.
        registry
            .reorder_groups(&[gamma.id, beta.id, alpha.id])
            .expect("reorder groups");

        let ordered = registry.list_groups().expect("list reordered groups");
        let ordered_ids: Vec<i64> = ordered.iter().map(|g| g.id).collect();
        assert_eq!(ordered_ids, vec![gamma.id, beta.id, alpha.id]);

        let project = registry
            .add_project(NewProject {
                name: Some("Client Site".to_string()),
                domain: None,
                protocol: None,
                root_path: site_dir.clone(),
                public_subfolder: None,
                php_version: php_ver,
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: Some(alpha.id),
            })
            .expect("add grouped project");
        assert_eq!(project.group_id, Some(alpha.id));

        (alpha.id, beta.id, project.id)
    };

    // Reopen and delete the group; ON DELETE SET NULL should ungroup the project.
    let reopened = ProjectRegistry::open(&db_path).expect("reopen registry");
    assert!(reopened.delete_group(alpha_id).expect("delete alpha group"));
    assert!(!reopened.delete_group(alpha_id).expect("delete missing group"));
    assert!(reopened.get_group(alpha_id).expect("get deleted group").is_none());
    assert!(reopened.get_group(beta_id).expect("get remaining group").is_some());

    let ungrouped = reopened
        .get_project(project_id)
        .expect("get project")
        .expect("project still exists");
    assert_eq!(ungrouped.group_id, None);
}

#[test]
fn project_group_assignment_pinning_reordering_and_last_started() {
    let temp = TempDir::new("project-ordering");
    let db_path = temp.path().join("phlox.db");
    let dir_a = temp.path().join("site-a");
    let dir_b = temp.path().join("site-b");
    let dir_c = temp.path().join("site-c");

    fs::create_dir_all(&dir_a).expect("create dir_a");
    fs::create_dir_all(&dir_b).expect("create dir_b");
    fs::create_dir_all(&dir_c).expect("create dir_c");

    let registry = ProjectRegistry::open(&db_path).expect("open registry");
    let php_ver = default_php_version(&registry);

    // Reject unknown group_id on add_project.
    let bad_group_add = registry.add_project(NewProject {
        name: Some("Bad Group".to_string()),
        domain: None,
        protocol: None,
        root_path: dir_a.clone(),
        public_subfolder: None,
        php_version: php_ver.clone(),
        composer_version: None,
        web_server: None,
        db_engine: None,
        db_version: None,
        db_name: None,
        group_id: Some(12345),
    });
    assert!(matches!(bad_group_add, Err(RegistryError::GroupNotFound(12345))));

    let group_one = registry.create_group("Work").expect("create group one");
    let group_two = registry.create_group("Play").expect("create group two");

    let proj_a = registry
        .add_project(NewProject {
            name: Some("Alpha".to_string()),
            domain: None,
            protocol: None,
            root_path: dir_a,
            public_subfolder: None,
            php_version: php_ver.clone(),
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: Some(group_one.id),
        })
        .expect("add proj_a");
    let proj_b = registry
        .add_project(NewProject {
            name: Some("Beta".to_string()),
            domain: None,
            protocol: None,
            root_path: dir_b,
            public_subfolder: None,
            php_version: php_ver.clone(),
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: Some(group_one.id),
        })
        .expect("add proj_b");
    let proj_c = registry
        .add_project(NewProject {
            name: Some("Gamma".to_string()),
            domain: None,
            protocol: None,
            root_path: dir_c,
            public_subfolder: None,
            php_version: php_ver,
            composer_version: None,
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
        })
        .expect("add proj_c");

    assert_eq!(proj_a.sort_order, 0);
    assert_eq!(proj_b.sort_order, 1);
    assert_eq!(proj_c.sort_order, 0);

    // Move proj_c into group_two and verify sort_order starts at 0 in destination group.
    let moved_c = registry
        .set_project_group(proj_c.id, Some(group_two.id))
        .expect("move proj_c to group_two");
    assert_eq!(moved_c.group_id, Some(group_two.id));
    assert_eq!(moved_c.sort_order, 0);

    // Reject unknown group_id on set_project_group.
    assert!(matches!(
        registry.set_project_group(proj_c.id, Some(9999)),
        Err(RegistryError::GroupNotFound(9999))
    ));

    // Reorder all projects: c, b, a.
    registry
        .reorder_projects(&[proj_c.id, proj_b.id, proj_a.id])
        .expect("reorder projects");

    let ordered_ids: Vec<i64> = registry
        .list_projects()
        .expect("list projects")
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(ordered_ids, vec![proj_c.id, proj_b.id, proj_a.id]);

    // Pinning proj_a moves it to the top of list_projects.
    let pinned_a = registry
        .toggle_project_pinned(proj_a.id)
        .expect("toggle pin on");
    assert!(pinned_a.is_pinned);

    let after_pin_ids: Vec<i64> = registry
        .list_projects()
        .expect("list projects after pin")
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(after_pin_ids, vec![proj_a.id, proj_c.id, proj_b.id]);

    let unpinned_a = registry
        .set_project_pinned(proj_a.id, false)
        .expect("unpin proj_a");
    assert!(!unpinned_a.is_pinned);

    // Touch last_started_at.
    assert_eq!(proj_b.last_started_at, None);
    registry
        .touch_project_last_started(proj_b.id)
        .expect("touch last_started_at");
    let touched_b = registry
        .get_project(proj_b.id)
        .expect("get touched project")
        .expect("project exists");
    assert!(touched_b.last_started_at.is_some_and(|ts| ts > 0));
}

#[test]
fn projects_ui_state_roundtrip_and_missing_file_default() {
    let temp = TempDir::new("ui-state");
    let phlox_dir = temp.path().join(".phlox");

    // Missing file returns default without creating directory or file.
    let default_state = load_projects_ui_state(&phlox_dir).expect("load default ui state");
    assert_eq!(default_state, ProjectsUiState::default());
    assert_eq!(default_state.selected_filter, ProjectListFilter::All);
    assert_eq!(default_state.sort_mode, ProjectSortMode::Manual);
    assert!(default_state.collapsed_group_ids.is_empty());
    assert!(!default_state.ungrouped_collapsed);
    assert!(!ui_state_path_from_phlox_dir(&phlox_dir).exists());

    assert_eq!(
        resolve_ui_state_path(Some(&phlox_dir)).expect("resolve override ui state path"),
        phlox_dir.join("ui-state.json")
    );

    let mut collapsed = BTreeSet::new();
    collapsed.insert(3);
    collapsed.insert(7);

    let custom = ProjectsUiState {
        selected_filter: ProjectListFilter::Group(7),
        sort_mode: ProjectSortMode::RecentlyStarted,
        collapsed_group_ids: collapsed,
        ungrouped_collapsed: true,
    };

    save_projects_ui_state(&phlox_dir, &custom).expect("save ui state");
    assert!(ui_state_path_from_phlox_dir(&phlox_dir).is_file());

    let reloaded = load_projects_ui_state(&phlox_dir).expect("reload ui state");
    assert_eq!(reloaded, custom);

    assert_eq!(ProjectSortMode::ALL.len(), 4);
    for mode in ProjectSortMode::ALL {
        assert!(!mode.label().is_empty());
    }
}

#[test]
fn composer_version_persists_validates_and_tracks_runtime_usage() {
    let temp = TempDir::new("composer-version");
    let db_path = temp.path().join("phlox.db");
    let proj_dir = temp.path().join("legacy-php56");
    fs::create_dir_all(&proj_dir).expect("create project dir");

    let registry = ProjectRegistry::open(&db_path).expect("open registry");
    let php_ver = default_php_version(&registry);

    assert_eq!(
        registry.available_composer_versions(),
        &["2.11.3", "2.2.34", "1.10.28"]
    );

    // Rejects unknown Composer version.
    let err = registry
        .add_project(NewProject {
            name: Some("Legacy".to_string()),
            domain: None,
            protocol: None,
            root_path: proj_dir.clone(),
            public_subfolder: None,
            php_version: php_ver.clone(),
            composer_version: Some("9.9.9".to_string()),
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
        })
        .expect_err("reject unknown composer version");
    assert!(matches!(err, RegistryError::UnsupportedComposerVersion { .. }));

    // Persists selected Composer 2.2.34 and reports runtime usage.
    let added = registry
        .add_project(NewProject {
            name: Some("Legacy".to_string()),
            domain: None,
            protocol: None,
            root_path: proj_dir.clone(),
            public_subfolder: None,
            php_version: php_ver.clone(),
            composer_version: Some("2.2.34".to_string()),
            web_server: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
        })
        .expect("add project with composer 2.2.34");
    assert_eq!(added.composer_version.as_deref(), Some("2.2.34"));

    let refs = phlox_core::projects_referencing_runtime(
        phlox_core::RuntimeKind::Composer,
        "2.2.34",
        std::slice::from_ref(&added),
    );
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].project_id, added.id);

    // Updating to None switches back to machine default composer.
    let updated = registry
        .update_project(
            added.id,
            UpdateProject {
                name: added.name.clone(),
                domain: added.domain.clone(),
                protocol: added.protocol.clone(),
                root_path: added.root_path.clone(),
                public_subfolder: added.public_subfolder.clone(),
                php_version: added.php_version.clone(),
                composer_version: None,
                web_server: phlox_core::WebServer::Apache,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            },
        )
        .expect("update project to system default composer");
    assert_eq!(updated.composer_version, None);
}

#[test]
fn migrates_v5_auxiliary_services_table_to_v6_with_memory_mb() {
    let temp = TempDir::new("migrate-v5-to-v6");
    let db_path = temp.path.join("phlox.db");

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw v5 sqlite");
        conn.execute_batch(
            "CREATE TABLE auxiliary_services (
                service_id TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL DEFAULT 0,
                autostart INTEGER NOT NULL DEFAULT 0,
                primary_port INTEGER NOT NULL CHECK (primary_port > 0 AND primary_port <= 65535),
                secondary_port INTEGER CHECK (secondary_port IS NULL OR (secondary_port > 0 AND secondary_port <= 65535)),
                expose_https INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO auxiliary_services (
                service_id, enabled, autostart, primary_port, secondary_port, expose_https, created_at, updated_at
            ) VALUES ('memcached', 1, 0, 11222, NULL, 0, 1000, 1000);
            PRAGMA user_version = 5;",
        )
        .expect("seed v5 schema");
    }

    let registry = ProjectRegistry::open(&db_path).expect("open and migrate to v6");
    let mc = registry
        .get_auxiliary_service_config(phlox_core::AuxiliaryServiceId::Memcached)
        .expect("read migrated memcached config");
    assert!(mc.enabled);
    assert_eq!(mc.primary_port, 11222);
    assert_eq!(mc.memory_mb, None);
    assert_eq!(
        mc.memcached_memory_mb(),
        phlox_core::DEFAULT_MEMCACHED_MEMORY_MB
    );
    drop(registry);

    let conn = rusqlite::Connection::open(&db_path).expect("reopen raw sqlite");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read user_version");
    assert_eq!(version, 7);
}

#[test]
fn migrates_v6_projects_table_to_v7_defaulting_web_server_to_apache() {
    let temp = TempDir::new("migrate-v6-to-v7");
    let db_path = temp.path.join("phlox.db");
    let site_dir = temp.path.join("legacy-site");
    std::fs::create_dir_all(&site_dir).expect("create site dir");
    let canonical_site = std::fs::canonicalize(&site_dir).expect("canonicalize site dir");

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw v6 sqlite");
        conn.execute_batch(
            "CREATE TABLE project_groups (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE projects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                domain TEXT NOT NULL UNIQUE,
                protocol TEXT NOT NULL DEFAULT 'http' CHECK (protocol IN ('http', 'https')),
                root_path TEXT NOT NULL UNIQUE,
                public_subfolder TEXT,
                php_version TEXT NOT NULL,
                composer_version TEXT,
                db_engine TEXT,
                db_version TEXT,
                db_name TEXT,
                group_id INTEGER REFERENCES project_groups(id) ON DELETE SET NULL,
                sort_order INTEGER NOT NULL DEFAULT 0,
                is_pinned INTEGER NOT NULL DEFAULT 0,
                last_started_at INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            PRAGMA user_version = 6;",
        )
        .expect("seed v6 schema");
        conn.execute(
            "INSERT INTO projects (
                name, slug, domain, protocol, root_path, php_version, created_at, updated_at
            ) VALUES ('Legacy', 'legacy', 'legacy.test', 'http', ?1, '8.4.23', 1000, 1000)",
            rusqlite::params![canonical_site.to_str().expect("utf8 path")],
        )
        .expect("insert legacy project");
    }

    let registry = ProjectRegistry::open_with_target(&db_path, "macos-aarch64")
        .expect("open and migrate to v7");
    let projects = registry.list_projects().expect("list migrated projects");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].web_server, phlox_core::WebServer::Apache);

    let updated = registry
        .update_project(
            projects[0].id,
            UpdateProject {
                name: projects[0].name.clone(),
                domain: projects[0].domain.clone(),
                protocol: projects[0].protocol.clone(),
                web_server: phlox_core::WebServer::Nginx,
                root_path: projects[0].root_path.clone(),
                public_subfolder: projects[0].public_subfolder.clone(),
                php_version: projects[0].php_version.clone(),
                composer_version: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            },
        )
        .expect("switch project web_server to nginx");
    assert_eq!(updated.web_server, phlox_core::WebServer::Nginx);

    drop(registry);

    let conn = rusqlite::Connection::open(&db_path).expect("reopen raw sqlite");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read user_version");
    assert_eq!(version, 7);
}
