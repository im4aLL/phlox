//! Shared core library for Phlox binaries (`phlox`, `phloxd`, `phlox-shim`).

pub mod error;
pub mod ipc;
pub mod paths;

pub use error::{CoreError, IpcError};
pub use ipc::{DaemonStatus, IpcClient, IpcRequest, IpcResponse};
pub use paths::{
    default_phlox_dir, default_socket_path, ensure_parent_dir, resolve_socket_path,
    PHLOX_SOCKET_ENV,
};
