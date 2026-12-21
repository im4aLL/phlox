//! Unix domain socket IPC server implementation for `phloxd`.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::ipc::{
    DaemonStatus, DnsResponderStatus, IpcClient, IpcRequest, IpcResponse, StartupRecoverySummary,
    DEFAULT_IPC_TIMEOUT, LIFECYCLE_IPC_TIMEOUT,
};
use phlox_core::paths::ensure_parent_dir;
use phlox_core::{rotate_all_logs, CoreError, LogRotationPolicy};
use thiserror::Error;

use crate::config::{ConfigError, DaemonConfig, DaemonConfigOverrides};
use crate::dns::DnsResponder;
use crate::process::append_daemon_log;
use crate::recovery::recover_orphaned_state;
use crate::supervisor::ProcessSupervisor;

/// Poll interval used by the non-blocking accept loop to check for shutdown signals.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Periodic interval for background size-capped log rotation while `phloxd` is running.
const LOG_ROTATION_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// Timeout used when probing an existing socket file to detect a live daemon.
const LIVE_DAEMON_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Errors returned by [`DaemonServer`] startup and execution.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// Resolving or creating the socket directory failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Resolving daemon runtime configuration failed.
    #[error(transparent)]
    Config(#[from] ConfigError),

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

/// Owned embedded DNS responder state tracked by [`DaemonServer`].
struct ManagedDns {
    responder: Option<DnsResponder>,
    error: Option<String>,
}

impl ManagedDns {
    /// Attempts to start [`DnsResponder`] on `bind_addr`, capturing any bind error without
    /// aborting daemon startup.
    fn start(bind_addr: &str, phlox_dir: &Path) -> Self {
        match DnsResponder::start(bind_addr) {
            Ok(responder) => {
                append_daemon_log(
                    phlox_dir,
                    &format!(
                        "embedded DNS responder listening on {}",
                        responder.listen_addr()
                    ),
                );
                Self {
                    responder: Some(responder),
                    error: None,
                }
            }
            Err(err) => {
                let message =
                    format!("embedded DNS responder failed to start on {bind_addr}: {err}");
                eprintln!("phloxd: {message}");
                append_daemon_log(phlox_dir, &message);
                Self {
                    responder: None,
                    error: Some(err.to_string()),
                }
            }
        }
    }

    /// Returns a [`DnsResponderStatus`] snapshot for IPC status responses.
    fn status(&self) -> DnsResponderStatus {
        if let Some(responder) = &self.responder {
            return responder.status();
        }

        DnsResponderStatus {
            running: false,
            listen_addr: None,
            error: self.error.clone(),
        }
    }

    /// Stops the embedded DNS responder cleanly if running.
    fn stop(&mut self) {
        if let Some(mut responder) = self.responder.take() {
            responder.stop();
        }
    }
}

/// Unix domain socket IPC server for the `phloxd` sidecar daemon.
pub struct DaemonServer {
    listener: UnixListener,
    socket_path: PathBuf,
    phlox_dir: PathBuf,
    started_at: Instant,
    startup_recovery: StartupRecoverySummary,
    supervisor: Mutex<ProcessSupervisor>,
    dns: Mutex<ManagedDns>,
    _socket_guard: SocketGuard,
}

impl DaemonServer {
    /// Prepares the socket directory, cleans up any stale socket, and binds `socket_path`
    /// using environment/default configuration for all other daemon settings.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::AlreadyRunning`] if a live daemon responds on `socket_path`,
    /// or another [`DaemonError`] if configuration, stale cleanup, or binding fails.
    pub fn bind(socket_path: PathBuf) -> Result<Self, DaemonError> {
        let config = DaemonConfig::resolve(DaemonConfigOverrides {
            socket_path: Some(socket_path),
            ..DaemonConfigOverrides::default()
        })?;

        Self::bind_with_config(config)
    }

    /// Prepares the socket directory, cleans up any stale socket, and binds using `config`.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::AlreadyRunning`] if a live daemon responds on `config.socket_path`,
    /// or another [`DaemonError`] if directory creation, stale cleanup, or binding fails.
    pub fn bind_with_config(config: DaemonConfig) -> Result<Self, DaemonError> {
        let socket_path = config.socket_path.clone();
        let phlox_dir = config.phlox_dir.clone();

        ensure_parent_dir(&socket_path)?;
        prepare_socket_path(&socket_path)?;

        let _ = rotate_all_logs(&phlox_dir, LogRotationPolicy::default());
        let startup_recovery = recover_orphaned_state(&phlox_dir, &config.run_dir());

        let listener = UnixListener::bind(&socket_path).map_err(|source| DaemonError::Bind {
            path: socket_path.clone(),
            source,
        })?;

        listener.set_nonblocking(true)?;

        append_daemon_log(
            &phlox_dir,
            &format!(
                "daemon started (pid {}, socket {})",
                std::process::id(),
                socket_path.display()
            ),
        );

        let socket_guard = SocketGuard::new(socket_path.clone());
        let dns = Mutex::new(ManagedDns::start(&config.dns_addr, &phlox_dir));
        let mut raw_supervisor = ProcessSupervisor::new(config);
        raw_supervisor.autostart_auxiliary_services();
        let supervisor = Mutex::new(raw_supervisor);

        Ok(Self {
            listener,
            socket_path,
            phlox_dir,
            started_at: Instant::now(),
            startup_recovery,
            supervisor,
            dns,
            _socket_guard: socket_guard,
        })
    }

    /// Returns the filesystem path of the bound Unix domain socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Runs the accept loop until `shutdown_flag` becomes `true` or a shutdown request arrives.
    ///
    /// Cleanly terminates all supervised child processes before returning.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::ListenerIo`] if `accept()` fails with a non-recoverable I/O error.
    pub fn run(&self, shutdown_flag: Arc<AtomicBool>) -> Result<(), DaemonError> {
        let mut last_rotation_check = Instant::now();

        let result = loop {
            if shutdown_flag.load(Ordering::SeqCst) {
                break Ok(());
            }

            if last_rotation_check.elapsed() >= LOG_ROTATION_CHECK_INTERVAL {
                let _ = rotate_all_logs(&self.phlox_dir, LogRotationPolicy::default());
                last_rotation_check = Instant::now();
            }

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
                    append_daemon_log(&self.phlox_dir, &format!("listener error: {err}"));
                    break Err(DaemonError::ListenerIo(err));
                }
            }
        };

        self.shutdown_services();
        append_daemon_log(&self.phlox_dir, "daemon stopped cleanly");

        result
    }

    /// Stops all supervised child processes and the embedded DNS responder cleanly.
    fn shutdown_services(&self) {
        if let Ok(mut supervisor) = self.supervisor.lock() {
            supervisor.shutdown_all();
        }

        if let Ok(mut dns) = self.dns.lock() {
            dns.stop();
        }
    }

    /// Returns the current [`DnsResponderStatus`] snapshot from the managed DNS responder.
    fn dns_status(&self) -> DnsResponderStatus {
        match self.dns.lock() {
            Ok(dns) => dns.status(),
            Err(_) => DnsResponderStatus {
                running: false,
                listen_addr: None,
                error: Some("DNS responder lock poisoned".to_string()),
            },
        }
    }

    /// Reads one JSON request line from `stream`, dispatches it, and writes the JSON response.
    fn handle_connection(&self, stream: UnixStream, shutdown_flag: &AtomicBool) {
        if let Err(err) = stream.set_nonblocking(false) {
            let msg = format!("failed to configure client stream blocking mode: {err}");
            eprintln!("phloxd: {msg}");
            append_daemon_log(&self.phlox_dir, &msg);
            return;
        }

        let _ = stream.set_read_timeout(Some(DEFAULT_IPC_TIMEOUT));
        let _ = stream.set_write_timeout(Some(LIFECYCLE_IPC_TIMEOUT));

        let mut writer = match stream.try_clone() {
            Ok(cloned) => cloned,
            Err(err) => {
                let msg = format!("failed to clone client stream: {err}");
                eprintln!("phloxd: {msg}");
                append_daemon_log(&self.phlox_dir, &msg);
                return;
            }
        };

        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();

        match reader.read_line(&mut request_line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(err) => {
                let msg = format!("failed to read IPC request: {err}");
                eprintln!("phloxd: {msg}");
                append_daemon_log(&self.phlox_dir, &msg);
                return;
            }
        }

        let response = self.dispatch_raw_request(request_line.trim_end(), shutdown_flag);

        if let Err(err) = write_response(&mut writer, &response) {
            let msg = format!("failed to write IPC response: {err}");
            eprintln!("phloxd: {msg}");
            append_daemon_log(&self.phlox_dir, &msg);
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
            IpcRequest::Status => {
                let daemon_pid = std::process::id();
                let (port_conflicts, memory_bytes, auxiliary_services) =
                    match self.supervisor.lock() {
                        Ok(mut supervisor) => (
                            supervisor.detect_port_conflicts(),
                            supervisor.total_stack_memory_bytes(daemon_pid),
                            supervisor.list_auxiliary_service_states(),
                        ),
                        Err(_) => (Vec::new(), None, Vec::new()),
                    };

                IpcResponse::Status(DaemonStatus {
                    pid: daemon_pid,
                    uptime_secs: self.started_at.elapsed().as_secs(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    socket_path: self.socket_path.display().to_string(),
                    dns: self.dns_status(),
                    port_conflicts,
                    startup_recovery: self.startup_recovery.clone(),
                    memory_bytes,
                    auxiliary_services,
                })
            }
            IpcRequest::StartProject { project_id } => {
                self.with_supervisor(|supervisor| match supervisor.start_project(project_id) {
                    Ok(state) => IpcResponse::ProjectState(state),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                })
            }
            IpcRequest::StopProject { project_id } => {
                self.with_supervisor(|supervisor| match supervisor.stop_project(project_id) {
                    Ok(state) => IpcResponse::ProjectState(state),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                })
            }
            IpcRequest::RestartProject { project_id } => {
                self.with_supervisor(|supervisor| match supervisor.restart_project(project_id) {
                    Ok(state) => IpcResponse::ProjectState(state),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                })
            }
            IpcRequest::ListProjectStates => {
                self.with_supervisor(|supervisor| IpcResponse::ProjectStates {
                    projects: supervisor.list_project_states(),
                })
            }
            IpcRequest::ReloadPhp { php_version } => {
                self.with_supervisor(|supervisor| match supervisor.reload_php(&php_version) {
                    Ok(status) => IpcResponse::PhpReloaded(status),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                })
            }
            IpcRequest::DropProjectDatabase { project_id } => self.with_supervisor(|supervisor| {
                match supervisor.drop_project_database(project_id) {
                    Ok(status) => IpcResponse::DatabaseDropped(status),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }),
            IpcRequest::StartDbWebUi { tool, project_id } => self.with_supervisor(|supervisor| {
                match supervisor.start_db_web_ui(tool, project_id) {
                    Ok(status) => IpcResponse::DbWebUiStarted(status),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }),
            IpcRequest::StartAuxiliaryService { service } => self.with_supervisor(|supervisor| {
                match supervisor.start_auxiliary_service(service) {
                    Ok(status) => IpcResponse::AuxiliaryServiceState(status),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }),
            IpcRequest::StopAuxiliaryService { service } => self.with_supervisor(|supervisor| {
                match supervisor.stop_auxiliary_service(service) {
                    Ok(status) => IpcResponse::AuxiliaryServiceState(status),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }),
            IpcRequest::RestartAuxiliaryService { service } => {
                self.with_supervisor(|supervisor| {
                    match supervisor.restart_auxiliary_service(service) {
                        Ok(status) => IpcResponse::AuxiliaryServiceState(status),
                        Err(err) => IpcResponse::Error {
                            message: err.to_string(),
                        },
                    }
                })
            }
            IpcRequest::ListAuxiliaryServiceStates => {
                self.with_supervisor(|supervisor| IpcResponse::AuxiliaryServiceStates {
                    services: supervisor.list_auxiliary_service_states(),
                })
            }
            IpcRequest::RestartDbInstance { engine, version } => {
                self.with_supervisor(|supervisor| {
                    match supervisor.restart_db_instance(&engine, &version) {
                        Ok(status) => IpcResponse::DbInstanceRestarted(status),
                        Err(err) => IpcResponse::Error {
                            message: err.to_string(),
                        },
                    }
                })
            }
            IpcRequest::Shutdown => {
                self.shutdown_services();
                shutdown_flag.store(true, Ordering::SeqCst);
                IpcResponse::ShuttingDown
            }
        }
    }

    /// Executes `operation` against the locked [`ProcessSupervisor`], returning an IPC error on poison.
    fn with_supervisor<F>(&self, operation: F) -> IpcResponse
    where
        F: FnOnce(&mut ProcessSupervisor) -> IpcResponse,
    {
        match self.supervisor.lock() {
            Ok(mut supervisor) => operation(&mut supervisor),
            Err(_) => IpcResponse::Error {
                message: "process supervisor lock poisoned".to_string(),
            },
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
