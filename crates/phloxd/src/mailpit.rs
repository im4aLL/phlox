//! Supervision for the global standalone Mailpit SMTP catcher and Web UI.

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    check_mailpit_ports, mailpit_log_path, runtime_install_dir, shell_quote,
    AuxiliaryServiceConfig, LogRotationPolicy, RuntimeKind,
};

use crate::config::DaemonConfig;
use crate::process::{
    append_daemon_log, open_log_stdio, remove_file_if_exists, ManagedProcess,
    DEFAULT_STOP_GRACE_PERIOD,
};
use crate::recovery::{tracked_pid_path, write_tracked_pid_file, TrackedProcessRecord};
use crate::supervisor::SupervisorError;

/// Maximum time to wait for Mailpit to accept TCP connections on SMTP and HTTP UI ports.
const MAILPIT_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for Mailpit TCP readiness.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// TCP connect timeout used during Mailpit readiness probing.
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Supervises the single managed Mailpit process independently of active projects.
pub struct MailpitSupervisor {
    process: Option<ManagedProcess>,
    version: Option<String>,
    binary_path: Option<PathBuf>,
    smtp_port: u16,
    http_port: u16,
    expose_https: bool,
    last_error: Option<String>,
}

impl Default for MailpitSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl MailpitSupervisor {
    /// Creates an idle [`MailpitSupervisor`] with no running process.
    pub fn new() -> Self {
        Self {
            process: None,
            version: None,
            binary_path: None,
            smtp_port: 1025,
            http_port: 8025,
            expose_https: false,
            last_error: None,
        }
    }

    /// Reaps the Mailpit child process if it exited unexpectedly.
    pub fn reap_if_exited(&mut self) {
        let exited = match self.process.as_mut() {
            Some(proc_handle) => !proc_handle.is_alive(),
            None => false,
        };

        if exited {
            if let Some(proc_handle) = self.process.take() {
                let _ = proc_handle;
            }
            self.version = None;
            self.binary_path = None;
        }
    }

    /// Returns `true` if the managed Mailpit process is currently alive.
    pub fn is_running(&mut self) -> bool {
        self.reap_if_exited();
        self.process.is_some()
    }

    /// Returns the OS PID of the running Mailpit process, if active.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(ManagedProcess::id)
    }

    /// Returns the running Mailpit runtime version string, if active.
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Returns the active SMTP port bound by the running Mailpit process.
    pub fn smtp_port(&self) -> u16 {
        self.smtp_port
    }

    /// Returns the active HTTP Web UI port bound by the running Mailpit process.
    pub fn http_port(&self) -> u16 {
        self.http_port
    }

    /// Returns `true` if HTTPS exposure via Caddy (`mailpit.test`) is currently active.
    pub fn is_https_exposed(&self) -> bool {
        self.process.is_some() && self.expose_https
    }

    /// Returns the last runtime or port conflict error, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Returns the `sendmail_path` command string for PHP `mail()` when Mailpit is running.
    pub fn sendmail_command(&self) -> Option<String> {
        self.process.as_ref()?;

        let bin = self.binary_path.as_ref()?;
        let quoted_bin = shell_quote(&bin.display().to_string());
        Some(format!(
            "{quoted_bin} sendmail --smtp-addr 127.0.0.1:{}",
            self.smtp_port
        ))
    }

    /// Takes ownership of the running Mailpit [`ManagedProcess`] for parallel daemon shutdown.
    pub fn take_process(&mut self) -> Option<ManagedProcess> {
        self.version = None;
        self.binary_path = None;
        self.expose_https = false;
        self.process.take()
    }

    /// Stops the managed Mailpit process gracefully if running.
    pub fn stop(&mut self) {
        if let Some(process) = self.take_process() {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
        }
    }

    /// Starts the managed Mailpit process using `service_config`, checking for port conflicts
    /// and verifying TCP readiness on both SMTP and HTTP UI ports.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if Mailpit is not installed, a configured port is already
    /// occupied, spawning fails, or Mailpit fails its readiness probe.
    pub fn start(
        &mut self,
        config: &DaemonConfig,
        service_config: &AuxiliaryServiceConfig,
    ) -> Result<(), SupervisorError> {
        self.reap_if_exited();

        let smtp_port = service_config.smtp_port();
        let http_port = service_config.http_port();

        if self.process.is_some() && self.smtp_port == smtp_port && self.http_port == http_port {
            self.expose_https = service_config.expose_https;
            self.last_error = None;
            return Ok(());
        }

        if self.process.is_some() {
            self.stop();
        }

        let (version, binary_path) = match discover_installed_mailpit(&config.runtimes_dir) {
            Some(found) => found,
            None => {
                let err = SupervisorError::MissingRuntime {
                    runtime: "Mailpit".to_string(),
                    expected_dir: config.runtimes_dir.join(RuntimeKind::Mailpit.as_str()),
                };
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        if let Some(conflict) = check_mailpit_ports(smtp_port, http_port).into_iter().next() {
            let err = SupervisorError::PortConflict(conflict);
            self.last_error = Some(err.to_string());
            return Err(err);
        }

        let mut process = match spawn_mailpit_process(
            config,
            &version,
            &binary_path,
            smtp_port,
            http_port,
        ) {
            Ok(process) => process,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        if let Err(err) = wait_for_mailpit_ready(&mut process, &version, smtp_port, http_port) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            self.last_error = Some(err.to_string());
            return Err(err);
        }

        append_daemon_log(
            &config.phlox_dir,
            &format!(
                "started Mailpit {version} (pid {}, smtp 127.0.0.1:{smtp_port}, ui 127.0.0.1:{http_port})",
                process.id()
            ),
        );

        self.process = Some(process);
        self.version = Some(version);
        self.binary_path = Some(binary_path);
        self.smtp_port = smtp_port;
        self.http_port = http_port;
        self.expose_https = service_config.expose_https;
        self.last_error = None;

        Ok(())
    }
}

/// Spawns the Mailpit process with isolated logging and a Phlox-scoped tracked PID record.
fn spawn_mailpit_process(
    config: &DaemonConfig,
    version: &str,
    binary_path: &Path,
    smtp_port: u16,
    http_port: u16,
) -> Result<ManagedProcess, SupervisorError> {
    let run_dir = config.run_dir();
    let log_path = mailpit_log_path(&config.phlox_dir);
    let tracked_pid = tracked_pid_path(&run_dir, "mailpit");
    let smtp_addr = format!("127.0.0.1:{smtp_port}");
    let http_addr = format!("127.0.0.1:{http_port}");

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
        .arg("--smtp")
        .arg(&smtp_addr)
        .arg("--listen")
        .arg(&http_addr)
        .stdin(Stdio::null())
        .stdout(stdout_stdio)
        .stderr(stderr_stdio);

    let child = command.spawn().map_err(|source| SupervisorError::Spawn {
        service: format!("Mailpit {version}"),
        binary: binary_path.to_path_buf(),
        source,
    })?;

    let record = TrackedProcessRecord::new(
        child.id(),
        "mailpit",
        binary_path.to_path_buf(),
        vec![binary_path.display().to_string(), smtp_addr, http_addr],
        libc::SIGTERM,
    );

    if let Err(err) = write_tracked_pid_file(&tracked_pid, &record) {
        append_daemon_log(
            &config.phlox_dir,
            &format!("failed to write Mailpit tracked PID file: {err}"),
        );
    }

    Ok(ManagedProcess::new(
        format!("Mailpit {version}"),
        child,
        vec![tracked_pid],
    ))
}

/// Discovers the newest installed Mailpit version and binary path under `runtimes_root`.
pub fn discover_installed_mailpit(runtimes_root: &Path) -> Option<(String, PathBuf)> {
    let root = runtimes_root.join(RuntimeKind::Mailpit.as_str());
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

            let install_dir = runtime_install_dir(runtimes_root, RuntimeKind::Mailpit.as_str(), &name);
            let binary = find_mailpit_binary(&install_dir)?;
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

/// Locates the `mailpit` executable inside an extracted runtime directory.
fn find_mailpit_binary(install_dir: &Path) -> Option<PathBuf> {
    for rel in ["mailpit", "bin/mailpit"] {
        let candidate = install_dir.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Waits until Mailpit accepts TCP connections on both its SMTP and HTTP UI ports.
fn wait_for_mailpit_ready(
    process: &mut ManagedProcess,
    version: &str,
    smtp_port: u16,
    http_port: u16,
) -> Result<(), SupervisorError> {
    let smtp_addr = SocketAddr::from(([127, 0, 0, 1], smtp_port));
    let http_addr = SocketAddr::from(([127, 0, 0, 1], http_port));
    let deadline = Instant::now() + MAILPIT_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Some(status) = process.try_wait().map_err(|source| SupervisorError::Io {
            path: PathBuf::from("mailpit"),
            source,
        })? {
            return Err(SupervisorError::ExitedEarly {
                service: format!("Mailpit {version}"),
                status: status.to_string(),
            });
        }

        let smtp_ready = TcpStream::connect_timeout(&smtp_addr, TCP_PROBE_TIMEOUT).is_ok();
        let http_ready = TcpStream::connect_timeout(&http_addr, TCP_PROBE_TIMEOUT).is_ok();

        if smtp_ready && http_ready {
            return Ok(());
        }

        thread::sleep(READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: format!("Mailpit {version}"),
        detail: format!("waiting for 127.0.0.1:{smtp_port} (SMTP) and 127.0.0.1:{http_port} (UI)"),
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
