//! Shared `php.ini` path access, file-manager reveal, clipboard copy, and async PHP-FPM reload
//! controller for the `phlox` GUI.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use phlox_core::{
    ensure_php_ini, php_ini_path_from_phlox_dir, resolve_phlox_dir, IpcClient, PhpReloadStatus,
};

/// Result delivered back to the UI thread when an off-thread `reload_php` IPC request completes.
struct PhpReloadOutcome {
    php_version: String,
    result: Result<PhpReloadStatus, String>,
}

/// Manages shared per-version `php.ini` paths, reveal/copy actions, and async `php-fpm` reloads.
pub struct PhpIniController {
    phlox_dir: Option<PathBuf>,
    init_error: Option<String>,
    pending_reloads: BTreeSet<String>,
    tx: Sender<PhpReloadOutcome>,
    rx: Receiver<PhpReloadOutcome>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl PhpIniController {
    /// Initializes [`PhpIniController`] using the resolved Phlox data directory (`~/.phlox`).
    pub fn open_default() -> Self {
        match resolve_phlox_dir(None) {
            Ok(dir) => Self::with_phlox_dir(dir),
            Err(err) => Self::with_error(err.to_string()),
        }
    }

    /// Initializes [`PhpIniController`] rooted at an explicit `phlox_dir`.
    pub fn with_phlox_dir(phlox_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();

        Self {
            phlox_dir: Some(phlox_dir),
            init_error: None,
            pending_reloads: BTreeSet::new(),
            tx,
            rx,
            last_notice: None,
            last_error: None,
        }
    }

    /// Initializes [`PhpIniController`] in an error state when `~/.phlox` could not be resolved.
    pub fn with_error(error: String) -> Self {
        let (tx, rx) = mpsc::channel();

        Self {
            phlox_dir: None,
            init_error: Some(error),
            pending_reloads: BTreeSet::new(),
            tx,
            rx,
            last_notice: None,
            last_error: None,
        }
    }

    /// Returns the expected shared `php.ini` filesystem path for `php_version`, if available.
    pub fn ini_path(&self, php_version: &str) -> Option<PathBuf> {
        self.phlox_dir
            .as_deref()
            .map(|dir| php_ini_path_from_phlox_dir(dir, php_version))
    }

    /// Ensures the shared `php.ini` for `php_version` exists on disk without clobbering edits.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if the Phlox data directory is unavailable or
    /// creating the default `php.ini` file fails.
    pub fn ensure_ini_file(&self, php_version: &str) -> Result<PathBuf, String> {
        let Some(phlox_dir) = &self.phlox_dir else {
            return Err(self
                .init_error
                .clone()
                .unwrap_or_else(|| "Phlox data directory is unavailable.".to_string()));
        };

        ensure_php_ini(phlox_dir, php_version).map_err(|err| err.to_string())
    }

    /// Provisions `php.ini` if missing, records user feedback, and returns the exact path string
    /// for the UI layer to place on the system clipboard.
    pub fn prepare_path_for_copy(&mut self, php_version: &str) -> Option<String> {
        match self.ensure_ini_file(php_version) {
            Ok(path) => {
                let text = path.display().to_string();
                self.last_error = None;
                self.last_notice = Some(format!(
                    "Copied PHP {php_version} php.ini path to clipboard."
                ));
                Some(text)
            }
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!(
                    "Failed to prepare php.ini for PHP {php_version}: {err}"
                ));
                None
            }
        }
    }

    /// Provisions `php.ini` if missing and reveals it in the host OS file manager.
    pub fn reveal_file(&mut self, php_version: &str) {
        let path = match self.ensure_ini_file(php_version) {
            Ok(path) => path,
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!(
                    "Failed to prepare php.ini for PHP {php_version}: {err}"
                ));
                return;
            }
        };

        match launch_file_manager(&path) {
            Ok(()) => {
                self.last_error = None;
                self.last_notice = Some(format!(
                    "Revealed PHP {php_version} php.ini ({}).",
                    path.display()
                ));
            }
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!(
                    "Failed to reveal php.ini for PHP {php_version}: {err}"
                ));
            }
        }
    }

    /// Dispatches an off-thread `ReloadPhp` IPC request to `phloxd` for `php_version`.
    ///
    /// Ignores duplicate requests if a reload is already in flight for `php_version`.
    pub fn dispatch_reload(&mut self, client: IpcClient, php_version: String) {
        if self.pending_reloads.contains(&php_version) {
            return;
        }

        self.pending_reloads.insert(php_version.clone());
        self.last_error = None;
        self.last_notice = None;

        let tx = self.tx.clone();

        thread::spawn(move || {
            let result = client
                .reload_php(&php_version)
                .map_err(|err| err.to_string());

            let _ = tx.send(PhpReloadOutcome {
                php_version,
                result,
            });
        });
    }

    /// Drains completed background `ReloadPhp` requests and updates user feedback.
    ///
    /// Returns `true` if at least one reload request is still in flight so the UI repaints.
    pub fn poll(&mut self) -> bool {
        while let Ok(outcome) = self.rx.try_recv() {
            self.pending_reloads.remove(&outcome.php_version);

            match outcome.result {
                Ok(status) => {
                    self.last_error = None;
                    self.last_notice = Some(status.message);
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_error = Some(format!(
                        "Failed to reload PHP {}: {err}",
                        outcome.php_version
                    ));
                }
            }
        }

        !self.pending_reloads.is_empty()
    }

    /// Returns `true` if a `ReloadPhp` request is currently in flight for `php_version`.
    pub fn is_reloading(&self, php_version: &str) -> bool {
        self.pending_reloads.contains(php_version)
    }

    /// Returns the latest success or informational notice from `php.ini` actions, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Clears the latest `php.ini` notice message.
    pub fn clear_last_notice(&mut self) {
        self.last_notice = None;
    }

    /// Returns the latest error message from `php.ini` actions, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clears the latest `php.ini` error message.
    pub fn clear_last_error(&mut self) {
        self.last_error = None;
    }
}

/// Builds the platform-appropriate command `(program, args)` to reveal `path` in the file manager.
///
/// On macOS, uses `open -R <file>` to highlight the exact `php.ini` file in Finder.
/// On Linux and other Unix platforms, uses `xdg-open <parent_dir>` to open its containing folder.
pub fn reveal_command_for_path(path: &Path) -> (&'static str, Vec<OsString>) {
    #[cfg(target_os = "macos")]
    {
        (
            "open",
            vec![OsString::from("-R"), path.as_os_str().to_os_string()],
        )
    }

    #[cfg(not(target_os = "macos"))]
    {
        let target = path.parent().unwrap_or(path);
        ("xdg-open", vec![target.as_os_str().to_os_string()])
    }
}

/// Spawns the OS file manager to reveal `path` without blocking the GUI thread.
fn launch_file_manager(path: &Path) -> Result<(), std::io::Error> {
    let (program, args) = reveal_command_for_path(path);

    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temp directory for `PhpIniController` unit tests.
    fn temp_phlox_dir(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-ini-ui-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn resolves_and_provisions_shared_php_ini_without_overwriting_edits() {
        let dir = temp_phlox_dir("provision");
        let controller = PhpIniController::with_phlox_dir(dir.clone());

        let expected = dir.join("config/php/8.4.23/php.ini");
        assert_eq!(controller.ini_path("8.4.23"), Some(expected.clone()));

        let created = controller
            .ensure_ini_file("8.4.23")
            .expect("provision php.ini");
        assert_eq!(created, expected);
        assert!(created.is_file());

        fs::write(&created, "memory_limit = 1024M\n").expect("write custom php.ini");
        controller
            .ensure_ini_file("8.4.23")
            .expect("ensure existing php.ini");

        let preserved = fs::read_to_string(&created).expect("read preserved php.ini");
        assert_eq!(preserved, "memory_limit = 1024M\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn builds_platform_reveal_command_for_php_ini() {
        let path = Path::new("/Users/dev/.phlox/config/php/8.4.23/php.ini");
        let (program, args) = reveal_command_for_path(path);

        #[cfg(target_os = "macos")]
        {
            assert_eq!(program, "open");
            assert_eq!(
                args,
                vec![
                    OsString::from("-R"),
                    OsString::from("/Users/dev/.phlox/config/php/8.4.23/php.ini")
                ]
            );
        }

        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(program, "xdg-open");
            assert_eq!(
                args,
                vec![OsString::from("/Users/dev/.phlox/config/php/8.4.23")]
            );
        }
    }

    #[test]
    fn drains_reload_outcomes_and_updates_feedback_banners() {
        let dir = temp_phlox_dir("poll");
        let mut controller = PhpIniController::with_phlox_dir(dir.clone());

        controller.pending_reloads.insert("8.4.23".to_string());
        assert!(controller.is_reloading("8.4.23"));

        controller
            .tx
            .send(PhpReloadOutcome {
                php_version: "8.4.23".to_string(),
                result: Ok(PhpReloadStatus {
                    php_version: "8.4.23".to_string(),
                    reloaded: true,
                    message: "Reloaded PHP 8.4.23 (php-fpm).".to_string(),
                }),
            })
            .expect("send outcome");

        let still_pending = controller.poll();
        assert!(!still_pending);
        assert!(!controller.is_reloading("8.4.23"));
        assert_eq!(
            controller.last_notice(),
            Some("Reloaded PHP 8.4.23 (php-fpm).")
        );
        assert!(controller.last_error().is_none());

        controller.clear_last_notice();
        assert!(controller.last_notice().is_none());

        controller.last_error = Some("Reload failed".to_string());
        controller.clear_last_error();
        assert!(controller.last_error().is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
