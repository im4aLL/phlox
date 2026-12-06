//! Sidecar lifecycle management for spawning, handshaking, and shutting down `phloxd`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    DaemonStatus, DbInstanceRestartStatus, IpcClient, IpcError, PhpReloadStatus,
    ProjectRuntimeState,
};
use thiserror::Error;

/// Optional environment variable to override the `phloxd` binary path.
pub const PHLOX_DAEMON_BIN_ENV: &str = "PHLOX_DAEMON_BIN";

/// Name of the sibling daemon executable located alongside `phlox`.
const DAEMON_BIN_NAME: &str = "phloxd";

/// Maximum time to wait for `phloxd` to bind its socket and answer a status handshake.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for `phloxd` startup or shutdown.
const LIFECYCLE_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Maximum time to wait for `phloxd` to exit gracefully before sending SIGKILL.
const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(2);

/// Errors returned while locating, spawning, or connecting to the `phloxd` sidecar.
#[derive(Debug, Error)]
pub enum SidecarError {
    /// Could not locate the `phloxd` binary next to the `phlox` executable.
    #[error("{0}")]
    LocateBinary(String),

    /// Spawning the `phloxd` child process failed.
    #[error("failed to spawn phloxd at {path}: {source}")]
    Spawn {
        /// Path of the daemon binary that failed to spawn.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The `phloxd` child process exited before completing the IPC handshake.
    #[error("phloxd exited prematurely with status {status}")]
    ExitedEarly {
        /// Exit status reported by the child process.
        status: ExitStatus,
    },

    /// Timed out waiting for `phloxd` to respond to the initial status handshake.
    #[error("timed out waiting for phloxd on {socket_path} (last error: {last_error})")]
    HandshakeTimeout {
        /// Socket path that failed to answer in time.
        socket_path: PathBuf,
        /// Last IPC error observed before timeout.
        last_error: String,
    },
}

/// Owns a spawned `phloxd` sidecar child process and its IPC client.
///
/// Dropping [`SidecarDaemon`] automatically triggers a graceful shutdown if not already stopped.
pub struct SidecarDaemon {
    child: Option<Child>,
    socket_path: PathBuf,
    client: IpcClient,
}

impl SidecarDaemon {
    /// Locates the sibling `phloxd` binary, spawns it on `socket_path`, and verifies connectivity.
    ///
    /// # Errors
    ///
    /// Returns [`SidecarError`] if `phloxd` cannot be located, spawned, or contacted over IPC.
    pub fn spawn(socket_path: PathBuf) -> Result<(Self, DaemonStatus), SidecarError> {
        let daemon_bin = resolve_daemon_binary()?;

        Self::spawn_with_binary(daemon_bin, socket_path)
    }

    /// Spawns `daemon_bin` configured for `socket_path` and waits for a successful status handshake.
    ///
    /// # Errors
    ///
    /// Returns [`SidecarError`] if spawning fails, the child exits early, or handshake times out.
    pub fn spawn_with_binary(
        daemon_bin: PathBuf,
        socket_path: PathBuf,
    ) -> Result<(Self, DaemonStatus), SidecarError> {
        Self::spawn_with_binary_and_env::<&str, &str, _>(daemon_bin, socket_path, [])
    }

    /// Spawns `daemon_bin` configured for `socket_path` with additional environment variables and
    /// waits for a successful status handshake.
    ///
    /// # Errors
    ///
    /// Returns [`SidecarError`] if spawning fails, the child exits early, or handshake times out.
    pub fn spawn_with_binary_and_env<K, V, I>(
        daemon_bin: PathBuf,
        socket_path: PathBuf,
        envs: I,
    ) -> Result<(Self, DaemonStatus), SidecarError>
    where
        K: AsRef<std::ffi::OsStr>,
        V: AsRef<std::ffi::OsStr>,
        I: IntoIterator<Item = (K, V)>,
    {
        let mut command = Command::new(&daemon_bin);
        command
            .arg("--socket")
            .arg(&socket_path)
            .envs(envs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());

        let child = command.spawn().map_err(|source| SidecarError::Spawn {
            path: daemon_bin,
            source,
        })?;

        let client = IpcClient::new(socket_path.clone());
        let mut sidecar = Self {
            child: Some(child),
            socket_path,
            client,
        };

        match sidecar.wait_for_ready() {
            Ok(status) => Ok((sidecar, status)),
            Err(err) => {
                sidecar.shutdown();
                Err(err)
            }
        }
    }

    /// Queries the running `phloxd` sidecar for its latest [`DaemonStatus`].
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or returns an error.
    pub fn status(&self) -> Result<DaemonStatus, IpcError> {
        self.client.status()
    }

    /// Returns a cloned [`IpcClient`] targeting this sidecar for off-thread IPC requests.
    pub fn ipc_client(&self) -> IpcClient {
        self.client.clone()
    }

    /// Lists live runtime states for all currently running projects managed by `phloxd`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or returns an error.
    pub fn list_project_states(&self) -> Result<Vec<ProjectRuntimeState>, IpcError> {
        self.client.list_project_states()
    }

    /// Requests `phloxd` to start serving `project_id`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or starting the project fails.
    pub fn start_project(&self, project_id: i64) -> Result<ProjectRuntimeState, IpcError> {
        self.client.start_project(project_id)
    }

    /// Requests `phloxd` to stop serving `project_id`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or stopping the project fails.
    pub fn stop_project(&self, project_id: i64) -> Result<ProjectRuntimeState, IpcError> {
        self.client.stop_project(project_id)
    }

    /// Requests `phloxd` to restart serving `project_id`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or restarting the project fails.
    pub fn restart_project(&self, project_id: i64) -> Result<ProjectRuntimeState, IpcError> {
        self.client.restart_project(project_id)
    }

    /// Requests `phloxd` to reload the running `php-fpm` master for `php_version`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or reloading fails.
    pub fn reload_php(&self, php_version: impl Into<String>) -> Result<PhpReloadStatus, IpcError> {
        self.client.reload_php(php_version)
    }

    /// Requests `phloxd` to restart a running `(engine, version)` database instance on its updated
    /// port from SQLite.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if the daemon cannot be reached or restarting the instance fails.
    pub fn restart_db_instance(
        &self,
        engine: impl Into<String>,
        version: impl Into<String>,
    ) -> Result<DbInstanceRestartStatus, IpcError> {
        self.client.restart_db_instance(engine, version)
    }

    /// Returns the Unix domain socket path used by this sidecar.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the child PID if the sidecar is still owned and running.
    pub fn child_pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Gracefully shuts down `phloxd` over IPC, falling back to force termination if needed.
    ///
    /// This method is idempotent and safe to call from both `eframe::App::on_exit` and `Drop`.
    pub fn shutdown(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };

        let _ = self.client.shutdown();

        if !wait_for_child_exit(&mut child, SHUTDOWN_GRACE_PERIOD) {
            let _ = child.kill();
            let _ = child.wait();
        }

        cleanup_residual_socket(&self.socket_path);
    }

    /// Polls the sidecar until it answers [`IpcClient::status`] or fails.
    fn wait_for_ready(&mut self) -> Result<DaemonStatus, SidecarError> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut last_error = String::from("no response yet");

        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    self.child = None;
                    return Err(SidecarError::ExitedEarly { status });
                }
            }

            match self.client.status() {
                Ok(status) => return Ok(status),
                Err(err) => {
                    last_error = err.to_string();
                    thread::sleep(LIFECYCLE_POLL_INTERVAL);
                }
            }
        }

        Err(SidecarError::HandshakeTimeout {
            socket_path: self.socket_path.clone(),
            last_error,
        })
    }
}

impl Drop for SidecarDaemon {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Resolves the `phloxd` executable path via `PHLOX_DAEMON_BIN` or sibling executable lookup.
pub fn resolve_daemon_binary() -> Result<PathBuf, SidecarError> {
    if let Some(env_bin) = std::env::var_os(PHLOX_DAEMON_BIN_ENV) {
        if !env_bin.is_empty() {
            let path = PathBuf::from(env_bin);

            if path.is_file() {
                return Ok(path);
            }

            return Err(SidecarError::LocateBinary(format!(
                "{PHLOX_DAEMON_BIN_ENV} points to missing binary: {}",
                path.display()
            )));
        }
    }

    let current_exe = std::env::current_exe().map_err(|err| {
        SidecarError::LocateBinary(format!("failed to resolve current executable path: {err}"))
    })?;

    let exe_dir = current_exe.parent().ok_or_else(|| {
        SidecarError::LocateBinary(format!(
            "current executable has no parent directory: {}",
            current_exe.display()
        ))
    })?;

    let sibling = exe_dir.join(DAEMON_BIN_NAME);

    if sibling.is_file() {
        return Ok(sibling);
    }

    Err(SidecarError::LocateBinary(format!(
        "could not find sibling `{DAEMON_BIN_NAME}` binary at {}; build workspace binaries with `cargo build` first",
        sibling.display()
    )))
}

/// Waits up to `timeout` for `child` to exit, returning `true` if it exited cleanly in time.
fn wait_for_child_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => thread::sleep(LIFECYCLE_POLL_INTERVAL),
            Err(_) => return true,
        }
    }

    matches!(child.try_wait(), Ok(Some(_)))
}

/// Removes a leftover socket file if `phloxd` was force-killed before its drop guard ran.
fn cleanup_residual_socket(socket_path: &Path) {
    if let Err(err) = fs::remove_file(socket_path) {
        if err.kind() != ErrorKind::NotFound {
            eprintln!(
                "phlox: failed to remove residual socket {}: {err}",
                socket_path.display()
            );
        }
    }
}
