//! Supervision for the global standalone Valkey (Redis-compatible) cache and queue service.

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    check_valkey_ports, ensure_parent_dir, render_valkey_conf, runtime_install_dir,
    valkey_conf_path, valkey_data_dir, valkey_log_path, valkey_pid_path, AuxiliaryServiceConfig,
    LogRotationPolicy, RuntimeKind, ValkeyConfig, DEFAULT_VALKEY_PORT,
};

use crate::config::DaemonConfig;
use crate::process::{
    append_daemon_log, open_log_stdio, remove_file_if_exists, ManagedProcess,
    DEFAULT_STOP_GRACE_PERIOD,
};
use crate::recovery::{tracked_pid_path, write_tracked_pid_file, TrackedProcessRecord};
use crate::supervisor::SupervisorError;

/// Maximum time to wait for Valkey to accept TCP connections on its configured port.
const VALKEY_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for Valkey TCP readiness.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// TCP connect timeout used during Valkey readiness probing.
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Supervises the single managed Valkey process independently of active projects.
pub struct ValkeySupervisor {
    process: Option<ManagedProcess>,
    version: Option<String>,
    binary_path: Option<PathBuf>,
    port: u16,
    last_error: Option<String>,
}

impl Default for ValkeySupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl ValkeySupervisor {
    /// Creates an idle [`ValkeySupervisor`] with no running process.
    pub fn new() -> Self {
        Self {
            process: None,
            version: None,
            binary_path: None,
            port: DEFAULT_VALKEY_PORT,
            last_error: None,
        }
    }

    /// Reaps the Valkey child process if it exited unexpectedly.
    pub fn reap_if_exited(&mut self) {
        let exited = match self.process.as_mut() {
            Some(proc_handle) => !proc_handle.is_alive(),
            None => false,
        };

        if exited {
            if let Some(proc_handle) = self.process.take() {
                proc_handle.stop(Duration::ZERO);
            }
            self.version = None;
            self.binary_path = None;
        }
    }

    /// Returns `true` if the managed Valkey process is currently alive.
    pub fn is_running(&mut self) -> bool {
        self.reap_if_exited();
        self.process.is_some()
    }

    /// Returns the OS PID of the running Valkey process, if active.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(ManagedProcess::id)
    }

    /// Returns the running Valkey runtime version string, if active.
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Returns the active TCP port bound by the running Valkey process.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the last runtime or port conflict error, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Takes ownership of the running Valkey [`ManagedProcess`] for parallel daemon shutdown.
    pub fn take_process(&mut self) -> Option<ManagedProcess> {
        self.version = None;
        self.binary_path = None;
        self.process.take()
    }

    /// Stops the managed Valkey process gracefully with `SIGTERM` if running.
    pub fn stop(&mut self) {
        if let Some(process) = self.take_process() {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
        }
    }

    /// Starts the managed Valkey process using `service_config`, rendering `valkey.conf`,
    /// checking for port conflicts, and verifying TCP readiness.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if Valkey is not installed, the configured port is already
    /// occupied, writing config fails, spawning fails, or Valkey fails its readiness probe.
    pub fn start(
        &mut self,
        config: &DaemonConfig,
        service_config: &AuxiliaryServiceConfig,
    ) -> Result<(), SupervisorError> {
        self.reap_if_exited();

        let port = service_config.valkey_port();

        if self.process.is_some() && self.port == port {
            self.last_error = None;
            return Ok(());
        }

        if self.process.is_some() {
            self.stop();
        }

        let (version, binary_path) = match discover_installed_valkey(&config.runtimes_dir) {
            Some(found) => found,
            None => {
                let err = SupervisorError::MissingRuntime {
                    runtime: "Valkey".to_string(),
                    expected_dir: config.runtimes_dir.join(RuntimeKind::Valkey.as_str()),
                };
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        if let Some(conflict) = check_valkey_ports(port).into_iter().next() {
            let err = SupervisorError::PortConflict(conflict);
            self.last_error = Some(err.to_string());
            return Err(err);
        }

        let conf_path = match write_valkey_conf(config, port) {
            Ok(path) => path,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        let mut process = match spawn_valkey_process(config, &version, &binary_path, &conf_path) {
            Ok(process) => process,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        if let Err(err) = wait_for_valkey_ready(&mut process, &version, port) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            self.last_error = Some(err.to_string());
            return Err(err);
        }

        append_daemon_log(
            &config.phlox_dir,
            &format!(
                "started Valkey {version} (pid {}, 127.0.0.1:{port})",
                process.id()
            ),
        );

        self.process = Some(process);
        self.version = Some(version);
        self.binary_path = Some(binary_path);
        self.port = port;
        self.last_error = None;

        Ok(())
    }
}

/// Ensures isolated Valkey directories exist and writes `~/.phlox/config/valkey.conf`.
fn write_valkey_conf(config: &DaemonConfig, port: u16) -> Result<PathBuf, SupervisorError> {
    let data_dir = valkey_data_dir(&config.phlox_dir);
    let run_dir = config.run_dir();
    let pid_path = valkey_pid_path(&run_dir);
    let conf_path = valkey_conf_path(&config.phlox_dir);

    fs::create_dir_all(&data_dir).map_err(|source| SupervisorError::Io {
        path: data_dir.clone(),
        source,
    })?;
    fs::create_dir_all(&run_dir).map_err(|source| SupervisorError::Io {
        path: run_dir.clone(),
        source,
    })?;
    ensure_parent_dir(&conf_path)?;

    let contents = render_valkey_conf(&ValkeyConfig {
        port,
        data_dir,
        pid_path,
        persistence: true,
    });

    fs::write(&conf_path, contents).map_err(|source| SupervisorError::Io {
        path: conf_path.clone(),
        source,
    })?;

    Ok(conf_path)
}

/// Spawns `valkey-server` with isolated logging, PID file, and tracked PID recovery record.
fn spawn_valkey_process(
    config: &DaemonConfig,
    version: &str,
    binary_path: &Path,
    conf_path: &Path,
) -> Result<ManagedProcess, SupervisorError> {
    let run_dir = config.run_dir();
    let pid_path = valkey_pid_path(&run_dir);
    let log_path = valkey_log_path(&config.phlox_dir);
    let tracked_pid = tracked_pid_path(&run_dir, "valkey");

    remove_file_if_exists(&pid_path);
    remove_file_if_exists(&tracked_pid);

    let (stdout_stdio, stderr_stdio) =
        open_log_stdio(&log_path, LogRotationPolicy::default()).map_err(|source| {
            SupervisorError::Io {
                path: log_path.clone(),
                source,
            }
        })?;

    let mut command = Command::new(binary_path);
    command
        .arg(conf_path)
        .stdin(Stdio::null())
        .stdout(stdout_stdio)
        .stderr(stderr_stdio);

    let child = command.spawn().map_err(|source| SupervisorError::Spawn {
        service: format!("Valkey {version}"),
        binary: binary_path.to_path_buf(),
        source,
    })?;

    let pid = child.id();

    if let Err(err) = fs::write(&pid_path, format!("{pid}\n")) {
        append_daemon_log(
            &config.phlox_dir,
            &format!("failed to write Valkey PID file: {err}"),
        );
    }

    let record = TrackedProcessRecord::new(
        pid,
        "valkey",
        binary_path.to_path_buf(),
        vec![
            binary_path.display().to_string(),
            conf_path.display().to_string(),
        ],
        libc::SIGTERM,
    );

    if let Err(err) = write_tracked_pid_file(&tracked_pid, &record) {
        append_daemon_log(
            &config.phlox_dir,
            &format!("failed to write Valkey tracked PID file: {err}"),
        );
    }

    Ok(ManagedProcess::new(
        format!("Valkey {version}"),
        child,
        vec![pid_path, tracked_pid],
    ))
}

/// Discovers the newest installed Valkey version and `valkey-server` binary under `runtimes_root`.
pub fn discover_installed_valkey(runtimes_root: &Path) -> Option<(String, PathBuf)> {
    let root = runtimes_root.join(RuntimeKind::Valkey.as_str());
    let entries = fs::read_dir(&root).ok()?;

    let mut versions: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_dir() {
                return None;
            }

            let name = entry.file_name().to_str()?.to_string();
            if name.starts_with('.') {
                return None;
            }

            let install_dir =
                runtime_install_dir(runtimes_root, RuntimeKind::Valkey.as_str(), &name);
            let binary = find_valkey_server_binary(&install_dir)?;
            Some((name, binary))
        })
        .collect();

    versions.sort_by(|left, right| {
        parse_version_key(&right.0)
            .cmp(&parse_version_key(&left.0))
            .then_with(|| right.0.cmp(&left.0))
    });

    versions.into_iter().next()
}

/// Locates the `valkey-server` executable inside an extracted runtime directory.
fn find_valkey_server_binary(install_dir: &Path) -> Option<PathBuf> {
    for rel in ["bin/valkey-server", "valkey-server"] {
        let candidate = install_dir.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Waits until Valkey accepts TCP connections on `127.0.0.1:<port>`.
fn wait_for_valkey_ready(
    process: &mut ManagedProcess,
    version: &str,
    port: u16,
) -> Result<(), SupervisorError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + VALKEY_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Some(status) = process.try_wait().map_err(|source| SupervisorError::Io {
            path: PathBuf::from("valkey-server"),
            source,
        })? {
            return Err(SupervisorError::ExitedEarly {
                service: format!("Valkey {version}"),
                status: status.to_string(),
            });
        }

        if TcpStream::connect_timeout(&addr, TCP_PROBE_TIMEOUT).is_ok() {
            return Ok(());
        }

        thread::sleep(READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: format!("Valkey {version}"),
        detail: format!("waiting for 127.0.0.1:{port}"),
    })
}

/// Parses a dotted version string into numeric segments for descending sort order.
fn parse_version_key(version: &str) -> Vec<u32> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|segment| segment.parse::<u32>().unwrap_or(0))
        .collect()
}
