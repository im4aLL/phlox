//! Unix domain socket IPC server implementation for `phloxd`.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::ipc::{DEFAULT_IPC_TIMEOUT, DaemonStatus, IpcClient, IpcRequest, IpcResponse};
use phlox_core::paths::ensure_parent_dir;
use phlox_core::CoreError;
use thiserror::Error;

/// Poll interval used by the non-blocking accept loop to check for shutdown signals.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Timeout used when probing an existing socket file to detect a live daemon.
const LIVE_DAEMON_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Errors returned by [`DaemonServer`] startup and execution.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// Resolving or creating the socket directory failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Another live `phloxd` process is already listening on the target socket.
    #[error("phloxd is already running on {path} (pid {pid})")]
    AlreadyRunning {
        /// Active Unix domain socket path.
        path: PathBuf,
        /// Process ID reported by the live daemon.
        pid: u32,
    },

    /// Removing a stale socket file before binding failed.
    #[error("failed to remove stale socket {path}: {source}")]
    RemoveStaleSocket {
        /// Stale socket path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Binding the Unix domain socket listener failed.
    #[error("failed to bind Unix socket {path}: {source}")]
    Bind {
        /// Socket path that failed to bind.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Configuring or accepting connections on the Unix listener failed.
    #[error("Unix socket listener error: {0}")]
    ListenerIo(#[from] std::io::Error),
}

/// RAII guard that removes the daemon's Unix domain socket file when dropped.
struct SocketGuard {
    path: PathBuf,
}

impl SocketGuard {
    /// Creates a new guard that will clean up `path` on drop.
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_file(&self.path) {
            if err.kind() != ErrorKind::NotFound {
                eprintln!(
                    "phloxd: failed to remove socket file {}: {err}",
                    self.path.display()
                );
            }
        }
    }
}

/// Unix domain socket IPC server for the `phloxd` sidecar daemon.
pub struct DaemonServer {
    listener: UnixListener,
    socket_path: PathBuf,
    started_at: Instant,
    _socket_guard: SocketGuard,
}

impl DaemonServer {
    /// Prepares the socket directory, cleans up any stale socket, and binds `socket_path`.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::AlreadyRunning`] if a live daemon responds on `socket_path`,
    /// or another [`DaemonError`] if directory creation, stale cleanup, or binding fails.
    pub fn bind(socket_path: PathBuf) -> Result<Self, DaemonError> {
        ensure_parent_dir(&socket_path)?;
        prepare_socket_path(&socket_path)?;

        let listener = UnixListener::bind(&socket_path).map_err(|source| DaemonError::Bind {
            path: socket_path.clone(),
            source,
        })?;

        listener.set_nonblocking(true)?;

        let socket_guard = SocketGuard::new(socket_path.clone());

        Ok(Self {
            listener,
            socket_path,
            started_at: Instant::now(),
            _socket_guard: socket_guard,
        })
    }

    /// Returns the filesystem path of the bound Unix domain socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Runs the accept loop until `shutdown_flag` becomes `true` or a shutdown request arrives.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::ListenerIo`] if `accept()` fails with a non-recoverable I/O error.
    pub fn run(&self, shutdown_flag: Arc<AtomicBool>) -> Result<(), DaemonError> {
        while !shutdown_flag.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    self.handle_connection(stream, &shutdown_flag);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(ACCEPT_POLL_INTERVAL);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => {
                    continue;
                }
                Err(err) => {
                    return Err(DaemonError::ListenerIo(err));
                }
            }
        }

        Ok(())
    }

    /// Reads one JSON request line from `stream`, dispatches it, and writes the JSON response.
    fn handle_connection(&self, stream: UnixStream, shutdown_flag: &AtomicBool) {
        if let Err(err) = stream.set_nonblocking(false) {
            eprintln!("phloxd: failed to configure client stream blocking mode: {err}");
            return;
        }

        let _ = stream.set_read_timeout(Some(DEFAULT_IPC_TIMEOUT));
        let _ = stream.set_write_timeout(Some(DEFAULT_IPC_TIMEOUT));

        let mut writer = match stream.try_clone() {
            Ok(cloned) => cloned,
            Err(err) => {
                eprintln!("phloxd: failed to clone client stream: {err}");
                return;
            }
        };

        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();

        match reader.read_line(&mut request_line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(err) => {
                eprintln!("phloxd: failed to read IPC request: {err}");
                return;
            }
        }

        let response = self.dispatch_raw_request(request_line.trim_end(), shutdown_flag);

        if let Err(err) = write_response(&mut writer, &response) {
            eprintln!("phloxd: failed to write IPC response: {err}");
        }
    }

    /// Parses and dispatches a single JSON-encoded request line.
    fn dispatch_raw_request(&self, raw: &str, shutdown_flag: &AtomicBool) -> IpcResponse {
        let request: IpcRequest = match serde_json::from_str(raw) {
            Ok(req) => req,
            Err(err) => {
                return IpcResponse::Error {
                    message: format!("invalid IPC request: {err}"),
                };
            }
        };

        match request {
            IpcRequest::Ping => IpcResponse::Pong {
                pid: std::process::id(),
            },
            IpcRequest::Status => IpcResponse::Status(DaemonStatus {
                pid: std::process::id(),
                uptime_secs: self.started_at.elapsed().as_secs(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                socket_path: self.socket_path.display().to_string(),
            }),
            IpcRequest::Shutdown => {
                shutdown_flag.store(true, Ordering::SeqCst);
                IpcResponse::ShuttingDown
            }
        }
    }
}

/// Checks for an existing file at `socket_path` and removes it if no live daemon responds.
fn prepare_socket_path(socket_path: &Path) -> Result<(), DaemonError> {
    if !socket_path.exists() {
        return Ok(());
    }

    let probe = IpcClient::with_timeout(socket_path.to_path_buf(), LIVE_DAEMON_PROBE_TIMEOUT);

    if let Ok(pid) = probe.ping() {
        return Err(DaemonError::AlreadyRunning {
            path: socket_path.to_path_buf(),
            pid,
        });
    }

    fs::remove_file(socket_path).map_err(|source| DaemonError::RemoveStaleSocket {
        path: socket_path.to_path_buf(),
        source,
    })
}

/// Serializes an [`IpcResponse`] as a single JSON line and flushes it to `writer`.
fn write_response(writer: &mut UnixStream, response: &IpcResponse) -> Result<(), std::io::Error> {
    let mut payload = serde_json::to_string(response).map_err(std::io::Error::other)?;
    payload.push('\n');

    writer.write_all(payload.as_bytes())?;
    writer.flush()
}
