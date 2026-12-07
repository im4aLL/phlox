//! Shared error types for `phlox-core`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors returned by path and filesystem operations in `phlox-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    /// The `HOME` environment variable is unset or empty.
    #[error("unable to determine user home directory: HOME environment variable is not set")]
    MissingHomeDir,

    /// Creating a required directory failed.
    #[error("failed to create directory {path}: {source}")]
    CreateDir {
        /// Directory path that could not be created.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Reading a required configuration or state file failed.
    #[error("failed to read file {path}: {source}")]
    ReadFile {
        /// File path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Writing a required configuration or state file failed.
    #[error("failed to write file {path}: {source}")]
    WriteFile {
        /// File path that could not be written.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Parsing or serializing a JSON configuration or state file failed.
    #[error("failed to parse or serialize JSON file {path}: {source}")]
    Json {
        /// File path associated with the JSON error.
        path: PathBuf,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
}

/// Errors returned by IPC client and protocol operations.
#[derive(Debug, Error)]
pub enum IpcError {
    /// Connecting to the daemon Unix domain socket failed.
    #[error("failed to connect to daemon socket {path}: {source}")]
    Connect {
        /// Socket path that failed to connect.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Reading from or writing to the IPC stream failed.
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Serializing a request or deserializing a response failed.
    #[error("IPC JSON codec error: {0}")]
    Codec(#[from] serde_json::Error),

    /// The daemon closed the connection without sending a response line.
    #[error("daemon closed IPC connection without returning a response")]
    EmptyResponse,

    /// The daemon returned an explicit protocol error response.
    #[error("daemon returned error: {0}")]
    Remote(String),

    /// The daemon returned a valid response variant that did not match the request.
    #[error("unexpected IPC response variant: expected {expected}, got {actual}")]
    UnexpectedResponse {
        /// Expected response description.
        expected: &'static str,
        /// Actual response description.
        actual: String,
    },
}
