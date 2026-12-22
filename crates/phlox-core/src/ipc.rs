//! Line-delimited JSON IPC protocol and Unix domain socket client for `phloxd`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::auxiliary::{AuxiliaryServiceId, AuxiliaryServiceStatus};
use crate::db_webui::DbWebUiTool;
use crate::error::IpcError;
use crate::ports::PortConflict;

/// Default read and write timeout for synchronous IPC calls.
pub const DEFAULT_IPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Extended read and write timeout for project lifecycle commands (`start`, `stop`, `restart`).
pub const LIFECYCLE_IPC_TIMEOUT: Duration = Duration::from_secs(15);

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
    /// Starts serving the project identified by `project_id`.
    StartProject {
        /// SQLite primary key of the project to start.
        project_id: i64,
    },
    /// Stops serving the project identified by `project_id`.
    StopProject {
        /// SQLite primary key of the project to stop.
        project_id: i64,
    },
    /// Restarts the project identified by `project_id`.
    RestartProject {
        /// SQLite primary key of the project to restart.
        project_id: i64,
    },
    /// Lists the live runtime state of all currently running projects.
    ListProjectStates,
    /// Reloads the running `php-fpm` master for `php_version` so `php.ini` edits take effect.
    ReloadPhp {
        /// PHP version string (e.g. `"8.4.23"`) whose shared `php-fpm` pool should reload.
        php_version: String,
    },
    /// Explicitly drops the managed database owned by `project_id` (`DROP DATABASE IF EXISTS`).
    ///
    /// Never deletes project files on disk and is only invoked when the user explicitly opts in.
    DropProjectDatabase {
        /// SQLite primary key of the project whose managed database should be dropped.
        project_id: i64,
    },
    /// Starts or refreshes a built-in database web UI (`pma.test` or `adminer.test`), regenerates
    /// its configuration with currently running DB instances, and returns the URL to open.
    StartDbWebUi {
        /// Built-in web UI tool to launch (`php_my_admin` or `adminer`).
        tool: DbWebUiTool,
        /// Optional project ID whose database should be pre-selected in the returned URL.
        #[serde(default)]
        project_id: Option<i64>,
    },
    /// Restarts a running managed database instance on its persisted port in SQLite, if active.
    RestartDbInstance {
        /// Canonical database engine (`"mysql"`, `"mariadb"`, or `"postgresql"`).
        engine: String,
        /// Database runtime version string (e.g. `"8.4.13.1"`).
        version: String,
    },
    /// Starts a global auxiliary service (such as Mailpit) independently of active projects.
    StartAuxiliaryService {
        /// Auxiliary service identifier.
        service: AuxiliaryServiceId,
    },
    /// Stops a running global auxiliary service.
    StopAuxiliaryService {
        /// Auxiliary service identifier.
        service: AuxiliaryServiceId,
    },
    /// Restarts a global auxiliary service using its latest persisted SQLite configuration.
    RestartAuxiliaryService {
        /// Auxiliary service identifier.
        service: AuxiliaryServiceId,
    },
    /// Queries live status and ports for all global auxiliary services.
    ListAuxiliaryServiceStates,
}

/// Live execution state of a registered Phlox project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRunState {
    /// Project is not currently served by `phloxd`.
    Stopped,
    /// Project is actively served through Caddy, Apache `httpd`, and `php-fpm`.
    Running,
}

/// Runtime status snapshot for a single Phlox project managed by `phloxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRuntimeState {
    /// SQLite primary key of the project.
    pub project_id: i64,
    /// Current runtime state (`running` or `stopped`).
    pub state: ProjectRunState,
    /// PHP version configured for this project.
    pub php_version: String,
    /// Local domain served for this project.
    pub domain: String,
    /// Effective URL where the project can be visited when running.
    pub url: String,
    /// Resident memory (RSS) in bytes of the backing PHP-FPM pool and managed database server
    /// serving this project, when available.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// `true` when at least one backing runtime (`php-fpm` or database server) is shared with
    /// another currently running project.
    #[serde(default)]
    pub memory_shared: bool,
}

/// Result returned by `phloxd` after handling [`IpcRequest::ReloadPhp`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhpReloadStatus {
    /// PHP version targeted by the reload request.
    pub php_version: String,
    /// `true` if a running `php-fpm` master was reloaded; `false` if none was active.
    pub reloaded: bool,
    /// Human-readable summary suitable for UI feedback.
    pub message: String,
}

/// Result returned by `phloxd` after handling [`IpcRequest::DropProjectDatabase`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropDatabaseStatus {
    /// SQLite primary key of the project whose database drop was requested.
    pub project_id: i64,
    /// Canonical lowercase database engine identifier, if the project used a managed database.
    pub engine: Option<String>,
    /// Database version string, if the project used a managed database.
    pub version: Option<String>,
    /// Database identifier targeted by `DROP DATABASE IF EXISTS`, if applicable.
    pub db_name: Option<String>,
    /// `true` if `DROP DATABASE IF EXISTS` was executed against the managed database instance.
    pub dropped: bool,
    /// Human-readable summary suitable for UI feedback.
    pub message: String,
}

/// Result returned by `phloxd` after handling [`IpcRequest::RestartDbInstance`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbInstanceRestartStatus {
    /// Canonical lowercase database engine identifier.
    pub engine: String,
    /// Database version string targeted by the restart request.
    pub version: String,
    /// Effective persisted TCP port for this instance.
    pub port: u16,
    /// `true` if a running database instance was restarted on the updated port.
    pub restarted: bool,
    /// Human-readable summary suitable for UI feedback.
    pub message: String,
}

/// Result returned by `phloxd` after handling [`IpcRequest::StartDbWebUi`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbWebUiStatus {
    /// Built-in database web UI tool that was started (`php_my_admin` or `adminer`).
    pub tool: DbWebUiTool,
    /// Reserved local domain serving the tool (`pma.test` or `adminer.test`).
    pub domain: String,
    /// Compatible PHP version running the tool's `php-fpm` pool.
    pub php_version: String,
    /// Installed tool version string (e.g. `"5.2.3"` or `"6.3.2"`).
    pub tool_version: String,
    /// Exact URL to open in the user's browser (including any pre-selected server/db query params).
    pub url: String,
}

/// Runtime status snapshot for the embedded `*.test` UDP DNS responder inside `phloxd`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DnsResponderStatus {
    /// `true` when the embedded UDP DNS responder thread is actively serving queries.
    pub running: bool,
    /// Effective `ip:port` address bound by the DNS responder when running.
    pub listen_addr: Option<String>,
    /// Optional diagnostic error if binding or starting the DNS responder failed.
    pub error: Option<String>,
}

/// Summary of crash and orphan cleanup performed by `phloxd` on startup.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StartupRecoverySummary {
    /// Number of `.pid` files scanned in `<phlox_dir>/run`.
    pub scanned_pid_files: usize,
    /// Number of live orphaned Phlox child processes terminated during recovery.
    pub terminated_orphans: usize,
    /// Number of stale `.pid` files removed (including dead, malformed, or PID-reused entries).
    pub removed_stale_pid_files: usize,
    /// Number of live non-Phlox processes skipped because their command line did not match.
    pub skipped_unrelated_pids: usize,
    /// Number of stale service Unix socket or lock files removed from `<phlox_dir>/run`.
    pub removed_stale_sockets: usize,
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
    /// Status of the embedded `*.test` local UDP DNS responder.
    #[serde(default)]
    pub dns: DnsResponderStatus,
    /// Detected TCP port conflicts on Caddy HTTP, HTTPS, or Admin API ports.
    #[serde(default)]
    pub port_conflicts: Vec<PortConflict>,
    /// Summary of crash/orphan process and socket cleanup performed when `phloxd` started.
    #[serde(default)]
    pub startup_recovery: StartupRecoverySummary,
    /// Resident memory (RSS) in bytes of `phloxd` and all supervised child service trees.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// Live status snapshots for global auxiliary services (starting with Mailpit).
    #[serde(default)]
    pub auxiliary_services: Vec<AuxiliaryServiceStatus>,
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
    /// Response to [`IpcRequest::StartProject`], [`IpcRequest::StopProject`], or [`IpcRequest::RestartProject`].
    ProjectState(ProjectRuntimeState),
    /// Response to [`IpcRequest::ListProjectStates`].
    ProjectStates {
        /// Currently active (running) project runtime snapshots.
        projects: Vec<ProjectRuntimeState>,
    },
    /// Response to [`IpcRequest::ReloadPhp`].
    PhpReloaded(PhpReloadStatus),
    /// Response to [`IpcRequest::DropProjectDatabase`].
    DatabaseDropped(DropDatabaseStatus),
    /// Response to [`IpcRequest::StartDbWebUi`].
    DbWebUiStarted(DbWebUiStatus),
    /// Response to [`IpcRequest::RestartDbInstance`].
    DbInstanceRestarted(DbInstanceRestartStatus),
    /// Response to auxiliary service start/stop/restart requests.
    AuxiliaryServiceState(AuxiliaryServiceStatus),
    /// Response to [`IpcRequest::ListAuxiliaryServiceStates`].
    AuxiliaryServiceStates {
        /// Status snapshots for all global auxiliary services.
        services: Vec<AuxiliaryServiceStatus>,
    },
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
        self.send_with_timeout(request, self.timeout)
    }

    /// Sends a single [`IpcRequest`] using an explicit read/write `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if connecting, writing, reading, or JSON serialization fails.
    pub fn send_with_timeout(
        &self,
        request: &IpcRequest,
        timeout: Duration,
    ) -> Result<IpcResponse, IpcError> {
        let mut stream =
            UnixStream::connect(&self.socket_path).map_err(|source| IpcError::Connect {
                path: self.socket_path.clone(),
                source,
            })?;

        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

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
        match self.send_with_timeout(&IpcRequest::Shutdown, LIFECYCLE_IPC_TIMEOUT)? {
            IpcResponse::ShuttingDown => Ok(()),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "shutting_down",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::StartProject`] and returns the resulting [`ProjectRuntimeState`].
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a startup failure.
    pub fn start_project(&self, project_id: i64) -> Result<ProjectRuntimeState, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::StartProject { project_id },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::ProjectState(state) => Ok(state),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "project_state",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::StopProject`] and returns the resulting [`ProjectRuntimeState`].
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a stop failure.
    pub fn stop_project(&self, project_id: i64) -> Result<ProjectRuntimeState, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::StopProject { project_id },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::ProjectState(state) => Ok(state),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "project_state",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::RestartProject`] and returns the resulting [`ProjectRuntimeState`].
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a restart failure.
    pub fn restart_project(&self, project_id: i64) -> Result<ProjectRuntimeState, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::RestartProject { project_id },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::ProjectState(state) => Ok(state),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "project_state",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::ListProjectStates`] and returns all currently running projects.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` returns an unexpected response.
    pub fn list_project_states(&self) -> Result<Vec<ProjectRuntimeState>, IpcError> {
        match self.send(&IpcRequest::ListProjectStates)? {
            IpcResponse::ProjectStates { projects } => Ok(projects),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "project_states",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::ReloadPhp`] to reload the running `php-fpm` master for `php_version`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a reload failure.
    pub fn reload_php(&self, php_version: impl Into<String>) -> Result<PhpReloadStatus, IpcError> {
        let php_version = php_version.into();

        match self.send_with_timeout(
            &IpcRequest::ReloadPhp { php_version },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::PhpReloaded(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "php_reloaded",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::DropProjectDatabase`] to explicitly drop the managed database of `project_id`.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a database drop failure.
    pub fn drop_project_database(&self, project_id: i64) -> Result<DropDatabaseStatus, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::DropProjectDatabase { project_id },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::DatabaseDropped(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "database_dropped",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::RestartDbInstance`] so a running `(engine, version)` instance restarts
    /// on its updated port from SQLite.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` fails to restart the instance.
    pub fn restart_db_instance(
        &self,
        engine: impl Into<String>,
        version: impl Into<String>,
    ) -> Result<DbInstanceRestartStatus, IpcError> {
        let engine = engine.into();
        let version = version.into();

        match self.send_with_timeout(
            &IpcRequest::RestartDbInstance { engine, version },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::DbInstanceRestarted(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "db_instance_restarted",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::StartDbWebUi`] to mount `pma.test` or `adminer.test` and return its URL.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a startup failure.
    pub fn start_db_web_ui(
        &self,
        tool: DbWebUiTool,
        project_id: Option<i64>,
    ) -> Result<DbWebUiStatus, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::StartDbWebUi { tool, project_id },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::DbWebUiStarted(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "db_web_ui_started",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::StartAuxiliaryService`] and returns the updated service status.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a startup failure.
    pub fn start_auxiliary_service(
        &self,
        service: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceStatus, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::StartAuxiliaryService { service },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::AuxiliaryServiceState(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "auxiliary_service_state",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::StopAuxiliaryService`] and returns the updated service status.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a stop failure.
    pub fn stop_auxiliary_service(
        &self,
        service: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceStatus, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::StopAuxiliaryService { service },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::AuxiliaryServiceState(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "auxiliary_service_state",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::RestartAuxiliaryService`] and returns the updated service status.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` reports a restart failure.
    pub fn restart_auxiliary_service(
        &self,
        service: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceStatus, IpcError> {
        match self.send_with_timeout(
            &IpcRequest::RestartAuxiliaryService { service },
            LIFECYCLE_IPC_TIMEOUT,
        )? {
            IpcResponse::AuxiliaryServiceState(status) => Ok(status),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "auxiliary_service_state",
                actual: format!("{other:?}"),
            }),
        }
    }

    /// Sends [`IpcRequest::ListAuxiliaryServiceStates`] and returns all global auxiliary service snapshots.
    ///
    /// # Errors
    ///
    /// Returns [`IpcError`] if communication fails or `phloxd` returns an unexpected response.
    pub fn list_auxiliary_service_states(&self) -> Result<Vec<AuxiliaryServiceStatus>, IpcError> {
        match self.send(&IpcRequest::ListAuxiliaryServiceStates)? {
            IpcResponse::AuxiliaryServiceStates { services } => Ok(services),
            IpcResponse::Error { message } => Err(IpcError::Remote(message)),
            other => Err(IpcError::UnexpectedResponse {
                expected: "auxiliary_service_states",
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
        let requests = [
            IpcRequest::Ping,
            IpcRequest::Status,
            IpcRequest::Shutdown,
            IpcRequest::StartProject { project_id: 7 },
            IpcRequest::StopProject { project_id: 7 },
            IpcRequest::RestartProject { project_id: 7 },
            IpcRequest::ListProjectStates,
            IpcRequest::ReloadPhp {
                php_version: "8.4.23".to_string(),
            },
            IpcRequest::DropProjectDatabase { project_id: 7 },
            IpcRequest::StartDbWebUi {
                tool: DbWebUiTool::PhpMyAdmin,
                project_id: Some(7),
            },
            IpcRequest::StartDbWebUi {
                tool: DbWebUiTool::Adminer,
                project_id: None,
            },
        ];

        for request in requests {
            let encoded = serde_json::to_string(&request).expect("serialize request");
            let decoded: IpcRequest = serde_json::from_str(&encoded).expect("deserialize request");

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
            dns: DnsResponderStatus {
                running: true,
                listen_addr: Some("127.0.0.1:53535".to_string()),
                error: None,
            },
            port_conflicts: Vec::new(),
            startup_recovery: StartupRecoverySummary {
                scanned_pid_files: 3,
                terminated_orphans: 2,
                removed_stale_pid_files: 3,
                skipped_unrelated_pids: 1,
                removed_stale_sockets: 2,
            },
            memory_bytes: Some(128 * 1024 * 1024),
            auxiliary_services: Vec::new(),
        };
        let project_state = ProjectRuntimeState {
            project_id: 7,
            state: ProjectRunState::Running,
            php_version: "8.4.23".to_string(),
            domain: "myapp.test".to_string(),
            url: "http://myapp.test".to_string(),
            memory_bytes: Some(64 * 1024 * 1024),
            memory_shared: false,
        };

        let responses = [
            IpcResponse::Pong { pid: 4242 },
            IpcResponse::Status(status),
            IpcResponse::ProjectState(project_state.clone()),
            IpcResponse::ProjectStates {
                projects: vec![project_state],
            },
            IpcResponse::PhpReloaded(PhpReloadStatus {
                php_version: "8.4.23".to_string(),
                reloaded: true,
                message: "Reloaded PHP 8.4.23 (php-fpm).".to_string(),
            }),
            IpcResponse::DatabaseDropped(DropDatabaseStatus {
                project_id: 7,
                engine: Some("mysql".to_string()),
                version: Some("8.4.13.1".to_string()),
                db_name: Some("my_app".to_string()),
                dropped: true,
                message: "Dropped MySQL database `my_app`.".to_string(),
            }),
            IpcResponse::DbWebUiStarted(DbWebUiStatus {
                tool: DbWebUiTool::PhpMyAdmin,
                domain: "pma.test".to_string(),
                php_version: "8.4.23".to_string(),
                tool_version: "5.2.3".to_string(),
                url: "http://pma.test/?server=1&db=my_app".to_string(),
            }),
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
