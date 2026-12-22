//! Runtime feed catalog parsing and target-platform version lookup.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::paths::{custom_php_runtimes_path, ensure_parent_dir};

/// Embedded copy of `feeds/catalog.json` compiled into `phlox-core`.
const EMBEDDED_CATALOG_JSON: &str = include_str!("../../../feeds/catalog.json");

/// Supported Phlox runtime types managed by the on-demand downloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeKind {
    /// PHP runtime (`static-php-cli` bulk CLI + PHP-FPM binaries).
    Php,
    /// Caddy reverse proxy binary.
    Caddy,
    /// Relocatable Apache `httpd` binary and modules.
    Httpd,
    /// Relocatable Nginx binary compiled with HTTP, FastCGI, gzip, and rewrite modules.
    Nginx,
    /// MySQL Community Server (`mysqld` + `mysql`).
    Mysql,
    /// MariaDB Server (`mariadbd` + `mariadb`).
    Mariadb,
    /// PostgreSQL Server (`postgres` + `psql` + `initdb`).
    #[serde(alias = "postgresql")]
    Postgres,
    /// Managed Composer PHAR executed via the project's PHP runtime.
    Composer,
    /// phpMyAdmin web UI for MySQL and MariaDB.
    #[serde(rename = "phpmyadmin")]
    PhpMyAdmin,
    /// Adminer standalone web UI for MySQL, MariaDB, PostgreSQL, and SQLite.
    #[serde(rename = "adminer")]
    Adminer,
    /// Mailpit local SMTP testing server and Web UI.
    #[serde(rename = "mailpit")]
    Mailpit,
    /// Valkey (Redis-compatible) cache and queue server.
    #[serde(rename = "valkey")]
    Valkey,
    /// Memcached in-memory object caching server.
    #[serde(rename = "memcached")]
    Memcached,
}

impl RuntimeKind {
    /// All runtime kinds managed by Phlox in display order.
    pub const ALL: [Self; 13] = [
        Self::Php,
        Self::Mysql,
        Self::Mariadb,
        Self::Postgres,
        Self::Composer,
        Self::Caddy,
        Self::Httpd,
        Self::Nginx,
        Self::PhpMyAdmin,
        Self::Adminer,
        Self::Mailpit,
        Self::Valkey,
        Self::Memcached,
    ];

    /// Returns the canonical lowercase directory and catalog key for this runtime.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Php => "php",
            Self::Caddy => "caddy",
            Self::Httpd => "httpd",
            Self::Nginx => "nginx",
            Self::Mysql => "mysql",
            Self::Mariadb => "mariadb",
            Self::Postgres => "postgres",
            Self::Composer => "composer",
            Self::PhpMyAdmin => "phpmyadmin",
            Self::Adminer => "adminer",
            Self::Mailpit => "mailpit",
            Self::Valkey => "valkey",
            Self::Memcached => "memcached",
        }
    }

    /// Returns a human-readable display name for UI labels.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Php => "PHP",
            Self::Caddy => "Caddy",
            Self::Httpd => "Apache httpd",
            Self::Nginx => "Nginx",
            Self::Mysql => "MySQL",
            Self::Mariadb => "MariaDB",
            Self::Postgres => "PostgreSQL",
            Self::Composer => "Composer",
            Self::PhpMyAdmin => "phpMyAdmin",
            Self::Adminer => "Adminer",
            Self::Mailpit => "Mailpit",
            Self::Valkey => "Valkey",
            Self::Memcached => "Memcached",
        }
    }

    /// Returns `true` if this runtime is a PHP web application rather than an OS executable binary.
    pub fn is_web_tool(self) -> bool {
        matches!(self, Self::PhpMyAdmin | Self::Adminer)
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported archive and standalone artifact formats referenced in `feeds/catalog.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveFormat {
    /// Gzip-compressed POSIX tar archive (`.tar.gz`).
    #[serde(rename = "tar.gz")]
    TarGz,
    /// XZ-compressed POSIX tar archive (`.tar.xz`).
    #[serde(rename = "tar.xz")]
    TarXz,
    /// ZIP archive (`.zip`).
    #[serde(rename = "zip")]
    Zip,
    /// Standalone PHP archive file (`.phar`).
    #[serde(rename = "phar")]
    Phar,
    /// Standalone raw file (e.g. single PHP script).
    #[serde(rename = "php")]
    RawFile,
}

/// Errors returned while loading or querying the runtime catalog.
#[derive(Debug, Error)]
pub enum CatalogError {
    /// The current OS/architecture combination is not supported by Phlox.
    #[error("unsupported platform target: {os}-{arch}")]
    UnsupportedPlatform {
        /// Rust `std::env::consts::OS` identifier.
        os: String,
        /// Rust `std::env::consts::ARCH` identifier.
        arch: String,
    },

    /// Deserializing the JSON runtime catalog failed.
    #[error("failed to parse runtime catalog JSON: {0}")]
    Parse(#[from] serde_json::Error),

    /// The requested runtime version is unavailable for the given platform target.
    #[error("runtime {runtime} version {version} is not available for target {target}")]
    UnavailableRuntime {
        /// Runtime identifier.
        runtime: RuntimeKind,
        /// Requested version string.
        version: String,
        /// Target platform identifier.
        target: String,
    },

    /// A user-defined custom PHP runtime entry failed validation.
    #[error("invalid custom PHP runtime: {0}")]
    InvalidCustomPhp(String),

    /// Filesystem I/O failure while loading or saving custom PHP runtimes.
    #[error("failed to access {path}: {source}")]
    Io {
        /// Filesystem path that failed.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

/// User-defined custom PHP runtime URL entry persisted in `~/.phlox/custom-php-runtimes.json`.
///
/// Enables installing legacy or custom PHP builds (such as PHP `5.6.40` or `7.4.33`) from
/// user-supplied archive URLs alongside the built-in `static-php-cli` catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomPhpRuntime {
    /// PHP version label (e.g. `"7.4.33"` or `"5.6.40"`).
    pub version: String,
    /// Direct HTTP(S) download URL for the PHP CLI archive (or combined CLI+FPM archive).
    pub cli_url: String,
    /// Optional direct HTTP(S) download URL for the PHP-FPM archive.
    ///
    /// When `None`, Phlox treats `cli_url` as a combined archive containing both `php` and `php-fpm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fpm_url: Option<String>,
    /// Optional 64-character hex SHA-256 checksum for `cli_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_sha256: Option<String>,
    /// Optional 64-character hex SHA-256 checksum for `fpm_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fpm_sha256: Option<String>,
}

/// Parsed Phlox runtime catalog from `feeds/catalog.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeCatalog {
    /// Catalog schema version.
    pub schema_version: u32,
    /// Supported target identifiers (e.g. `macos-aarch64`, `linux-x86_64`).
    pub targets: Vec<String>,
    /// Runtime definitions keyed by runtime type.
    pub runtimes: CatalogRuntimes,
}

/// Top-level runtimes section in `feeds/catalog.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct CatalogRuntimes {
    /// PHP CLI and PHP-FPM feed metadata and version matrix.
    pub php: PhpCatalog,
    /// Caddy reverse proxy feed metadata and version matrix.
    pub caddy: StandardRuntimeCatalog,
    /// Relocatable Apache `httpd` feed metadata and version matrix.
    pub httpd: StandardRuntimeCatalog,
    /// Relocatable Nginx feed metadata and version matrix.
    #[serde(default)]
    pub nginx: StandardRuntimeCatalog,
    /// MySQL Community Server feed metadata and version matrix.
    #[serde(default)]
    pub mysql: StandardRuntimeCatalog,
    /// MariaDB Server feed metadata and version matrix.
    #[serde(default)]
    pub mariadb: StandardRuntimeCatalog,
    /// PostgreSQL Server feed metadata and version matrix.
    #[serde(default)]
    pub postgresql: StandardRuntimeCatalog,
    /// Managed Composer PHAR feed metadata and versions.
    #[serde(default)]
    pub composer: PlatformIndependentCatalog,
    /// phpMyAdmin web UI feed metadata and versions.
    #[serde(default)]
    pub phpmyadmin: PlatformIndependentCatalog,
    /// Adminer web UI feed metadata and versions.
    #[serde(default)]
    pub adminer: PlatformIndependentCatalog,
    /// Mailpit local email testing server feed metadata and version matrix.
    #[serde(default)]
    pub mailpit: StandardRuntimeCatalog,
    /// Valkey cache and queue server feed metadata and version matrix.
    #[serde(default)]
    pub valkey: StandardRuntimeCatalog,
    /// Memcached object caching server feed metadata and version matrix.
    #[serde(default)]
    pub memcached: StandardRuntimeCatalog,
}

/// PHP runtime feed definition in `feeds/catalog.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct PhpCatalog {
    /// Default archive format for PHP tarballs.
    #[serde(default = "default_tar_gz")]
    pub archive_format: ArchiveFormat,
    /// Number of leading path components to strip during extraction.
    #[serde(default)]
    pub strip_components: usize,
    /// Available PHP versions keyed by version string (e.g. `"8.4.23"`).
    pub versions: BTreeMap<String, PhpVersionTargets>,
}

/// Target matrices for a single PHP version (`cli` and `fpm`).
#[derive(Debug, Clone, Deserialize)]
pub struct PhpVersionTargets {
    /// Available `php` CLI builds keyed by target identifier.
    pub cli: BTreeMap<String, CatalogArtifact>,
    /// Available `php-fpm` builds keyed by target identifier.
    pub fpm: BTreeMap<String, CatalogArtifact>,
}

/// Standard target-matrix runtime feed definition (used by Caddy, Apache `httpd`, MySQL, MariaDB, and PostgreSQL).
#[derive(Debug, Clone, Deserialize)]
pub struct StandardRuntimeCatalog {
    /// Default archive format for this runtime's tarballs.
    #[serde(default = "default_tar_gz")]
    pub archive_format: ArchiveFormat,
    /// Number of leading path components to strip during extraction.
    #[serde(default)]
    pub strip_components: usize,
    /// Available versions keyed by version string.
    #[serde(default)]
    pub versions: BTreeMap<String, StandardVersionTargets>,
}

impl Default for StandardRuntimeCatalog {
    fn default() -> Self {
        Self {
            archive_format: default_tar_gz(),
            strip_components: 0,
            versions: BTreeMap::new(),
        }
    }
}

/// Target map for a single version of a standard runtime (Caddy, Apache `httpd`).
#[derive(Debug, Clone, Deserialize)]
pub struct StandardVersionTargets {
    /// Target artifacts keyed by platform target identifier.
    pub targets: BTreeMap<String, CatalogArtifact>,
}

/// Platform-independent runtime feed definition (used by phpMyAdmin and Adminer).
#[derive(Debug, Clone, Deserialize)]
pub struct PlatformIndependentCatalog {
    /// Default archive or standalone artifact format for this runtime.
    #[serde(default = "default_tar_gz")]
    pub archive_format: ArchiveFormat,
    /// Number of leading path components to strip during extraction.
    #[serde(default)]
    pub strip_components: usize,
    /// Available versions keyed by version string.
    #[serde(default)]
    pub versions: BTreeMap<String, PlatformIndependentVersion>,
}

impl Default for PlatformIndependentCatalog {
    fn default() -> Self {
        Self {
            archive_format: default_tar_gz(),
            strip_components: 0,
            versions: BTreeMap::new(),
        }
    }
}

/// Single version entry inside a [`PlatformIndependentCatalog`].
#[derive(Debug, Clone, Deserialize)]
pub struct PlatformIndependentVersion {
    /// Direct download URL for the archive or standalone PHP file.
    pub url: String,
    /// Optional pinned lowercase hex SHA-256 checksum.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Optional upstream URL serving a SHA-256 checksum sidecar file.
    #[serde(default)]
    pub sha256_url: Option<String>,
    /// Optional archive format override for this version.
    #[serde(default)]
    pub archive_format: Option<ArchiveFormat>,
    /// Optional `strip_components` override for this version.
    #[serde(default)]
    pub strip_components: Option<usize>,
    /// Optional standalone filename saved inside the installation directory (e.g. `"adminer-6.3.2.php"`).
    #[serde(default)]
    pub filename: Option<String>,
    /// Optional web entrypoint filename inside the installation directory (e.g. `"index.php"`).
    #[serde(default)]
    pub entrypoint: Option<String>,
    /// Optional upstream PHP version constraint string (e.g. `">=7.2,<8.4"`).
    #[serde(default)]
    pub php_constraint: Option<String>,
    /// Optional minimum PHP version required by this runtime (e.g. `"7.2.5"` for Composer).
    #[serde(default)]
    pub min_php: Option<String>,
}

/// Single downloadable archive or binary entry inside `feeds/catalog.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct CatalogArtifact {
    /// Direct download URL for the artifact.
    pub url: String,
    /// Optional pinned lowercase hex SHA-256 checksum.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Optional upstream URL serving a SHA-256 checksum sidecar file.
    #[serde(default)]
    pub sha256_url: Option<String>,
    /// Optional archive format override for this specific target.
    #[serde(default)]
    pub archive_format: Option<ArchiveFormat>,
    /// Optional `strip_components` override for this specific target.
    #[serde(default)]
    pub strip_components: Option<usize>,
    /// Optional relative path to the primary binary inside the extracted directory.
    #[serde(default)]
    pub binary: Option<String>,
    /// Optional map of named binaries inside the extracted directory.
    #[serde(default)]
    pub binaries: Option<BTreeMap<String, String>>,
}

/// Concrete download artifact resolved from [`RuntimeCatalog`] for a single download step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadArtifact {
    /// Human-readable label for progress reporting (e.g. `"php-cli"`, `"php-fpm"`, `"caddy"`).
    pub label: String,
    /// HTTP(S) URL to download.
    pub url: String,
    /// Optional pinned SHA-256 hex digest from the catalog.
    pub sha256: Option<String>,
    /// Optional upstream SHA-256 sidecar URL to fetch and parse if `sha256` is absent.
    pub sha256_url: Option<String>,
    /// Archive format to use when extracting this artifact.
    pub archive_format: ArchiveFormat,
    /// Number of leading path components to strip during extraction.
    pub strip_components: usize,
    /// Relative paths of binaries expected to exist after extraction.
    pub expected_binaries: Vec<String>,
}

/// Resolved installation plan for a runtime version on a specific platform target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDownloadPlan {
    /// Runtime being installed.
    pub runtime: RuntimeKind,
    /// Version string being installed.
    pub version: String,
    /// Target platform identifier (e.g. `"macos-aarch64"`).
    pub target: String,
    /// Ordered list of artifacts to download, verify, and extract into the same install root.
    pub artifacts: Vec<DownloadArtifact>,
}

impl RuntimeDownloadPlan {
    /// Returns all unique expected relative binary paths across all artifacts in this plan.
    pub fn expected_binaries(&self) -> Vec<String> {
        let mut binaries = Vec::new();

        for artifact in &self.artifacts {
            for binary in &artifact.expected_binaries {
                if !binaries.contains(binary) {
                    binaries.push(binary.clone());
                }
            }
        }

        binaries
    }
}

impl RuntimeCatalog {
    /// Loads and parses the embedded `feeds/catalog.json`.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::Parse`] if the embedded JSON cannot be parsed.
    pub fn embedded() -> Result<Self, CatalogError> {
        Self::from_json(EMBEDDED_CATALOG_JSON)
    }

    /// Loads the embedded `feeds/catalog.json` and merges any user-defined custom PHP runtimes
    /// stored under `phlox_dir` (`~/.phlox/custom-php-runtimes.json`) for `target`.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError`] if the embedded catalog or custom PHP JSON cannot be parsed or read.
    pub fn embedded_for_phlox_dir(phlox_dir: &Path, target: &str) -> Result<Self, CatalogError> {
        let mut catalog = Self::embedded()?;
        let custom_entries = load_custom_php_runtimes(phlox_dir)?;
        catalog.merge_custom_php_runtimes(target, &custom_entries);

        Ok(catalog)
    }

    /// Merges user-defined [`CustomPhpRuntime`] entries into this catalog's PHP version matrix
    /// for `target`, without overwriting built-in catalog entries for the same version.
    pub fn merge_custom_php_runtimes(&mut self, target: &str, entries: &[CustomPhpRuntime]) {
        for entry in entries {
            let Ok(normalized) = validate_custom_php_runtime(entry) else {
                continue;
            };

            let cli_format = detect_archive_format_from_url(&normalized.cli_url);
            let fpm_url = normalized
                .fpm_url
                .clone()
                .unwrap_or_else(|| normalized.cli_url.clone());
            let fpm_format = detect_archive_format_from_url(&fpm_url);
            let fpm_sha256 = if normalized.fpm_url.is_some() {
                normalized.fpm_sha256.clone()
            } else {
                normalized.cli_sha256.clone()
            };

            let version_entry = self
                .runtimes
                .php
                .versions
                .entry(normalized.version.clone())
                .or_insert_with(|| PhpVersionTargets {
                    cli: BTreeMap::new(),
                    fpm: BTreeMap::new(),
                });

            version_entry
                .cli
                .entry(target.to_string())
                .or_insert_with(|| CatalogArtifact {
                    url: normalized.cli_url.clone(),
                    sha256: normalized.cli_sha256.clone(),
                    sha256_url: None,
                    archive_format: Some(cli_format),
                    strip_components: None,
                    binary: Some("php".to_string()),
                    binaries: None,
                });

            version_entry
                .fpm
                .entry(target.to_string())
                .or_insert_with(|| CatalogArtifact {
                    url: fpm_url,
                    sha256: fpm_sha256,
                    sha256_url: None,
                    archive_format: Some(fpm_format),
                    strip_components: None,
                    binary: Some("php-fpm".to_string()),
                    binaries: None,
                });
        }
    }

    /// Parses a [`RuntimeCatalog`] from a JSON string.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::Parse`] if the JSON is malformed or missing required fields.
    pub fn from_json(json: &str) -> Result<Self, CatalogError> {
        let catalog: Self = serde_json::from_str(json)?;

        Ok(catalog)
    }

    /// Returns available versions for `runtime` on `target`, sorted from newest to oldest.
    pub fn available_versions(&self, runtime: RuntimeKind, target: &str) -> Vec<String> {
        let mut versions: Vec<String> = match runtime {
            RuntimeKind::Php => self
                .runtimes
                .php
                .versions
                .iter()
                .filter(|(_version, entry)| {
                    entry.cli.contains_key(target) && entry.fpm.contains_key(target)
                })
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Caddy => self
                .runtimes
                .caddy
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Httpd => self
                .runtimes
                .httpd
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Nginx => self
                .runtimes
                .nginx
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Mysql => self
                .runtimes
                .mysql
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Mariadb => self
                .runtimes
                .mariadb
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Postgres => self
                .runtimes
                .postgresql
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Composer => self.runtimes.composer.versions.keys().cloned().collect(),
            RuntimeKind::PhpMyAdmin => self.runtimes.phpmyadmin.versions.keys().cloned().collect(),
            RuntimeKind::Adminer => self.runtimes.adminer.versions.keys().cloned().collect(),
            RuntimeKind::Mailpit => self
                .runtimes
                .mailpit
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Valkey => self
                .runtimes
                .valkey
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
            RuntimeKind::Memcached => self
                .runtimes
                .memcached
                .versions
                .iter()
                .filter(|(_version, entry)| entry.targets.contains_key(target))
                .map(|(version, _entry)| version.clone())
                .collect(),
        };

        sort_versions_descending(&mut versions);

        versions
    }

    /// Returns available versions for `runtime` on the current host OS and architecture.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::UnsupportedPlatform`] if the current OS/arch is unsupported.
    pub fn available_versions_for_current_target(
        &self,
        runtime: RuntimeKind,
    ) -> Result<Vec<String>, CatalogError> {
        let target = current_target()?;

        Ok(self.available_versions(runtime, target))
    }

    /// Returns PHP versions available for `target` (having both `cli` and `fpm` builds),
    /// sorted from newest to oldest.
    pub fn available_php_versions(&self, target: &str) -> Vec<String> {
        self.available_versions(RuntimeKind::Php, target)
    }

    /// Returns PHP versions available for the current host OS and CPU architecture,
    /// sorted from newest to oldest.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::UnsupportedPlatform`] if the current OS/arch is unsupported.
    pub fn available_php_versions_for_current_target(&self) -> Result<Vec<String>, CatalogError> {
        self.available_versions_for_current_target(RuntimeKind::Php)
    }

    /// Returns `true` if `version` has both `cli` and `fpm` builds available for `target`.
    pub fn is_php_version_available(&self, version: &str, target: &str) -> bool {
        self.runtimes
            .php
            .versions
            .get(version)
            .is_some_and(|entry| entry.cli.contains_key(target) && entry.fpm.contains_key(target))
    }

    /// Returns MySQL versions available for `target`, sorted from newest to oldest.
    pub fn available_mysql_versions(&self, target: &str) -> Vec<String> {
        self.available_versions(RuntimeKind::Mysql, target)
    }

    /// Returns MariaDB versions available for `target`, sorted from newest to oldest.
    pub fn available_mariadb_versions(&self, target: &str) -> Vec<String> {
        self.available_versions(RuntimeKind::Mariadb, target)
    }

    /// Returns PostgreSQL versions available for `target`, sorted from newest to oldest.
    pub fn available_postgres_versions(&self, target: &str) -> Vec<String> {
        self.available_versions(RuntimeKind::Postgres, target)
    }

    /// Returns platform-independent Composer PHAR versions available in the catalog, newest first.
    pub fn available_composer_versions(&self) -> Vec<String> {
        self.available_versions(RuntimeKind::Composer, "any")
    }

    /// Returns the minimum PHP version required by Composer `version` (e.g. `"7.2.5"` or `"5.3.0"`), if defined.
    pub fn composer_min_php(&self, version: &str) -> Option<&str> {
        self.runtimes
            .composer
            .versions
            .get(version)
            .and_then(|entry| entry.min_php.as_deref())
    }

    /// Returns `true` when `php_version` satisfies the catalog `min_php` requirement for `composer_version`.
    pub fn is_php_compatible_with_composer(&self, php_version: &str, composer_version: &str) -> bool {
        let Some(min_php) = self.composer_min_php(composer_version) else {
            return true;
        };

        version_at_least(php_version, min_php)
    }

    /// Returns platform-independent phpMyAdmin versions available in the catalog, newest first.
    pub fn available_phpmyadmin_versions(&self) -> Vec<String> {
        self.available_versions(RuntimeKind::PhpMyAdmin, "any")
    }

    /// Returns platform-independent Adminer versions available in the catalog, newest first.
    pub fn available_adminer_versions(&self) -> Vec<String> {
        self.available_versions(RuntimeKind::Adminer, "any")
    }

    /// Returns the catalog filename for Adminer `version` (e.g. `"adminer-6.3.2.php"`), if defined.
    pub fn adminer_script_filename(&self, version: &str) -> Option<&str> {
        self.runtimes
            .adminer
            .versions
            .get(version)
            .and_then(|entry| entry.filename.as_deref())
    }

    /// Resolves the ordered [`RuntimeDownloadPlan`] for `(runtime, version, target)`.
    ///
    /// For [`RuntimeKind::Php`], the plan includes both `cli` and `fpm` artifacts.
    /// For [`RuntimeKind::Caddy`] and [`RuntimeKind::Httpd`], the plan contains the single
    /// platform archive artifact.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::UnavailableRuntime`] if the version or target is absent.
    pub fn resolve_download_plan(
        &self,
        runtime: RuntimeKind,
        version: &str,
        target: &str,
    ) -> Result<RuntimeDownloadPlan, CatalogError> {
        let artifacts = match runtime {
            RuntimeKind::Php => {
                let entry = self.runtimes.php.versions.get(version).ok_or_else(|| {
                    CatalogError::UnavailableRuntime {
                        runtime,
                        version: version.to_string(),
                        target: target.to_string(),
                    }
                })?;

                let cli =
                    entry
                        .cli
                        .get(target)
                        .ok_or_else(|| CatalogError::UnavailableRuntime {
                            runtime,
                            version: version.to_string(),
                            target: target.to_string(),
                        })?;

                let fpm =
                    entry
                        .fpm
                        .get(target)
                        .ok_or_else(|| CatalogError::UnavailableRuntime {
                            runtime,
                            version: version.to_string(),
                            target: target.to_string(),
                        })?;

                if cli.url == fpm.url {
                    let mut combined = build_download_artifact(
                        "php",
                        cli,
                        self.runtimes.php.archive_format,
                        self.runtimes.php.strip_components,
                    );
                    let fpm_artifact = build_download_artifact(
                        "php-fpm",
                        fpm,
                        self.runtimes.php.archive_format,
                        self.runtimes.php.strip_components,
                    );

                    for binary in fpm_artifact.expected_binaries {
                        if !combined.expected_binaries.contains(&binary) {
                            combined.expected_binaries.push(binary);
                        }
                    }

                    vec![combined]
                } else {
                    vec![
                        build_download_artifact(
                            "php-cli",
                            cli,
                            self.runtimes.php.archive_format,
                            self.runtimes.php.strip_components,
                        ),
                        build_download_artifact(
                            "php-fpm",
                            fpm,
                            self.runtimes.php.archive_format,
                            self.runtimes.php.strip_components,
                        ),
                    ]
                }
            }
            RuntimeKind::Caddy => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.caddy, runtime, version, target)?;

                vec![build_download_artifact(
                    "caddy",
                    artifact,
                    self.runtimes.caddy.archive_format,
                    self.runtimes.caddy.strip_components,
                )]
            }
            RuntimeKind::Httpd => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.httpd, runtime, version, target)?;

                vec![build_download_artifact(
                    "httpd",
                    artifact,
                    self.runtimes.httpd.archive_format,
                    self.runtimes.httpd.strip_components,
                )]
            }
            RuntimeKind::Nginx => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.nginx, runtime, version, target)?;

                vec![build_download_artifact(
                    "nginx",
                    artifact,
                    self.runtimes.nginx.archive_format,
                    self.runtimes.nginx.strip_components,
                )]
            }
            RuntimeKind::Mysql => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.mysql, runtime, version, target)?;

                vec![build_download_artifact(
                    "mysql",
                    artifact,
                    self.runtimes.mysql.archive_format,
                    self.runtimes.mysql.strip_components,
                )]
            }
            RuntimeKind::Mariadb => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.mariadb, runtime, version, target)?;

                vec![build_download_artifact(
                    "mariadb",
                    artifact,
                    self.runtimes.mariadb.archive_format,
                    self.runtimes.mariadb.strip_components,
                )]
            }
            RuntimeKind::Postgres => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.postgresql, runtime, version, target)?;

                vec![build_download_artifact(
                    "postgres",
                    artifact,
                    self.runtimes.postgresql.archive_format,
                    self.runtimes.postgresql.strip_components,
                )]
            }
            RuntimeKind::Composer => {
                let entry = resolve_platform_independent_version(
                    &self.runtimes.composer,
                    runtime,
                    version,
                    target,
                )?;

                vec![build_platform_independent_artifact(
                    "composer",
                    entry,
                    self.runtimes.composer.archive_format,
                    self.runtimes.composer.strip_components,
                )]
            }
            RuntimeKind::PhpMyAdmin => {
                let entry = resolve_platform_independent_version(
                    &self.runtimes.phpmyadmin,
                    runtime,
                    version,
                    target,
                )?;

                vec![build_platform_independent_artifact(
                    "phpmyadmin",
                    entry,
                    self.runtimes.phpmyadmin.archive_format,
                    self.runtimes.phpmyadmin.strip_components,
                )]
            }
            RuntimeKind::Adminer => {
                let entry = resolve_platform_independent_version(
                    &self.runtimes.adminer,
                    runtime,
                    version,
                    target,
                )?;

                vec![build_platform_independent_artifact(
                    "adminer",
                    entry,
                    self.runtimes.adminer.archive_format,
                    self.runtimes.adminer.strip_components,
                )]
            }
            RuntimeKind::Mailpit => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.mailpit, runtime, version, target)?;

                vec![build_download_artifact(
                    "mailpit",
                    artifact,
                    self.runtimes.mailpit.archive_format,
                    self.runtimes.mailpit.strip_components,
                )]
            }
            RuntimeKind::Valkey => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.valkey, runtime, version, target)?;

                vec![build_download_artifact(
                    "valkey",
                    artifact,
                    self.runtimes.valkey.archive_format,
                    self.runtimes.valkey.strip_components,
                )]
            }
            RuntimeKind::Memcached => {
                let artifact =
                    resolve_standard_artifact(&self.runtimes.memcached, runtime, version, target)?;

                vec![build_download_artifact(
                    "memcached",
                    artifact,
                    self.runtimes.memcached.archive_format,
                    self.runtimes.memcached.strip_components,
                )]
            }
        };

        Ok(RuntimeDownloadPlan {
            runtime,
            version: version.to_string(),
            target: target.to_string(),
            artifacts,
        })
    }
}

/// Resolves the Phlox catalog target identifier for the current host OS and architecture.
///
/// # Errors
///
/// Returns [`CatalogError::UnsupportedPlatform`] if the current platform is outside Phlox's
/// supported Linux and macOS targets.
pub fn current_target() -> Result<&'static str, CatalogError> {
    target_from_os_arch(std::env::consts::OS, std::env::consts::ARCH)
}

/// Pure helper that maps `(os, arch)` constants to a catalog target identifier.
///
/// # Errors
///
/// Returns [`CatalogError::UnsupportedPlatform`] for unsupported OS/architecture pairs.
pub fn target_from_os_arch(os: &str, arch: &str) -> Result<&'static str, CatalogError> {
    match (os, arch) {
        ("macos", "aarch64") => Ok("macos-aarch64"),
        ("macos", "x86_64") => Ok("macos-x86_64"),
        ("linux", "aarch64") => Ok("linux-aarch64"),
        ("linux", "x86_64") => Ok("linux-x86_64"),
        _ => Err(CatalogError::UnsupportedPlatform {
            os: os.to_string(),
            arch: arch.to_string(),
        }),
    }
}

/// Default serde helper returning [`ArchiveFormat::TarGz`].
fn default_tar_gz() -> ArchiveFormat {
    ArchiveFormat::TarGz
}

/// Looks up a target artifact in a [`StandardRuntimeCatalog`].
fn resolve_standard_artifact<'a>(
    catalog: &'a StandardRuntimeCatalog,
    runtime: RuntimeKind,
    version: &str,
    target: &str,
) -> Result<&'a CatalogArtifact, CatalogError> {
    let entry = catalog
        .versions
        .get(version)
        .ok_or_else(|| CatalogError::UnavailableRuntime {
            runtime,
            version: version.to_string(),
            target: target.to_string(),
        })?;

    entry
        .targets
        .get(target)
        .ok_or_else(|| CatalogError::UnavailableRuntime {
            runtime,
            version: version.to_string(),
            target: target.to_string(),
        })
}

/// Looks up a version entry in a [`PlatformIndependentCatalog`].
fn resolve_platform_independent_version<'a>(
    catalog: &'a PlatformIndependentCatalog,
    runtime: RuntimeKind,
    version: &str,
    target: &str,
) -> Result<&'a PlatformIndependentVersion, CatalogError> {
    catalog
        .versions
        .get(version)
        .ok_or_else(|| CatalogError::UnavailableRuntime {
            runtime,
            version: version.to_string(),
            target: target.to_string(),
        })
}

/// Converts a [`PlatformIndependentVersion`] into a resolved [`DownloadArtifact`].
fn build_platform_independent_artifact(
    label: &str,
    entry: &PlatformIndependentVersion,
    default_format: ArchiveFormat,
    default_strip_components: usize,
) -> DownloadArtifact {
    let format = entry.archive_format.unwrap_or(default_format);
    let mut expected_binaries = Vec::new();

    if matches!(format, ArchiveFormat::RawFile | ArchiveFormat::Phar) {
        if let Some(filename) = &entry.filename {
            expected_binaries.push(filename.clone());
        }
    } else if let Some(entrypoint) = &entry.entrypoint {
        expected_binaries.push(entrypoint.clone());
    }

    DownloadArtifact {
        label: label.to_string(),
        url: entry.url.clone(),
        sha256: entry.sha256.clone(),
        sha256_url: entry.sha256_url.clone(),
        archive_format: format,
        strip_components: entry.strip_components.unwrap_or(default_strip_components),
        expected_binaries,
    }
}

/// Converts a raw [`CatalogArtifact`] into a resolved [`DownloadArtifact`].
fn build_download_artifact(
    label: &str,
    artifact: &CatalogArtifact,
    default_format: ArchiveFormat,
    default_strip_components: usize,
) -> DownloadArtifact {
    let mut expected_binaries = Vec::new();

    if let Some(binary) = &artifact.binary {
        expected_binaries.push(binary.clone());
    }

    if let Some(binaries) = &artifact.binaries {
        for path in binaries.values() {
            if !expected_binaries.contains(path) {
                expected_binaries.push(path.clone());
            }
        }
    }

    DownloadArtifact {
        label: label.to_string(),
        url: artifact.url.clone(),
        sha256: artifact.sha256.clone(),
        sha256_url: artifact.sha256_url.clone(),
        archive_format: artifact.archive_format.unwrap_or(default_format),
        strip_components: artifact
            .strip_components
            .unwrap_or(default_strip_components),
        expected_binaries,
    }
}

/// Validates and normalizes a user-defined [`CustomPhpRuntime`] entry.
///
/// # Errors
///
/// Returns [`CatalogError::InvalidCustomPhp`] if the version string, HTTP(S) URLs, or optional
/// SHA-256 hex digests are malformed.
pub fn validate_custom_php_runtime(
    entry: &CustomPhpRuntime,
) -> Result<CustomPhpRuntime, CatalogError> {
    let version = entry.version.trim();

    if version.is_empty()
        || version.contains("..")
        || version.contains('/')
        || version.contains('\\')
        || !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
        || !version.chars().next().is_some_and(|ch| ch.is_ascii_digit())
    {
        return Err(CatalogError::InvalidCustomPhp(
            "version must start with a digit (e.g. `7.4.33` or `5.6.40`) and contain only letters, digits, `.`, `-`, or `_`".to_string(),
        ));
    }

    let cli_url = validate_custom_php_source(entry.cli_url.trim(), "PHP CLI URL or path")?;
    let fpm_url = match entry.fpm_url.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(url) => Some(validate_custom_php_source(url, "PHP-FPM URL or path")?),
    };

    if cli_url.starts_with("file://") && !is_archive_source(&cli_url) && fpm_url.is_none() {
        return Err(CatalogError::InvalidCustomPhp(
            "PHP-FPM binary path or archive is required when registering a local PHP CLI binary"
                .to_string(),
        ));
    }

    let cli_sha256 = normalize_optional_sha256(entry.cli_sha256.as_deref(), "CLI SHA-256")?;
    let fpm_sha256 = normalize_optional_sha256(entry.fpm_sha256.as_deref(), "FPM SHA-256")?;

    Ok(CustomPhpRuntime {
        version: version.to_string(),
        cli_url,
        fpm_url,
        cli_sha256,
        fpm_sha256,
    })
}

/// Returns `true` when `source` ends with a supported archive extension (`.tar.gz`, `.tgz`,
/// `.tar.xz`, `.txz`, or `.zip`), ignoring URL query parameters or fragments.
pub fn is_archive_source(source: &str) -> bool {
    let path_part = source
        .split(['?', '#'])
        .next()
        .unwrap_or(source)
        .to_ascii_lowercase();

    path_part.ends_with(".tar.gz")
        || path_part.ends_with(".tgz")
        || path_part.ends_with(".tar.xz")
        || path_part.ends_with(".txz")
        || path_part.ends_with(".zip")
}

/// Infers a PHP version label (such as `7.4.33` or `5.6.40`) from an archive URL or local path.
pub fn infer_php_version_from_source(source: &str) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }

    let path_part = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let bytes = path_part.as_bytes();
    let mut best_two_part: Option<String> = None;

    for idx in 0..bytes.len() {
        if !bytes[idx].is_ascii_digit() {
            continue;
        }
        // Only start at a boundary so we don't match mid-number (e.g. `17.4`).
        if idx > 0 && bytes[idx - 1].is_ascii_digit() {
            continue;
        }

        let rest = &path_part[idx..];
        let mut parts = Vec::new();
        let mut consumed = 0;

        for seg in rest.split('.') {
            let digits_len = seg.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len == 0 {
                break;
            }
            parts.push(&seg[..digits_len]);
            consumed += digits_len;
            if digits_len < seg.len() || parts.len() == 3 {
                break;
            }
            consumed += 1; // '.'
        }

        if parts.len() == 3 {
            let major: u32 = parts[0].parse().ok()?;
            if (4..=9).contains(&major) {
                let candidate = format!("{}.{}.{}", parts[0], parts[1], parts[2]);
                let end_idx = idx + consumed;
                let next_ok =
                    end_idx >= path_part.len() || !path_part.as_bytes()[end_idx].is_ascii_digit();
                if next_ok {
                    return Some(candidate);
                }
            }
        } else if parts.len() == 2 && best_two_part.is_none() {
            if let Ok(major) = parts[0].parse::<u32>() {
                if (4..=9).contains(&major) {
                    best_two_part = Some(format!("{}.{}", parts[0], parts[1]));
                }
            }
        }
    }

    best_two_part
}

/// Infers the [`ArchiveFormat`] from a download URL's path extension (defaulting to `.tar.gz`).
pub fn detect_archive_format_from_url(url: &str) -> ArchiveFormat {
    let path_part = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();

    if path_part.ends_with(".tar.xz") || path_part.ends_with(".txz") {
        ArchiveFormat::TarXz
    } else if path_part.ends_with(".zip") {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    }
}

/// Loads all saved custom PHP runtime entries from `<phlox_dir>/custom-php-runtimes.json`.
///
/// Returns an empty list if the file does not exist yet.
///
/// # Errors
///
/// Returns [`CatalogError::Io`] or [`CatalogError::Parse`] on read or JSON parse failure.
pub fn load_custom_php_runtimes(phlox_dir: &Path) -> Result<Vec<CustomPhpRuntime>, CatalogError> {
    let path = custom_php_runtimes_path(phlox_dir);

    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(CatalogError::Io { path, source }),
    };

    let entries: Vec<CustomPhpRuntime> = serde_json::from_str(&raw)?;

    Ok(entries)
}

/// Persists `entries` atomically to `<phlox_dir>/custom-php-runtimes.json`.
///
/// # Errors
///
/// Returns [`CatalogError::Io`] or [`CatalogError::Parse`] on serialization or write failure.
pub fn save_custom_php_runtimes(
    phlox_dir: &Path,
    entries: &[CustomPhpRuntime],
) -> Result<(), CatalogError> {
    let path = custom_php_runtimes_path(phlox_dir);
    ensure_parent_dir(&path).map_err(|err| CatalogError::Io {
        path: path.clone(),
        source: std::io::Error::other(err.to_string()),
    })?;

    let payload = serde_json::to_string_pretty(entries)?;
    fs::write(&path, format!("{payload}\n")).map_err(|source| CatalogError::Io { path, source })
}

/// Validates and adds or updates a custom PHP runtime entry in `<phlox_dir>/custom-php-runtimes.json`.
///
/// Rejects versions that already exist in the built-in catalog for `target`.
///
/// # Errors
///
/// Returns [`CatalogError::InvalidCustomPhp`] on invalid inputs or duplicate built-in version,
/// or [`CatalogError::Io`] / [`CatalogError::Parse`] on persistence failure.
pub fn upsert_custom_php_runtime(
    phlox_dir: &Path,
    target: &str,
    entry: CustomPhpRuntime,
) -> Result<Vec<CustomPhpRuntime>, CatalogError> {
    let normalized = validate_custom_php_runtime(&entry)?;
    let builtin = RuntimeCatalog::embedded()?;

    if builtin.is_php_version_available(&normalized.version, target) {
        return Err(CatalogError::InvalidCustomPhp(format!(
            "PHP {} is already in the built-in catalog",
            normalized.version
        )));
    }

    let mut entries = load_custom_php_runtimes(phlox_dir)?;
    entries.retain(|existing| existing.version != normalized.version);
    entries.push(normalized);
    entries.sort_by(|left, right| {
        parse_version_key(&right.version)
            .cmp(&parse_version_key(&left.version))
            .then_with(|| right.version.cmp(&left.version))
    });
    save_custom_php_runtimes(phlox_dir, &entries)?;

    Ok(entries)
}

/// Removes a saved custom PHP runtime entry by `version` from `<phlox_dir>/custom-php-runtimes.json`.
///
/// # Errors
///
/// Returns [`CatalogError::Io`] or [`CatalogError::Parse`] on read/write failure.
pub fn remove_custom_php_runtime(
    phlox_dir: &Path,
    version: &str,
) -> Result<Vec<CustomPhpRuntime>, CatalogError> {
    let mut entries = load_custom_php_runtimes(phlox_dir)?;
    entries.retain(|existing| existing.version != version);
    save_custom_php_runtimes(phlox_dir, &entries)?;

    Ok(entries)
}

/// Validates that `raw` is a non-empty `http://`, `https://`, `file://`, or absolute local path.
///
/// Absolute local paths (`/path/to/file`) are normalized to `file:///path/to/file`.
fn validate_custom_php_source(raw: &str, field_name: &str) -> Result<String, CatalogError> {
    if raw.is_empty() {
        return Err(CatalogError::InvalidCustomPhp(format!(
            "{field_name} is required"
        )));
    }

    if let Some(local_path) = raw.strip_prefix("file://") {
        if local_path.is_empty() || !local_path.starts_with('/') {
            return Err(CatalogError::InvalidCustomPhp(format!(
                "{field_name} file:// URL must be an absolute path"
            )));
        }
        return Ok(raw.to_string());
    }

    if raw.starts_with('/') {
        return Ok(format!("file://{raw}"));
    }

    if raw.chars().any(char::is_whitespace) {
        return Err(CatalogError::InvalidCustomPhp(format!(
            "{field_name} must not contain whitespace"
        )));
    }

    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .ok_or_else(|| {
            CatalogError::InvalidCustomPhp(format!(
                "{field_name} must start with https://, http://, file://, or /"
            ))
        })?;

    if rest.is_empty() || rest.starts_with('/') {
        return Err(CatalogError::InvalidCustomPhp(format!(
            "{field_name} must include a host name"
        )));
    }

    Ok(raw.to_string())
}

/// Validates and lowercases an optional 64-character hexadecimal SHA-256 digest.
fn normalize_optional_sha256(
    raw: Option<&str>,
    field_name: &str,
) -> Result<Option<String>, CatalogError> {
    let Some(trimmed) = raw.map(str::trim).filter(|val| !val.is_empty()) else {
        return Ok(None);
    };

    if trimmed.len() != 64 || !trimmed.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(CatalogError::InvalidCustomPhp(format!(
            "{field_name} must be a 64-character hex SHA-256 digest"
        )));
    }

    Ok(Some(trimmed.to_ascii_lowercase()))
}

/// Sorts dotted version strings in descending semantic-like numeric order.
pub(crate) fn sort_versions_descending(versions: &mut [String]) {
    versions.sort_by(|left, right| {
        parse_version_key(right)
            .cmp(&parse_version_key(left))
            .then_with(|| right.cmp(left))
    });
}

/// Parses a dotted numeric version string (ignoring `+...` build metadata) into numeric segments.
fn parse_version_key(version: &str) -> Vec<u32> {
    version
        .split('+')
        .next()
        .unwrap_or(version)
        .split('.')
        .map(|segment| segment.parse::<u32>().unwrap_or(0))
        .collect()
}

/// Returns `true` when `version` is greater than or equal to `min_version` by numeric segments.
fn version_at_least(version: &str, min_version: &str) -> bool {
    let left = parse_version_key(version);
    let right = parse_version_key(min_version);
    let max_len = left.len().max(right.len());

    for idx in 0..max_len {
        let l = left.get(idx).copied().unwrap_or(0);
        let r = right.get(idx).copied().unwrap_or(0);
        if l != r {
            return l > r;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_parses_and_lists_sorted_php_versions() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        assert_eq!(catalog.schema_version, 1);

        for target in [
            "linux-x86_64",
            "linux-aarch64",
            "macos-x86_64",
            "macos-aarch64",
        ] {
            let versions = catalog.available_php_versions(target);

            assert!(!versions.is_empty(), "expected PHP versions for {target}");
            assert_eq!(versions[0], "8.5.8");
            assert!(versions.contains(&"8.4.23".to_string()));
            assert!(catalog.is_php_version_available("8.4.23", target));
            assert!(!catalog.is_php_version_available("5.6.0", target));
        }
    }

    #[test]
    fn resolves_php_caddy_and_httpd_download_plans() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        let php_plan = catalog
            .resolve_download_plan(RuntimeKind::Php, "8.4.23", "macos-aarch64")
            .expect("resolve php plan");
        assert_eq!(php_plan.artifacts.len(), 2);
        assert_eq!(php_plan.artifacts[0].label, "php-cli");
        assert_eq!(php_plan.artifacts[1].label, "php-fpm");
        assert!(php_plan.artifacts[0].sha256.is_some());
        assert!(php_plan.artifacts[1].sha256.is_some());
        assert_eq!(php_plan.expected_binaries(), vec!["php", "php-fpm"]);

        let caddy_plan = catalog
            .resolve_download_plan(RuntimeKind::Caddy, "2.11.9", "macos-aarch64")
            .expect("resolve caddy plan");
        assert_eq!(caddy_plan.artifacts.len(), 1);
        assert_eq!(caddy_plan.artifacts[0].label, "caddy");
        assert_eq!(caddy_plan.expected_binaries(), vec!["caddy"]);

        let httpd_plan = catalog
            .resolve_download_plan(RuntimeKind::Httpd, "2.4.43", "macos-aarch64")
            .expect("resolve httpd plan");
        assert_eq!(httpd_plan.artifacts.len(), 1);
        assert_eq!(httpd_plan.artifacts[0].label, "httpd");
        assert_eq!(httpd_plan.expected_binaries(), vec!["bin/httpd"]);

        // LocalWP httpd is not published for linux-aarch64.
        assert!(catalog
            .resolve_download_plan(RuntimeKind::Httpd, "2.4.43", "linux-aarch64")
            .is_err());
    }

    #[test]
    fn maps_supported_os_arch_pairs_and_rejects_unknown_targets() {
        assert_eq!(
            target_from_os_arch("macos", "aarch64").unwrap(),
            "macos-aarch64"
        );
        assert_eq!(
            target_from_os_arch("macos", "x86_64").unwrap(),
            "macos-x86_64"
        );
        assert_eq!(
            target_from_os_arch("linux", "aarch64").unwrap(),
            "linux-aarch64"
        );
        assert_eq!(
            target_from_os_arch("linux", "x86_64").unwrap(),
            "linux-x86_64"
        );
        assert!(target_from_os_arch("windows", "x86_64").is_err());
    }

    #[test]
    fn unknown_target_has_no_available_php_versions() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        assert!(catalog.available_php_versions("windows-x86_64").is_empty());
        assert!(!catalog.is_php_version_available("8.4.23", "windows-x86_64"));
    }

    #[test]
    fn resolves_mysql_and_mariadb_download_plans() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        let mysql_macos = catalog
            .resolve_download_plan(RuntimeKind::Mysql, "8.4.13.1", "macos-aarch64")
            .expect("resolve mysql 8.4 on macos-aarch64");
        assert_eq!(mysql_macos.artifacts.len(), 1);
        assert_eq!(mysql_macos.artifacts[0].label, "mysql");
        assert_eq!(
            mysql_macos.artifacts[0].archive_format,
            ArchiveFormat::TarGz
        );
        assert_eq!(mysql_macos.artifacts[0].strip_components, 1);
        assert!(mysql_macos.artifacts[0].sha256.is_some());
        assert!(mysql_macos
            .expected_binaries()
            .contains(&"bin/mysqld".to_string()));
        assert!(mysql_macos
            .expected_binaries()
            .contains(&"bin/mysql".to_string()));

        let mysql_linux = catalog
            .resolve_download_plan(RuntimeKind::Mysql, "8.4.13.1", "linux-x86_64")
            .expect("resolve mysql 8.4 on linux-x86_64");
        assert_eq!(
            mysql_linux.artifacts[0].archive_format,
            ArchiveFormat::TarXz
        );
        assert_eq!(mysql_linux.artifacts[0].strip_components, 1);

        // MySQL 8.4.13.1 is not published for macos-x86_64, while 8.0.46 and 5.7.28 are.
        assert!(catalog
            .resolve_download_plan(RuntimeKind::Mysql, "8.4.13.1", "macos-x86_64")
            .is_err());
        assert_eq!(
            catalog.available_mysql_versions("macos-x86_64"),
            vec!["8.0.46", "5.7.28"]
        );
        assert_eq!(
            catalog.available_mysql_versions("macos-aarch64"),
            vec!["8.4.13.1", "8.0.46", "5.7.28"]
        );

        let mysql_57 = catalog
            .resolve_download_plan(RuntimeKind::Mysql, "5.7.28", "macos-aarch64")
            .expect("resolve mysql 5.7 on macos-aarch64");
        assert_eq!(mysql_57.artifacts.len(), 1);
        assert_eq!(mysql_57.artifacts[0].archive_format, ArchiveFormat::TarGz);
        assert_eq!(mysql_57.artifacts[0].strip_components, 0);
        assert!(mysql_57.artifacts[0].sha256.is_some());
        assert!(mysql_57
            .expected_binaries()
            .contains(&"bin/mysqld".to_string()));
        assert!(mysql_57
            .expected_binaries()
            .contains(&"bin/mysql".to_string()));

        let mariadb_linux = catalog
            .resolve_download_plan(RuntimeKind::Mariadb, "11.8.10", "linux-x86_64")
            .expect("resolve mariadb 11.8 on linux-x86_64");
        assert_eq!(mariadb_linux.artifacts.len(), 1);
        assert_eq!(mariadb_linux.artifacts[0].label, "mariadb");
        assert_eq!(
            mariadb_linux.artifacts[0].archive_format,
            ArchiveFormat::TarGz
        );
        assert_eq!(mariadb_linux.artifacts[0].strip_components, 1);
        assert!(mariadb_linux.artifacts[0].sha256.is_some());
        assert!(mariadb_linux
            .expected_binaries()
            .contains(&"bin/mariadbd".to_string()));
        assert!(mariadb_linux
            .expected_binaries()
            .contains(&"bin/mariadb".to_string()));
        assert_eq!(
            catalog.available_mariadb_versions("linux-x86_64"),
            vec!["11.8.10", "11.4.14"]
        );

        // Official MariaDB tarballs are linux-x86_64 only.
        assert!(catalog
            .available_mariadb_versions("macos-aarch64")
            .is_empty());
        assert!(catalog
            .resolve_download_plan(RuntimeKind::Mariadb, "11.8.10", "macos-aarch64")
            .is_err());
    }

    #[test]
    fn resolves_postgres_download_plans() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        for target in [
            "linux-x86_64",
            "linux-aarch64",
            "macos-x86_64",
            "macos-aarch64",
        ] {
            assert_eq!(
                catalog.available_postgres_versions(target),
                vec!["18.7.0", "17.12.0"],
                "expected PostgreSQL versions for {target}"
            );

            let plan = catalog
                .resolve_download_plan(RuntimeKind::Postgres, "18.7.0", target)
                .expect("resolve postgres 18.7.0 plan");
            assert_eq!(plan.artifacts.len(), 1);
            assert_eq!(plan.artifacts[0].label, "postgres");
            assert_eq!(plan.artifacts[0].archive_format, ArchiveFormat::TarGz);
            assert_eq!(plan.artifacts[0].strip_components, 1);
            assert!(plan.artifacts[0].sha256.is_some());
            assert!(plan.artifacts[0].sha256_url.is_some());

            let binaries = plan.expected_binaries();
            assert!(binaries.contains(&"bin/postgres".to_string()));
            assert!(binaries.contains(&"bin/psql".to_string()));
            assert!(binaries.contains(&"bin/initdb".to_string()));
            assert!(binaries.contains(&"bin/pg_ctl".to_string()));
        }

        assert!(catalog
            .resolve_download_plan(RuntimeKind::Postgres, "9.6.0", "macos-aarch64")
            .is_err());
    }

    #[test]
    fn resolves_phpmyadmin_and_adminer_download_plans() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        assert_eq!(catalog.available_phpmyadmin_versions(), vec!["5.2.3"]);
        assert_eq!(catalog.available_adminer_versions(), vec!["6.3.2"]);
        assert_eq!(
            catalog.adminer_script_filename("6.3.2"),
            Some("adminer-6.3.2.php")
        );

        let pma_plan = catalog
            .resolve_download_plan(RuntimeKind::PhpMyAdmin, "5.2.3", "macos-aarch64")
            .expect("resolve phpmyadmin plan");
        assert_eq!(pma_plan.artifacts.len(), 1);
        assert_eq!(pma_plan.artifacts[0].label, "phpmyadmin");
        assert_eq!(pma_plan.artifacts[0].archive_format, ArchiveFormat::TarGz);
        assert_eq!(pma_plan.artifacts[0].strip_components, 1);
        assert!(pma_plan.artifacts[0].sha256.is_some());
        assert!(pma_plan.artifacts[0].sha256_url.is_some());
        assert_eq!(pma_plan.expected_binaries(), vec!["index.php"]);

        let adminer_plan = catalog
            .resolve_download_plan(RuntimeKind::Adminer, "6.3.2", "linux-x86_64")
            .expect("resolve adminer plan");
        assert_eq!(adminer_plan.artifacts.len(), 1);
        assert_eq!(adminer_plan.artifacts[0].label, "adminer");
        assert_eq!(
            adminer_plan.artifacts[0].archive_format,
            ArchiveFormat::RawFile
        );
        assert!(adminer_plan.artifacts[0].sha256.is_some());
        assert_eq!(adminer_plan.expected_binaries(), vec!["adminer-6.3.2.php"]);
    }

    #[test]
    fn resolves_composer_download_plan() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        assert_eq!(
            catalog.available_composer_versions(),
            vec!["2.11.3", "2.2.34", "1.10.28"]
        );
        assert_eq!(catalog.composer_min_php("2.11.3"), Some("7.2.5"));
        assert_eq!(catalog.composer_min_php("2.2.34"), Some("5.3.0"));
        assert_eq!(catalog.composer_min_php("1.10.28"), Some("5.3.0"));
        assert!(!catalog.is_php_compatible_with_composer("5.6.40", "2.11.3"));
        assert!(catalog.is_php_compatible_with_composer("5.6.40", "2.2.34"));
        assert!(catalog.is_php_compatible_with_composer("5.6.40", "1.10.28"));
        assert!(catalog.is_php_compatible_with_composer("8.4.23", "2.11.3"));

        for version in ["2.11.3", "2.2.34", "1.10.28"] {
            for target in [
                "linux-x86_64",
                "linux-aarch64",
                "macos-x86_64",
                "macos-aarch64",
            ] {
                let plan = catalog
                    .resolve_download_plan(RuntimeKind::Composer, version, target)
                    .expect("resolve composer plan");
                assert_eq!(plan.artifacts.len(), 1);
                assert_eq!(plan.artifacts[0].label, "composer");
                assert_eq!(plan.artifacts[0].archive_format, ArchiveFormat::Phar);
                assert!(plan.artifacts[0].sha256.is_some());
                assert!(plan.artifacts[0].sha256_url.is_some());
                assert_eq!(plan.expected_binaries(), vec!["composer.phar"]);
            }
        }

        assert!(catalog
            .resolve_download_plan(RuntimeKind::Composer, "1.0.0", "macos-aarch64")
            .is_err());
    }

    #[test]
    fn custom_php_runtimes_validate_persist_and_merge_split_and_combined_plans() {
        let unique = format!(
            "phlox-custom-php-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );
        let phlox_dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&phlox_dir).expect("create temp phlox dir");

        // Reject invalid versions, non-HTTP URLs, bad SHA-256, and built-in duplicates.
        assert!(validate_custom_php_runtime(&CustomPhpRuntime {
            version: "../7.4".to_string(),
            cli_url: "https://example.com/php.tar.gz".to_string(),
            fpm_url: None,
            cli_sha256: None,
            fpm_sha256: None,
        })
        .is_err());
        assert!(validate_custom_php_runtime(&CustomPhpRuntime {
            version: "7.4.33".to_string(),
            cli_url: "ftp://example.com/php.tar.gz".to_string(),
            fpm_url: None,
            cli_sha256: None,
            fpm_sha256: None,
        })
        .is_err());
        assert!(validate_custom_php_runtime(&CustomPhpRuntime {
            version: "7.4.33".to_string(),
            cli_url: "https://example.com/php.tar.gz".to_string(),
            fpm_url: None,
            cli_sha256: Some("not-a-sha".to_string()),
            fpm_sha256: None,
        })
        .is_err());
        assert!(upsert_custom_php_runtime(
            &phlox_dir,
            "macos-aarch64",
            CustomPhpRuntime {
                version: "8.4.23".to_string(),
                cli_url: "https://example.com/php-8.4.23.tar.gz".to_string(),
                fpm_url: None,
                cli_sha256: None,
                fpm_sha256: None,
            },
        )
        .is_err());

        // Add PHP 7.4.33 (split CLI + FPM tar.xz) and PHP 5.6.40 (combined zip).
        upsert_custom_php_runtime(
            &phlox_dir,
            "macos-aarch64",
            CustomPhpRuntime {
                version: "7.4.33".to_string(),
                cli_url: "https://example.com/php-7.4.33-cli.tar.xz".to_string(),
                fpm_url: Some("https://example.com/php-7.4.33-fpm.tar.xz".to_string()),
                cli_sha256: Some("a".repeat(64)),
                fpm_sha256: Some("b".repeat(64)),
            },
        )
        .expect("upsert 7.4.33");
        upsert_custom_php_runtime(
            &phlox_dir,
            "macos-aarch64",
            CustomPhpRuntime {
                version: "5.6.40".to_string(),
                cli_url: "https://example.com/php-5.6.40.zip?download=1".to_string(),
                fpm_url: None,
                cli_sha256: None,
                fpm_sha256: None,
            },
        )
        .expect("upsert 5.6.40");

        let merged =
            RuntimeCatalog::embedded_for_phlox_dir(&phlox_dir, "macos-aarch64").expect("merge");
        let versions = merged.available_php_versions("macos-aarch64");
        assert!(versions.contains(&"7.4.33".to_string()));
        assert!(versions.contains(&"5.6.40".to_string()));

        // Split archive plan emits 2 artifacts with TarXz format.
        let split_plan = merged
            .resolve_download_plan(RuntimeKind::Php, "7.4.33", "macos-aarch64")
            .expect("resolve 7.4.33 plan");
        assert_eq!(split_plan.artifacts.len(), 2);
        assert_eq!(split_plan.artifacts[0].archive_format, ArchiveFormat::TarXz);
        assert_eq!(split_plan.artifacts[1].archive_format, ArchiveFormat::TarXz);
        assert_eq!(split_plan.expected_binaries(), vec!["php", "php-fpm"]);

        // Combined archive plan emits 1 artifact with Zip format expecting both binaries.
        let combined_plan = merged
            .resolve_download_plan(RuntimeKind::Php, "5.6.40", "macos-aarch64")
            .expect("resolve 5.6.40 plan");
        assert_eq!(combined_plan.artifacts.len(), 1);
        assert_eq!(
            combined_plan.artifacts[0].archive_format,
            ArchiveFormat::Zip
        );
        assert_eq!(combined_plan.expected_binaries(), vec!["php", "php-fpm"]);

        // Removing 5.6.40 removes it from the merged catalog.
        remove_custom_php_runtime(&phlox_dir, "5.6.40").expect("remove 5.6.40");
        let after_remove =
            RuntimeCatalog::embedded_for_phlox_dir(&phlox_dir, "macos-aarch64").expect("reload");
        assert!(!after_remove.is_php_version_available("5.6.40", "macos-aarch64"));
        assert!(after_remove.is_php_version_available("7.4.33", "macos-aarch64"));

        let _ = fs::remove_dir_all(&phlox_dir);
    }

    #[test]
    fn custom_php_supports_local_paths_file_urls_and_version_inference() {
        let normalized_archive = validate_custom_php_runtime(&CustomPhpRuntime {
            version: "7.4.33".to_string(),
            cli_url: "/tmp/php-7.4.33-cli.tar.gz".to_string(),
            fpm_url: None,
            cli_sha256: None,
            fpm_sha256: None,
        })
        .expect("local archive path should normalize to file://");
        assert_eq!(
            normalized_archive.cli_url,
            "file:///tmp/php-7.4.33-cli.tar.gz"
        );

        // Local binary without FPM path should be rejected.
        assert!(validate_custom_php_runtime(&CustomPhpRuntime {
            version: "7.4.33".to_string(),
            cli_url: "/opt/homebrew/opt/php@7.4/bin/php".to_string(),
            fpm_url: None,
            cli_sha256: None,
            fpm_sha256: None,
        })
        .is_err());

        // Local binary with FPM path succeeds.
        let local_bins = validate_custom_php_runtime(&CustomPhpRuntime {
            version: "5.6.40".to_string(),
            cli_url: "/usr/local/bin/php".to_string(),
            fpm_url: Some("file:///usr/local/sbin/php-fpm".to_string()),
            cli_sha256: None,
            fpm_sha256: None,
        })
        .expect("local binaries with fpm should validate");
        assert_eq!(local_bins.cli_url, "file:///usr/local/bin/php");
        assert_eq!(
            local_bins.fpm_url.as_deref(),
            Some("file:///usr/local/sbin/php-fpm")
        );

        assert_eq!(
            infer_php_version_from_source(
                "https://github.com/org/repo/releases/download/v1/php-7.4.33-cli-macos-aarch64.tar.gz"
            ),
            Some("7.4.33".to_string())
        );
        assert_eq!(
            infer_php_version_from_source("/opt/homebrew/Cellar/php@7.4/7.4.33_1/bin/php"),
            Some("7.4.33".to_string())
        );
        assert_eq!(
            infer_php_version_from_source("/opt/homebrew/opt/php@5.6/bin/php"),
            Some("5.6".to_string())
        );
        assert_eq!(
            infer_php_version_from_source("https://example.com/php.tar.gz"),
            None
        );
    }

    #[test]
    fn embedded_catalog_exposes_legacy_php_74_and_56_as_combined_pinned_archives() {
        let catalog = RuntimeCatalog::embedded().expect("embedded catalog should parse");

        for target in ["macos-aarch64", "macos-x86_64", "linux-x86_64"] {
            for version in ["7.4.30", "5.6.39"] {
                let plan = catalog
                    .resolve_download_plan(RuntimeKind::Php, version, target)
                    .expect("legacy php version should resolve");

                assert_eq!(plan.artifacts.len(), 1);
                let artifact = &plan.artifacts[0];
                assert!(artifact.sha256.is_some());
                assert!(artifact.expected_binaries.contains(&"bin/php".to_string()));
                assert!(artifact
                    .expected_binaries
                    .contains(&"sbin/php-fpm".to_string()));
            }
        }
    }

    #[test]
    fn parse_version_key_strips_build_metadata() {
        assert_eq!(parse_version_key("8.4.23+memcached"), vec![8, 4, 23]);
        assert_eq!(parse_version_key("8.4.23"), vec![8, 4, 23]);
        assert!(version_at_least("8.4.23+memcached", "8.4.1"));
        assert!(version_at_least("8.4.23+memcached", "8.4.23"));

        let mut versions = vec![
            "8.4.1".to_string(),
            "8.4.23+memcached".to_string(),
            "8.4.23".to_string(),
            "8.5.0".to_string(),
        ];
        sort_versions_descending(&mut versions);
        assert_eq!(
            versions,
            vec!["8.5.0", "8.4.23+memcached", "8.4.23", "8.4.1"]
        );
    }
}
