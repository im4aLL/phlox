//! Per-project PHP error log and service diagnostic log discovery, bounded tail reading,
//! size-capped rotation, and log clearing helpers.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::error::CoreError;
use crate::paths::{
    ensure_parent_dir, project_error_log_path, project_logs_dir, service_log_path, service_logs_dir,
};
use crate::project::Project;

/// Default maximum size in bytes (5 MiB) for an active log file before rotation triggers.
pub const DEFAULT_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Default maximum number of rotated backup files retained (`.log.1`, `.log.2`).
pub const DEFAULT_LOG_MAX_BACKUPS: usize = 2;

/// Default maximum number of trailing bytes read when displaying a log tail in the UI (64 KiB).
pub const DEFAULT_LOG_TAIL_MAX_BYTES: usize = 64 * 1024;

/// Default maximum number of trailing lines returned when displaying a log tail in the UI.
pub const DEFAULT_LOG_TAIL_MAX_LINES: usize = 1000;

/// Baseline service log identifiers always shown in the UI selector even before output exists.
const BASELINE_SERVICE_LOGS: &[&str] = &["phloxd", "caddy", "httpd", "nginx", "mailpit", "valkey", "memcached"];

/// Errors returned by log rotation, tail reading, or log clearing operations.
#[derive(Debug, Error)]
pub enum LogError {
    /// Creating parent directories or resolving paths failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Filesystem I/O failed on a log file or directory.
    #[error("log I/O error on {path}: {source}")]
    Io {
        /// Path associated with the failed I/O operation.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

/// Policy controlling size-capped log rotation so disk usage remains strictly bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRotationPolicy {
    /// Maximum size in bytes of the active log file before rotation is triggered.
    pub max_bytes: u64,
    /// Maximum number of rotated backup files retained (e.g. `2` keeps `.1` and `.2`).
    pub max_backups: usize,
}

impl LogRotationPolicy {
    /// Creates a [`LogRotationPolicy`] with explicit `max_bytes` and `max_backups` caps.
    pub const fn new(max_bytes: u64, max_backups: usize) -> Self {
        Self {
            max_bytes,
            max_backups,
        }
    }
}

impl Default for LogRotationPolicy {
    /// Returns the default 5 MiB / 2-backup rotation policy.
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_LOG_MAX_BYTES,
            max_backups: DEFAULT_LOG_MAX_BACKUPS,
        }
    }
}

/// Classification distinguishing per-project PHP error logs from managed service logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogCategory {
    /// Per-project PHP error log (`~/.phlox/logs/projects/<slug>.log`).
    Project,
    /// Managed service or daemon diagnostic log (`~/.phlox/logs/services/<service>.log`).
    Service,
}

/// Metadata describing an inspectable project or service log file for the UI selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSource {
    /// Category of this log source (project PHP error log vs service diagnostic log).
    pub category: LogCategory,
    /// Stable identifier (project slug or service log stem such as `"caddy"` or `"php-fpm-8.4.23"`).
    pub id: String,
    /// Human-readable label shown in the UI selector.
    pub label: String,
    /// Absolute filesystem path to the active `.log` file.
    pub path: PathBuf,
    /// Whether the active `.log` file currently exists on disk.
    pub exists: bool,
    /// Size in bytes of the active `.log` file (`0` when missing).
    pub size_bytes: u64,
    /// Total size in bytes across the active log file and all rotated backups.
    pub total_bytes: u64,
}

/// Bounded tail snapshot returned by [`read_log_tail`] for fast UI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTail {
    /// UTF-8 (lossy) decoded text from the tail of the log file.
    pub content: String,
    /// Total size in bytes of the active log file on disk.
    pub file_size_bytes: u64,
    /// Whether older content at the beginning of the file was omitted due to byte or line caps.
    pub truncated: bool,
    /// Number of lines contained in `content`.
    pub line_count: usize,
}

/// Result returned by [`rotate_log_if_needed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationOutcome {
    /// Whether rotation was performed.
    pub rotated: bool,
    /// Size in bytes of the active log file before rotation.
    pub previous_size_bytes: u64,
    /// Existing rotated backup paths after rotation completed.
    pub backup_paths: Vec<PathBuf>,
}

/// Returns the rotated backup path `<log_path>.<index>` (for example, `app.log.1`).
pub fn rotated_backup_path(log_path: &Path, index: usize) -> PathBuf {
    let mut os = log_path.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

/// Rotates `log_path` in place using copy-truncate when its size exceeds `policy.max_bytes`.
///
/// Using copy-truncate preserves the inode of `log_path` so already-running processes holding
/// `O_APPEND` file descriptors continue appending cleanly at offset 0 of the active log file.
/// When `log_path` exceeds `policy.max_bytes`, at most the newest `policy.max_bytes` bytes are
/// copied into `.1` so total backup disk usage stays strictly bounded by
/// `policy.max_backups * policy.max_bytes`.
///
/// # Errors
///
/// Returns [`LogError`] if reading, copying, renaming, or truncating the log files fails.
pub fn rotate_log_if_needed(
    log_path: &Path,
    policy: LogRotationPolicy,
) -> Result<RotationOutcome, LogError> {
    let metadata = match fs::metadata(log_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(RotationOutcome {
                rotated: false,
                previous_size_bytes: 0,
                backup_paths: Vec::new(),
            });
        }
        Err(source) => {
            return Err(LogError::Io {
                path: log_path.to_path_buf(),
                source,
            });
        }
    };

    let size = metadata.len();

    if policy.max_bytes == 0 || size <= policy.max_bytes {
        return Ok(RotationOutcome {
            rotated: false,
            previous_size_bytes: size,
            backup_paths: existing_backup_paths(log_path),
        });
    }

    if policy.max_backups == 0 {
        truncate_file_in_place(log_path)?;
        remove_backups_above(log_path, 0)?;

        return Ok(RotationOutcome {
            rotated: true,
            previous_size_bytes: size,
            backup_paths: Vec::new(),
        });
    }

    // Remove the oldest allowed backup and any backups exceeding `max_backups`.
    remove_backups_above(log_path, policy.max_backups.saturating_sub(1))?;

    // Shift `.{idx}` -> `.{idx + 1}` from highest down to 1.
    for idx in (1..policy.max_backups).rev() {
        let src = rotated_backup_path(log_path, idx);
        let dst = rotated_backup_path(log_path, idx + 1);

        if src.exists() {
            fs::rename(&src, &dst).map_err(|source| LogError::Io { path: dst, source })?;
        }
    }

    let first_backup = rotated_backup_path(log_path, 1);
    copy_newest_bytes(log_path, &first_backup, policy.max_bytes)?;
    truncate_file_in_place(log_path)?;

    Ok(RotationOutcome {
        rotated: true,
        previous_size_bytes: size,
        backup_paths: existing_backup_paths(log_path),
    })
}

/// Rotates all active `.log` files directly inside `dir` that exceed `policy.max_bytes`.
///
/// Missing directories are treated as empty and return `Ok(0)`.
///
/// # Errors
///
/// Returns [`LogError`] if reading `dir` or rotating a log file fails.
pub fn rotate_logs_in_dir(dir: &Path, policy: LogRotationPolicy) -> Result<usize, LogError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(LogError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    };

    let mut rotated_count = 0usize;

    for entry in entries {
        let entry = entry.map_err(|source| LogError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();

        if !path.is_file() {
            continue;
        }

        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if !name_str.ends_with(".log") {
            continue;
        }

        if rotate_log_if_needed(&path, policy)?.rotated {
            rotated_count += 1;
        }
    }

    Ok(rotated_count)
}

/// Rotates all oversized project PHP error logs and service diagnostic logs under `phlox_dir`.
///
/// # Errors
///
/// Returns [`LogError`] if scanning or rotating either log directory fails.
pub fn rotate_all_logs(phlox_dir: &Path, policy: LogRotationPolicy) -> Result<usize, LogError> {
    let project_rotated = rotate_logs_in_dir(&project_logs_dir(phlox_dir), policy)?;
    let service_rotated = rotate_logs_in_dir(&service_logs_dir(phlox_dir), policy)?;

    Ok(project_rotated + service_rotated)
}

/// Clears `log_path` by truncating the active file to 0 bytes (if present) and removing all
/// rotated backup files (`<log_path>.1`, `<log_path>.2`, ...).
///
/// Truncating in place keeps existing `O_APPEND` file descriptors held by running services valid.
///
/// # Errors
///
/// Returns [`LogError`] if truncating the active log or deleting a rotated backup fails.
pub fn clear_log(log_path: &Path) -> Result<(), LogError> {
    if log_path.exists() {
        truncate_file_in_place(log_path)?;
    }

    remove_backups_above(log_path, 0)?;

    Ok(())
}

/// Opens `log_path` in append mode (creating parent directories and rotating first if oversized).
///
/// # Errors
///
/// Returns [`LogError`] if directory creation, rotation, or opening the file fails.
pub fn open_log_file_append(log_path: &Path, policy: LogRotationPolicy) -> Result<File, LogError> {
    ensure_parent_dir(log_path)?;
    rotate_log_if_needed(log_path, policy)?;

    OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|source| LogError::Io {
            path: log_path.to_path_buf(),
            source,
        })
}

/// Appends a single diagnostic `line` (followed by `\n`) to `log_path`, applying `policy` rotation.
///
/// # Errors
///
/// Returns [`LogError`] if opening, rotating, or writing to `log_path` fails.
pub fn append_log_line(
    log_path: &Path,
    line: &str,
    policy: LogRotationPolicy,
) -> Result<(), LogError> {
    let mut file = open_log_file_append(log_path, policy)?;
    let trimmed = line.trim_end_matches(['\r', '\n']);

    writeln!(file, "{trimmed}").map_err(|source| LogError::Io {
        path: log_path.to_path_buf(),
        source,
    })
}

/// Reads the trailing portion of `log_path`, bounded by `max_bytes` and `max_lines` for fast UI
/// rendering.
///
/// Missing or empty files return an empty [`LogTail`] with `truncated: false`.
///
/// # Errors
///
/// Returns [`LogError`] if opening, seeking, or reading `log_path` fails.
pub fn read_log_tail(
    log_path: &Path,
    max_bytes: usize,
    max_lines: usize,
) -> Result<LogTail, LogError> {
    let mut file = match File::open(log_path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(LogTail {
                content: String::new(),
                file_size_bytes: 0,
                truncated: false,
                line_count: 0,
            });
        }
        Err(source) => {
            return Err(LogError::Io {
                path: log_path.to_path_buf(),
                source,
            });
        }
    };

    let file_size_bytes = file
        .metadata()
        .map_err(|source| LogError::Io {
            path: log_path.to_path_buf(),
            source,
        })?
        .len();

    if file_size_bytes == 0 || max_bytes == 0 {
        return Ok(LogTail {
            content: String::new(),
            file_size_bytes,
            truncated: file_size_bytes > 0,
            line_count: 0,
        });
    }

    let mut truncated = false;

    if file_size_bytes > max_bytes as u64 {
        let start_offset = file_size_bytes - max_bytes as u64;
        file.seek(SeekFrom::Start(start_offset))
            .map_err(|source| LogError::Io {
                path: log_path.to_path_buf(),
                source,
            })?;
        truncated = true;
    }

    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(|source| LogError::Io {
        path: log_path.to_path_buf(),
        source,
    })?;

    // When byte-truncated mid-file, skip the partial first line so output begins cleanly.
    let slice = if truncated {
        match raw.iter().position(|byte| *byte == b'\n') {
            Some(pos) if pos + 1 < raw.len() => &raw[pos + 1..],
            _ => &raw[..],
        }
    } else {
        &raw[..]
    };

    let decoded = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = decoded.lines().collect();
    let total_lines = lines.len();

    let (content, line_count) = if max_lines > 0 && total_lines > max_lines {
        truncated = true;
        let tail_lines = &lines[total_lines - max_lines..];
        (tail_lines.join("\n"), tail_lines.len())
    } else {
        drop(lines);
        (decoded.into_owned(), total_lines)
    };

    Ok(LogTail {
        content,
        file_size_bytes,
        truncated,
        line_count,
    })
}

/// Discovers all inspectable project PHP error logs and service diagnostic logs under `phlox_dir`.
///
/// Always includes every registered project from `projects` and baseline service logs (`phloxd`,
/// `caddy`, `httpd`), plus any additional `.log` files discovered under `logs/projects/` and
/// `logs/services/` (such as `php-fpm-<ver>.log`, `mysql-<ver>.log`, `mariadb-<ver>.log`, and
/// `postgres-<ver>.log`).
pub fn list_log_sources(phlox_dir: &Path, projects: &[Project]) -> Vec<LogSource> {
    let mut sources = Vec::new();
    let mut seen_project_slugs = BTreeSet::new();

    for project in projects {
        seen_project_slugs.insert(project.slug.clone());
        let path = project_error_log_path(phlox_dir, &project.slug);
        sources.push(build_log_source(
            LogCategory::Project,
            project.slug.clone(),
            format!("{} ({})", project.name, project.slug),
            path,
        ));
    }

    for stem in discover_log_stems(&project_logs_dir(phlox_dir)) {
        if seen_project_slugs.insert(stem.clone()) {
            let path = project_error_log_path(phlox_dir, &stem);
            sources.push(build_log_source(
                LogCategory::Project,
                stem.clone(),
                stem,
                path,
            ));
        }
    }

    let mut seen_services = BTreeSet::new();

    for baseline in BASELINE_SERVICE_LOGS {
        seen_services.insert((*baseline).to_string());
        let path = service_log_path(phlox_dir, baseline);
        sources.push(build_log_source(
            LogCategory::Service,
            (*baseline).to_string(),
            format_service_log_label(baseline),
            path,
        ));
    }

    for stem in discover_log_stems(&service_logs_dir(phlox_dir)) {
        if seen_services.insert(stem.clone()) {
            let path = service_log_path(phlox_dir, &stem);
            sources.push(build_log_source(
                LogCategory::Service,
                stem.clone(),
                format_service_log_label(&stem),
                path,
            ));
        }
    }

    sources
}

/// Computes active size and total size (including rotated backups) for one [`LogSource`].
fn build_log_source(category: LogCategory, id: String, label: String, path: PathBuf) -> LogSource {
    let (exists, size_bytes) = match fs::metadata(&path) {
        Ok(meta) => (true, meta.len()),
        Err(_) => (false, 0),
    };

    let backup_bytes: u64 = existing_backup_paths(&path)
        .iter()
        .filter_map(|backup| fs::metadata(backup).ok())
        .map(|meta| meta.len())
        .sum();

    LogSource {
        category,
        id,
        label,
        path,
        exists,
        size_bytes,
        total_bytes: size_bytes.saturating_add(backup_bytes),
    }
}

/// Formats a service log file stem (e.g. `"php-fpm-8.4.23"`, `"caddy"`) into a clean UI label.
fn format_service_log_label(stem: &str) -> String {
    match stem {
        "phloxd" => "phloxd (Daemon)".to_string(),
        "caddy" => "Caddy (Reverse Proxy)".to_string(),
        "httpd" => "Apache httpd".to_string(),
        "nginx" => "Nginx".to_string(),
        other => other.to_string(),
    }
}

/// Scans `dir` for active `.log` files and returns their sorted filename stems (without `.log`).
fn discover_log_stems(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut stems = Vec::new();

    for entry in entries.filter_map(Result::ok) {
        if !entry.path().is_file() {
            continue;
        }

        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if let Some(stem) = name_str.strip_suffix(".log") {
            if !stem.is_empty() {
                stems.push(stem.to_string());
            }
        }
    }

    stems.sort();
    stems
}

/// Copies the newest `min(file_len, max_bytes)` bytes from `src_path` to `dst_path`.
fn copy_newest_bytes(src_path: &Path, dst_path: &Path, max_bytes: u64) -> Result<(), LogError> {
    let mut src = File::open(src_path).map_err(|source| LogError::Io {
        path: src_path.to_path_buf(),
        source,
    })?;

    let len = src
        .metadata()
        .map_err(|source| LogError::Io {
            path: src_path.to_path_buf(),
            source,
        })?
        .len();

    if len > max_bytes {
        src.seek(SeekFrom::Start(len - max_bytes))
            .map_err(|source| LogError::Io {
                path: src_path.to_path_buf(),
                source,
            })?;
    }

    let mut dst = File::create(dst_path).map_err(|source| LogError::Io {
        path: dst_path.to_path_buf(),
        source,
    })?;

    io::copy(&mut src, &mut dst).map_err(|source| LogError::Io {
        path: dst_path.to_path_buf(),
        source,
    })?;

    dst.flush().map_err(|source| LogError::Io {
        path: dst_path.to_path_buf(),
        source,
    })
}

/// Truncates `path` in place to 0 bytes without unlinking its inode.
fn truncate_file_in_place(path: &Path) -> Result<(), LogError> {
    OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .map(|_| ())
        .map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })
}

/// Lists all existing numbered rotated backup files (`<log_path>.<N>`) sorted by index ascending.
fn existing_backup_paths(log_path: &Path) -> Vec<PathBuf> {
    let Some(parent) = log_path.parent() else {
        return Vec::new();
    };
    let Some(base_name) = log_path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{base_name}.");

    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };

    let mut indexed: Vec<(usize, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name_str = name.to_str()?;
            let suffix = name_str.strip_prefix(&prefix)?;
            let idx = suffix.parse::<usize>().ok()?;

            if idx >= 1 {
                Some((idx, entry.path()))
            } else {
                None
            }
        })
        .collect();

    indexed.sort_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, path)| path).collect()
}

/// Removes all numbered rotated backup files for `log_path` whose index is strictly greater than `keep_max`.
fn remove_backups_above(log_path: &Path, keep_max: usize) -> Result<(), LogError> {
    let Some(base_name) = log_path.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let prefix = format!("{base_name}.");

    for backup in existing_backup_paths(log_path) {
        let Some(name) = backup.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(idx) = name
            .strip_prefix(&prefix)
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };

        if idx > keep_max {
            if let Err(source) = fs::remove_file(&backup) {
                if source.kind() != ErrorKind::NotFound {
                    return Err(LogError::Io {
                        path: backup,
                        source,
                    });
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates an isolated temporary directory for log unit tests.
    fn temp_dir(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-logs-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn size_capped_rotation_bounds_disk_growth_and_preserves_newest_entries() {
        let root = temp_dir("rotation");
        let log_path = root.join("app.log");
        let policy = LogRotationPolicy::new(100, 2);

        // Write 120 bytes (exceeds 100 byte cap) -> triggers first rotation.
        let batch_1 = format!("OLD_START_{}END_BATCH_1\n", "a".repeat(95));
        fs::write(&log_path, &batch_1).expect("write batch 1");

        let outcome_1 = rotate_log_if_needed(&log_path, policy).expect("rotate 1");
        assert!(outcome_1.rotated);
        assert_eq!(fs::metadata(&log_path).expect("active meta").len(), 0);

        let backup_1 = rotated_backup_path(&log_path, 1);
        let backup_1_text = fs::read_to_string(&backup_1).expect("read .1");
        assert!(backup_1_text.len() <= 100);
        assert!(backup_1_text.contains("END_BATCH_1"));
        assert!(!backup_1_text.contains("OLD_START_"));

        // Second rotation: .1 shifts to .2, new content goes to .1.
        let batch_2 = format!("{}END_BATCH_2\n", "b".repeat(110));
        fs::write(&log_path, &batch_2).expect("write batch 2");
        let outcome_2 = rotate_log_if_needed(&log_path, policy).expect("rotate 2");
        assert!(outcome_2.rotated);
        assert_eq!(outcome_2.backup_paths.len(), 2);

        // Third rotation: oldest backup is dropped, max 2 backups remain, total size bounded.
        let batch_3 = format!("{}END_BATCH_3\n", "c".repeat(110));
        fs::write(&log_path, &batch_3).expect("write batch 3");
        let outcome_3 = rotate_log_if_needed(&log_path, policy).expect("rotate 3");
        assert!(outcome_3.rotated);
        assert_eq!(outcome_3.backup_paths.len(), 2);
        assert!(!rotated_backup_path(&log_path, 3).exists());

        let latest_1 = fs::read_to_string(rotated_backup_path(&log_path, 1)).expect("read .1");
        let latest_2 = fs::read_to_string(rotated_backup_path(&log_path, 2)).expect("read .2");
        assert!(latest_1.contains("END_BATCH_3"));
        assert!(latest_2.contains("END_BATCH_2"));

        let total_backup_bytes: u64 = outcome_3
            .backup_paths
            .iter()
            .map(|p| fs::metadata(p).expect("backup meta").len())
            .sum();
        assert!(total_backup_bytes <= 200);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_log_truncates_active_file_and_removes_all_rotated_backups() {
        let root = temp_dir("clear");
        let log_path = root.join("service.log");
        let policy = LogRotationPolicy::new(50, 2);

        fs::write(&log_path, "x".repeat(80)).expect("write 1");
        rotate_log_if_needed(&log_path, policy).expect("rotate 1");
        fs::write(&log_path, "y".repeat(80)).expect("write 2");
        rotate_log_if_needed(&log_path, policy).expect("rotate 2");
        fs::write(&log_path, "active line\n").expect("write active");

        assert!(rotated_backup_path(&log_path, 1).exists());
        assert!(rotated_backup_path(&log_path, 2).exists());

        clear_log(&log_path).expect("clear log");

        assert!(log_path.exists());
        assert_eq!(fs::metadata(&log_path).expect("active meta").len(), 0);
        assert!(!rotated_backup_path(&log_path, 1).exists());
        assert!(!rotated_backup_path(&log_path, 2).exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_log_tail_handles_missing_small_and_truncated_files() {
        let root = temp_dir("tail");
        let missing = root.join("missing.log");

        let empty = read_log_tail(&missing, 1024, 100).expect("read missing");
        assert!(empty.content.is_empty());
        assert_eq!(empty.file_size_bytes, 0);
        assert!(!empty.truncated);

        let log_path = root.join("big.log");
        let lines: Vec<String> = (1..=50).map(|i| format!("line-{i:03} payload")).collect();
        fs::write(&log_path, lines.join("\n") + "\n").expect("write big log");

        // Cap by line count.
        let tail_lines = read_log_tail(&log_path, 10_000, 5).expect("read tail lines");
        assert!(tail_lines.truncated);
        assert_eq!(tail_lines.line_count, 5);
        assert!(tail_lines.content.contains("line-046"));
        assert!(tail_lines.content.contains("line-050"));
        assert!(!tail_lines.content.contains("line-045"));

        // Cap by byte count.
        let tail_bytes = read_log_tail(&log_path, 60, 100).expect("read tail bytes");
        assert!(tail_bytes.truncated);
        assert!(tail_bytes.content.contains("line-050"));
        assert!(!tail_bytes.content.contains("line-001"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn list_log_sources_includes_projects_baseline_services_and_discovered_logs() {
        let root = temp_dir("list");
        let blog_log = project_error_log_path(&root, "blog");
        let fpm_log = service_log_path(&root, "php-fpm-8.4.23");
        let mysql_log = service_log_path(&root, "mysql-8.4.13.1");

        append_log_line(&blog_log, "PHP Warning: test", LogRotationPolicy::default())
            .expect("append blog log");
        append_log_line(&fpm_log, "fpm ready", LogRotationPolicy::default())
            .expect("append fpm log");
        append_log_line(&mysql_log, "mysqld ready", LogRotationPolicy::default())
            .expect("append mysql log");

        let projects = vec![Project {
            id: 1,
            name: "Blog".to_string(),
            slug: "blog".to_string(),
            domain: "blog.test".to_string(),
            protocol: "http".to_string(),
            web_server: crate::project::WebServer::Apache,
            root_path: root.join("sites/blog"),
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            composer_version: None,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
        }];

        let sources = list_log_sources(&root, &projects);

        let blog_source = sources
            .iter()
            .find(|s| s.category == LogCategory::Project && s.id == "blog")
            .expect("blog project log listed");
        assert!(blog_source.exists);
        assert!(blog_source.size_bytes > 0);

        for expected_service in [
            "phloxd",
            "caddy",
            "httpd",
            "php-fpm-8.4.23",
            "mysql-8.4.13.1",
        ] {
            assert!(
                sources
                    .iter()
                    .any(|s| s.category == LogCategory::Service && s.id == expected_service),
                "expected service log `{expected_service}` in {sources:?}"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rotate_all_logs_rotates_both_project_and_service_directories() {
        let root = temp_dir("rotate-all");
        let project_log = project_error_log_path(&root, "shop");
        let service_log = service_log_path(&root, "caddy");

        ensure_parent_dir(&project_log).expect("project dir");
        ensure_parent_dir(&service_log).expect("service dir");

        fs::write(&project_log, "p".repeat(120)).expect("write project log");
        fs::write(&service_log, "s".repeat(120)).expect("write service log");

        let count = rotate_all_logs(&root, LogRotationPolicy::new(64, 2)).expect("rotate all");
        assert_eq!(count, 2);
        assert!(rotated_backup_path(&project_log, 1).exists());
        assert!(rotated_backup_path(&service_log, 1).exists());

        let _ = fs::remove_dir_all(&root);
    }
}
