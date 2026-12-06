//! Runtime feed catalog parsing and target-platform version lookup.

use std::collections::BTreeMap;

use serde::Deserialize;
use thiserror::Error;

/// Embedded copy of `feeds/catalog.json` compiled into `phlox-core`.
const EMBEDDED_CATALOG_JSON: &str = include_str!("../../../feeds/catalog.json");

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
}

/// PHP runtime feed definition in `feeds/catalog.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct PhpCatalog {
    /// Available PHP versions keyed by version string (e.g. `"8.4.23"`).
    pub versions: BTreeMap<String, PhpVersionTargets>,
}

/// Target matrices for a single PHP version (`cli` and `fpm`).
#[derive(Debug, Clone, Deserialize)]
pub struct PhpVersionTargets {
    /// Available `php` CLI builds keyed by target identifier.
    pub cli: BTreeMap<String, serde_json::Value>,
    /// Available `php-fpm` builds keyed by target identifier.
    pub fpm: BTreeMap<String, serde_json::Value>,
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

    /// Parses a [`RuntimeCatalog`] from a JSON string.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::Parse`] if the JSON is malformed or missing required fields.
    pub fn from_json(json: &str) -> Result<Self, CatalogError> {
        let catalog: Self = serde_json::from_str(json)?;

        Ok(catalog)
    }

    /// Returns PHP versions available for `target` (having both `cli` and `fpm` builds),
    /// sorted from newest to oldest.
    pub fn available_php_versions(&self, target: &str) -> Vec<String> {
        let mut versions: Vec<String> = self
            .runtimes
            .php
            .versions
            .iter()
            .filter(|(_version, entry)| {
                entry.cli.contains_key(target) && entry.fpm.contains_key(target)
            })
            .map(|(version, _entry)| version.clone())
            .collect();

        versions.sort_by(|left, right| {
            parse_version_key(right)
                .cmp(&parse_version_key(left))
                .then_with(|| right.cmp(left))
        });

        versions
    }

    /// Returns PHP versions available for the current host OS and CPU architecture,
    /// sorted from newest to oldest.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError::UnsupportedPlatform`] if the current OS/arch is unsupported.
    pub fn available_php_versions_for_current_target(&self) -> Result<Vec<String>, CatalogError> {
        let target = current_target()?;

        Ok(self.available_php_versions(target))
    }

    /// Returns `true` if `version` has both `cli` and `fpm` builds available for `target`.
    pub fn is_php_version_available(&self, version: &str, target: &str) -> bool {
        self.runtimes.php.versions.get(version).is_some_and(|entry| {
            entry.cli.contains_key(target) && entry.fpm.contains_key(target)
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

/// Parses a dotted numeric version string into a comparable vector of numeric segments.
fn parse_version_key(version: &str) -> Vec<u32> {
    version
        .split('.')
        .map(|segment| segment.parse::<u32>().unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_parses_and_lists_sorted_php_versions() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        assert_eq!(catalog.schema_version, 1);

        for target in ["linux-x86_64", "linux-aarch64", "macos-x86_64", "macos-aarch64"] {
            let versions = catalog.available_php_versions(target);

            assert!(!versions.is_empty(), "expected PHP versions for {target}");
            assert_eq!(versions[0], "8.5.8");
            assert!(versions.contains(&"8.4.23".to_string()));
            assert!(catalog.is_php_version_available("8.4.23", target));
            assert!(!catalog.is_php_version_available("5.6.0", target));
        }
    }

    #[test]
    fn maps_supported_os_arch_pairs_and_rejects_unknown_targets() {
        assert_eq!(target_from_os_arch("macos", "aarch64").unwrap(), "macos-aarch64");
        assert_eq!(target_from_os_arch("macos", "x86_64").unwrap(), "macos-x86_64");
        assert_eq!(target_from_os_arch("linux", "aarch64").unwrap(), "linux-aarch64");
        assert_eq!(target_from_os_arch("linux", "x86_64").unwrap(), "linux-x86_64");
        assert!(target_from_os_arch("windows", "x86_64").is_err());
    }

    #[test]
    fn unknown_target_has_no_available_php_versions() {
        let catalog = RuntimeCatalog::embedded().expect("parse embedded catalog");

        assert!(catalog.available_php_versions("windows-x86_64").is_empty());
        assert!(!catalog.is_php_version_available("8.4.23", "windows-x86_64"));
    }
}
