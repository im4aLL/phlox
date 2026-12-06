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

/// Reserved local domains owned by built-in Phlox tools (phpMyAdmin and Adminer).
pub const RESERVED_DOMAINS: &[&str] = &["pma.test", "adminer.test"];

/// Maximum allowed length of a fully-qualified domain name (RFC 1035).
const MAX_DOMAIN_LEN: usize = 253;

/// Maximum allowed length of a single DNS label (RFC 1035).
const MAX_DOMAIN_LABEL_LEN: usize = 63;

/// Fallback project name and slug when a directory name has no usable characters.
const FALLBACK_PROJECT_NAME: &str = "project";

/// Candidate document-root subfolders auto-detected in priority order.
const AUTO_DETECT_SUBFOLDERS: [&str; 2] = ["public", "web"];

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
    /// Canonical absolute path to the project root directory on disk.
    pub root_path: PathBuf,
    /// Optional relative document-root subfolder (e.g. `Some("public")` or `Some("web")`).
    pub public_subfolder: Option<String>,
    /// Configured PHP version string from the runtime catalog (e.g. `"8.4.23"`).
    pub php_version: String,
    /// Optional database engine identifier reserved for future database management.
    pub db_engine: Option<String>,
    /// Optional database version string reserved for future database management.
    pub db_version: Option<String>,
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

    /// Returns `true` if this project is configured to serve over HTTPS.
    pub fn is_https(&self) -> bool {
        self.protocol.eq_ignore_ascii_case(PROTOCOL_HTTPS)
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
    /// Directory path to the project root on disk.
    pub root_path: PathBuf,
    /// Optional relative document-root subfolder (e.g. `"public"`, `"web"`, or `None`).
    pub public_subfolder: Option<String>,
    /// Required PHP version string bounded by the catalog for the target platform.
    pub php_version: String,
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
    /// Updated project root directory path on disk.
    pub root_path: PathBuf,
    /// Updated optional relative document-root subfolder.
    pub public_subfolder: Option<String>,
    /// Updated PHP version string bounded by the catalog for the target platform.
    pub php_version: String,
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

    /// No project exists with the specified ID.
    #[error("project with id {0} was not found")]
    ProjectNotFound(i64),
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

/// Returns `true` if `domain` matches a built-in Phlox reserved domain (e.g. `pma.test`).
pub fn is_reserved_domain(domain: &str) -> bool {
    let normalized = domain.trim().to_ascii_lowercase();

    RESERVED_DOMAINS.iter().any(|reserved| *reserved == normalized)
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
            reason: "domain must include a TLD (for example, myapp.test or myapp.local)".to_string(),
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
        assert_eq!(default_project_name(Path::new("/Users/hadi/code/my-blog")), "my-blog");
        assert_eq!(default_project_name(Path::new("/")), "project");
    }

    #[test]
    fn validates_and_normalizes_domains_and_rejects_reserved_names() {
        assert_eq!(
            normalize_domain("  API.MyApp.TEST  ").unwrap(),
            "api.myapp.test"
        );
        assert_eq!(normalize_domain("myapp.local").unwrap(), "myapp.local");
        assert_eq!(normalize_domain("sub.my-app.dev").unwrap(), "sub.my-app.dev");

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
}
