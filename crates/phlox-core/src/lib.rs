//! Shared core library for Phlox binaries (`phlox`, `phloxd`, `phlox-shim`).

pub mod archive;
pub mod catalog;
pub mod error;
pub mod ipc;
pub mod paths;
pub mod project;
pub mod registry;
pub mod runtime;

pub use archive::{extract_archive, ArchiveError};
pub use catalog::{
    current_target, ArchiveFormat, CatalogError, DownloadArtifact, RuntimeCatalog,
    RuntimeDownloadPlan, RuntimeKind,
};
pub use error::{CoreError, IpcError};
pub use ipc::{DaemonStatus, IpcClient, IpcRequest, IpcResponse};
pub use paths::{
    default_db_path, default_phlox_dir, default_runtimes_dir, default_socket_path,
    ensure_parent_dir, resolve_db_path, resolve_runtimes_dir, resolve_socket_path,
    runtime_install_dir, PHLOX_DB_ENV, PHLOX_RUNTIMES_ENV, PHLOX_SOCKET_ENV,
};
pub use project::{
    default_domain_for_slug, default_project_name, detect_public_subfolder,
    normalize_public_subfolder, slugify, NewProject, Project, RegistryError, UpdateProject,
};
pub use registry::ProjectRegistry;
pub use runtime::{
    ChecksumPolicy, DownloadPhase, DownloadProgress, InstalledRuntime, RuntimeError,
    RuntimeManager,
};
