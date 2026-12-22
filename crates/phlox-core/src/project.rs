//! Project domain types, validation helpers, and document-root auto-detection.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::catalog::CatalogError;
use crate::error::CoreError;

/// HTTP protocol value stored for plain HTTP projects.
pub const PROTOCOL_HTTP: &str = "http";

/// HTTPS protocol value stored for TLS-enabled local projects.
pub const PROTOCOL_HTTPS: &str = "https";

/// Default HTTP protocol stored for newly registered projects.
pub const DEFAULT_PROTOCOL: &str = PROTOCOL_HTTP;

/// Default local TLD appended to project slugs for default domains.
pub const DEFAULT_LOCAL_TLD: &str = "test";

/// Reserved local domains owned by built-in Phlox tools and auxiliary services.
pub const RESERVED_DOMAINS: &[&str] = &["pma.test", "adminer.test", "mailpit.test"];

/// Maximum allowed length of a fully-qualified domain name (RFC 1035).
const MAX_DOMAIN_LEN: usize = 253;

/// Maximum allowed length of a single DNS label (RFC 1035).
const MAX_DOMAIN_LABEL_LEN: usize = 63;

/// Maximum allowed length of a MySQL, MariaDB, or PostgreSQL database identifier.
const MAX_DB_NAME_LEN: usize = 64;

/// Fallback database name when a project slug has no usable identifier characters.
const FALLBACK_DB_NAME: &str = "phlox_db";

/// Fallback project name and slug when a directory name has no usable characters.
const FALLBACK_PROJECT_NAME: &str = "project";

/// Per-project web server backend sitting behind Caddy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebServer {
    /// Apache `httpd` with `.htaccess` (`AllowOverride All`) support (default).
    #[default]
    Apache,
    /// Nginx with `try_files` and FastCGI routing behind Caddy.
    Nginx,
}

impl WebServer {
    /// All supported per-project web servers in display order.
    pub const ALL: [Self; 2] = [Self::Apache, Self::Nginx];

    /// Returns the canonical lowercase string stored in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apache => "apache",
            Self::Nginx => "nginx",
        }
    }

    /// Returns a human-readable label for UI display.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Apache => "Apache",
            Self::Nginx => "Nginx",
        }
    }

    /// Maps this web server backend to its corresponding [`crate::catalog::RuntimeKind`].
    pub fn runtime_kind(self) -> crate::catalog::RuntimeKind {
        match self {
            Self::Apache => crate::catalog::RuntimeKind::Httpd,
            Self::Nginx => crate::catalog::RuntimeKind::Nginx,
        }
    }

    /// Parses a stored web server identifier into a [`WebServer`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apache" | "httpd" => Some(Self::Apache),
            "nginx" => Some(Self::Nginx),
            _ => None,
        }
    }
}

impl std::fmt::Display for WebServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Managed database engine supported by Phlox projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbEngine {
    /// MySQL Community Server (`mysqld`).
    Mysql,
    /// MariaDB Server (`mariadbd`).
    Mariadb,
    /// PostgreSQL Server (`postgres`).
    Postgresql,
}

impl DbEngine {
    /// Returns the canonical lowercase string stored in SQLite and used in runtime paths.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mysql => "mysql",
            Self::Mariadb => "mariadb",
            Self::Postgresql => "postgresql",
        }
    }

    /// Returns a human-readable label for UI display.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Mysql => "MySQL",
            Self::Mariadb => "MariaDB",
            Self::Postgresql => "PostgreSQL",
        }
    }

    /// Returns `true` if this engine speaks the MySQL protocol and uses `mysqld`/`mariadbd`.
    pub fn is_mysql_family(self) -> bool {
        matches!(self, Self::Mysql | Self::Mariadb)
    }

    /// Returns `true` if this engine is PostgreSQL (`postgres`).
    pub fn is_postgres(self) -> bool {
        matches!(self, Self::Postgresql)
    }

    /// Returns the conventional host default port that Phlox must never collide with.
    pub fn default_host_port(self) -> u16 {
        match self {
            Self::Mysql | Self::Mariadb => 3306,
            Self::Postgresql => 5432,
        }
    }

    /// Maps this managed database engine to its corresponding [`crate::catalog::RuntimeKind`].
    pub fn runtime_kind(self) -> crate::catalog::RuntimeKind {
        match self {
            Self::Mysql => crate::catalog::RuntimeKind::Mysql,
            Self::Mariadb => crate::catalog::RuntimeKind::Mariadb,
            Self::Postgresql => crate::catalog::RuntimeKind::Postgres,
        }
    }
}

impl std::fmt::Display for DbEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted port allocation for a shared `(engine, version)` database instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseInstance {
    /// Canonical lowercase database engine name (`"mysql"`, `"mariadb"`, `"postgresql"`).
    pub engine: String,
    /// Database runtime version string (e.g. `"8.4.13.1"`).
    pub version: String,
    /// Persisted loopback TCP port allocated for this instance (never `3306` or `5432`).
    pub port: u16,
    /// Creation timestamp in Unix epoch seconds (UTC).
    pub created_at: i64,
    /// Last modification timestamp in Unix epoch seconds (UTC).
    pub updated_at: i64,
}

/// Filesystem availability status for a registered project's root and document root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectPathHealth {
    /// Both `root_path` and effective `document_root` exist as accessible directories on disk.
    Available,
    /// The project's `root_path` is missing, moved, deleted, or on an unmounted external drive.
    RootMissing {
        /// Expected project root directory path.
        root_path: PathBuf,
    },
    /// The project's `root_path` exists, but its configured `public_subfolder` directory is missing.
    PublicSubfolderMissing {
        /// Existing project root directory path.
        root_path: PathBuf,
        /// Configured relative public subfolder (e.g. `"public"`).
        public_subfolder: String,
        /// Expected full document root path (`root_path.join(public_subfolder)`).
        document_root: PathBuf,
    },
}

impl ProjectPathHealth {
    /// Returns `true` when both the project root and effective document root exist on disk.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// Returns a concise status badge label when the project directory is unavailable.
    pub fn short_badge(&self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::RootMissing { .. } => Some("Directory missing / drive unmounted"),
            Self::PublicSubfolderMissing { .. } => Some("Public subfolder missing"),
        }
    }

    /// Returns a human-readable diagnostic description when the project directory is unavailable.
    pub fn detail_message(&self) -> Option<String> {
        match self {
            Self::Available => None,
            Self::RootMissing { root_path } => Some(format!(
                "Project directory is missing or its drive is unmounted: {}",
                root_path.display()
            )),
            Self::PublicSubfolderMissing {
                public_subfolder,
                document_root,
                ..
            } => Some(format!(
                "Configured public subfolder `/{public_subfolder}` is missing: {}",
                document_root.display()
            )),
        }
    }
}

/// Candidate document-root subfolders auto-detected in priority order.
const AUTO_DETECT_SUBFOLDERS: [&str; 2] = ["public", "web"];

/// User-defined project group stored in the local SQLite registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectGroup {
    /// Stable SQLite primary key for this group.
    pub id: i64,
    /// Display name of the group (unique case-insensitively).
    pub name: String,
    /// Manual display order for this group (lower values appear first).
    pub sort_order: i64,
    /// Creation timestamp in Unix epoch seconds (UTC).
    pub created_at: i64,
    /// Last modification timestamp in Unix epoch seconds (UTC).
    pub updated_at: i64,
}

/// Registered Phlox PHP project stored in the local SQLite registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Stable SQLite primary key for this project.
    pub id: i64,
    /// User-facing project name (defaults to folder name, editable).
    pub name: String,
    /// URL-safe unique slug derived from the project name.
    pub slug: String,
    /// Local domain for this project (defaults to `<slug>.test`).
    pub domain: String,
    /// Site protocol (`"http"` or `"https"`).
    pub protocol: String,
    /// Per-project web server backend (`apache` or `nginx`) sitting behind Caddy.
    #[serde(default)]
    pub web_server: WebServer,
    /// Canonical absolute path to the project root directory on disk.
    pub root_path: PathBuf,
    /// Optional relative document-root subfolder (e.g. `Some("public")` or `Some("web")`).
    pub public_subfolder: Option<String>,
    /// Configured PHP version string from the runtime catalog (e.g. `"8.4.23"`).
    pub php_version: String,
    /// Optional managed Composer version string (e.g. `"2.2.34"`), or `None` to use the machine's default `composer`.
    #[serde(default)]
    pub composer_version: Option<String>,
    /// Optional database engine identifier (`"mysql"`, `"mariadb"`, `"postgresql"`, or `None` for None/SQLite).
    pub db_engine: Option<String>,
    /// Optional database version string from the runtime catalog (e.g. `"8.4.13.1"`).
    pub db_version: Option<String>,
    /// Optional database name derived from the project slug (e.g. `"my_app"`).
    pub db_name: Option<String>,
    /// Optional parent [`ProjectGroup`] ID, or `None` when ungrouped.
    pub group_id: Option<i64>,
    /// Manual display order within the project's group (lower values appear first).
    pub sort_order: i64,
    /// Whether the project is pinned to the top of the project list.
    pub is_pinned: bool,
    /// Last time the project was started by `phloxd` in Unix epoch seconds (UTC), if ever.
    pub last_started_at: Option<i64>,
    /// Creation timestamp in Unix epoch seconds (UTC).
    pub created_at: i64,
    /// Last modification timestamp in Unix epoch seconds (UTC).
    pub updated_at: i64,
}

impl Project {
    /// Returns the effective document root path (`root_path` joined with `public_subfolder`).
    pub fn document_root(&self) -> PathBuf {
        match &self.public_subfolder {
            Some(subfolder) => self.root_path.join(subfolder),
            None => self.root_path.clone(),
        }
    }

    /// Returns `true` if `root_path` currently exists as a directory on disk.
    pub fn root_exists(&self) -> bool {
        self.root_path.is_dir()
    }

    /// Inspects disk state for this project's `root_path` and configured `public_subfolder`
    /// without mutating or deleting any project metadata.
    pub fn check_path_health(&self) -> ProjectPathHealth {
        if !self.root_path.is_dir() {
            return ProjectPathHealth::RootMissing {
                root_path: self.root_path.clone(),
            };
        }

        if let Some(subfolder) = &self.public_subfolder {
            let document_root = self.document_root();

            if !document_root.is_dir() {
                return ProjectPathHealth::PublicSubfolderMissing {
                    root_path: self.root_path.clone(),
                    public_subfolder: subfolder.clone(),
                    document_root,
                };
            }
        }

        ProjectPathHealth::Available
    }

    /// Returns `true` if this project is configured to serve over HTTPS.
    pub fn is_https(&self) -> bool {
        self.protocol.eq_ignore_ascii_case(PROTOCOL_HTTPS)
    }

    /// Parses the configured [`DbEngine`], returning `None` for `None`/SQLite projects.
    pub fn parsed_db_engine(&self) -> Option<DbEngine> {
        normalize_db_engine(self.db_engine.as_deref())
            .ok()
            .flatten()
    }

    /// Returns the effective database name for managed database projects, falling back to
    /// [`derive_db_name`] when `db_name` is not explicitly stored.
    pub fn effective_db_name(&self) -> Option<String> {
        self.parsed_db_engine()?;

        match self
            .db_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => Some(name.to_string()),
            None => Some(derive_db_name(&self.slug)),
        }
    }
}

/// Input payload for adding a new project to the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProject {
    /// Optional project name; defaults to the folder name of `root_path` when `None` or blank.
    pub name: Option<String>,
    /// Optional custom domain (e.g. `api.myapp.test`, `myapp.local`); defaults to `<slug>.test`.
    pub domain: Option<String>,
    /// Optional site protocol (`"http"` or `"https"`); defaults to `"http"` when `None` or blank.
    pub protocol: Option<String>,
    /// Optional web server backend (`Apache` or `Nginx`); defaults to `Apache` when `None`.
    pub web_server: Option<WebServer>,
    /// Directory path to the project root on disk.
    pub root_path: PathBuf,
    /// Optional relative document-root subfolder (e.g. `"public"`, `"web"`, or `None`).
    pub public_subfolder: Option<String>,
    /// Required PHP version string bounded by the catalog for the target platform.
    pub php_version: String,
    /// Optional managed Composer version string, or `None` to use the machine's default `composer`.
    pub composer_version: Option<String>,
    /// Optional database engine (`"mysql"`, `"mariadb"`, `"postgresql"`, or `None`/`"sqlite"`).
    pub db_engine: Option<String>,
    /// Optional database version string (required when `db_engine` is a managed engine).
    pub db_version: Option<String>,
    /// Optional database name; defaults to [`derive_db_name`] from the project slug when omitted.
    pub db_name: Option<String>,
    /// Optional parent [`ProjectGroup`] ID, or `None` to leave the project ungrouped.
    pub group_id: Option<i64>,
}

/// Input payload for updating an existing project's editable fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProject {
    /// Updated display name (must be non-empty after trimming).
    pub name: String,
    /// Updated local domain (normalized to lowercase and validated for uniqueness/reserved names).
    pub domain: String,
    /// Updated site protocol (`"http"` or `"https"`).
    pub protocol: String,
    /// Updated web server backend (`Apache` or `Nginx`).
    pub web_server: WebServer,
    /// Updated project root directory path on disk.
    pub root_path: PathBuf,
    /// Updated optional relative document-root subfolder.
    pub public_subfolder: Option<String>,
    /// Updated PHP version string bounded by the catalog for the target platform.
    pub php_version: String,
    /// Updated optional managed Composer version string, or `None` to use the machine's default `composer`.
    pub composer_version: Option<String>,
    /// Updated optional database engine (`"mysql"`, `"mariadb"`, `"postgresql"`, or `None`/`"sqlite"`).
    pub db_engine: Option<String>,
    /// Updated optional database version string (required when `db_engine` is a managed engine).
    pub db_version: Option<String>,
    /// Updated optional database name; defaults to [`derive_db_name`] from the project slug when omitted.
    pub db_name: Option<String>,
    /// Updated optional parent [`ProjectGroup`] ID, or `None` to ungroup the project.
    pub group_id: Option<i64>,
}

/// Errors returned by project validation and SQLite registry operations.
#[derive(Debug, Error)]
pub enum RegistryError {
    /// Path resolution or parent-directory creation failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Runtime catalog loading or platform detection failed.
    #[error(transparent)]
    Catalog(#[from] CatalogError),

    /// An underlying SQLite operation failed.
    #[error("SQLite registry error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A project name was empty or whitespace-only.
    #[error("project name must not be empty")]
    EmptyProjectName,

    /// The supplied project root path does not exist, is not a directory, or cannot be resolved.
    #[error("invalid project root path {path}: {reason}")]
    InvalidRootPath {
        /// Path provided by the caller.
        path: PathBuf,
        /// Human-readable explanation of why the path was rejected.
        reason: String,
    },

    /// The supplied public subfolder is not a safe relative path.
    #[error("invalid public subfolder `{subfolder}`: {reason}")]
    InvalidPublicSubfolder {
        /// Raw subfolder value provided by the caller.
        subfolder: String,
        /// Human-readable explanation of why the subfolder was rejected.
        reason: String,
    },

    /// The requested PHP version is not available in the runtime catalog for the target platform.
    #[error("PHP version `{version}` is not available for target `{target}`")]
    UnsupportedPhpVersion {
        /// Requested PHP version string.
        version: String,
        /// Target platform identifier (e.g. `macos-aarch64`).
        target: String,
    },

    /// The requested Composer version is not available in the runtime catalog.
    #[error("Composer version `{version}` is not available in the runtime catalog")]
    UnsupportedComposerVersion {
        /// Requested Composer version string.
        version: String,
    },

    /// Another registered project already uses the same canonical root path.
    #[error("a project is already registered at {0}")]
    DuplicateRootPath(PathBuf),

    /// The supplied project domain failed hostname validation.
    #[error("invalid domain `{domain}`: {reason}")]
    InvalidDomain {
        /// Raw domain provided by the caller.
        domain: String,
        /// Human-readable explanation of why the domain was rejected.
        reason: String,
    },

    /// The supplied project domain is reserved by a built-in Phlox service.
    #[error("domain `{0}` is reserved by Phlox (reserved domains: pma.test, adminer.test)")]
    ReservedDomain(String),

    /// Another registered project already uses the same normalized domain.
    #[error("domain `{0}` is already used by another project")]
    DuplicateDomain(String),

    /// The supplied protocol is not `"http"` or `"https"`.
    #[error("invalid protocol `{0}`: expected `http` or `https`")]
    InvalidProtocol(String),

    /// The supplied web server identifier is not `"apache"` or `"nginx"`.
    #[error("invalid web server `{0}`: expected `apache` or `nginx`")]
    InvalidWebServer(String),

    /// The supplied database engine is not recognized.
    #[error("invalid database engine `{0}`: expected `none`, `sqlite`, `mysql`, `mariadb`, or `postgresql`")]
    InvalidDbEngine(String),

    /// A managed database engine was selected without specifying a version.
    #[error("database version is required when database engine `{0}` is selected")]
    MissingDbVersion(String),

    /// The requested database version is unavailable in the runtime catalog for the target platform.
    #[error("{engine} version `{version}` is not available for target `{target}`")]
    UnsupportedDbVersion {
        /// Database engine identifier.
        engine: String,
        /// Requested database version string.
        version: String,
        /// Target platform identifier.
        target: String,
    },

    /// The supplied database name failed identifier validation.
    #[error("invalid database name `{name}`: {reason}")]
    InvalidDbName {
        /// Raw database name provided by the caller.
        name: String,
        /// Human-readable explanation of why the name was rejected.
        reason: String,
    },

    /// Allocating a free loopback TCP port for a database instance failed.
    #[error("failed to allocate free TCP port for {engine} {version}: {reason}")]
    PortAllocationFailed {
        /// Database engine identifier.
        engine: String,
        /// Database version string.
        version: String,
        /// Failure detail.
        reason: String,
    },

    /// A persisted global auxiliary service configuration failed validation.
    #[error("invalid configuration for auxiliary service `{service}`: {reason}")]
    InvalidAuxiliaryConfig {
        /// Auxiliary service identifier.
        service: String,
        /// Human-readable explanation of why the configuration was rejected.
        reason: String,
    },

    /// No project exists with the specified ID.
    #[error("project with id {0} was not found")]
    ProjectNotFound(i64),

    /// A project group name was empty or whitespace-only.
    #[error("group name must not be empty")]
    EmptyGroupName,

    /// Another project group already uses the same name (case-insensitive).
    #[error("group `{0}` already exists")]
    DuplicateGroupName(String),

    /// No project group exists with the specified ID.
    #[error("project group with id {0} was not found")]
    GroupNotFound(i64),
}

/// Auto-detects a conventional framework public subfolder under `root_path`.
///
/// Checks `public` first, then `web`, returning the first one that exists as a directory.
pub fn detect_public_subfolder(root_path: &Path) -> Option<String> {
    for candidate in AUTO_DETECT_SUBFOLDERS {
        if root_path.join(candidate).is_dir() {
            return Some(candidate.to_string());
        }
    }

    None
}

/// Derives the default editable project name from the final directory component of `root_path`.
pub fn default_project_name(root_path: &Path) -> String {
    let raw_name = root_path
        .file_name()
        .map(|name| name.to_string_lossy().trim().to_string())
        .unwrap_or_default();

    if raw_name.is_empty() {
        return FALLBACK_PROJECT_NAME.to_string();
    }

    raw_name
}

/// Converts an arbitrary project name into a lowercase, hyphen-separated URL-safe slug.
pub fn slugify(input: &str) -> String {
    let mut slug = String::with_capacity(input.len());
    let mut last_was_dash = true;

    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_was_dash = false;
        } else if !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }

    if slug.is_empty() {
        return FALLBACK_PROJECT_NAME.to_string();
    }

    slug
}

/// Builds the default local `.test` domain for a project slug.
pub fn default_domain_for_slug(slug: &str) -> String {
    format!("{slug}.{DEFAULT_LOCAL_TLD}")
}

/// Normalizes an optional database engine string into an optional [`DbEngine`].
///
/// `None`, empty strings, `"none"`, and `"sqlite"` normalize to `Ok(None)` because SQLite
/// requires no managed background server.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidDbEngine`] for unrecognized engine identifiers.
pub fn normalize_db_engine(raw: Option<&str>) -> Result<Option<DbEngine>, RegistryError> {
    let Some(value) = raw else {
        return Ok(None);
    };

    let normalized = value.trim().to_ascii_lowercase();

    match normalized.as_str() {
        "" | "none" | "sqlite" => Ok(None),
        "mysql" => Ok(Some(DbEngine::Mysql)),
        "mariadb" => Ok(Some(DbEngine::Mariadb)),
        "postgresql" | "postgres" => Ok(Some(DbEngine::Postgresql)),
        _ => Err(RegistryError::InvalidDbEngine(value.to_string())),
    }
}

/// Derives a safe, lowercase SQL identifier for a project's database from its `slug`.
///
/// Replaces hyphens and punctuation with underscores, ensures the identifier does not begin
/// with a digit, and truncates to 64 characters for MySQL, MariaDB, and PostgreSQL compatibility.
pub fn derive_db_name(slug: &str) -> String {
    let mut name = String::with_capacity(slug.len());
    let mut last_was_underscore = true;

    for ch in slug.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch.to_ascii_lowercase());
            last_was_underscore = false;
        } else if !last_was_underscore {
            name.push('_');
            last_was_underscore = true;
        }
    }

    while name.ends_with('_') {
        name.pop();
    }

    if name.is_empty() {
        return FALLBACK_DB_NAME.to_string();
    }

    if name.as_bytes()[0].is_ascii_digit() {
        name.insert_str(0, "db_");
    }

    if name.len() > MAX_DB_NAME_LEN {
        name.truncate(MAX_DB_NAME_LEN);
        while name.ends_with('_') {
            name.pop();
        }
    }

    if name.is_empty() {
        return FALLBACK_DB_NAME.to_string();
    }

    name
}

/// Validates and normalizes an explicit database identifier.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidDbName`] if the name is empty, exceeds 64 characters,
/// begins with a digit, or contains characters outside `[a-z0-9_]`.
pub fn normalize_db_name(raw: &str) -> Result<String, RegistryError> {
    let normalized = raw.trim().to_ascii_lowercase();

    if normalized.is_empty() {
        return Err(RegistryError::InvalidDbName {
            name: raw.to_string(),
            reason: "database name must not be empty".to_string(),
        });
    }

    if normalized.len() > MAX_DB_NAME_LEN {
        return Err(RegistryError::InvalidDbName {
            name: raw.to_string(),
            reason: format!("database name must be at most {MAX_DB_NAME_LEN} characters"),
        });
    }

    if normalized.as_bytes()[0].is_ascii_digit() {
        return Err(RegistryError::InvalidDbName {
            name: raw.to_string(),
            reason: "database name must start with a letter or underscore".to_string(),
        });
    }

    if !normalized
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
    {
        return Err(RegistryError::InvalidDbName {
            name: raw.to_string(),
            reason: "database name may only contain ASCII letters, digits, and underscores"
                .to_string(),
        });
    }

    Ok(normalized)
}

/// Returns `true` if `domain` matches a built-in Phlox reserved domain (e.g. `pma.test`).
pub fn is_reserved_domain(domain: &str) -> bool {
    let normalized = domain.trim().to_ascii_lowercase();

    RESERVED_DOMAINS
        .iter()
        .any(|reserved| *reserved == normalized)
}

/// Returns `true` if `domain` uses the wildcard `.test` TLD handled by Phlox's embedded DNS.
pub fn is_test_tld(domain: &str) -> bool {
    let normalized = domain.trim().to_ascii_lowercase();

    normalized.ends_with(".test") && normalized.len() > ".test".len()
}

/// Returns `true` if `domain` uses a non-`.test` TLD requiring `/etc/hosts` fallback management.
pub fn requires_hosts_fallback(domain: &str) -> bool {
    !is_test_tld(domain)
}

/// Normalizes a web server identifier string into a [`WebServer`].
///
/// # Errors
///
/// Returns [`RegistryError::InvalidWebServer`] for unrecognized identifiers.
pub fn normalize_web_server(raw: &str) -> Result<WebServer, RegistryError> {
    WebServer::parse(raw).ok_or_else(|| RegistryError::InvalidWebServer(raw.to_string()))
}

/// Validates and normalizes a project protocol string to lowercase `"http"` or `"https"`.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidProtocol`] if `raw` is not `"http"` or `"https"`
/// (case-insensitive after trimming whitespace).
pub fn normalize_protocol(raw: &str) -> Result<String, RegistryError> {
    let normalized = raw.trim().to_ascii_lowercase();

    match normalized.as_str() {
        PROTOCOL_HTTP => Ok(PROTOCOL_HTTP.to_string()),
        PROTOCOL_HTTPS => Ok(PROTOCOL_HTTPS.to_string()),
        _ => Err(RegistryError::InvalidProtocol(raw.to_string())),
    }
}

/// Validates and normalizes a custom project domain to lowercase ASCII.
///
/// Supports subdomains (e.g. `api.myapp.test`) and custom TLDs (e.g. `myapp.local`, `myapp.dev`).
///
/// # Errors
///
/// Returns [`RegistryError::InvalidDomain`] for malformed hostnames or
/// [`RegistryError::ReservedDomain`] for built-in reserved domains (`pma.test`, `adminer.test`).
pub fn normalize_domain(raw: &str) -> Result<String, RegistryError> {
    let trimmed = raw.trim();

    if trimmed.is_empty() {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "domain must not be empty".to_string(),
        });
    }

    if trimmed.contains("://") {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "enter only the hostname without http:// or https://".to_string(),
        });
    }

    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "domain must not contain path separators".to_string(),
        });
    }

    if trimmed.contains(':') {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "domain must not include a port number".to_string(),
        });
    }

    if trimmed.chars().any(char::is_whitespace) {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "domain must not contain whitespace".to_string(),
        });
    }

    let normalized = trimmed.to_ascii_lowercase();

    if normalized.len() > MAX_DOMAIN_LEN {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: format!("domain must be at most {MAX_DOMAIN_LEN} characters"),
        });
    }

    if normalized.starts_with('.') || normalized.ends_with('.') {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "domain must not start or end with a dot".to_string(),
        });
    }

    let labels: Vec<&str> = normalized.split('.').collect();

    if labels.len() < 2 {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "domain must include a TLD (for example, myapp.test or myapp.local)"
                .to_string(),
        });
    }

    for label in &labels {
        validate_domain_label(raw, label)?;
    }

    let tld = labels[labels.len() - 1];

    if tld.len() < 2 || !tld.chars().any(|ch| ch.is_ascii_alphabetic()) {
        return Err(RegistryError::InvalidDomain {
            domain: raw.to_string(),
            reason: "TLD must be at least 2 characters and contain a letter".to_string(),
        });
    }

    if is_reserved_domain(&normalized) {
        return Err(RegistryError::ReservedDomain(normalized));
    }

    Ok(normalized)
}

/// Validates a single dot-separated DNS hostname label.
fn validate_domain_label(raw_domain: &str, label: &str) -> Result<(), RegistryError> {
    if label.is_empty() {
        return Err(RegistryError::InvalidDomain {
            domain: raw_domain.to_string(),
            reason: "domain must not contain empty labels (consecutive dots)".to_string(),
        });
    }

    if label.len() > MAX_DOMAIN_LABEL_LEN {
        return Err(RegistryError::InvalidDomain {
            domain: raw_domain.to_string(),
            reason: format!("each domain label must be at most {MAX_DOMAIN_LABEL_LEN} characters"),
        });
    }

    if label.starts_with('-') || label.ends_with('-') {
        return Err(RegistryError::InvalidDomain {
            domain: raw_domain.to_string(),
            reason: "domain labels must not start or end with a hyphen".to_string(),
        });
    }

    if !label
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    {
        return Err(RegistryError::InvalidDomain {
            domain: raw_domain.to_string(),
            reason: "domain labels may only contain ASCII letters, digits, and hyphens".to_string(),
        });
    }

    Ok(())
}

/// Validates and normalizes an optional relative public subfolder path.
///
/// Leading/trailing slashes and whitespace are trimmed (so `"/public"` becomes `Some("public")`).
/// Empty or `"/"` inputs normalize to `None`.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidPublicSubfolder`] if the path contains backslashes, NUL bytes,
/// parent-directory (`..`) segments, or absolute prefixes.
pub fn normalize_public_subfolder(input: Option<&str>) -> Result<Option<String>, RegistryError> {
    let Some(raw) = input else {
        return Ok(None);
    };

    if raw.contains('\0') {
        return Err(RegistryError::InvalidPublicSubfolder {
            subfolder: raw.to_string(),
            reason: "must not contain NUL bytes".to_string(),
        });
    }

    if raw.contains('\\') {
        return Err(RegistryError::InvalidPublicSubfolder {
            subfolder: raw.to_string(),
            reason: "must use forward slashes instead of backslashes".to_string(),
        });
    }

    let trimmed = raw.trim().trim_matches('/');

    if trimmed.is_empty() {
        return Ok(None);
    }

    let mut normalized_parts = Vec::new();

    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(segment) => {
                let part = segment.to_string_lossy();

                if !part.is_empty() {
                    normalized_parts.push(part.into_owned());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(RegistryError::InvalidPublicSubfolder {
                    subfolder: raw.to_string(),
                    reason: "must not contain `..` parent directory segments".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(RegistryError::InvalidPublicSubfolder {
                    subfolder: raw.to_string(),
                    reason: "must be a relative path inside the project root".to_string(),
                });
            }
        }
    }

    if normalized_parts.is_empty() {
        return Ok(None);
    }

    Ok(Some(normalized_parts.join("/")))
}

/// Validates that `root_path` exists and is a directory, returning its canonicalized absolute path.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidRootPath`] if `root_path` is empty, missing, not a directory,
/// or cannot be canonicalized.
pub fn canonicalize_root_path(root_path: &Path) -> Result<PathBuf, RegistryError> {
    if root_path.as_os_str().is_empty() {
        return Err(RegistryError::InvalidRootPath {
            path: root_path.to_path_buf(),
            reason: "path must not be empty".to_string(),
        });
    }

    let metadata = fs::metadata(root_path).map_err(|err| RegistryError::InvalidRootPath {
        path: root_path.to_path_buf(),
        reason: format!("directory does not exist or is inaccessible ({err})"),
    })?;

    if !metadata.is_dir() {
        return Err(RegistryError::InvalidRootPath {
            path: root_path.to_path_buf(),
            reason: "path is not a directory".to_string(),
        });
    }

    fs::canonicalize(root_path).map_err(|err| RegistryError::InvalidRootPath {
        path: root_path.to_path_buf(),
        reason: format!("failed to canonicalize path ({err})"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugifies_names_cleanly() {
        assert_eq!(slugify("My Laravel App"), "my-laravel-app");
        assert_eq!(slugify("  API_v2.test!! "), "api-v2-test");
        assert_eq!(slugify("///"), "project");
        assert_eq!(default_domain_for_slug("my-app"), "my-app.test");
    }

    #[test]
    fn normalizes_and_validates_public_subfolder() {
        assert_eq!(normalize_public_subfolder(None).unwrap(), None);
        assert_eq!(normalize_public_subfolder(Some("")).unwrap(), None);
        assert_eq!(normalize_public_subfolder(Some("  /  ")).unwrap(), None);
        assert_eq!(
            normalize_public_subfolder(Some("/public/")).unwrap(),
            Some("public".to_string())
        );
        assert_eq!(
            normalize_public_subfolder(Some("web/app")).unwrap(),
            Some("web/app".to_string())
        );
        assert!(normalize_public_subfolder(Some("../secret")).is_err());
        assert!(normalize_public_subfolder(Some("public/../secret")).is_err());
        assert!(normalize_public_subfolder(Some(r"public\nested")).is_err());
    }

    #[test]
    fn derives_default_project_name_from_path() {
        assert_eq!(
            default_project_name(Path::new("/Users/hadi/code/my-blog")),
            "my-blog"
        );
        assert_eq!(default_project_name(Path::new("/")), "project");
    }

    #[test]
    fn validates_and_normalizes_domains_and_rejects_reserved_names() {
        assert_eq!(
            normalize_domain("  API.MyApp.TEST  ").unwrap(),
            "api.myapp.test"
        );
        assert_eq!(normalize_domain("myapp.local").unwrap(), "myapp.local");
        assert_eq!(
            normalize_domain("sub.my-app.dev").unwrap(),
            "sub.my-app.dev"
        );

        assert!(is_test_tld("api.myapp.test"));
        assert!(!requires_hosts_fallback("api.myapp.test"));
        assert!(!is_test_tld("myapp.local"));
        assert!(requires_hosts_fallback("myapp.local"));
        assert!(requires_hosts_fallback("myapp.dev"));

        assert!(matches!(
            normalize_domain("pma.test"),
            Err(RegistryError::ReservedDomain(_))
        ));
        assert!(matches!(
            normalize_domain("ADMINER.TEST"),
            Err(RegistryError::ReservedDomain(_))
        ));
        assert!(matches!(
            normalize_domain(""),
            Err(RegistryError::InvalidDomain { .. })
        ));
        assert!(matches!(
            normalize_domain("http://myapp.test"),
            Err(RegistryError::InvalidDomain { .. })
        ));
        assert!(matches!(
            normalize_domain("myapp.test:8080"),
            Err(RegistryError::InvalidDomain { .. })
        ));
        assert!(matches!(
            normalize_domain("localhost"),
            Err(RegistryError::InvalidDomain { .. })
        ));
        assert!(matches!(
            normalize_domain("-bad.test"),
            Err(RegistryError::InvalidDomain { .. })
        ));
        assert!(matches!(
            normalize_domain("a..b.test"),
            Err(RegistryError::InvalidDomain { .. })
        ));
        assert!(matches!(
            normalize_domain("127.0.0.1"),
            Err(RegistryError::InvalidDomain { .. })
        ));
    }

    #[test]
    fn validates_and_normalizes_protocols() {
        assert_eq!(normalize_protocol("http").unwrap(), "http");
        assert_eq!(normalize_protocol("  HTTPS ").unwrap(), "https");
        assert_eq!(normalize_protocol("Http").unwrap(), "http");
        assert!(matches!(
            normalize_protocol("ftp"),
            Err(RegistryError::InvalidProtocol(_))
        ));
        assert!(matches!(
            normalize_protocol(""),
            Err(RegistryError::InvalidProtocol(_))
        ));
    }

    #[test]
    fn normalizes_db_engines_and_derives_safe_db_names() {
        assert_eq!(normalize_db_engine(None).unwrap(), None);
        assert_eq!(normalize_db_engine(Some("")).unwrap(), None);
        assert_eq!(normalize_db_engine(Some("none")).unwrap(), None);
        assert_eq!(normalize_db_engine(Some("SQLite")).unwrap(), None);
        assert_eq!(
            normalize_db_engine(Some("MySQL")).unwrap(),
            Some(DbEngine::Mysql)
        );
        assert_eq!(
            normalize_db_engine(Some("mariadb")).unwrap(),
            Some(DbEngine::Mariadb)
        );
        assert_eq!(
            normalize_db_engine(Some("postgres")).unwrap(),
            Some(DbEngine::Postgresql)
        );
        assert_eq!(
            normalize_db_engine(Some("PostgreSQL")).unwrap(),
            Some(DbEngine::Postgresql)
        );
        assert!(matches!(
            normalize_db_engine(Some("oracle")),
            Err(RegistryError::InvalidDbEngine(_))
        ));

        assert_eq!(derive_db_name("my-laravel-app"), "my_laravel_app");
        assert_eq!(derive_db_name("123-shop"), "db_123_shop");
        assert_eq!(derive_db_name("---"), "phlox_db");
        assert_eq!(derive_db_name(&"a".repeat(80)).len(), 64);

        assert_eq!(normalize_db_name("  My_App_2 ").unwrap(), "my_app_2");
        assert!(normalize_db_name("123abc").is_err());
        assert!(normalize_db_name("bad-name").is_err());
        assert!(normalize_db_name("bad;drop").is_err());
    }

    #[test]
    fn checks_project_path_health_for_missing_root_subfolder_and_recovery() {
        let base =
            std::env::temp_dir().join(format!("phlox-path-health-test-{}", std::process::id()));
        let root = base.join("my-app");
        let public = root.join("public");
        let moved_root = base.join("my-app-moved");
        let moved_public = root.join("public-moved");

        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&public).expect("create project and public dir");

        let project = Project {
            id: 1,
            name: "My App".to_string(),
            slug: "my-app".to_string(),
            domain: "my-app.test".to_string(),
            protocol: PROTOCOL_HTTP.to_string(),
            web_server: WebServer::Apache,
            root_path: root.clone(),
            public_subfolder: Some("public".to_string()),
            php_version: "8.4.23".to_string(),
            composer_version: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            created_at: 0,
            updated_at: 0,
        };

        assert_eq!(project.check_path_health(), ProjectPathHealth::Available);
        assert!(project.check_path_health().is_available());
        assert_eq!(project.check_path_health().short_badge(), None);

        // Temporarily rename public/ subfolder.
        fs::rename(&public, &moved_public).expect("rename public");
        let sub_health = project.check_path_health();
        assert_eq!(
            sub_health,
            ProjectPathHealth::PublicSubfolderMissing {
                root_path: root.clone(),
                public_subfolder: "public".to_string(),
                document_root: public.clone(),
            }
        );
        assert!(!sub_health.is_available());
        assert_eq!(sub_health.short_badge(), Some("Public subfolder missing"));
        assert!(sub_health
            .detail_message()
            .is_some_and(|msg| msg.contains("/public")));

        // Restore public/ and temporarily rename entire project root (simulating unmounted drive).
        fs::rename(&moved_public, &public).expect("restore public");
        assert_eq!(project.check_path_health(), ProjectPathHealth::Available);

        fs::rename(&root, &moved_root).expect("rename root");
        let root_health = project.check_path_health();
        assert_eq!(
            root_health,
            ProjectPathHealth::RootMissing {
                root_path: root.clone(),
            }
        );
        assert!(!root_health.is_available());
        assert_eq!(
            root_health.short_badge(),
            Some("Directory missing / drive unmounted")
        );
        assert!(root_health
            .detail_message()
            .is_some_and(|msg| msg.contains("unmounted")));

        // Restoring root restores Available health.
        fs::rename(&moved_root, &root).expect("restore root");
        assert_eq!(project.check_path_health(), ProjectPathHealth::Available);

        let _ = fs::remove_dir_all(&base);
    }
}
