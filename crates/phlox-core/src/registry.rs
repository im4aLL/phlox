//! SQLite-backed project registry (`~/.phlox/phlox.db`) and CRUD operations.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::catalog::{current_target, RuntimeCatalog};
use crate::paths::{ensure_parent_dir, resolve_db_path};
use crate::project::{
    canonicalize_root_path, default_domain_for_slug, default_project_name, is_reserved_domain,
    normalize_domain, normalize_protocol, normalize_public_subfolder, slugify, NewProject, Project,
    RegistryError, UpdateProject, DEFAULT_PROTOCOL, PROTOCOL_HTTP, PROTOCOL_HTTPS,
};

/// Current SQLite schema version stored in `PRAGMA user_version`.
const SCHEMA_VERSION: u32 = 1;

/// Busy timeout applied to SQLite connections so GUI, daemon, and CLI shims coexist safely.
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// SQLite-backed registry managing Phlox PHP project definitions.
pub struct ProjectRegistry {
    conn: Connection,
    target: String,
    allowed_php_versions: Vec<String>,
}

impl ProjectRegistry {
    /// Opens or creates the SQLite project registry at the default path (`~/.phlox/phlox.db`
    /// or `PHLOX_DB_PATH` if set).
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if path resolution, directory creation, SQLite initialization,
    /// or runtime catalog loading fails.
    pub fn open_default() -> Result<Self, RegistryError> {
        let db_path = resolve_db_path(None)?;

        Self::open(&db_path)
    }

    /// Opens or creates the SQLite project registry at `db_path` for the current host platform.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if parent directory creation, SQLite initialization, or
    /// catalog loading fails.
    pub fn open(db_path: &Path) -> Result<Self, RegistryError> {
        let target = current_target()?;

        Self::open_with_target(db_path, target)
    }

    /// Opens or creates the SQLite project registry at `db_path` bounded by PHP versions for `target`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if directory creation, SQLite initialization, or catalog loading fails.
    pub fn open_with_target(db_path: &Path, target: &str) -> Result<Self, RegistryError> {
        ensure_parent_dir(db_path)?;

        let conn = Connection::open(db_path)?;

        Self::from_connection(conn, target)
    }

    /// Opens an isolated in-memory SQLite project registry for tests.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if SQLite initialization or catalog loading fails.
    pub fn open_in_memory() -> Result<Self, RegistryError> {
        let target = current_target()?;
        let conn = Connection::open_in_memory()?;

        Self::from_connection(conn, target)
    }

    /// Returns the catalog PHP versions available for this registry's target platform.
    pub fn available_php_versions(&self) -> &[String] {
        &self.allowed_php_versions
    }

    /// Returns the target platform identifier used to validate PHP versions.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Lists all registered projects ordered case-insensitively by name, then by ID.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the query fails.
    pub fn list_projects(&self) -> Result<Vec<Project>, RegistryError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, slug, domain, protocol, root_path, public_subfolder,
                    php_version, db_engine, db_version, created_at, updated_at
             FROM projects
             ORDER BY name COLLATE NOCASE ASC, id ASC",
        )?;

        let rows = stmt.query_map([], map_project_row)?;
        let mut projects = Vec::new();

        for row in rows {
            projects.push(row?);
        }

        Ok(projects)
    }

    /// Fetches a single registered project by its ID, returning `None` if it does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the query fails.
    pub fn get_project(&self, id: i64) -> Result<Option<Project>, RegistryError> {
        self.conn
            .query_row(
                "SELECT id, name, slug, domain, protocol, root_path, public_subfolder,
                        php_version, db_engine, db_version, created_at, updated_at
                 FROM projects
                 WHERE id = ?1",
                params![id],
                map_project_row,
            )
            .optional()
            .map_err(RegistryError::from)
    }

    /// Validates and inserts a new project into the SQLite registry.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if `root_path` is invalid or already registered, `php_version`
    /// is unsupported for the target platform, `public_subfolder` is unsafe, or SQLite fails.
    pub fn add_project(&self, input: NewProject) -> Result<Project, RegistryError> {
        let canonical_root = canonicalize_root_path(&input.root_path)?;
        let root_path_str = path_to_utf8(&canonical_root)?;

        self.validate_php_version(&input.php_version)?;

        let public_subfolder = normalize_public_subfolder(input.public_subfolder.as_deref())?;
        let name = resolve_new_project_name(input.name.as_deref(), &canonical_root);
        let protocol = match input
            .protocol
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw_protocol) => normalize_protocol(raw_protocol)?,
            None => DEFAULT_PROTOCOL.to_string(),
        };

        if self.root_path_exists(&root_path_str, None)? {
            return Err(RegistryError::DuplicateRootPath(canonical_root));
        }

        let (slug, domain) = match input
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw_domain) => {
                let normalized_domain = normalize_domain(raw_domain)?;

                if self.domain_exists(&normalized_domain, None)? {
                    return Err(RegistryError::DuplicateDomain(normalized_domain));
                }

                let slug = self.allocate_unique_slug(&name)?;
                (slug, normalized_domain)
            }
            None => self.allocate_unique_slug_and_domain(&name)?,
        };
        let now = current_unix_timestamp();

        self.conn.execute(
            "INSERT INTO projects (
                name, slug, domain, protocol, root_path, public_subfolder,
                php_version, db_engine, db_version, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9)",
            params![
                name,
                slug,
                domain,
                protocol,
                root_path_str,
                public_subfolder,
                input.php_version,
                now,
                now,
            ],
        )?;

        let id = self.conn.last_insert_rowid();

        self.get_project(id)?
            .ok_or(RegistryError::ProjectNotFound(id))
    }

    /// Validates and updates an existing project's editable fields in the SQLite registry.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if the project does not exist, any field is invalid,
    /// `root_path` collides with another project, or SQLite fails.
    pub fn update_project(&self, id: i64, input: UpdateProject) -> Result<Project, RegistryError> {
        if self.get_project(id)?.is_none() {
            return Err(RegistryError::ProjectNotFound(id));
        }

        let name = input.name.trim();

        if name.is_empty() {
            return Err(RegistryError::EmptyProjectName);
        }

        let canonical_root = canonicalize_root_path(&input.root_path)?;
        let root_path_str = path_to_utf8(&canonical_root)?;
        let domain = normalize_domain(&input.domain)?;
        let protocol = normalize_protocol(&input.protocol)?;

        self.validate_php_version(&input.php_version)?;

        let public_subfolder = normalize_public_subfolder(input.public_subfolder.as_deref())?;

        if self.root_path_exists(&root_path_str, Some(id))? {
            return Err(RegistryError::DuplicateRootPath(canonical_root));
        }

        if self.domain_exists(&domain, Some(id))? {
            return Err(RegistryError::DuplicateDomain(domain));
        }

        let updated_at = current_unix_timestamp();

        self.conn.execute(
            "UPDATE projects
             SET name = ?1,
                 domain = ?2,
                 protocol = ?3,
                 root_path = ?4,
                 public_subfolder = ?5,
                 php_version = ?6,
                 updated_at = ?7
             WHERE id = ?8",
            params![
                name,
                domain,
                protocol,
                root_path_str,
                public_subfolder,
                input.php_version,
                updated_at,
                id,
            ],
        )?;

        self.get_project(id)?
            .ok_or(RegistryError::ProjectNotFound(id))
    }

    /// Updates only the `protocol` (`"http"` or `"https"`) for project `id`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::ProjectNotFound`] if no project matches `id`,
    /// [`RegistryError::InvalidProtocol`] if `protocol` is invalid, or [`RegistryError::Sqlite`]
    /// if the update fails.
    pub fn set_project_protocol(
        &self,
        id: i64,
        protocol: &str,
    ) -> Result<Project, RegistryError> {
        if self.get_project(id)?.is_none() {
            return Err(RegistryError::ProjectNotFound(id));
        }

        let normalized = normalize_protocol(protocol)?;
        let updated_at = current_unix_timestamp();

        self.conn.execute(
            "UPDATE projects
             SET protocol = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![normalized, updated_at, id],
        )?;

        self.get_project(id)?
            .ok_or(RegistryError::ProjectNotFound(id))
    }

    /// Toggles project `id` between `"http"` and `"https"` and returns the updated [`Project`].
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::ProjectNotFound`] if no project matches `id`, or
    /// [`RegistryError::Sqlite`] if the query or update fails.
    pub fn toggle_project_protocol(&self, id: i64) -> Result<Project, RegistryError> {
        let project = self
            .get_project(id)?
            .ok_or(RegistryError::ProjectNotFound(id))?;

        let next_protocol = if project.is_https() {
            PROTOCOL_HTTP
        } else {
            PROTOCOL_HTTPS
        };

        self.set_project_protocol(id, next_protocol)
    }

    /// Removes a project entry from the SQLite registry without touching any files on disk.
    ///
    /// Returns `Ok(true)` if a row was deleted, or `Ok(false)` if no project matched `id`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the delete query fails.
    pub fn remove_project(&self, id: i64) -> Result<bool, RegistryError> {
        let deleted = self
            .conn
            .execute("DELETE FROM projects WHERE id = ?1", params![id])?;

        Ok(deleted > 0)
    }

    /// Configures pragmas, initializes the schema, and binds catalog versions for `target`.
    fn from_connection(conn: Connection, target: &str) -> Result<Self, RegistryError> {
        configure_connection(&conn)?;
        initialize_schema(&conn)?;

        let catalog = RuntimeCatalog::embedded()?;
        let allowed_php_versions = catalog.available_php_versions(target);

        Ok(Self {
            conn,
            target: target.to_string(),
            allowed_php_versions,
        })
    }

    /// Verifies that `php_version` is present in the catalog for this registry's target.
    fn validate_php_version(&self, php_version: &str) -> Result<(), RegistryError> {
        if self.allowed_php_versions.iter().any(|v| v == php_version) {
            return Ok(());
        }

        Err(RegistryError::UnsupportedPhpVersion {
            version: php_version.to_string(),
            target: self.target.clone(),
        })
    }

    /// Checks whether `root_path` is already used by another project (optionally excluding `exclude_id`).
    fn root_path_exists(
        &self,
        root_path: &str,
        exclude_id: Option<i64>,
    ) -> Result<bool, RegistryError> {
        let count: i64 = match exclude_id {
            Some(id) => self.conn.query_row(
                "SELECT COUNT(1) FROM projects WHERE root_path = ?1 AND id != ?2",
                params![root_path, id],
                |row| row.get(0),
            )?,
            None => self.conn.query_row(
                "SELECT COUNT(1) FROM projects WHERE root_path = ?1",
                params![root_path],
                |row| row.get(0),
            )?,
        };

        Ok(count > 0)
    }

    /// Checks whether `domain` is already used by another project (optionally excluding `exclude_id`).
    fn domain_exists(&self, domain: &str, exclude_id: Option<i64>) -> Result<bool, RegistryError> {
        let count: i64 = match exclude_id {
            Some(id) => self.conn.query_row(
                "SELECT COUNT(1) FROM projects WHERE LOWER(domain) = LOWER(?1) AND id != ?2",
                params![domain, id],
                |row| row.get(0),
            )?,
            None => self.conn.query_row(
                "SELECT COUNT(1) FROM projects WHERE LOWER(domain) = LOWER(?1)",
                params![domain],
                |row| row.get(0),
            )?,
        };

        Ok(count > 0)
    }

    /// Generates a unique URL-safe slug for a new project with an explicit custom domain.
    fn allocate_unique_slug(&self, name: &str) -> Result<String, RegistryError> {
        let base_slug = slugify(name);
        let mut suffix: u32 = 1;

        loop {
            let candidate_slug = if suffix == 1 {
                base_slug.clone()
            } else {
                format!("{base_slug}-{suffix}")
            };

            let count: i64 = self.conn.query_row(
                "SELECT COUNT(1) FROM projects WHERE slug = ?1",
                params![candidate_slug],
                |row| row.get(0),
            )?;

            if count == 0 {
                return Ok(candidate_slug);
            }

            suffix += 1;
        }
    }

    /// Generates a unique slug and corresponding non-reserved default `.test` domain for a new project.
    fn allocate_unique_slug_and_domain(&self, name: &str) -> Result<(String, String), RegistryError> {
        let base_slug = slugify(name);
        let mut suffix: u32 = 1;

        loop {
            let candidate_slug = if suffix == 1 {
                base_slug.clone()
            } else {
                format!("{base_slug}-{suffix}")
            };

            let candidate_domain = default_domain_for_slug(&candidate_slug);

            if is_reserved_domain(&candidate_domain) {
                suffix += 1;
                continue;
            }

            let count: i64 = self.conn.query_row(
                "SELECT COUNT(1) FROM projects WHERE slug = ?1 OR LOWER(domain) = LOWER(?2)",
                params![candidate_slug, candidate_domain],
                |row| row.get(0),
            )?;

            if count == 0 {
                return Ok((candidate_slug, candidate_domain));
            }

            suffix += 1;
        }
    }
}

/// Applies SQLite connection pragmas (WAL mode, foreign keys, busy timeout).
fn configure_connection(conn: &Connection) -> Result<(), RegistryError> {
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");

    Ok(())
}

/// Creates the extensible `projects` table and records the schema version when uninitialized.
fn initialize_schema(conn: &Connection) -> Result<(), RegistryError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS projects (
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
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )?;

    let current_version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

    if current_version < SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }

    Ok(())
}

/// Maps a SQLite result row into a [`Project`] domain struct.
fn map_project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    let root_path_raw: String = row.get(5)?;

    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        slug: row.get(2)?,
        domain: row.get(3)?,
        protocol: row.get(4)?,
        root_path: PathBuf::from(root_path_raw),
        public_subfolder: row.get(6)?,
        php_version: row.get(7)?,
        db_engine: row.get(8)?,
        db_version: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

/// Resolves the final project name, falling back to the folder name when omitted or blank.
fn resolve_new_project_name(explicit: Option<&str>, canonical_root: &Path) -> String {
    if let Some(raw) = explicit {
        let trimmed = raw.trim();

        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    default_project_name(canonical_root)
}

/// Converts a canonicalized filesystem path into UTF-8 for SQLite storage.
fn path_to_utf8(path: &Path) -> Result<String, RegistryError> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| RegistryError::InvalidRootPath {
            path: path.to_path_buf(),
            reason: "path is not valid UTF-8".to_string(),
        })
}

/// Returns the current UTC timestamp in Unix epoch seconds.
fn current_unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}
