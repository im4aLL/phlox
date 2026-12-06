//! Shared core library for Phlox binaries (`phlox`, `phloxd`, `phlox-shim`).

pub mod catalog;
pub mod error;
pub mod ipc;
pub mod paths;
pub mod project;
pub mod registry;

pub use catalog::{current_target, CatalogError, RuntimeCatalog};
pub use error::{CoreError, IpcError};
pub use ipc::{DaemonStatus, IpcClient, IpcRequest, IpcResponse};
pub use paths::{
    default_db_path, default_phlox_dir, default_socket_path, ensure_parent_dir, resolve_db_path,
    resolve_socket_path, PHLOX_DB_ENV, PHLOX_SOCKET_ENV,
};
pub use project::{
    default_domain_for_slug, default_project_name, detect_public_subfolder,
    normalize_public_subfolder, slugify, NewProject, Project, RegistryError, UpdateProject,
};
pub use registry::ProjectRegistry;
