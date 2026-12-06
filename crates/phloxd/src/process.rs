//! Child process supervision primitives (graceful `SIGTERM`, `SIGKILL` fallback, cleanup).

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use phlox_core::{append_log_line, open_log_file_append, phloxd_log_path, LogRotationPolicy};

/// Poll interval used while waiting for a child process to terminate.
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Default grace period after `SIGTERM` before escalating to `SIGKILL`.
pub const DEFAULT_STOP_GRACE_PERIOD: Duration = Duration::from_secs(2);

/// Owns a supervised native child process and any socket/PID files to clean up on stop.
pub struct ManagedProcess {
    label: String,
    child: Child,
    cleanup_paths: Vec<PathBuf>,
    stop_signal: libc::c_int,
}

impl ManagedProcess {
    /// Wraps a freshly spawned `child` process with its display `label` and `cleanup_paths`.
    ///
    /// Defaults to sending `SIGTERM` for graceful shutdown; use [`Self::with_stop_signal`] to
    /// override (for example, `SIGINT` for PostgreSQL fast shutdown).
    pub fn new(label: impl Into<String>, child: Child, cleanup_paths: Vec<PathBuf>) -> Self {
        Self {
            label: label.into(),
            child,
            cleanup_paths,
            stop_signal: libc::SIGTERM,
        }
    }

    /// Configures the POSIX signal sent during graceful shutdown (e.g. `libc::SIGINT` for `postgres`).
    pub fn with_stop_signal(mut self, signal: libc::c_int) -> Self {
        self.stop_signal = signal;
        self
    }

    /// Returns the OS process ID of the supervised child.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Returns the descriptive label of this process (e.g. `"php-fpm 8.4.23"`).
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns `true` if the child process is still running (has not exited yet).
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Checks whether the child has already exited without blocking.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, std::io::Error> {
        self.child.try_wait()
    }

    /// Sends `SIGTERM` to the child process without blocking.
    pub fn send_sigterm(&self) {
        let _ = send_signal_to_pid(self.child.id(), libc::SIGTERM);
    }

    /// Sends the configured graceful shutdown signal (`SIGTERM` by default, or `SIGINT` for `postgres`).
    pub fn send_stop_signal(&self) {
        let _ = send_signal_to_pid(self.child.id(), self.stop_signal);
    }

    /// Sends `SIGUSR2` to the child process to trigger a graceful reload (e.g. `php-fpm`).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the PID cannot be converted or `kill(2)` fails.
    pub fn send_sigusr2(&self) -> Result<(), std::io::Error> {
        send_signal_to_pid(self.child.id(), libc::SIGUSR2)
    }

    /// Gracefully stops the child process (stop signal -> wait -> `SIGKILL`) and removes cleanup paths.
    pub fn stop(mut self, grace_period: Duration) {
        if self.is_alive() {
            self.send_stop_signal();

            if !wait_for_exit(&mut self.child, grace_period) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }

        cleanup_files(&self.cleanup_paths);
    }

    /// Waits for exit until `deadline`, escalating to `SIGKILL` if still running, then cleans up files.
    pub fn finish_stop_by(mut self, deadline: Instant) {
        let remaining = deadline.saturating_duration_since(Instant::now());

        if self.is_alive() && !wait_for_exit(&mut self.child, remaining) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }

        cleanup_files(&self.cleanup_paths);
    }
}

/// Sends each process's configured stop signal in parallel, waits within `grace_period`, and cleans up.
pub fn stop_all_processes(processes: Vec<ManagedProcess>, grace_period: Duration) {
    if processes.is_empty() {
        return;
    }

    for process in &processes {
        process.send_stop_signal();
    }

    let deadline = Instant::now() + grace_period;

    for process in processes {
        process.finish_stop_by(deadline);
    }
}

/// Removes a list of socket or PID files, ignoring files that no longer exist.
pub fn cleanup_files(paths: &[PathBuf]) {
    for path in paths {
        remove_file_if_exists(path);
    }
}

/// Removes a single file if it exists, ignoring `NotFound`.
pub fn remove_file_if_exists(path: &Path) {
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != ErrorKind::NotFound {
            eprintln!("phloxd: failed to remove {}: {err}", path.display());
        }
    }
}

/// Opens `log_path` in append mode (rotating first if it exceeds `policy`) and returns
/// `(stdout, stderr)` [`Stdio`] handles pointing to the same log file.
///
/// # Errors
///
/// Returns an [`std::io::Error`] if creating parent directories, rotating, opening, or cloning
/// the file descriptor fails.
pub fn open_log_stdio(
    log_path: &Path,
    policy: LogRotationPolicy,
) -> Result<(Stdio, Stdio), std::io::Error> {
    let stdout_file = open_log_file_append(log_path, policy).map_err(std::io::Error::other)?;
    let stderr_file = stdout_file.try_clone()?;

    Ok((Stdio::from(stdout_file), Stdio::from(stderr_file)))
}

/// Appends a timestamped diagnostic message to `<phlox_dir>/logs/services/phloxd.log`.
///
/// Failures to write the daemon log are ignored so diagnostic logging never crashes supervision.
pub fn append_daemon_log(phlox_dir: &Path, message: &str) {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{timestamp}] phloxd: {message}");
    let log_path = phloxd_log_path(phlox_dir);

    let _ = append_log_line(&log_path, &line, LogRotationPolicy::default());
}

/// Sends a POSIX `signal` to `pid`.
#[cfg(unix)]
fn send_signal_to_pid(pid: u32, signal: libc::c_int) -> Result<(), std::io::Error> {
    let raw_pid = libc::pid_t::try_from(pid).map_err(|_| {
        std::io::Error::new(
            ErrorKind::InvalidInput,
            format!("process ID {pid} exceeds pid_t range"),
        )
    })?;

    // SAFETY: `libc::kill` with a positive PID and valid POSIX signal number is safe.
    let rc = unsafe { libc::kill(raw_pid, signal) };

    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Polls `child.try_wait()` until the child exits or `timeout` elapses.
fn wait_for_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => thread::sleep(STOP_POLL_INTERVAL),
            Err(_) => return true,
        }
    }

    matches!(child.try_wait(), Ok(Some(_)))
}
