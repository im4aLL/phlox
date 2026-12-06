//! Line-delimited JSON IPC protocol and Unix domain socket client for `phloxd`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::IpcError;

/// Default read and write timeout for synchronous IPC calls.
pub const DEFAULT_IPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Request messages sent from clients (`phlox`, tests, tools) to `phloxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum IpcRequest {
    /// Lightweight liveness probe.
    Ping,
    /// Requests current daemon runtime status metadata.
    Status,
    /// Requests a graceful daemon shutdown and socket cleanup.
    Shutdown,
}

/// Runtime status snapshot returned by `phloxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    /// Operating system process ID of the running `phloxd` instance.
    pub pid: u32,
    /// Number of whole seconds since `phloxd` started.
    pub uptime_secs: u64,
    /// Semantic version of the `phloxd` binary.
    pub version: String,
    /// Filesystem path of the active Unix domain socket.
    pub socket_path: String,
}

/// Response messages sent from `phloxd` back to IPC clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    /// Response to [`IpcRequest::Ping`].
    Pong {
        /// Process ID of the responding daemon.
        pid: u32,
    },
    /// Response to [`IpcRequest::Status`].
    Status(DaemonStatus),
    /// Acknowledgement for [`IpcRequest::Shutdown`].
    ShuttingDown,
    /// Error response for malformed or failed requests.
    Error {
        /// Human-readable error message.
        message: String,
    },
}

/// Synchronous Unix domain socket client for communicating with `phloxd`.
#[derive(Debug, Clone)]
pub struct IpcClient {
    socket_path: PathBuf,
    timeout: Duration,
}

impl IpcClient {
    /// Creates a new IPC client targeting `socket_path` with [`DEFAULT_IPC_TIMEOUT`].
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            timeout: DEFAULT_IPC_TIMEOUT,
        }
    }

    /// Creates a new IPC client with a custom per-operation read/write timeout.
    pub fn with_timeout(socket_path: PathBuf, timeout: Duration) -> Self {
        Self {
            socket_path,
            timeout,
        }
    }

    /// Returns the Unix domain socket path targeted by this client.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Sends a single [`IpcRequest`] and reads the corresponding [`IpcResponse`].
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if connecting, writing, reading, or JSON serialization fails.
    pub fn send(&self, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
        let mut stream = UnixStream::connect(&self.socket_path).map_err(|source| {
            IpcError::Connect {
                path: self.socket_path.clone(),
                source,
            }
        })?;

        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;

        let mut payload = serde_json::to_string(request)?;
        payload.push('\n');

        stream.write_all(payload.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut response_line = String::new();
        let bytes_read = reader.read_line(&mut response_line)?;

        if bytes_read == 0 {
            return Err(IpcError::EmptyResponse);
        }

        let response: IpcResponse = serde_json::from_str(response_line.trim_end())?;

        Ok(response)
    }

    /// Sends [`IpcRequest::Ping`] and returns the responding daemon's PID.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or the daemon returns an unexpected response.
    pub fn ping(&self) -> Result<u32, IpcError> {
        match self.send(&IpcRequest::Ping)? {
            IpcResponse::Pong { pid } => Ok(pid),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "pong",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::Status`] and returns the daemon's [`DaemonStatus`].
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or the daemon returns an unexpected response.
    pub fn status(&self) -> Result<DaemonStatus, IpcError> {
        match self.send(&IpcRequest::Status)? {
            IpcResponse::Status(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "status",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::Shutdown`] and verifies that the daemon acknowledges shutdown.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or the daemon returns an unexpected response.
    pub fn shutdown(&self) -> Result<(), IpcError> {
        match self.send(&IpcRequest::Shutdown)? {
            IpcResponse::ShuttingDown => Ok(()),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "shutting_down",
                actual: format!("{other:?}"),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_ipc_requests() {
        let requests = [IpcRequest::Ping, IpcRequest::Status, IpcRequest::Shutdown];

        for request in requests {
            let encoded = serde_json::to_string(&request).expect("serialize request");
            let decoded: IpcRequest =
                serde_json::from_str(&encoded).expect("deserialize request");

            assert_eq!(decoded, request);
        }
    }

    #[test]
    fn round_trips_ipc_responses() {
        let status = DaemonStatus {
            pid: 4242,
            uptime_secs: 15,
            version: "0.1.0".to_string(),
            socket_path: "/tmp/phloxd.sock".to_string(),
        };

        let responses = [
            IpcResponse::Pong { pid: 4242 },
            IpcResponse::Status(status),
            IpcResponse::ShuttingDown,
            IpcResponse::Error {
                message: "invalid request".to_string(),
            },
        ];

        for response in responses {
            let encoded = serde_json::to_string(&response).expect("serialize response");
            let decoded: IpcResponse =
                serde_json::from_str(&encoded).expect("deserialize response");

            assert_eq!(decoded, response);
        }
    }
}
