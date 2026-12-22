//! Crash and orphan process recovery for `phloxd` startup.
//!
//! Tracks every spawned child service (`caddy`, `httpd`, `php-fpm`, `mysqld`/`mariadbd`, `postgres`)
//! with a structured JSON PID metadata file (`<run_dir>/<service>.phlox.pid`). On startup, scans
//! `<run_dir>` for leftover `.pid` files and stale Unix sockets from prior unclean exits, verifies
//! live process command lines before terminating genuine orphans, and never signals unrelated
//! processes whose OS PID was reused.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use phlox_core::StartupRecoverySummary;
use serde::{Deserialize, Serialize};

use crate::process::{append_daemon_log, remove_file_if_exists};

/// Schema marker written into every structured Phlox PID metadata file.
pub const PHLOX_PID_MARKER: &str = "phlox-managed-process-v1";

/// File suffix distinguishing Phlox structured PID metadata files from native service PID files.
pub const TRACKED_PID_SUFFIX: &str = ".phlox.pid";

/// Grace period after sending a graceful stop signal before escalating to `SIGKILL` during recovery.
const ORPHAN_STOP_GRACE_PERIOD: Duration = Duration::from_secs(2);

/// Maximum wait after sending `SIGKILL` for the OS to reap a terminated orphan.
const ORPHAN_KILL_WAIT: Duration = Duration::from_millis(500);

/// Poll interval while waiting for an orphaned process to exit.
const ORPHAN_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Structured metadata persisted to `<run_dir>/<service_key>.phlox.pid` for every child process
/// spawned by `phloxd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedProcessRecord {
    /// Schema marker identifying this file as a Phlox-managed PID metadata record.
    pub marker: String,
    /// Operating system process ID of the spawned child.
    pub pid: u32,
    /// Service name (e.g. `"caddy"`, `"httpd"`, `"php-fpm"`, `"mysql"`, `"mariadb"`, `"postgres"`).
    pub service: String,
    /// Absolute path to the executable binary spawned by `phloxd`.
    pub binary_path: PathBuf,
    /// Substrings expected to appear in the OS command line (config, socket, or data-dir paths)
    /// so PID reuse by an unrelated process is never misidentified.
    pub command_markers: Vec<String>,
    /// Preferred POSIX signal number for graceful termination (`SIGTERM` or `SIGINT`).
    pub stop_signal: i32,
    /// Unix epoch timestamp (seconds) when `phloxd` spawned this child process.
    pub started_at_secs: u64,
}

impl TrackedProcessRecord {
    /// Creates a new [`TrackedProcessRecord`] stamped with the current Unix timestamp.
    pub fn new(
        pid: u32,
        service: impl Into<String>,
        binary_path: PathBuf,
        command_markers: Vec<String>,
        stop_signal: i32,
    ) -> Self {
        let started_at_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        Self {
            marker: PHLOX_PID_MARKER.to_string(),
            pid,
            service: service.into(),
            binary_path,
            command_markers,
            stop_signal,
            started_at_secs,
        }
    }
}

/// Parsed representation of either a structured `.phlox.pid` JSON record or a legacy/native
/// plain-integer `.pid` file written by a child service.
enum ParsedPidEntry {
    /// Structured JSON metadata written by `phloxd`.
    Structured(TrackedProcessRecord),
    /// Native plain-integer PID file written directly by a child service (e.g. `httpd.pid`).
    Plain {
        pid: u32,
        service: String,
        expected_tokens: Vec<String>,
        phlox_dir_markers: Vec<String>,
        stop_signal: i32,
    },
}

/// Returns the structured Phlox PID metadata file path (`<run_dir>/<service_key>.phlox.pid`).
pub fn tracked_pid_path(run_dir: &Path, service_key: &str) -> PathBuf {
    run_dir.join(format!("{service_key}{TRACKED_PID_SUFFIX}"))
}

/// Persists `record` as pretty JSON to `path`, creating parent directories if needed.
///
/// # Errors
///
/// Returns an [`std::io::Error`] if directory creation, serialization, or writing fails.
pub fn write_tracked_pid_file(
    path: &Path,
    record: &TrackedProcessRecord,
) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let payload = serde_json::to_string_pretty(record).map_err(std::io::Error::other)?;
    fs::write(path, payload)
}

/// Scans `run_dir` for leftover `.pid` files and stale service sockets from prior unclean exits,
/// terminates verified orphaned Phlox child processes, removes stale files, and logs a structured
/// recovery summary to `<phlox_dir>/logs/services/phloxd.log`.
pub fn recover_orphaned_state(phlox_dir: &Path, run_dir: &Path) -> StartupRecoverySummary {
    let mut summary = StartupRecoverySummary::default();

    if !run_dir.is_dir() {
        log_recovery_summary(phlox_dir, &summary);
        return summary;
    }

    let pid_files = collect_pid_files(run_dir);

    for pid_path in pid_files {
        summary.scanned_pid_files += 1;
        recover_single_pid_file(phlox_dir, &pid_path, &mut summary);
    }

    summary.removed_stale_sockets += cleanup_stale_service_sockets(run_dir);
    log_recovery_summary(phlox_dir, &summary);

    summary
}

/// Evaluates whether a live process `cmdline` matches a structured [`TrackedProcessRecord`].
///
/// Requires both a binary path/name match and (when configured) at least one Phlox-specific
/// command marker match so unrelated processes reusing the same PID are never terminated.
pub fn cmdline_matches_tracked_record(cmdline: &str, record: &TrackedProcessRecord) -> bool {
    let trimmed = cmdline.trim();

    if trimmed.is_empty() {
        return false;
    }

    let binary_matched = path_variants(&record.binary_path)
        .iter()
        .any(|variant| trimmed.contains(variant))
        || record
            .binary_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !name.is_empty() && cmdline_contains_token(trimmed, name));

    if !binary_matched {
        return false;
    }

    if record.command_markers.is_empty() {
        return true;
    }

    record.command_markers.iter().any(|marker| {
        if marker.is_empty() {
            return false;
        }

        if trimmed.contains(marker) {
            return true;
        }

        path_variants(Path::new(marker))
            .iter()
            .any(|variant| trimmed.contains(variant))
    })
}

/// Collects all `*.pid` file paths in `run_dir`, ordering structured `*.phlox.pid` files before
/// plain native `.pid` files so structured metadata is always processed first.
fn collect_pid_files(run_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(run_dir) else {
        return Vec::new();
    };

    let mut structured = Vec::new();
    let mut native = Vec::new();

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        if !name.ends_with(".pid") || !path.is_file() {
            continue;
        }

        if name.ends_with(TRACKED_PID_SUFFIX) {
            structured.push(path);
        } else {
            native.push(path);
        }
    }

    structured.sort();
    native.sort();
    structured.extend(native);
    structured
}

/// Inspects a single `.pid` file, terminating the referenced process only if it is alive and its
/// command line matches Phlox metadata, then removes the `.pid` file.
fn recover_single_pid_file(
    phlox_dir: &Path,
    pid_path: &Path,
    summary: &mut StartupRecoverySummary,
) {
    let file_name = pid_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown.pid");

    let Ok(contents) = fs::read_to_string(pid_path) else {
        if remove_pid_file(pid_path) {
            summary.removed_stale_pid_files += 1;
        }
        return;
    };

    let Some(entry) = parse_pid_file(pid_path, &contents, phlox_dir) else {
        if remove_pid_file(pid_path) {
            summary.removed_stale_pid_files += 1;
        }
        return;
    };

    let (pid, service, stop_signal) = match &entry {
        ParsedPidEntry::Structured(record) => {
            (record.pid, record.service.as_str(), record.stop_signal)
        }
        ParsedPidEntry::Plain {
            pid,
            service,
            stop_signal,
            ..
        } => (*pid, service.as_str(), *stop_signal),
    };

    if pid <= 1 || pid == std::process::id() || !is_pid_alive_and_not_zombie(pid) {
        if remove_pid_file(pid_path) {
            summary.removed_stale_pid_files += 1;
        }
        return;
    }

    let Some(cmdline) = process_cmdline(pid) else {
        // Process exited between liveness check and cmdline inspection, or is inaccessible.
        if !is_pid_alive_and_not_zombie(pid) {
            if remove_pid_file(pid_path) {
                summary.removed_stale_pid_files += 1;
            }
        } else {
            summary.skipped_unrelated_pids += 1;
            append_daemon_log(
                phlox_dir,
                &format!(
                    "startup recovery: skipped pid {pid} from {file_name} (unable to inspect command line)"
                ),
            );
            if remove_pid_file(pid_path) {
                summary.removed_stale_pid_files += 1;
            }
        }
        return;
    };

    let is_phlox_process = match &entry {
        ParsedPidEntry::Structured(record) => cmdline_matches_tracked_record(&cmdline, record),
        ParsedPidEntry::Plain {
            expected_tokens,
            phlox_dir_markers,
            ..
        } => cmdline_matches_plain_entry(&cmdline, expected_tokens, phlox_dir_markers),
    };

    if is_phlox_process {
        if terminate_orphan_pid(pid, stop_signal, ORPHAN_STOP_GRACE_PERIOD) {
            summary.terminated_orphans += 1;
            append_daemon_log(
                phlox_dir,
                &format!("startup recovery: terminated orphaned {service} process (pid {pid})"),
            );
        }
    } else {
        summary.skipped_unrelated_pids += 1;
        append_daemon_log(
            phlox_dir,
            &format!(
                "startup recovery: skipped unrelated live pid {pid} from {file_name} (command line did not match Phlox service)"
            ),
        );
    }

    if remove_pid_file(pid_path) {
        summary.removed_stale_pid_files += 1;
    }
}

/// Parses either a structured JSON [`TrackedProcessRecord`] or a native plain-integer `.pid` file.
fn parse_pid_file(pid_path: &Path, contents: &str, phlox_dir: &Path) -> Option<ParsedPidEntry> {
    let trimmed = contents.trim();

    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('{') {
        let record: TrackedProcessRecord = serde_json::from_str(trimmed).ok()?;

        if record.marker != PHLOX_PID_MARKER || record.pid <= 1 {
            return None;
        }

        return Some(ParsedPidEntry::Structured(record));
    }

    let first_line = trimmed.lines().next()?.trim();
    let pid = first_line.parse::<u32>().ok()?;

    if pid <= 1 {
        return None;
    }

    let file_name = pid_path.file_name()?.to_str()?;
    let (service, expected_tokens, stop_signal) = infer_service_from_pid_filename(file_name)?;
    let phlox_dir_markers = path_variants(phlox_dir);

    Some(ParsedPidEntry::Plain {
        pid,
        service: service.to_string(),
        expected_tokens,
        phlox_dir_markers,
        stop_signal,
    })
}

/// Infers expected service binary tokens and stop signal from a native service `.pid` filename.
fn infer_service_from_pid_filename(file_name: &str) -> Option<(&'static str, Vec<String>, i32)> {
    if file_name == "httpd.pid" {
        return Some(("httpd", vec!["httpd".to_string()], libc::SIGTERM));
    }

    if file_name == "caddy.pid" {
        return Some(("caddy", vec!["caddy".to_string()], libc::SIGTERM));
    }

    if file_name.starts_with("php-fpm-") {
        return Some(("php-fpm", vec!["php-fpm".to_string()], libc::SIGTERM));
    }

    if file_name.starts_with("mysql-") {
        return Some(("mysql", vec!["mysqld".to_string()], libc::SIGTERM));
    }

    if file_name.starts_with("mariadb-") {
        return Some((
            "mariadb",
            vec!["mariadbd".to_string(), "mysqld".to_string()],
            libc::SIGTERM,
        ));
    }

    if file_name.starts_with("postgres-") {
        return Some(("postgres", vec!["postgres".to_string()], libc::SIGINT));
    }

    None
}

/// Verifies a live process command line against a plain-integer native `.pid` entry.
///
/// Requires both a matching service binary token AND a `phlox_dir` path marker so host-installed
/// services (e.g. system Apache or system MySQL) are never terminated.
fn cmdline_matches_plain_entry(
    cmdline: &str,
    expected_tokens: &[String],
    phlox_dir_markers: &[String],
) -> bool {
    let token_matched = expected_tokens
        .iter()
        .any(|token| cmdline_contains_token(cmdline, token));

    if !token_matched {
        return false;
    }

    phlox_dir_markers
        .iter()
        .any(|marker| !marker.is_empty() && cmdline.contains(marker))
}

/// Removes stale service Unix sockets (`php-fpm-*.sock`, `mysql-*.sock`, `mariadb-*.sock`) and
/// leftover PostgreSQL socket/lock files (`postgres-*/.s.PGSQL.*`) inside `run_dir`.
fn cleanup_stale_service_sockets(run_dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(run_dir) else {
        return 0;
    };

    let mut removed = 0;

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        if is_managed_service_socket_name(name) && !path.is_dir() {
            if remove_file_counted(&path) {
                removed += 1;
            }
            continue;
        }

        if name.starts_with("postgres-") && path.is_dir() {
            removed += cleanup_postgres_socket_dir(&path);
        }
    }

    removed
}

/// Returns `true` if `file_name` matches a Phlox-managed service Unix socket filename.
fn is_managed_service_socket_name(file_name: &str) -> bool {
    file_name.ends_with(".sock")
        && (file_name.starts_with("php-fpm-")
            || file_name.starts_with("mysql-")
            || file_name.starts_with("mariadb-"))
}

/// Removes leftover `.s.PGSQL.*` socket and lock files inside a `postgres-<version>` socket dir.
fn cleanup_postgres_socket_dir(socket_dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(socket_dir) else {
        return 0;
    };

    let mut removed = 0;

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };

        if name.starts_with(".s.PGSQL.") && remove_file_counted(&path) {
            removed += 1;
        }
    }

    removed
}

/// Removes a `.pid` file, returning `true` when the file was removed.
fn remove_pid_file(path: &Path) -> bool {
    remove_file_counted(path)
}

/// Removes a single file and returns `true` if it existed and was deleted.
fn remove_file_counted(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(_) => {
            remove_file_if_exists(path);
            false
        }
    }
}

/// Appends the structured startup recovery summary line to `phloxd.log`.
fn log_recovery_summary(phlox_dir: &Path, summary: &StartupRecoverySummary) {
    append_daemon_log(
        phlox_dir,
        &format!(
            "startup recovery complete (scanned_pid_files={}, terminated_orphans={}, removed_stale_pid_files={}, skipped_unrelated_pids={}, removed_stale_sockets={})",
            summary.scanned_pid_files,
            summary.terminated_orphans,
            summary.removed_stale_pid_files,
            summary.skipped_unrelated_pids,
            summary.removed_stale_sockets,
        ),
    );
}

/// Returns raw and canonicalized string representations of `path` to handle OS symlinks
/// (such as `/tmp` -> `/private/tmp` on macOS).
fn path_variants(path: &Path) -> Vec<String> {
    let mut variants = Vec::with_capacity(2);
    let raw = path.to_string_lossy().into_owned();

    if !raw.is_empty() {
        variants.push(raw.clone());
    }

    if let Ok(canonical) = fs::canonicalize(path) {
        let canon = canonical.to_string_lossy().into_owned();

        if !canon.is_empty() && canon != raw {
            variants.push(canon);
        }
    }

    variants
}

/// Checks whether `cmdline` contains `token` as a standalone argument or executable basename.
fn cmdline_contains_token(cmdline: &str, token: &str) -> bool {
    cmdline.split_whitespace().any(|arg| {
        arg == token
            || arg.ends_with(&format!("/{token}"))
            || Path::new(arg)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == token)
    })
}

/// Returns `true` if `pid` exists in the OS process table and is not a zombie.
#[cfg(unix)]
fn is_pid_alive_and_not_zombie(pid: u32) -> bool {
    if !is_pid_present(pid) {
        return false;
    }

    !is_pid_zombie(pid)
}

/// Returns `true` if `kill(pid, 0)` reports the process exists.
#[cfg(unix)]
fn is_pid_present(pid: u32) -> bool {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };

    // SAFETY: `kill(pid, 0)` probes process existence without delivering a signal.
    let rc = unsafe { libc::kill(raw_pid, 0) };

    if rc == 0 {
        return true;
    }

    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Returns `true` when `pid` is already in zombie (`Z`) state awaiting parent `wait()`.
#[cfg(target_os = "linux")]
fn is_pid_zombie(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };

    // Format: `<pid> (<comm>) <state> ...`; find the final ')' to safely handle spaces in comm.
    let Some(close_idx) = stat.rfind(')') else {
        return false;
    };

    stat[close_idx + 1..].trim_start().starts_with('Z')
}

/// Returns `true` when `pid` is already in zombie (`Z`) state awaiting parent `wait()`.
#[cfg(all(unix, not(target_os = "linux")))]
fn is_pid_zombie(pid: u32) -> bool {
    let Ok(output) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output()
    else {
        return false;
    };

    if !output.status.success() {
        return false;
    }

    String::from_utf8_lossy(&output.stdout)
        .trim()
        .starts_with('Z')
}

/// Reads the OS command line for `pid` via `/proc/<pid>/cmdline` on Linux.
#[cfg(target_os = "linux")]
pub fn process_cmdline(pid: u32) -> Option<String> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;

    if raw.is_empty() {
        return None;
    }

    let parts: Vec<String> = raw
        .split(|&byte| byte == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();

    if parts.is_empty() {
        return None;
    }

    Some(parts.join(" "))
}

/// Reads the OS command line for `pid` via `ps -p <pid> -o command=` on macOS and non-Linux Unix.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn process_cmdline(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let trimmed = String::from_utf8_lossy(&output.stdout).trim().to_string();

    if trimmed.is_empty() {
        return None;
    }

    Some(trimmed)
}

/// Terminates an orphaned process cleanly using `stop_signal` with `SIGKILL` fallback.
///
/// Returns `true` if a live process was signaled and terminated.
#[cfg(unix)]
fn terminate_orphan_pid(pid: u32, stop_signal: i32, grace_period: Duration) -> bool {
    if pid <= 1 || pid == std::process::id() {
        return false;
    }

    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };

    let signal = if stop_signal > 0 {
        stop_signal
    } else {
        libc::SIGTERM
    };

    // SAFETY: `raw_pid` is strictly > 1 and not self; `signal` is a valid POSIX signal.
    let rc = unsafe { libc::kill(raw_pid, signal) };

    if rc != 0 {
        let err = std::io::Error::last_os_error();

        if err.raw_os_error() == Some(libc::ESRCH) {
            return false;
        }
    }

    if wait_for_pid_exit(pid, grace_period) {
        return true;
    }

    // Escalate to SIGKILL if the orphaned process ignored graceful shutdown.
    // SAFETY: `raw_pid` is strictly > 1 and not self.
    unsafe {
        libc::kill(raw_pid, libc::SIGKILL);
    }

    let _ = wait_for_pid_exit(pid, ORPHAN_KILL_WAIT);

    true
}

/// Polls until `pid` is no longer alive (or becomes a zombie) or `timeout` elapses.
#[cfg(unix)]
fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        if !is_pid_alive_and_not_zombie(pid) {
            return true;
        }

        thread::sleep(ORPHAN_POLL_INTERVAL);
    }

    !is_pid_alive_and_not_zombie(pid)
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::phloxd_log_path;

    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique isolated temp directory for recovery unit tests.
    fn temp_workspace(label: &str) -> (PathBuf, PathBuf) {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let phlox_dir = std::env::temp_dir().join(format!(
            "phlox-recovery-{label}-{}-{id}",
            std::process::id()
        ));
        let run_dir = phlox_dir.join("run");
        fs::create_dir_all(&run_dir).expect("create run dir");
        (phlox_dir, run_dir)
    }

    #[test]
    fn matches_tracked_record_cmdline_and_rejects_unrelated_commands() {
        let record = TrackedProcessRecord::new(
            4242,
            "caddy",
            PathBuf::from("/Users/test/.phlox/runtimes/caddy/2.11.9/caddy"),
            vec!["/Users/test/.phlox/config/caddy-bootstrap.json".to_string()],
            libc::SIGTERM,
        );

        assert!(cmdline_matches_tracked_record(
            "/Users/test/.phlox/runtimes/caddy/2.11.9/caddy run --config /Users/test/.phlox/config/caddy-bootstrap.json",
            &record
        ));
        assert!(cmdline_matches_tracked_record(
            "node /Users/test/.phlox/runtimes/caddy/2.11.9/caddy run --config /Users/test/.phlox/config/caddy-bootstrap.json",
            &record
        ));

        // Wrong command (PID reused by unrelated process).
        assert!(!cmdline_matches_tracked_record("sleep 60", &record));
        // Same binary name but unrelated config path (e.g. host Caddy instance).
        assert!(!cmdline_matches_tracked_record(
            "/usr/local/bin/caddy run --config /etc/caddy/Caddyfile",
            &record
        ));
    }

    #[test]
    fn recovery_skips_unrelated_live_process_and_cleans_stale_pid_and_sockets() {
        let (phlox_dir, run_dir) = temp_workspace("unrelated");

        // Spawn an unrelated live process (sleep).
        let mut unrelated = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn unrelated sleep");
        let unrelated_pid = unrelated.id();

        // Write a stale structured PID file pointing to the unrelated PID with non-matching metadata.
        let structured_path = tracked_pid_path(&run_dir, "caddy");
        let fake_record = TrackedProcessRecord::new(
            unrelated_pid,
            "caddy",
            phlox_dir.join("runtimes/caddy/2.11.9/caddy"),
            vec![phlox_dir
                .join("config/caddy-bootstrap.json")
                .display()
                .to_string()],
            libc::SIGTERM,
        );
        write_tracked_pid_file(&structured_path, &fake_record).expect("write fake pid file");

        // Write a stale plain-integer PID file pointing to the same unrelated PID.
        let plain_path = run_dir.join("httpd.pid");
        fs::write(&plain_path, format!("{unrelated_pid}\n")).expect("write plain pid");

        // Write a dead PID file and stale sockets.
        let dead_path = tracked_pid_path(&run_dir, "php-fpm-8.4.23");
        let dead_record = TrackedProcessRecord::new(
            999_999,
            "php-fpm",
            phlox_dir.join("runtimes/php/8.4.23/php-fpm"),
            vec![phlox_dir
                .join("config/php-fpm-8.4.23.conf")
                .display()
                .to_string()],
            libc::SIGTERM,
        );
        write_tracked_pid_file(&dead_path, &dead_record).expect("write dead pid file");

        let fpm_sock = run_dir.join("php-fpm-8.4.23.sock");
        let mysql_sock = run_dir.join("mysql-8.4.13.1.sock");
        let pg_dir = run_dir.join("postgres-18.7.0");
        fs::create_dir_all(&pg_dir).expect("create pg socket dir");
        let pg_sock = pg_dir.join(".s.PGSQL.55432");
        let pg_lock = pg_dir.join(".s.PGSQL.55432.lock");
        fs::write(&fpm_sock, "").expect("write fpm sock");
        fs::write(&mysql_sock, "").expect("write mysql sock");
        fs::write(&pg_sock, "").expect("write pg sock");
        fs::write(&pg_lock, "").expect("write pg lock");

        let summary = recover_orphaned_state(&phlox_dir, &run_dir);

        // Unrelated process MUST still be alive!
        assert!(
            matches!(unrelated.try_wait(), Ok(None)),
            "recovery must NEVER kill an unrelated live process"
        );

        assert_eq!(summary.scanned_pid_files, 3);
        assert_eq!(summary.terminated_orphans, 0);
        assert_eq!(summary.skipped_unrelated_pids, 2);
        assert_eq!(summary.removed_stale_pid_files, 3);
        assert_eq!(summary.removed_stale_sockets, 4);

        assert!(!structured_path.exists());
        assert!(!plain_path.exists());
        assert!(!dead_path.exists());
        assert!(!fpm_sock.exists());
        assert!(!mysql_sock.exists());
        assert!(!pg_sock.exists());
        assert!(!pg_lock.exists());

        let daemon_log = fs::read_to_string(phloxd_log_path(&phlox_dir)).expect("read phloxd.log");
        assert!(daemon_log.contains("startup recovery complete"));
        assert!(daemon_log.contains("skipped_unrelated_pids=2"));

        let _ = unrelated.kill();
        let _ = unrelated.wait();
        let _ = fs::remove_dir_all(&phlox_dir);
    }

    #[test]
    fn nginx_tracked_record_matches_only_phlox_owned_paths() {
        let record = TrackedProcessRecord::new(
            4242,
            "nginx",
            PathBuf::from("/Users/test/.phlox/runtimes/nginx/1.28.0/bin/nginx"),
            vec![
                "/Users/test/.phlox/run/nginx".to_string(),
                "/Users/test/.phlox/config/nginx.conf".to_string(),
            ],
            libc::SIGQUIT,
        );

        assert!(cmdline_matches_tracked_record(
            "/Users/test/.phlox/runtimes/nginx/1.28.0/bin/nginx -p /Users/test/.phlox/run/nginx -c /Users/test/.phlox/config/nginx.conf -g daemon off;",
            &record
        ));
        assert!(!cmdline_matches_tracked_record(
            "/usr/sbin/nginx -c /etc/nginx/nginx.conf",
            &record
        ));
        assert!(!cmdline_matches_tracked_record(
            "/opt/homebrew/bin/nginx -p /opt/homebrew/var/nginx -c /opt/homebrew/etc/nginx/nginx.conf",
            &record
        ));
    }
}
