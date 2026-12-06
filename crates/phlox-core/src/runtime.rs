//! On-demand runtime downloading, SHA-256 checksum verification, and atomic installation.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::archive::{extract_archive, ArchiveError};
use crate::catalog::{
    current_target, is_archive_source, CatalogError, DownloadArtifact, RuntimeCatalog,
    RuntimeDownloadPlan, RuntimeKind,
};
use crate::db_webui::write_adminer_wrapper;
use crate::error::CoreError;
use crate::paths::{
    composer_phar_path, resolve_phlox_dir, resolve_runtimes_dir, runtime_install_dir,
};
use crate::project::Project;
use crate::runtime_inventory::{
    inspect_all_runtime_versions, inspect_runtime_versions, sync_composer_phar_link,
    uninstall_runtime_version,
};

pub use crate::runtime_inventory::{
    directory_size_bytes, projects_referencing_runtime, RuntimeProjectRef, RuntimeVersionInfo,
    UninstallOutcome,
};

/// Buffer size used when streaming HTTP response bodies to disk and hashing.
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;

/// Default connect timeout for runtime download HTTP requests.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default read timeout for runtime download HTTP requests.
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Monotonic counter used to generate unique staging directory names within a process.
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Lifecycle phase of an on-demand runtime installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    /// Streaming the archive bytes over HTTP(S).
    Downloading,
    /// Verifying the downloaded archive against its expected SHA-256 checksum.
    Verifying,
    /// Extracting the verified archive into an isolated staging directory.
    Extracting,
    /// Installation succeeded and binaries are ready in the final runtime directory.
    Ready,
    /// Installation failed and any staging artifacts have been cleaned up.
    Failed,
}

impl DownloadPhase {
    /// Returns a concise human-readable label for UI status indicators.
    pub fn label(self) -> &'static str {
        match self {
            Self::Downloading => "Downloading",
            Self::Verifying => "Verifying SHA-256",
            Self::Extracting => "Extracting",
            Self::Ready => "Ready",
            Self::Failed => "Failed",
        }
    }
}

/// Progress snapshot emitted during runtime download, verification, and extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProgress {
    /// Runtime being installed (e.g. PHP, Caddy, Apache `httpd`).
    pub runtime: RuntimeKind,
    /// Version string being installed (e.g. `"8.4.23"`).
    pub version: String,
    /// Label of the current artifact step (e.g. `"php-cli"`, `"php-fpm"`, `"caddy"`).
    pub artifact_label: String,
    /// 1-based index of the current artifact within the plan.
    pub artifact_index: usize,
    /// Total number of artifacts in the installation plan.
    pub artifact_count: usize,
    /// Current phase of the installation pipeline.
    pub phase: DownloadPhase,
    /// Bytes downloaded so far for the current artifact.
    pub bytes_downloaded: u64,
    /// Total bytes expected for the current artifact when `Content-Length` is provided.
    pub total_bytes: Option<u64>,
    /// Optional status detail or failure message.
    pub message: Option<String>,
}

/// Policy governing how missing catalog/upstream SHA-256 checksums are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksumPolicy {
    /// Reject any artifact that has neither a pinned `sha256` nor an upstream `sha256_url`.
    Required,
    /// Always verify when `sha256` or `sha256_url` is present, and permit unpinned entries otherwise.
    VerifyIfPresent,
}

/// Metadata describing an installed runtime directory and its verified executable paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledRuntime {
    /// Installed runtime kind.
    pub runtime: RuntimeKind,
    /// Installed version string.
    pub version: String,
    /// Final installation root (`~/.phlox/runtimes/<runtime>/<version>`).
    pub install_dir: PathBuf,
    /// Resolved paths to expected binaries keyed by their catalog relative path.
    pub binaries: BTreeMap<String, PathBuf>,
}

/// Errors returned during runtime download, checksum verification, or atomic installation.
#[derive(Debug, Error)]
pub enum RuntimeError {
    /// Catalog lookup or platform detection failed.
    #[error(transparent)]
    Catalog(#[from] CatalogError),

    /// Core path resolution failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Archive extraction failed.
    #[error(transparent)]
    Archive(#[from] ArchiveError),

    /// HTTP download or checksum fetch failed.
    #[error("HTTP request failed for {url}: {message}")]
    Http {
        /// Request URL that failed.
        url: String,
        /// Error description or HTTP status detail.
        message: String,
    },

    /// Filesystem I/O failed during staging, downloading, or atomic commit.
    #[error("runtime filesystem error at {path}: {source}")]
    Io {
        /// Path associated with the failed operation.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// Downloaded archive SHA-256 digest did not match the expected checksum.
    #[error("SHA-256 checksum mismatch for {artifact}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// Artifact label that failed verification.
        artifact: String,
        /// Expected lowercase hex SHA-256 digest.
        expected: String,
        /// Computed lowercase hex SHA-256 digest.
        actual: String,
    },

    /// Upstream checksum file did not contain a parseable 64-character hex SHA-256 digest.
    #[error("could not parse SHA-256 checksum from {url}")]
    InvalidChecksumFile {
        /// URL of the checksum sidecar file.
        url: String,
    },

    /// Checksum verification was required, but the catalog artifact provided neither `sha256` nor `sha256_url`.
    #[error("no SHA-256 checksum or checksum URL is configured for artifact {artifact}")]
    MissingChecksum {
        /// Artifact label missing checksum metadata.
        artifact: String,
    },

    /// An expected binary declared in the catalog was not present after archive extraction.
    #[error("expected binary for {artifact} not found after extraction: {expected_path}")]
    MissingBinary {
        /// Artifact label whose binary was missing.
        artifact: String,
        /// Expected filesystem path inside the staging directory.
        expected_path: PathBuf,
    },

    /// Refused to uninstall a runtime version because one or more registered projects reference it.
    #[error("cannot uninstall {runtime} {version}: in use by {}", projects.join(", "))]
    InUse {
        /// Runtime kind that was requested for removal.
        runtime: RuntimeKind,
        /// Version string that was requested for removal.
        version: String,
        /// Names of registered projects referencing this runtime version.
        projects: Vec<String>,
    },

    /// Requested runtime version is not installed on disk.
    #[error("runtime {runtime} {version} is not installed at {install_dir}")]
    NotInstalled {
        /// Runtime kind that was requested for removal.
        runtime: RuntimeKind,
        /// Version string that was requested for removal.
        version: String,
        /// Expected installation directory.
        install_dir: PathBuf,
    },

    /// Supplied runtime version string is empty or contains unsafe path traversal characters.
    #[error("invalid version `{version}` for runtime {runtime}")]
    InvalidVersion {
        /// Runtime kind.
        runtime: RuntimeKind,
        /// Invalid version string.
        version: String,
    },
}

/// Manages on-demand downloading, SHA-256 verification, and extraction of Phlox runtimes.
pub struct RuntimeManager {
    runtimes_root: PathBuf,
    catalog: RuntimeCatalog,
    checksum_policy: ChecksumPolicy,
    agent: ureq::Agent,
}

impl RuntimeManager {
    /// Creates a [`RuntimeManager`] targeting `runtimes_root` and using `catalog`.
    ///
    /// Defaults to [`ChecksumPolicy::Required`]; call [`Self::with_checksum_policy`] to override
    /// explicitly when unpinned catalog entries must be permitted.
    pub fn new(runtimes_root: PathBuf, catalog: RuntimeCatalog) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(HTTP_CONNECT_TIMEOUT)
            .timeout_read(HTTP_READ_TIMEOUT)
            .redirects(10)
            .user_agent(concat!("phlox/", env!("CARGO_PKG_VERSION")))
            .build();

        Self {
            runtimes_root,
            catalog,
            checksum_policy: ChecksumPolicy::Required,
            agent,
        }
    }

    /// Creates a [`RuntimeManager`] backed by the default `~/.phlox/runtimes` root and embedded
    /// catalog merged with any user-defined custom PHP runtimes.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Core`] if `HOME` is unset or [`RuntimeError::Catalog`] if the
    /// catalog fails to parse.
    pub fn open_default() -> Result<Self, RuntimeError> {
        let phlox_dir = resolve_phlox_dir(None)?;
        let runtimes_root = resolve_runtimes_dir(None)?;
        let catalog = match current_target() {
            Ok(target) => RuntimeCatalog::embedded_for_phlox_dir(&phlox_dir, target)?,
            Err(_) => RuntimeCatalog::embedded()?,
        };

        Ok(Self::new(runtimes_root, catalog))
    }

    /// Configures the [`ChecksumPolicy`] used when an artifact lacks pinned or upstream checksums.
    pub fn with_checksum_policy(mut self, policy: ChecksumPolicy) -> Self {
        self.checksum_policy = policy;
        self
    }

    /// Returns the active [`ChecksumPolicy`] for this manager.
    pub fn checksum_policy(&self) -> ChecksumPolicy {
        self.checksum_policy
    }

    /// Returns the configured root directory where runtimes are extracted.
    pub fn runtimes_root(&self) -> &Path {
        &self.runtimes_root
    }

    /// Returns a reference to the loaded [`RuntimeCatalog`].
    pub fn catalog(&self) -> &RuntimeCatalog {
        &self.catalog
    }

    /// Returns the final installation directory `<runtimes_root>/<runtime>/<version>`.
    pub fn install_dir(&self, runtime: RuntimeKind, version: &str) -> PathBuf {
        runtime_install_dir(&self.runtimes_root, runtime.as_str(), version)
    }

    /// Returns `true` if `runtime` `version` for `target` is installed with all expected binaries.
    pub fn is_installed(&self, runtime: RuntimeKind, version: &str, target: &str) -> bool {
        let Ok(plan) = self.catalog.resolve_download_plan(runtime, version, target) else {
            return false;
        };

        self.is_plan_installed(&plan)
    }

    /// Returns `true` if `runtime` `version` is installed for the current host OS and architecture.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Catalog`] if the host platform is unsupported.
    pub fn is_installed_for_current_target(
        &self,
        runtime: RuntimeKind,
        version: &str,
    ) -> Result<bool, RuntimeError> {
        let target = current_target()?;

        Ok(self.is_installed(runtime, version, target))
    }

    /// Inspects all available and installed versions for `runtime` on `target`, including
    /// recursive disk usage in bytes and registered projects referencing each version.
    pub fn inspect_runtime(
        &self,
        runtime: RuntimeKind,
        target: &str,
        projects: &[Project],
    ) -> Vec<RuntimeVersionInfo> {
        inspect_runtime_versions(self, runtime, target, projects)
    }

    /// Inspects all available and installed versions for `runtime` on the current host target.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Catalog`] if the current OS/architecture is unsupported.
    pub fn inspect_runtime_for_current_target(
        &self,
        runtime: RuntimeKind,
        projects: &[Project],
    ) -> Result<Vec<RuntimeVersionInfo>, RuntimeError> {
        let target = current_target()?;

        Ok(self.inspect_runtime(runtime, target, projects))
    }

    /// Inspects all managed runtime kinds on `target`, including installed status, disk usage,
    /// and registered project references.
    pub fn inspect_all_runtimes(
        &self,
        target: &str,
        projects: &[Project],
    ) -> Vec<RuntimeVersionInfo> {
        inspect_all_runtime_versions(self, target, projects)
    }

    /// Inspects all managed runtime kinds for the current host OS and architecture.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Catalog`] if the current OS/architecture is unsupported.
    pub fn inspect_all_runtimes_for_current_target(
        &self,
        projects: &[Project],
    ) -> Result<Vec<RuntimeVersionInfo>, RuntimeError> {
        let target = current_target()?;

        Ok(self.inspect_all_runtimes(target, projects))
    }

    /// Safely uninstalls an unused runtime version directory from disk, reclaiming its disk space.
    ///
    /// Refuses with [`RuntimeError::InUse`] if any project in `projects` references `(runtime, version)`.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::InUse`] when referenced by a project, [`RuntimeError::NotInstalled`]
    /// when absent on disk, [`RuntimeError::InvalidVersion`] for unsafe version strings, or
    /// [`RuntimeError::Io`] on filesystem failure.
    pub fn uninstall_runtime(
        &self,
        runtime: RuntimeKind,
        version: &str,
        projects: &[Project],
    ) -> Result<UninstallOutcome, RuntimeError> {
        uninstall_runtime_version(self, runtime, version, projects)
    }

    /// Installs `(runtime, version)` for the current host platform, reporting progress via `on_progress`.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] if the platform is unsupported, the catalog entry is missing,
    /// downloading fails, checksum verification fails, or extraction fails.
    pub fn install_for_current_target<F>(
        &self,
        runtime: RuntimeKind,
        version: &str,
        on_progress: F,
    ) -> Result<InstalledRuntime, RuntimeError>
    where
        F: FnMut(DownloadProgress),
    {
        let target = current_target()?;

        self.install(runtime, version, target, on_progress)
    }

    /// Installs `(runtime, version)` for `target`, reporting progress via `on_progress`.
    ///
    /// If all expected binaries are already present in the final install directory, emits a
    /// [`DownloadPhase::Ready`] event and returns immediately without re-downloading.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] on catalog, network, checksum, extraction, or I/O failures.
    pub fn install<F>(
        &self,
        runtime: RuntimeKind,
        version: &str,
        target: &str,
        mut on_progress: F,
    ) -> Result<InstalledRuntime, RuntimeError>
    where
        F: FnMut(DownloadProgress),
    {
        let plan = self
            .catalog
            .resolve_download_plan(runtime, version, target)?;

        self.install_plan(&plan, &mut on_progress)
    }

    /// Executes a resolved [`RuntimeDownloadPlan`] using atomic staging and SHA-256 verification.
    ///
    /// Any error leaves the final runtime directory untouched and removes the temporary staging
    /// directory before returning.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] if downloading, checksum verification, extraction, or atomic
    /// directory commit fails.
    pub fn install_plan<F>(
        &self,
        plan: &RuntimeDownloadPlan,
        on_progress: &mut F,
    ) -> Result<InstalledRuntime, RuntimeError>
    where
        F: FnMut(DownloadProgress),
    {
        let final_dir = self.install_dir(plan.runtime, &plan.version);

        if self.is_plan_installed(plan) {
            let installed = build_installed_runtime(plan, final_dir);
            let total = plan.artifacts.len().max(1);

            on_progress(DownloadProgress {
                runtime: plan.runtime,
                version: plan.version.clone(),
                artifact_label: plan.runtime.as_str().to_string(),
                artifact_index: total,
                artifact_count: total,
                phase: DownloadPhase::Ready,
                bytes_downloaded: 0,
                total_bytes: None,
                message: Some("Already installed".to_string()),
            });

            return Ok(installed);
        }

        let runtime_parent = self.runtimes_root.join(plan.runtime.as_str());

        fs::create_dir_all(&runtime_parent).map_err(|source| RuntimeError::Io {
            path: runtime_parent.clone(),
            source,
        })?;

        let mut staging = StagingGuard::create(&runtime_parent, &plan.version)?;
        let downloads_dir = staging.path().join("downloads");
        let extracted_dir = staging.path().join("extracted");

        fs::create_dir_all(&downloads_dir).map_err(|source| RuntimeError::Io {
            path: downloads_dir.clone(),
            source,
        })?;

        fs::create_dir_all(&extracted_dir).map_err(|source| RuntimeError::Io {
            path: extracted_dir.clone(),
            source,
        })?;

        let artifact_count = plan.artifacts.len();

        for (index, artifact) in plan.artifacts.iter().enumerate() {
            let artifact_index = index + 1;

            let step_result = self.process_artifact(
                plan,
                artifact,
                artifact_index,
                artifact_count,
                &downloads_dir,
                &extracted_dir,
                on_progress,
            );

            if let Err(err) = step_result {
                on_progress(DownloadProgress {
                    runtime: plan.runtime,
                    version: plan.version.clone(),
                    artifact_label: artifact.label.clone(),
                    artifact_index,
                    artifact_count,
                    phase: DownloadPhase::Failed,
                    bytes_downloaded: 0,
                    total_bytes: None,
                    message: Some(err.to_string()),
                });

                return Err(err);
            }
        }

        if let Err(err) = commit_staging_dir(&extracted_dir, &final_dir) {
            on_progress(DownloadProgress {
                runtime: plan.runtime,
                version: plan.version.clone(),
                artifact_label: plan.runtime.as_str().to_string(),
                artifact_index: artifact_count,
                artifact_count,
                phase: DownloadPhase::Failed,
                bytes_downloaded: 0,
                total_bytes: None,
                message: Some(err.to_string()),
            });

            return Err(err);
        }

        if plan.runtime == RuntimeKind::Composer {
            if let Err(err) = sync_composer_phar_link(&self.runtimes_root, &plan.version) {
                on_progress(DownloadProgress {
                    runtime: plan.runtime,
                    version: plan.version.clone(),
                    artifact_label: plan.runtime.as_str().to_string(),
                    artifact_index: artifact_count,
                    artifact_count,
                    phase: DownloadPhase::Failed,
                    bytes_downloaded: 0,
                    total_bytes: None,
                    message: Some(err.to_string()),
                });

                return Err(err);
            }
        }

        staging.cleanup_after_commit();

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: plan.runtime.as_str().to_string(),
            artifact_index: artifact_count,
            artifact_count,
            phase: DownloadPhase::Ready,
            bytes_downloaded: 0,
            total_bytes: None,
            message: Some(format!("Installed to {}", final_dir.display())),
        });

        Ok(build_installed_runtime(plan, final_dir))
    }

    /// Returns `true` if every expected binary in `plan` already exists in the final directory.
    fn is_plan_installed(&self, plan: &RuntimeDownloadPlan) -> bool {
        let final_dir = self.install_dir(plan.runtime, &plan.version);

        if !final_dir.is_dir() {
            return false;
        }

        let expected = plan.expected_binaries();

        let binaries_present = if expected.is_empty() {
            true
        } else {
            expected.iter().all(|rel| final_dir.join(rel).is_file())
        };

        if !binaries_present {
            return false;
        }

        if plan.runtime == RuntimeKind::Composer {
            return composer_phar_path(&self.runtimes_root).is_file();
        }

        true
    }

    /// Downloads, verifies, and extracts a single [`DownloadArtifact`] inside the staging area.
    #[allow(clippy::too_many_arguments)]
    fn process_artifact<F>(
        &self,
        plan: &RuntimeDownloadPlan,
        artifact: &DownloadArtifact,
        artifact_index: usize,
        artifact_count: usize,
        downloads_dir: &Path,
        extracted_dir: &Path,
        on_progress: &mut F,
    ) -> Result<(), RuntimeError>
    where
        F: FnMut(DownloadProgress),
    {
        let file_name = filename_from_url(&artifact.url, &artifact.label);

        if let Some(local_path_str) = artifact.url.strip_prefix("file://") {
            if !is_archive_source(&artifact.url) {
                return self.link_local_binary(
                    plan,
                    artifact,
                    artifact_index,
                    artifact_count,
                    Path::new(local_path_str),
                    &file_name,
                    extracted_dir,
                    on_progress,
                );
            }
        }

        let archive_path = downloads_dir.join(&file_name);

        let (actual_sha256, bytes_downloaded, total_bytes) = self.download_and_hash(
            plan,
            artifact,
            artifact_index,
            artifact_count,
            &archive_path,
            on_progress,
        )?;

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: artifact.label.clone(),
            artifact_index,
            artifact_count,
            phase: DownloadPhase::Verifying,
            bytes_downloaded,
            total_bytes,
            message: None,
        });

        self.verify_checksum(artifact, &file_name, &actual_sha256)?;

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: artifact.label.clone(),
            artifact_index,
            artifact_count,
            phase: DownloadPhase::Extracting,
            bytes_downloaded,
            total_bytes,
            message: None,
        });

        extract_archive(
            &archive_path,
            extracted_dir,
            artifact.archive_format,
            artifact.strip_components,
        )?;

        for rel_binary in &artifact.expected_binaries {
            let binary_path = extracted_dir.join(rel_binary);

            if !binary_path.is_file() {
                return Err(RuntimeError::MissingBinary {
                    artifact: artifact.label.clone(),
                    expected_path: binary_path,
                });
            }

            if !plan.runtime.is_web_tool() {
                ensure_executable(&binary_path)?;
            }

            if plan.runtime == RuntimeKind::Adminer {
                write_adminer_wrapper(extracted_dir, rel_binary, &[])?;
            }
        }

        Ok(())
    }

    /// Links a local executable binary (such as Homebrew or system `php` / `php-fpm`) into the
    /// staging directory after computing and verifying its optional SHA-256 checksum.
    #[allow(clippy::too_many_arguments)]
    fn link_local_binary<F>(
        &self,
        plan: &RuntimeDownloadPlan,
        artifact: &DownloadArtifact,
        artifact_index: usize,
        artifact_count: usize,
        local_path: &Path,
        file_name: &str,
        extracted_dir: &Path,
        on_progress: &mut F,
    ) -> Result<(), RuntimeError>
    where
        F: FnMut(DownloadProgress),
    {
        if !local_path.is_file() {
            return Err(RuntimeError::Io {
                path: local_path.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("local binary `{}` does not exist", local_path.display()),
                ),
            });
        }

        let (actual_sha256, total_bytes) = hash_local_file(local_path)?;

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: artifact.label.clone(),
            artifact_index,
            artifact_count,
            phase: DownloadPhase::Verifying,
            bytes_downloaded: total_bytes,
            total_bytes: Some(total_bytes),
            message: None,
        });

        self.verify_checksum(artifact, file_name, &actual_sha256)?;

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: artifact.label.clone(),
            artifact_index,
            artifact_count,
            phase: DownloadPhase::Extracting,
            bytes_downloaded: total_bytes,
            total_bytes: Some(total_bytes),
            message: None,
        });

        for rel_binary in &artifact.expected_binaries {
            let dest_path = extracted_dir.join(rel_binary);
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent).map_err(|source| RuntimeError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }

            #[cfg(unix)]
            std::os::unix::fs::symlink(local_path, &dest_path).map_err(|source| {
                RuntimeError::Io {
                    path: dest_path.clone(),
                    source,
                }
            })?;

            #[cfg(not(unix))]
            fs::copy(local_path, &dest_path).map_err(|source| RuntimeError::Io {
                path: dest_path.clone(),
                source,
            })?;

            if !dest_path.is_file() {
                return Err(RuntimeError::MissingBinary {
                    artifact: artifact.label.clone(),
                    expected_path: dest_path,
                });
            }

            if !plan.runtime.is_web_tool() {
                ensure_executable(&dest_path)?;
            }
        }

        Ok(())
    }

    /// Streams `artifact.url` to `archive_path` while computing its lowercase hex SHA-256 digest.
    fn download_and_hash<F>(
        &self,
        plan: &RuntimeDownloadPlan,
        artifact: &DownloadArtifact,
        artifact_index: usize,
        artifact_count: usize,
        archive_path: &Path,
        on_progress: &mut F,
    ) -> Result<(String, u64, Option<u64>), RuntimeError>
    where
        F: FnMut(DownloadProgress),
    {
        if let Some(local_path_str) = artifact.url.strip_prefix("file://") {
            let local_path = Path::new(local_path_str);
            let mut reader = File::open(local_path).map_err(|source| RuntimeError::Io {
                path: local_path.to_path_buf(),
                source,
            })?;
            let total_bytes = reader.metadata().ok().map(|meta| meta.len());

            on_progress(DownloadProgress {
                runtime: plan.runtime,
                version: plan.version.clone(),
                artifact_label: artifact.label.clone(),
                artifact_index,
                artifact_count,
                phase: DownloadPhase::Downloading,
                bytes_downloaded: 0,
                total_bytes,
                message: None,
            });

            return copy_and_hash_reader(
                plan,
                artifact,
                artifact_index,
                artifact_count,
                &mut reader,
                total_bytes,
                archive_path,
                on_progress,
            );
        }

        let response = self
            .agent
            .get(&artifact.url)
            .call()
            .map_err(|err| RuntimeError::Http {
                url: artifact.url.clone(),
                message: err.to_string(),
            })?;

        let total_bytes = response
            .header("Content-Length")
            .and_then(|value| value.parse::<u64>().ok());

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: artifact.label.clone(),
            artifact_index,
            artifact_count,
            phase: DownloadPhase::Downloading,
            bytes_downloaded: 0,
            total_bytes,
            message: None,
        });

        let mut reader = response.into_reader();
        copy_and_hash_reader(
            plan,
            artifact,
            artifact_index,
            artifact_count,
            &mut reader,
            total_bytes,
            archive_path,
            on_progress,
        )
    }

    /// Verifies `actual_sha256` against pinned catalog `sha256`, upstream `sha256_url`, or policy.
    fn verify_checksum(
        &self,
        artifact: &DownloadArtifact,
        file_name: &str,
        actual_sha256: &str,
    ) -> Result<(), RuntimeError> {
        let expected = if let Some(pinned) = &artifact.sha256 {
            Some(pinned.trim().to_ascii_lowercase())
        } else if let Some(url) = &artifact.sha256_url {
            let fetched = self.fetch_upstream_sha256(url, file_name)?;
            Some(fetched)
        } else {
            None
        };

        let Some(expected_sha256) = expected else {
            return match self.checksum_policy {
                ChecksumPolicy::Required => Err(RuntimeError::MissingChecksum {
                    artifact: artifact.label.clone(),
                }),
                ChecksumPolicy::VerifyIfPresent => Ok(()),
            };
        };

        if actual_sha256 != expected_sha256 {
            return Err(RuntimeError::ChecksumMismatch {
                artifact: artifact.label.clone(),
                expected: expected_sha256,
                actual: actual_sha256.to_string(),
            });
        }

        Ok(())
    }

    /// Fetches an upstream `.sha256` / `.sha256sum` text file and extracts the matching digest.
    fn fetch_upstream_sha256(&self, url: &str, file_name: &str) -> Result<String, RuntimeError> {
        let response = self
            .agent
            .get(url)
            .call()
            .map_err(|err| RuntimeError::Http {
                url: url.to_string(),
                message: err.to_string(),
            })?;

        let body = response
            .into_string()
            .map_err(|source| RuntimeError::Http {
                url: url.to_string(),
                message: source.to_string(),
            })?;

        parse_sha256_checksum_text(&body, Some(file_name)).ok_or_else(|| {
            RuntimeError::InvalidChecksumFile {
                url: url.to_string(),
            }
        })
    }
}

/// RAII guard that creates a unique staging directory and deletes it on drop unless cleaned up.
struct StagingGuard {
    dir: PathBuf,
    active: bool,
}

impl StagingGuard {
    /// Creates a unique staging directory inside `parent_dir` for `version`.
    fn create(parent_dir: &Path, version: &str) -> Result<Self, RuntimeError> {
        let id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = parent_dir.join(format!(".staging-{version}-{}-{id}", std::process::id()));

        fs::create_dir_all(&dir).map_err(|source| RuntimeError::Io {
            path: dir.clone(),
            source,
        })?;

        Ok(Self { dir, active: true })
    }

    /// Returns the staging directory path.
    fn path(&self) -> &Path {
        &self.dir
    }

    /// Removes the remaining temporary staging wrapper after `extracted/` has been moved into place.
    fn cleanup_after_commit(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        self.active = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Atomically moves `extracted_dir` into `final_dir` on the same filesystem.
fn commit_staging_dir(extracted_dir: &Path, final_dir: &Path) -> Result<(), RuntimeError> {
    if final_dir.exists() {
        fs::remove_dir_all(final_dir).map_err(|source| RuntimeError::Io {
            path: final_dir.to_path_buf(),
            source,
        })?;
    }

    fs::rename(extracted_dir, final_dir).map_err(|source| RuntimeError::Io {
        path: final_dir.to_path_buf(),
        source,
    })
}

/// Builds an [`InstalledRuntime`] struct from a completed [`RuntimeDownloadPlan`] and install root.
fn build_installed_runtime(plan: &RuntimeDownloadPlan, install_dir: PathBuf) -> InstalledRuntime {
    let mut binaries = BTreeMap::new();

    for rel in plan.expected_binaries() {
        let full_path = install_dir.join(&rel);
        binaries.insert(rel, full_path);
    }

    InstalledRuntime {
        runtime: plan.runtime,
        version: plan.version.clone(),
        install_dir,
        binaries,
    }
}

/// Streams `reader` into `archive_path` while computing its lowercase hex SHA-256 digest.
#[allow(clippy::too_many_arguments)]
fn copy_and_hash_reader<R, F>(
    plan: &RuntimeDownloadPlan,
    artifact: &DownloadArtifact,
    artifact_index: usize,
    artifact_count: usize,
    reader: &mut R,
    total_bytes: Option<u64>,
    archive_path: &Path,
    on_progress: &mut F,
) -> Result<(String, u64, Option<u64>), RuntimeError>
where
    R: Read,
    F: FnMut(DownloadProgress),
{
    let mut out_file = File::create(archive_path).map_err(|source| RuntimeError::Io {
        path: archive_path.to_path_buf(),
        source,
    })?;

    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut bytes_downloaded: u64 = 0;

    loop {
        let read_count = reader
            .read(&mut buffer)
            .map_err(|source| RuntimeError::Io {
                path: archive_path.to_path_buf(),
                source,
            })?;

        if read_count == 0 {
            break;
        }

        let chunk = &buffer[..read_count];

        out_file
            .write_all(chunk)
            .map_err(|source| RuntimeError::Io {
                path: archive_path.to_path_buf(),
                source,
            })?;

        hasher.update(chunk);
        bytes_downloaded += read_count as u64;

        on_progress(DownloadProgress {
            runtime: plan.runtime,
            version: plan.version.clone(),
            artifact_label: artifact.label.clone(),
            artifact_index,
            artifact_count,
            phase: DownloadPhase::Downloading,
            bytes_downloaded,
            total_bytes,
            message: None,
        });
    }

    out_file.flush().map_err(|source| RuntimeError::Io {
        path: archive_path.to_path_buf(),
        source,
    })?;

    let digest = hex_encode(&hasher.finalize());

    Ok((digest, bytes_downloaded, total_bytes))
}

/// Computes the lowercase hex SHA-256 digest and byte size of a local file.
fn hash_local_file(path: &Path) -> Result<(String, u64), RuntimeError> {
    let mut file = File::open(path).map_err(|source| RuntimeError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        let read_count = file.read(&mut buffer).map_err(|source| RuntimeError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        if read_count == 0 {
            break;
        }

        hasher.update(&buffer[..read_count]);
        total_bytes += read_count as u64;
    }

    Ok((hex_encode(&hasher.finalize()), total_bytes))
}

/// Ensures an extracted binary file has Unix executable bits set (at least `0o755` if non-executable).
fn ensure_executable(path: &Path) -> Result<(), RuntimeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let metadata = fs::metadata(path).map_err(|source| RuntimeError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        let current_mode = metadata.permissions().mode();

        if current_mode & 0o111 == 0 {
            let next_mode = (current_mode & 0o777) | 0o755;
            fs::set_permissions(path, fs::Permissions::from_mode(next_mode)).map_err(|source| {
                RuntimeError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
        }
    }

    #[cfg(not(unix))]
    {
        let _ = path;
    }

    Ok(())
}

/// Extracts a safe filename from `url`, falling back to `fallback_label`.
fn filename_from_url(url: &str, fallback_label: &str) -> String {
    let without_query = url.split('?').next().unwrap_or(url);

    without_query
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty() && !name.contains(".."))
        .unwrap_or(fallback_label)
        .to_string()
}

/// Parses a lowercase 64-character SHA-256 hex digest from standard checksum file formats.
///
/// Supports bare digests (`<hex>`), GNU coreutils format (`<hex>  <filename>` or `<hex> *<filename>`),
/// and multi-line checksum manifests (preferring the line matching `filename_hint` when present).
pub fn parse_sha256_checksum_text(content: &str, filename_hint: Option<&str>) -> Option<String> {
    let mut first_valid: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut parts = line.split_whitespace();
        let Some(candidate) = parts.next() else {
            continue;
        };

        if !is_valid_sha256_hex(candidate) {
            continue;
        }

        let normalized = candidate.to_ascii_lowercase();

        if let Some(hint) = filename_hint {
            if let Some(file_token) = parts.next() {
                let cleaned_token = file_token.trim_start_matches('*').trim_start_matches("./");

                if cleaned_token == hint || cleaned_token.ends_with(&format!("/{hint}")) {
                    return Some(normalized);
                }
            }
        }

        if first_valid.is_none() {
            first_valid = Some(normalized);
        }
    }

    first_valid
}

/// Returns `true` if `value` is a 64-character ASCII hexadecimal SHA-256 string.
fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Encodes raw hash bytes into a lowercase hexadecimal string.
fn hex_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);

    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut output, "{byte:02x}");
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_and_multi_line_sha256_checksum_files() {
        let digest_a = "a".repeat(64);
        let digest_b = "B".repeat(64);

        assert_eq!(
            parse_sha256_checksum_text(&digest_a, None).as_deref(),
            Some(digest_a.as_str())
        );

        let manifest = format!(
            "# checksums\n{digest_a}  other.tar.gz\n{digest_b} *caddy_2.11.9_mac_arm64.tar.gz\n"
        );

        assert_eq!(
            parse_sha256_checksum_text(&manifest, Some("caddy_2.11.9_mac_arm64.tar.gz")).as_deref(),
            Some("b".repeat(64).as_str())
        );

        assert!(parse_sha256_checksum_text("not-a-valid-checksum", None).is_none());
    }

    #[test]
    fn extracts_filename_from_url_ignoring_query_string() {
        assert_eq!(
            filename_from_url(
                "https://dl.static-php.dev/static-php-cli/bulk/php-8.4.23-cli-macos-aarch64.tar.gz?foo=bar",
                "php-cli"
            ),
            "php-8.4.23-cli-macos-aarch64.tar.gz"
        );
    }
}
