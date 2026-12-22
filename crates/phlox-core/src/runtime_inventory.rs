//! Installed runtime inspection, recursive disk usage calculation, Composer PHAR linking, and safe uninstallation.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{sort_versions_descending, RuntimeKind};
use crate::paths::{
    composer_phar_path, composer_version_phar_path, runtime_install_dir, COMPOSER_PHAR_FILE_NAME,
};
use crate::project::{DbEngine, Project};
use crate::runtime::{RuntimeError, RuntimeManager};

/// Summary of a registered project referencing a specific runtime version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProjectRef {
    /// SQLite project ID.
    pub project_id: i64,
    /// Human-readable project name.
    pub project_name: String,
}

/// Inspection snapshot for a single `(runtime, version)` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeVersionInfo {
    /// Runtime kind (PHP, MySQL, MariaDB, PostgreSQL, Composer, Caddy, Apache `httpd`, phpMyAdmin, Adminer).
    pub runtime: RuntimeKind,
    /// Version string (e.g. `"8.4.23"`, `"2.11.3"`).
    pub version: String,
    /// Whether this version is available in the catalog for the target platform.
    pub available_in_catalog: bool,
    /// Whether this version is currently installed on disk with its expected files.
    pub installed: bool,
    /// Expected installation directory (`<runtimes_root>/<runtime>/<version>`).
    pub install_dir: PathBuf,
    /// Total recursive disk usage in bytes when installed (`0` when not installed).
    pub disk_usage_bytes: u64,
    /// Registered projects that reference this runtime version.
    pub referencing_projects: Vec<RuntimeProjectRef>,
}

impl RuntimeVersionInfo {
    /// Returns `true` if at least one registered project references this runtime version.
    pub fn is_in_use(&self) -> bool {
        !self.referencing_projects.is_empty()
    }
}

/// Result returned after successfully uninstalling an unused runtime version from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOutcome {
    /// Uninstalled runtime kind.
    pub runtime: RuntimeKind,
    /// Uninstalled version string.
    pub version: String,
    /// Runtime directory removed from disk.
    pub removed_dir: PathBuf,
    /// Disk space reclaimed in bytes.
    pub reclaimed_bytes: u64,
}

/// Recursively calculates the total size in bytes of `path` without following symlinks.
///
/// Missing paths return `Ok(0)`. Symlinks contribute `0` bytes so internal runtime symlinks
/// (such as `bin/mysqld -> mariadbd` or versioned shared libraries) are never double-counted
/// and cannot cause traversal loops.
///
/// # Errors
///
/// Returns [`RuntimeError::Io`] if reading directory entries or file metadata fails for an
/// unexpected reason other than `NotFound`.
pub fn directory_size_bytes(path: &Path) -> Result<u64, RuntimeError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(RuntimeError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let file_type = metadata.file_type();

    if file_type.is_symlink() {
        return Ok(0);
    }

    if file_type.is_file() {
        return Ok(metadata.len());
    }

    if !file_type.is_dir() {
        return Ok(0);
    }

    let entries = fs::read_dir(path).map_err(|source| RuntimeError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let mut total: u64 = 0;

    for entry_result in entries {
        let entry = entry_result.map_err(|source| RuntimeError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let entry_path = entry.path();
        let entry_size = directory_size_bytes(&entry_path)?;

        total = total.saturating_add(entry_size);
    }

    Ok(total)
}

/// Returns all registered projects in `projects` that reference `(runtime, version)`.
///
/// Results are sorted deterministically by project name (case-insensitive) and then ID.
pub fn projects_referencing_runtime(
    runtime: RuntimeKind,
    version: &str,
    projects: &[Project],
) -> Vec<RuntimeProjectRef> {
    let target_version = version.trim();

    if target_version.is_empty() {
        return Vec::new();
    }

    let mut refs: Vec<RuntimeProjectRef> = projects
        .iter()
        .filter(|project| project_references_runtime(project, runtime, target_version))
        .map(|project| RuntimeProjectRef {
            project_id: project.id,
            project_name: project.name.clone(),
        })
        .collect();

    refs.sort_by(|left, right| {
        left.project_name
            .to_ascii_lowercase()
            .cmp(&right.project_name.to_ascii_lowercase())
            .then_with(|| left.project_id.cmp(&right.project_id))
    });

    refs
}

/// Inspects all catalog and installed versions for a single [`RuntimeKind`] on `target`.
pub(crate) fn inspect_runtime_versions(
    manager: &RuntimeManager,
    runtime: RuntimeKind,
    target: &str,
    projects: &[Project],
) -> Vec<RuntimeVersionInfo> {
    let catalog_versions = manager.catalog().available_versions(runtime, target);
    let catalog_set: BTreeSet<&str> = catalog_versions.iter().map(String::as_str).collect();
    let disk_versions = discover_installed_version_dirs(manager.runtimes_root(), runtime);

    let mut all_versions: BTreeSet<String> = catalog_versions.iter().cloned().collect();
    all_versions.extend(disk_versions);

    let mut sorted_versions: Vec<String> = all_versions.into_iter().collect();
    sort_versions_descending(&mut sorted_versions);

    sorted_versions
        .into_iter()
        .map(|version| {
            let available_in_catalog = catalog_set.contains(version.as_str());
            let install_dir = manager.install_dir(runtime, &version);
            let installed = if available_in_catalog {
                manager.is_installed(runtime, &version, target)
            } else {
                install_dir.is_dir()
            };
            let disk_usage_bytes = if installed {
                directory_size_bytes(&install_dir).unwrap_or(0)
            } else {
                0
            };
            let referencing_projects = projects_referencing_runtime(runtime, &version, projects);

            RuntimeVersionInfo {
                runtime,
                version,
                available_in_catalog,
                installed,
                install_dir,
                disk_usage_bytes,
                referencing_projects,
            }
        })
        .collect()
}

/// Inspects all managed [`RuntimeKind`] entries on `target` in canonical display order.
pub(crate) fn inspect_all_runtime_versions(
    manager: &RuntimeManager,
    target: &str,
    projects: &[Project],
) -> Vec<RuntimeVersionInfo> {
    let mut entries = Vec::new();

    for runtime in RuntimeKind::ALL {
        entries.extend(inspect_runtime_versions(manager, runtime, target, projects));
    }

    entries
}

/// Safely uninstalls an unused runtime version directory from disk and returns reclaimed bytes.
///
/// Refuses with [`RuntimeError::InUse`] if any project in `projects` references `(runtime, version)`.
/// For [`RuntimeKind::Composer`], also updates or removes `<runtimes_root>/composer/composer.phar`
/// so `phlox-shim` never sees a dangling symlink.
///
/// # Errors
///
/// Returns [`RuntimeError::InvalidVersion`] if `version` is empty or contains path separators,
/// [`RuntimeError::InUse`] if referenced by any registered project, [`RuntimeError::NotInstalled`]
/// if the version directory does not exist, or [`RuntimeError::Io`] on filesystem failure.
pub(crate) fn uninstall_runtime_version(
    manager: &RuntimeManager,
    runtime: RuntimeKind,
    version: &str,
    projects: &[Project],
) -> Result<UninstallOutcome, RuntimeError> {
    validate_version_segment(runtime, version)?;

    let referencing = projects_referencing_runtime(runtime, version, projects);

    if !referencing.is_empty() {
        return Err(RuntimeError::InUse {
            runtime,
            version: version.to_string(),
            projects: referencing.into_iter().map(|r| r.project_name).collect(),
        });
    }

    let install_dir = manager.install_dir(runtime, version);

    if !install_dir.exists() {
        return Err(RuntimeError::NotInstalled {
            runtime,
            version: version.to_string(),
            install_dir,
        });
    }

    let reclaimed_bytes = directory_size_bytes(&install_dir)?;

    fs::remove_dir_all(&install_dir).map_err(|source| RuntimeError::Io {
        path: install_dir.clone(),
        source,
    })?;

    if runtime == RuntimeKind::Composer {
        reconcile_composer_phar_link(manager.runtimes_root())?;
    }

    Ok(UninstallOutcome {
        runtime,
        version: version.to_string(),
        removed_dir: install_dir,
        reclaimed_bytes,
    })
}

/// Points `<runtimes_root>/composer/composer.phar` at `<version>/composer.phar` so `phlox-shim`
/// resolves the installed managed Composer PHAR directly.
///
/// # Errors
///
/// Returns [`RuntimeError::MissingBinary`] if the versioned `composer.phar` does not exist,
/// or [`RuntimeError::Io`] if replacing the link/file fails.
pub(crate) fn sync_composer_phar_link(
    runtimes_root: &Path,
    version: &str,
) -> Result<PathBuf, RuntimeError> {
    let versioned_phar = composer_version_phar_path(runtimes_root, version);

    if !versioned_phar.is_file() {
        return Err(RuntimeError::MissingBinary {
            artifact: "composer".to_string(),
            expected_path: versioned_phar,
        });
    }

    let link_path = composer_phar_path(runtimes_root);

    if fs::symlink_metadata(&link_path).is_ok() {
        fs::remove_file(&link_path).map_err(|source| RuntimeError::Io {
            path: link_path.clone(),
            source,
        })?;
    }

    #[cfg(unix)]
    {
        let relative_target = PathBuf::from(version).join(COMPOSER_PHAR_FILE_NAME);

        std::os::unix::fs::symlink(&relative_target, &link_path).map_err(|source| {
            RuntimeError::Io {
                path: link_path.clone(),
                source,
            }
        })?;
    }

    #[cfg(not(unix))]
    {
        fs::copy(&versioned_phar, &link_path).map_err(|source| RuntimeError::Io {
            path: link_path.clone(),
            source,
        })?;
    }

    Ok(link_path)
}

/// Updates `<runtimes_root>/composer/composer.phar` to point to the newest installed Composer
/// version, or removes it if no Composer versions remain installed.
pub(crate) fn reconcile_composer_phar_link(runtimes_root: &Path) -> Result<(), RuntimeError> {
    let mut remaining: Vec<String> =
        discover_installed_version_dirs(runtimes_root, RuntimeKind::Composer)
            .into_iter()
            .filter(|version| composer_version_phar_path(runtimes_root, version).is_file())
            .collect();

    sort_versions_descending(&mut remaining);

    if let Some(newest) = remaining.first() {
        sync_composer_phar_link(runtimes_root, newest)?;
        return Ok(());
    }

    let link_path = composer_phar_path(runtimes_root);

    if fs::symlink_metadata(&link_path).is_ok() {
        fs::remove_file(&link_path).map_err(|source| RuntimeError::Io {
            path: link_path,
            source,
        })?;
    }

    Ok(())
}

/// Returns `true` if `project` is configured to use `(runtime, version)`.
fn project_references_runtime(project: &Project, runtime: RuntimeKind, version: &str) -> bool {
    match runtime {
        RuntimeKind::Php => project.php_version.trim() == version,
        RuntimeKind::Mysql => {
            project.parsed_db_engine() == Some(DbEngine::Mysql)
                && project.db_version.as_deref().map(str::trim) == Some(version)
        }
        RuntimeKind::Mariadb => {
            project.parsed_db_engine() == Some(DbEngine::Mariadb)
                && project.db_version.as_deref().map(str::trim) == Some(version)
        }
        RuntimeKind::Postgres => {
            project.parsed_db_engine() == Some(DbEngine::Postgresql)
                && project.db_version.as_deref().map(str::trim) == Some(version)
        }
        RuntimeKind::Composer => {
            project.composer_version.as_deref().map(str::trim) == Some(version)
        }
        RuntimeKind::Caddy
        | RuntimeKind::Httpd
        | RuntimeKind::Nginx
        | RuntimeKind::PhpMyAdmin
        | RuntimeKind::Adminer
        | RuntimeKind::Mailpit
        | RuntimeKind::Valkey
        | RuntimeKind::Memcached => false,
    }
}

/// Lists non-hidden version directory names currently present under `<runtimes_root>/<runtime>`.
fn discover_installed_version_dirs(runtimes_root: &Path, runtime: RuntimeKind) -> Vec<String> {
    let runtime_dir = runtimes_root.join(runtime.as_str());
    let Ok(entries) = fs::read_dir(&runtime_dir) else {
        return Vec::new();
    };

    let mut versions = Vec::new();

    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if !file_type.is_dir() {
            continue;
        }

        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };

        if name.starts_with('.') {
            continue;
        }

        if runtime_install_dir(runtimes_root, runtime.as_str(), &name).is_dir() {
            versions.push(name);
        }
    }

    versions
}

/// Validates that `version` is a safe single path segment without traversal characters.
fn validate_version_segment(runtime: RuntimeKind, version: &str) -> Result<(), RuntimeError> {
    let trimmed = version.trim();

    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(RuntimeError::InvalidVersion {
            runtime,
            version: version.to_string(),
        });
    }

    Ok(())
}
