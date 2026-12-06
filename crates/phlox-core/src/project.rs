//! Project domain types, validation helpers, and document-root auto-detection.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::catalog::CatalogError;
use crate::error::CoreError;

/// Default HTTP protocol stored for newly registered projects.
pub const DEFAULT_PROTOCOL: &str = "http";

/// Default local TLD appended to project slugs for default domains.
pub const DEFAULT_LOCAL_TLD: &str = "test";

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
}

/// Input payload for adding a new project to the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProject {
    /// Optional project name; defaults to the folder name of `root_path` when `None` or blank.
    pub name: Option<String>,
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
}
