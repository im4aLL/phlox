//! SQLite-backed project registry (`~/.phlox/phlox.db`) and CRUD operations.

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::auxiliary::{AuxiliaryServiceConfig, AuxiliaryServiceId};
use crate::catalog::{current_target, RuntimeCatalog};
use crate::paths::{ensure_parent_dir, resolve_db_path};
use crate::project::{
    canonicalize_root_path, default_domain_for_slug, default_project_name, derive_db_name,
    is_reserved_domain, normalize_db_engine, normalize_db_name, normalize_domain,
    normalize_protocol, normalize_public_subfolder, slugify, DatabaseInstance, DbEngine,
    NewProject, Project, ProjectGroup, RegistryError, UpdateProject, WebServer, DEFAULT_PROTOCOL,
    PROTOCOL_HTTP, PROTOCOL_HTTPS,
};

/// Current SQLite schema version stored in `PRAGMA user_version`.
const SCHEMA_VERSION: u32 = 7;

/// Busy timeout applied to SQLite connections so GUI, daemon, and CLI shims coexist safely.
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Well-known host and Phlox service ports that auto-allocated fallback database ports avoid.
const RESERVED_DB_PORTS: &[u16] = &[80, 443, 1025, 2019, 3306, 5432, 6379, 8025, 11211, 18080, 18081, 33060, 53535];

/// Core Phlox web/DNS/auxiliary infrastructure ports that even user-selected database ports must avoid.
const RESERVED_INFRA_PORTS: &[u16] = &[80, 443, 1025, 2019, 6379, 8025, 11211, 18080, 18081, 53535];

/// Maximum attempts when requesting a free non-reserved loopback port from the OS.
const EPHEMERAL_PORT_MAX_ATTEMPTS: usize = 64;

/// SQLite-backed registry managing Phlox PHP project definitions and database port allocations.
pub struct ProjectRegistry {
    conn: Connection,
    target: String,
    allowed_php_versions: Vec<String>,
    allowed_composer_versions: Vec<String>,
    allowed_mysql_versions: Vec<String>,
    allowed_mariadb_versions: Vec<String>,
    allowed_postgres_versions: Vec<String>,
}

/// Validated and normalized `(db_engine, db_version, db_name)` tuple for a project.
type ResolvedDbConfig = (Option<String>, Option<String>, Option<String>);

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

        Self::from_connection(conn, target, db_path.parent())
    }

    /// Opens an isolated in-memory SQLite project registry for tests.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if SQLite initialization or catalog loading fails.
    pub fn open_in_memory() -> Result<Self, RegistryError> {
        let target = current_target()?;
        let conn = Connection::open_in_memory()?;

        Self::from_connection(conn, target, None)
    }

    /// Reloads the allowed PHP version list by merging built-in catalog versions with any
    /// user-defined custom PHP runtimes saved under `phlox_dir`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Catalog`] if reading or parsing the catalog fails.
    pub fn reload_available_php_versions(&mut self, phlox_dir: &Path) -> Result<(), RegistryError> {
        let catalog = RuntimeCatalog::embedded_for_phlox_dir(phlox_dir, &self.target)?;
        self.allowed_php_versions = catalog.available_php_versions(&self.target);

        Ok(())
    }

    /// Returns the catalog PHP versions available for this registry's target platform.
    pub fn available_php_versions(&self) -> &[String] {
        &self.allowed_php_versions
    }

    /// Returns the catalog Composer versions available in this registry, newest first.
    pub fn available_composer_versions(&self) -> &[String] {
        &self.allowed_composer_versions
    }

    /// Returns the catalog MySQL versions available for this registry's target platform.
    pub fn available_mysql_versions(&self) -> &[String] {
        &self.allowed_mysql_versions
    }

    /// Returns the catalog MariaDB versions available for this registry's target platform.
    pub fn available_mariadb_versions(&self) -> &[String] {
        &self.allowed_mariadb_versions
    }

    /// Returns the catalog PostgreSQL versions available for this registry's target platform.
    pub fn available_postgres_versions(&self) -> &[String] {
        &self.allowed_postgres_versions
    }

    /// Returns the target platform identifier used to validate runtime versions.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Lists all registered projects ordered by pinned state, manual sort order, name, then ID.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the query fails.
    pub fn list_projects(&self) -> Result<Vec<Project>, RegistryError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, slug, domain, protocol, root_path, public_subfolder,
                    php_version, composer_version, db_engine, db_version, db_name, group_id, sort_order,
                    is_pinned, last_started_at, created_at, updated_at, web_server
             FROM projects
             ORDER BY is_pinned DESC, sort_order ASC, name COLLATE NOCASE ASC, id ASC",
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
                        php_version, composer_version, db_engine, db_version, db_name, group_id, sort_order,
                        is_pinned, last_started_at, created_at, updated_at, web_server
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
        let composer_version = self.resolve_composer_version(input.composer_version.as_deref())?;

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

        self.ensure_group_exists(input.group_id)?;

        let (db_engine, db_version, db_name) = self.resolve_db_config(
            input.db_engine.as_deref(),
            input.db_version.as_deref(),
            input.db_name.as_deref(),
            &slug,
        )?;
        let sort_order = self.next_project_sort_order(input.group_id)?;
        let web_server = input.web_server.unwrap_or_default();
        let now = current_unix_timestamp();

        self.conn.execute(
            "INSERT INTO projects (
                name, slug, domain, protocol, web_server, root_path, public_subfolder,
                php_version, composer_version, db_engine, db_version, db_name, group_id, sort_order,
                created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                name,
                slug,
                domain,
                protocol,
                web_server.as_str(),
                root_path_str,
                public_subfolder,
                input.php_version,
                composer_version,
                db_engine,
                db_version,
                db_name,
                input.group_id,
                sort_order,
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
        let Some(existing) = self.get_project(id)? else {
            return Err(RegistryError::ProjectNotFound(id));
        };

        let name = input.name.trim();

        if name.is_empty() {
            return Err(RegistryError::EmptyProjectName);
        }

        let canonical_root = canonicalize_root_path(&input.root_path)?;
        let root_path_str = path_to_utf8(&canonical_root)?;
        let domain = normalize_domain(&input.domain)?;
        let protocol = normalize_protocol(&input.protocol)?;

        self.validate_php_version(&input.php_version)?;
        let composer_version = self.resolve_composer_version(input.composer_version.as_deref())?;

        let public_subfolder = normalize_public_subfolder(input.public_subfolder.as_deref())?;
        let (db_engine, db_version, db_name) = self.resolve_db_config(
            input.db_engine.as_deref(),
            input.db_version.as_deref(),
            input.db_name.as_deref(),
            &existing.slug,
        )?;

        self.ensure_group_exists(input.group_id)?;

        if self.root_path_exists(&root_path_str, Some(id))? {
            return Err(RegistryError::DuplicateRootPath(canonical_root));
        }

        if self.domain_exists(&domain, Some(id))? {
            return Err(RegistryError::DuplicateDomain(domain));
        }

        let sort_order = if existing.group_id != input.group_id {
            self.next_project_sort_order(input.group_id)?
        } else {
            existing.sort_order
        };
        let updated_at = current_unix_timestamp();

        self.conn.execute(
            "UPDATE projects
             SET name = ?1,
                 domain = ?2,
                 protocol = ?3,
                 web_server = ?4,
                 root_path = ?5,
                 public_subfolder = ?6,
                 php_version = ?7,
                 composer_version = ?8,
                 db_engine = ?9,
                 db_version = ?10,
                 db_name = ?11,
                 group_id = ?12,
                 sort_order = ?13,
                 updated_at = ?14
             WHERE id = ?15",
            params![
                name,
                domain,
                protocol,
                input.web_server.as_str(),
                root_path_str,
                public_subfolder,
                input.php_version,
                composer_version,
                db_engine,
                db_version,
                db_name,
                input.group_id,
                sort_order,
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
    pub fn set_project_protocol(&self, id: i64, protocol: &str) -> Result<Project, RegistryError> {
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

    /// Lists all user-defined project groups ordered by manual sort order, name, then ID.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the query fails.
    pub fn list_groups(&self) -> Result<Vec<ProjectGroup>, RegistryError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, sort_order, created_at, updated_at
             FROM project_groups
             ORDER BY sort_order ASC, name COLLATE NOCASE ASC, id ASC",
        )?;

        let rows = stmt.query_map([], map_group_row)?;
        let mut groups = Vec::new();

        for row in rows {
            groups.push(row?);
        }

        Ok(groups)
    }

    /// Fetches a single project group by its ID, returning `None` if it does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the query fails.
    pub fn get_group(&self, id: i64) -> Result<Option<ProjectGroup>, RegistryError> {
        self.conn
            .query_row(
                "SELECT id, name, sort_order, created_at, updated_at
                 FROM project_groups
                 WHERE id = ?1",
                params![id],
                map_group_row,
            )
            .optional()
            .map_err(RegistryError::from)
    }

    /// Creates a new project group with a unique case-insensitive name.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::EmptyGroupName`] if `name` is blank,
    /// [`RegistryError::DuplicateGroupName`] if another group uses the same name,
    /// or [`RegistryError::Sqlite`] if the insert fails.
    pub fn create_group(&self, name: &str) -> Result<ProjectGroup, RegistryError> {
        let trimmed = name.trim();

        if trimmed.is_empty() {
            return Err(RegistryError::EmptyGroupName);
        }

        if self.group_name_exists(trimmed, None)? {
            return Err(RegistryError::DuplicateGroupName(trimmed.to_string()));
        }

        let sort_order = self.next_group_sort_order()?;
        let now = current_unix_timestamp();

        self.conn.execute(
            "INSERT INTO project_groups (name, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![trimmed, sort_order, now, now],
        )?;

        let id = self.conn.last_insert_rowid();

        self.get_group(id)?.ok_or(RegistryError::GroupNotFound(id))
    }

    /// Renames an existing project group after validating uniqueness.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::GroupNotFound`] if `id` does not exist,
    /// [`RegistryError::EmptyGroupName`] if `name` is blank,
    /// [`RegistryError::DuplicateGroupName`] if another group uses the same name,
    /// or [`RegistryError::Sqlite`] if the update fails.
    pub fn rename_group(&self, id: i64, name: &str) -> Result<ProjectGroup, RegistryError> {
        if self.get_group(id)?.is_none() {
            return Err(RegistryError::GroupNotFound(id));
        }

        let trimmed = name.trim();

        if trimmed.is_empty() {
            return Err(RegistryError::EmptyGroupName);
        }

        if self.group_name_exists(trimmed, Some(id))? {
            return Err(RegistryError::DuplicateGroupName(trimmed.to_string()));
        }

        let updated_at = current_unix_timestamp();

        self.conn.execute(
            "UPDATE project_groups
             SET name = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![trimmed, updated_at, id],
        )?;

        self.get_group(id)?.ok_or(RegistryError::GroupNotFound(id))
    }

    /// Deletes a project group by ID; member projects are ungrouped via `ON DELETE SET NULL`.
    ///
    /// Returns `Ok(true)` if a row was deleted, or `Ok(false)` if no group matched `id`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the delete fails.
    pub fn delete_group(&self, id: i64) -> Result<bool, RegistryError> {
        let deleted = self
            .conn
            .execute("DELETE FROM project_groups WHERE id = ?1", params![id])?;

        Ok(deleted > 0)
    }

    /// Updates `sort_order` for each group ID in `ordered_ids` inside a single transaction.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the transaction or update fails.
    pub fn reorder_groups(&self, ordered_ids: &[i64]) -> Result<(), RegistryError> {
        let tx = self.conn.unchecked_transaction()?;
        let updated_at = current_unix_timestamp();

        for (idx, group_id) in ordered_ids.iter().enumerate() {
            tx.execute(
                "UPDATE project_groups
                 SET sort_order = ?1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![idx as i64, updated_at, group_id],
            )?;
        }

        tx.commit()?;

        Ok(())
    }

    /// Assigns `project_id` to `group_id` (or ungroups it when `None`).
    ///
    /// If the destination group differs from the project's current group, the project is placed
    /// at the end of the destination group's manual sort order.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::ProjectNotFound`] if `project_id` does not exist,
    /// [`RegistryError::GroupNotFound`] if `group_id` is `Some` and does not exist,
    /// or [`RegistryError::Sqlite`] if the update fails.
    pub fn set_project_group(
        &self,
        project_id: i64,
        group_id: Option<i64>,
    ) -> Result<Project, RegistryError> {
        let existing = self
            .get_project(project_id)?
            .ok_or(RegistryError::ProjectNotFound(project_id))?;

        self.ensure_group_exists(group_id)?;

        let sort_order = if existing.group_id != group_id {
            self.next_project_sort_order(group_id)?
        } else {
            existing.sort_order
        };
        let updated_at = current_unix_timestamp();

        self.conn.execute(
            "UPDATE projects
             SET group_id = ?1,
                 sort_order = ?2,
                 updated_at = ?3
             WHERE id = ?4",
            params![group_id, sort_order, updated_at, project_id],
        )?;

        self.get_project(project_id)?
            .ok_or(RegistryError::ProjectNotFound(project_id))
    }

    /// Sets the pinned state of `project_id` and returns the updated [`Project`].
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::ProjectNotFound`] if `project_id` does not exist,
    /// or [`RegistryError::Sqlite`] if the update fails.
    pub fn set_project_pinned(
        &self,
        project_id: i64,
        is_pinned: bool,
    ) -> Result<Project, RegistryError> {
        if self.get_project(project_id)?.is_none() {
            return Err(RegistryError::ProjectNotFound(project_id));
        }

        let updated_at = current_unix_timestamp();

        self.conn.execute(
            "UPDATE projects
             SET is_pinned = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![i64::from(is_pinned), updated_at, project_id],
        )?;

        self.get_project(project_id)?
            .ok_or(RegistryError::ProjectNotFound(project_id))
    }

    /// Toggles the pinned state of `project_id` and returns the updated [`Project`].
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::ProjectNotFound`] if `project_id` does not exist,
    /// or [`RegistryError::Sqlite`] if the query or update fails.
    pub fn toggle_project_pinned(&self, project_id: i64) -> Result<Project, RegistryError> {
        let project = self
            .get_project(project_id)?
            .ok_or(RegistryError::ProjectNotFound(project_id))?;

        self.set_project_pinned(project_id, !project.is_pinned)
    }

    /// Updates `sort_order` for each project ID in `ordered_ids` inside a single transaction.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the transaction or update fails.
    pub fn reorder_projects(&self, ordered_ids: &[i64]) -> Result<(), RegistryError> {
        let tx = self.conn.unchecked_transaction()?;
        let updated_at = current_unix_timestamp();

        for (idx, project_id) in ordered_ids.iter().enumerate() {
            tx.execute(
                "UPDATE projects
                 SET sort_order = ?1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![idx as i64, updated_at, project_id],
            )?;
        }

        tx.commit()?;

        Ok(())
    }

    /// Records the current Unix timestamp as `last_started_at` for `project_id`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the update fails.
    pub fn touch_project_last_started(&self, project_id: i64) -> Result<(), RegistryError> {
        let now = current_unix_timestamp();

        self.conn.execute(
            "UPDATE projects
             SET last_started_at = ?1
             WHERE id = ?2",
            params![now, project_id],
        )?;

        Ok(())
    }

    /// Fetches the persisted [`DatabaseInstance`] port allocation for `(engine, version)`, if any.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::InvalidDbEngine`] or [`RegistryError::Sqlite`] on failure.
    pub fn get_db_instance(
        &self,
        engine: &str,
        version: &str,
    ) -> Result<Option<DatabaseInstance>, RegistryError> {
        let Some(parsed_engine) = normalize_db_engine(Some(engine))? else {
            return Err(RegistryError::InvalidDbEngine(engine.to_string()));
        };

        let trimmed_version = version.trim();

        self.conn
            .query_row(
                "SELECT engine, version, port, created_at, updated_at
                 FROM database_instances
                 WHERE engine = ?1 AND version = ?2",
                params![parsed_engine.as_str(), trimmed_version],
                map_db_instance_row,
            )
            .optional()
            .map_err(RegistryError::from)
    }

    /// Lists all persisted database instance port allocations ordered by engine and version.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if the query fails.
    pub fn list_db_instances(&self) -> Result<Vec<DatabaseInstance>, RegistryError> {
        let mut stmt = self.conn.prepare(
            "SELECT engine, version, port, created_at, updated_at
             FROM database_instances
             ORDER BY engine ASC, version ASC",
        )?;

        let rows = stmt.query_map([], map_db_instance_row)?;
        let mut instances = Vec::new();

        for row in rows {
            instances.push(row?);
        }

        Ok(instances)
    }

    /// Returns the persisted TCP port for `(engine, version)`, allocating and saving a new free
    /// loopback port on first use.
    ///
    /// For MySQL and MariaDB, defaults to `3306` when it is free on the host and not already
    /// assigned to another Phlox database instance; otherwise allocates a free ephemeral port.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if `engine` or `version` is invalid, no free port can be bound,
    /// or SQLite persistence fails.
    pub fn get_or_allocate_db_port(
        &self,
        engine: &str,
        version: &str,
    ) -> Result<u16, RegistryError> {
        let Some(parsed_engine) = normalize_db_engine(Some(engine))? else {
            return Err(RegistryError::InvalidDbEngine(engine.to_string()));
        };

        let trimmed_version = version.trim();

        if trimmed_version.is_empty() {
            return Err(RegistryError::MissingDbVersion(
                parsed_engine.as_str().to_string(),
            ));
        }

        if let Some(existing) = self.get_db_instance(parsed_engine.as_str(), trimmed_version)? {
            return Ok(existing.port);
        }

        let allocated_ports = self.allocated_db_ports()?;
        let port = allocate_free_db_port(parsed_engine, trimmed_version, &allocated_ports)?;
        let now = current_unix_timestamp();

        self.conn.execute(
            "INSERT OR IGNORE INTO database_instances (engine, version, port, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![parsed_engine.as_str(), trimmed_version, i64::from(port), now, now],
        )?;

        let saved = self
            .get_db_instance(parsed_engine.as_str(), trimmed_version)?
            .ok_or_else(|| RegistryError::PortAllocationFailed {
                engine: parsed_engine.as_str().to_string(),
                version: trimmed_version.to_string(),
                reason: "persisted database instance row was not found after insert".to_string(),
            })?;

        Ok(saved.port)
    }

    /// Persists an explicit TCP `port` for `(engine, version)` after checking for Phlox
    /// infrastructure port collisions and duplicate database instance assignments.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if `engine` or `version` is invalid, `port` is `0`, `port`
    /// collides with Phlox HTTP/HTTPS/DNS ports or another database instance, or SQLite fails.
    pub fn set_db_port(
        &self,
        engine: &str,
        version: &str,
        port: u16,
    ) -> Result<u16, RegistryError> {
        let Some(parsed_engine) = normalize_db_engine(Some(engine))? else {
            return Err(RegistryError::InvalidDbEngine(engine.to_string()));
        };

        let trimmed_version = version.trim();

        if trimmed_version.is_empty() {
            return Err(RegistryError::MissingDbVersion(
                parsed_engine.as_str().to_string(),
            ));
        }

        if port == 0 {
            return Err(RegistryError::PortAllocationFailed {
                engine: parsed_engine.as_str().to_string(),
                version: trimmed_version.to_string(),
                reason: "TCP port must be between 1 and 65535".to_string(),
            });
        }

        if RESERVED_INFRA_PORTS.contains(&port) {
            return Err(RegistryError::PortAllocationFailed {
                engine: parsed_engine.as_str().to_string(),
                version: trimmed_version.to_string(),
                reason: format!("port {port} is reserved for Phlox web/DNS services"),
            });
        }

        let conflicting_owner: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT engine, version
                 FROM database_instances
                 WHERE port = ?1 AND NOT (engine = ?2 AND version = ?3)",
                params![i64::from(port), parsed_engine.as_str(), trimmed_version],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        if let Some((other_engine, other_version)) = conflicting_owner {
            return Err(RegistryError::PortAllocationFailed {
                engine: parsed_engine.as_str().to_string(),
                version: trimmed_version.to_string(),
                reason: format!("port {port} is already assigned to {other_engine} {other_version}"),
            });
        }

        let now = current_unix_timestamp();

        self.conn.execute(
            "INSERT INTO database_instances (engine, version, port, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(engine, version) DO UPDATE SET
                 port = excluded.port,
                 updated_at = excluded.updated_at",
            params![parsed_engine.as_str(), trimmed_version, i64::from(port), now, now],
        )?;

        Ok(port)
    }

    /// Resets `(engine, version)` to its default port allocation (`3306` for MySQL/MariaDB if
    /// free on the host and not assigned to another instance, otherwise a free ephemeral port).
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] if `engine` or `version` is invalid, no free port can be bound,
    /// or SQLite persistence fails.
    pub fn reset_db_port_to_default(
        &self,
        engine: &str,
        version: &str,
    ) -> Result<u16, RegistryError> {
        let Some(parsed_engine) = normalize_db_engine(Some(engine))? else {
            return Err(RegistryError::InvalidDbEngine(engine.to_string()));
        };

        let trimmed_version = version.trim();

        if trimmed_version.is_empty() {
            return Err(RegistryError::MissingDbVersion(
                parsed_engine.as_str().to_string(),
            ));
        }

        let other_allocated =
            self.allocated_db_ports_excluding(parsed_engine.as_str(), trimmed_version)?;
        let port = allocate_free_db_port(parsed_engine, trimmed_version, &other_allocated)?;
        self.set_db_port(parsed_engine.as_str(), trimmed_version, port)
    }

    /// Configures pragmas, initializes the schema, and binds catalog versions for `target`.
    fn from_connection(
        conn: Connection,
        target: &str,
        phlox_dir: Option<&Path>,
    ) -> Result<Self, RegistryError> {
        configure_connection(&conn)?;
        initialize_schema(&conn)?;

        let catalog = match phlox_dir {
            Some(dir) => RuntimeCatalog::embedded_for_phlox_dir(dir, target)?,
            None => RuntimeCatalog::embedded()?,
        };
        let allowed_php_versions = catalog.available_php_versions(target);
        let allowed_composer_versions = catalog.available_composer_versions();
        let allowed_mysql_versions = catalog.available_mysql_versions(target);
        let allowed_mariadb_versions = catalog.available_mariadb_versions(target);
        let allowed_postgres_versions = catalog.available_postgres_versions(target);

        Ok(Self {
            conn,
            target: target.to_string(),
            allowed_php_versions,
            allowed_composer_versions,
            allowed_mysql_versions,
            allowed_mariadb_versions,
            allowed_postgres_versions,
        })
    }

    /// Validates and normalizes `(db_engine, db_version, db_name)` for a project.
    fn resolve_db_config(
        &self,
        raw_engine: Option<&str>,
        raw_version: Option<&str>,
        raw_db_name: Option<&str>,
        slug: &str,
    ) -> Result<ResolvedDbConfig, RegistryError> {
        let Some(engine) = normalize_db_engine(raw_engine)? else {
            return Ok((None, None, None));
        };

        let version = raw_version
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| RegistryError::MissingDbVersion(engine.as_str().to_string()))?;

        match engine {
            DbEngine::Mysql => {
                if !self.allowed_mysql_versions.iter().any(|v| v == version) {
                    return Err(RegistryError::UnsupportedDbVersion {
                        engine: engine.display_name().to_string(),
                        version: version.to_string(),
                        target: self.target.clone(),
                    });
                }
            }
            DbEngine::Mariadb => {
                if !self.allowed_mariadb_versions.iter().any(|v| v == version) {
                    return Err(RegistryError::UnsupportedDbVersion {
                        engine: engine.display_name().to_string(),
                        version: version.to_string(),
                        target: self.target.clone(),
                    });
                }
            }
            DbEngine::Postgresql => {
                if !self.allowed_postgres_versions.iter().any(|v| v == version) {
                    return Err(RegistryError::UnsupportedDbVersion {
                        engine: engine.display_name().to_string(),
                        version: version.to_string(),
                        target: self.target.clone(),
                    });
                }
            }
        }

        let db_name = match raw_db_name.map(str::trim).filter(|name| !name.is_empty()) {
            Some(explicit) => normalize_db_name(explicit)?,
            None => derive_db_name(slug),
        };

        Ok((
            Some(engine.as_str().to_string()),
            Some(version.to_string()),
            Some(db_name),
        ))
    }

    /// Returns the set of all TCP ports currently persisted in `database_instances`.
    fn allocated_db_ports(&self) -> Result<BTreeSet<u16>, RegistryError> {
        let mut stmt = self.conn.prepare("SELECT port FROM database_instances")?;
        let rows = stmt.query_map([], |row| row.get::<_, u16>(0))?;
        let mut ports = BTreeSet::new();

        for row in rows {
            ports.insert(row?);
        }

        Ok(ports)
    }

    /// Returns persisted TCP ports in `database_instances` excluding `(engine, version)`.
    fn allocated_db_ports_excluding(
        &self,
        engine: &str,
        version: &str,
    ) -> Result<BTreeSet<u16>, RegistryError> {
        let mut stmt = self.conn.prepare(
            "SELECT port FROM database_instances WHERE NOT (engine = ?1 AND version = ?2)",
        )?;
        let rows = stmt.query_map(params![engine, version], |row| row.get::<_, u16>(0))?;
        let mut ports = BTreeSet::new();

        for row in rows {
            ports.insert(row?);
        }

        Ok(ports)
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

    /// Normalizes and validates an optional Composer version against the runtime catalog.
    fn resolve_composer_version(
        &self,
        raw_version: Option<&str>,
    ) -> Result<Option<String>, RegistryError> {
        let Some(version) = raw_version.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(None);
        };

        if self.allowed_composer_versions.iter().any(|v| v == version) {
            return Ok(Some(version.to_string()));
        }

        Err(RegistryError::UnsupportedComposerVersion {
            version: version.to_string(),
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

    /// Verifies that `group_id` exists in `project_groups` when `Some`.
    fn ensure_group_exists(&self, group_id: Option<i64>) -> Result<(), RegistryError> {
        let Some(gid) = group_id else {
            return Ok(());
        };

        if self.get_group(gid)?.is_none() {
            return Err(RegistryError::GroupNotFound(gid));
        }

        Ok(())
    }

    /// Checks whether a group with `name` (case-insensitive) already exists, optionally excluding `exclude_id`.
    fn group_name_exists(
        &self,
        name: &str,
        exclude_id: Option<i64>,
    ) -> Result<bool, RegistryError> {
        let count: i64 = match exclude_id {
            Some(id) => self.conn.query_row(
                "SELECT COUNT(1) FROM project_groups WHERE LOWER(name) = LOWER(?1) AND id != ?2",
                params![name, id],
                |row| row.get(0),
            )?,
            None => self.conn.query_row(
                "SELECT COUNT(1) FROM project_groups WHERE LOWER(name) = LOWER(?1)",
                params![name],
                |row| row.get(0),
            )?,
        };

        Ok(count > 0)
    }

    /// Computes the next `sort_order` value for a newly created project group.
    fn next_group_sort_order(&self) -> Result<i64, RegistryError> {
        let next: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM project_groups",
            [],
            |row| row.get(0),
        )?;

        Ok(next)
    }

    /// Computes the next `sort_order` value for a project placed into `group_id` (or ungrouped).
    fn next_project_sort_order(&self, group_id: Option<i64>) -> Result<i64, RegistryError> {
        let next: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM projects WHERE group_id IS ?1",
            params![group_id],
            |row| row.get(0),
        )?;

        Ok(next)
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

    /// Fetches the persisted configuration for a global auxiliary service, falling back to its defaults.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if querying SQLite fails.
    pub fn get_auxiliary_service_config(
        &self,
        service_id: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceConfig, RegistryError> {
        let row = self
            .conn
            .query_row(
                "SELECT service_id, enabled, autostart, primary_port, secondary_port, expose_https, memory_mb
                 FROM auxiliary_services
                 WHERE service_id = ?1",
                params![service_id.as_str()],
                map_auxiliary_service_row,
            )
            .optional()?;

        Ok(row.unwrap_or_else(|| service_id.default_config()))
    }

    /// Lists configurations for all supported global auxiliary services in display order.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if querying SQLite fails.
    pub fn list_auxiliary_service_configs(
        &self,
    ) -> Result<Vec<AuxiliaryServiceConfig>, RegistryError> {
        let mut configs = Vec::with_capacity(AuxiliaryServiceId::ALL.len());

        for service_id in AuxiliaryServiceId::ALL {
            configs.push(self.get_auxiliary_service_config(service_id)?);
        }

        Ok(configs)
    }

    /// Persists the configuration for a global auxiliary service in SQLite.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Sqlite`] if updating SQLite fails or ports are invalid.
    pub fn upsert_auxiliary_service_config(
        &self,
        config: &AuxiliaryServiceConfig,
    ) -> Result<AuxiliaryServiceConfig, RegistryError> {
        if config.primary_port == 0 {
            return Err(RegistryError::PortAllocationFailed {
                engine: config.service_id.as_str().to_string(),
                version: "service".to_string(),
                reason: "primary port must be between 1 and 65535".to_string(),
            });
        }

        if let Some(secondary) = config.secondary_port {
            if secondary == 0 {
                return Err(RegistryError::PortAllocationFailed {
                    engine: config.service_id.as_str().to_string(),
                    version: "service".to_string(),
                    reason: "secondary port must be between 1 and 65535".to_string(),
                });
            }

            if secondary == config.primary_port {
                return Err(RegistryError::PortAllocationFailed {
                    engine: config.service_id.as_str().to_string(),
                    version: "service".to_string(),
                    reason: "secondary port must differ from primary port".to_string(),
                });
            }
        }

        if config.memory_mb == Some(0) {
            return Err(RegistryError::InvalidAuxiliaryConfig {
                service: config.service_id.as_str().to_string(),
                reason: "memory limit must be greater than 0 MB".to_string(),
            });
        }

        let now = current_unix_timestamp();

        self.conn.execute(
            "INSERT INTO auxiliary_services (
                service_id, enabled, autostart, primary_port, secondary_port, expose_https, memory_mb, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
            ON CONFLICT(service_id) DO UPDATE SET
                enabled = excluded.enabled,
                autostart = excluded.autostart,
                primary_port = excluded.primary_port,
                secondary_port = excluded.secondary_port,
                expose_https = excluded.expose_https,
                memory_mb = excluded.memory_mb,
                updated_at = excluded.updated_at",
            params![
                config.service_id.as_str(),
                i64::from(config.enabled),
                i64::from(config.autostart),
                i64::from(config.primary_port),
                config.secondary_port.map(i64::from),
                i64::from(config.expose_https),
                config.memory_mb.map(i64::from),
                now,
            ],
        )?;

        Ok(config.clone())
    }

    /// Generates a unique slug and corresponding non-reserved default `.test` domain for a new project.
    fn allocate_unique_slug_and_domain(
        &self,
        name: &str,
    ) -> Result<(String, String), RegistryError> {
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

/// Creates and migrates the `project_groups`, `projects`, and `database_instances` tables.
fn initialize_schema(conn: &Connection) -> Result<(), RegistryError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_groups (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE,
            sort_order INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS projects (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            slug TEXT NOT NULL UNIQUE,
            domain TEXT NOT NULL UNIQUE,
            protocol TEXT NOT NULL DEFAULT 'http' CHECK (protocol IN ('http', 'https')),
            web_server TEXT NOT NULL DEFAULT 'apache' CHECK (web_server IN ('apache', 'nginx')),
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

        CREATE TABLE IF NOT EXISTS database_instances (
            engine TEXT NOT NULL,
            version TEXT NOT NULL,
            port INTEGER NOT NULL UNIQUE CHECK (port > 0 AND port <= 65535),
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (engine, version)
        );

        CREATE TABLE IF NOT EXISTS auxiliary_services (
            service_id TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL DEFAULT 0,
            autostart INTEGER NOT NULL DEFAULT 0,
            primary_port INTEGER NOT NULL CHECK (primary_port > 0 AND primary_port <= 65535),
            secondary_port INTEGER CHECK (secondary_port IS NULL OR (secondary_port > 0 AND secondary_port <= 65535)),
            expose_https INTEGER NOT NULL DEFAULT 0,
            memory_mb INTEGER CHECK (memory_mb IS NULL OR memory_mb > 0),
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )?;

    ensure_column_exists(
        conn,
        "projects",
        "web_server",
        "TEXT NOT NULL DEFAULT 'apache' CHECK (web_server IN ('apache', 'nginx'))",
    )?;
    ensure_column_exists(conn, "projects", "composer_version", "TEXT")?;
    ensure_column_exists(conn, "projects", "db_name", "TEXT")?;
    ensure_column_exists(
        conn,
        "projects",
        "group_id",
        "INTEGER REFERENCES project_groups(id) ON DELETE SET NULL",
    )?;
    ensure_column_exists(conn, "projects", "sort_order", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column_exists(conn, "projects", "is_pinned", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column_exists(conn, "projects", "last_started_at", "INTEGER")?;
    ensure_column_exists(
        conn,
        "auxiliary_services",
        "memory_mb",
        "INTEGER CHECK (memory_mb IS NULL OR memory_mb > 0)",
    )?;

    let current_version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

    if current_version < SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }

    Ok(())
}

/// Adds `column_name` to `table_name` if it does not already exist for idempotent schema migrations.
fn ensure_column_exists(
    conn: &Connection,
    table_name: &str,
    column_name: &str,
    column_def: &str,
) -> Result<(), RegistryError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table_name})"))?;
    let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;

    for col in columns {
        if col? == column_name {
            return Ok(());
        }
    }

    conn.execute(
        &format!("ALTER TABLE {table_name} ADD COLUMN {column_name} {column_def}"),
        [],
    )?;

    Ok(())
}

/// Maps a SQLite result row into a [`Project`] domain struct.
fn map_project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    let root_path_raw: String = row.get(5)?;
    let is_pinned_raw: i64 = row.get(14)?;
    let web_server_raw: String = row.get(18)?;
    let web_server = WebServer::parse(&web_server_raw).unwrap_or_default();

    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        slug: row.get(2)?,
        domain: row.get(3)?,
        protocol: row.get(4)?,
        web_server,
        root_path: PathBuf::from(root_path_raw),
        public_subfolder: row.get(6)?,
        php_version: row.get(7)?,
        composer_version: row.get(8)?,
        db_engine: row.get(9)?,
        db_version: row.get(10)?,
        db_name: row.get(11)?,
        group_id: row.get(12)?,
        sort_order: row.get(13)?,
        is_pinned: is_pinned_raw != 0,
        last_started_at: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
}

/// Maps a SQLite result row into a [`ProjectGroup`] domain struct.
fn map_group_row(row: &Row<'_>) -> rusqlite::Result<ProjectGroup> {
    Ok(ProjectGroup {
        id: row.get(0)?,
        name: row.get(1)?,
        sort_order: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

/// Maps a SQLite result row into a [`DatabaseInstance`] struct.
fn map_db_instance_row(row: &Row<'_>) -> rusqlite::Result<DatabaseInstance> {
    Ok(DatabaseInstance {
        engine: row.get(0)?,
        version: row.get(1)?,
        port: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

/// Selects a free loopback TCP port for `(engine, version)`.
///
/// For MySQL and MariaDB, prefers `3306` when it is not already assigned in `allocated_ports`
/// and is currently unbound on `127.0.0.1` / `0.0.0.0`. Otherwise falls back to an ephemeral
/// loopback port avoiding reserved and allocated ports.
fn allocate_free_db_port(
    engine: DbEngine,
    version: &str,
    allocated_ports: &BTreeSet<u16>,
) -> Result<u16, RegistryError> {
    if matches!(engine, DbEngine::Mysql | DbEngine::Mariadb) {
        let default_port = engine.default_host_port();

        if !allocated_ports.contains(&default_port)
            && crate::ports::probe_port_conflict(
                engine.display_name(),
                "127.0.0.1",
                default_port,
                true,
            )
            .is_none()
        {
            return Ok(default_port);
        }
    }

    let mut excluded = allocated_ports.clone();

    for &reserved in RESERVED_DB_PORTS {
        excluded.insert(reserved);
    }

    excluded.insert(engine.default_host_port());

    for _ in 0..EPHEMERAL_PORT_MAX_ATTEMPTS {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|err| {
            RegistryError::PortAllocationFailed {
                engine: engine.as_str().to_string(),
                version: version.to_string(),
                reason: err.to_string(),
            }
        })?;
        let candidate = listener
            .local_addr()
            .map_err(|err| RegistryError::PortAllocationFailed {
                engine: engine.as_str().to_string(),
                version: version.to_string(),
                reason: err.to_string(),
            })?
            .port();

        drop(listener);

        if candidate > 0 && !excluded.contains(&candidate) {
            return Ok(candidate);
        }
    }

    Err(RegistryError::PortAllocationFailed {
        engine: engine.as_str().to_string(),
        version: version.to_string(),
        reason: "unable to find an unoccupied non-reserved loopback port".to_string(),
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

/// Maps a row from `auxiliary_services` into an [`AuxiliaryServiceConfig`].
fn map_auxiliary_service_row(row: &Row<'_>) -> rusqlite::Result<AuxiliaryServiceConfig> {
    let raw_id: String = row.get(0)?;
    let service_id = AuxiliaryServiceId::parse(&raw_id).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("unknown auxiliary service id: {raw_id}").into(),
        )
    })?;
    let enabled = row.get::<_, i64>(1)? != 0;
    let autostart = row.get::<_, i64>(2)? != 0;
    let primary_port = row.get::<_, i64>(3)? as u16;
    let secondary_port = row.get::<_, Option<i64>>(4)?.map(|p| p as u16);
    let expose_https = row.get::<_, i64>(5)? != 0;
    let memory_mb = row.get::<_, Option<i64>>(6)?.map(|m| m as u32);

    Ok(AuxiliaryServiceConfig {
        service_id,
        enabled,
        autostart,
        primary_port,
        secondary_port,
        expose_https,
        memory_mb,
    })
}
