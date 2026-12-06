//! Background runtime download orchestration and live `egui` progress rendering.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;

use eframe::egui;
use phlox_core::{
    current_target, discover_installed_php_fpm_versions, ensure_php_ini, load_custom_php_runtimes,
    remove_custom_php_runtime, resolve_phlox_dir, select_compatible_php_version,
    upsert_custom_php_runtime, ChecksumPolicy, CustomPhpRuntime, DownloadPhase, DownloadProgress,
    PhpSelection, RuntimeCatalog, RuntimeKind, RuntimeManager,
};

use crate::theme::{self, StatusTone};

/// State of a single runtime download job tracked by [`RuntimeDownloadController`].
struct DownloadJob {
    latest: DownloadProgress,
    rx: Option<Receiver<DownloadProgress>>,
}

/// Manages asynchronous runtime installations and renders live download/extraction progress in `egui`.
pub struct RuntimeDownloadController {
    manager: Option<Arc<RuntimeManager>>,
    phlox_dir: Option<PathBuf>,
    target: Option<String>,
    init_error: Option<String>,
    custom_php_versions: BTreeSet<String>,
    jobs: BTreeMap<(RuntimeKind, String), DownloadJob>,
    completed_since_last_check: bool,
}

impl RuntimeDownloadController {
    /// Initializes [`RuntimeDownloadController`] with the default `~/.phlox/runtimes` root.
    ///
    /// Uses [`ChecksumPolicy::VerifyIfPresent`] so all pinned catalog hashes and upstream
    /// checksum sidecars are strictly verified while allowing unpinned catalog entries during v1.
    pub fn open_default() -> Self {
        let target = match current_target() {
            Ok(target) => target.to_string(),
            Err(err) => return Self::with_error(err.to_string()),
        };

        let phlox_dir = resolve_phlox_dir(None).ok();

        match RuntimeManager::open_default() {
            Ok(manager) => {
                let mut controller = Self::from_manager(
                    manager.with_checksum_policy(ChecksumPolicy::VerifyIfPresent),
                    target,
                );
                controller.phlox_dir = phlox_dir;
                controller.refresh_custom_php_version_set();
                controller
            }
            Err(err) => Self::with_error(err.to_string()),
        }
    }

    /// Initializes [`RuntimeDownloadController`] with an injected [`RuntimeManager`] and target.
    pub fn from_manager(manager: RuntimeManager, target: String) -> Self {
        let phlox_dir = manager.runtimes_root().parent().map(PathBuf::from);
        let mut controller = Self {
            manager: Some(Arc::new(manager)),
            phlox_dir,
            target: Some(target),
            init_error: None,
            custom_php_versions: BTreeSet::new(),
            jobs: BTreeMap::new(),
            completed_since_last_check: false,
        };
        controller.refresh_custom_php_version_set();
        controller
    }

    /// Initializes [`RuntimeDownloadController`] in an error state when runtime setup failed.
    pub fn with_error(error: String) -> Self {
        Self {
            manager: None,
            phlox_dir: None,
            target: None,
            init_error: Some(error),
            custom_php_versions: BTreeSet::new(),
            jobs: BTreeMap::new(),
            completed_since_last_check: false,
        }
    }

    /// Returns `true` if `version` was added via a user-supplied custom PHP URL.
    pub fn is_custom_php_version(&self, version: &str) -> bool {
        self.custom_php_versions.contains(version)
    }

    /// Validates, persists, and merges a user-defined custom PHP runtime URL into the live catalog.
    ///
    /// Returns the normalized version string on success.
    pub fn add_custom_php_runtime(&mut self, entry: CustomPhpRuntime) -> Result<String, String> {
        let phlox_dir = self
            .phlox_dir
            .clone()
            .ok_or_else(|| "Phlox data directory is unavailable.".to_string())?;
        let target = self
            .target
            .clone()
            .ok_or_else(|| "Host platform target is unavailable.".to_string())?;
        let version = entry.version.trim().to_string();

        let entries =
            upsert_custom_php_runtime(&phlox_dir, &target, entry).map_err(|err| err.to_string())?;
        self.custom_php_versions = entries.into_iter().map(|item| item.version).collect();
        self.reload_manager_catalog(&phlox_dir, &target)?;

        Ok(version)
    }

    /// Removes a user-defined custom PHP runtime entry by `version` and reloads the live catalog.
    pub fn remove_custom_php_runtime(&mut self, version: &str) -> Result<(), String> {
        let phlox_dir = self
            .phlox_dir
            .clone()
            .ok_or_else(|| "Phlox data directory is unavailable.".to_string())?;
        let target = self
            .target
            .clone()
            .ok_or_else(|| "Host platform target is unavailable.".to_string())?;

        let entries =
            remove_custom_php_runtime(&phlox_dir, version).map_err(|err| err.to_string())?;
        self.custom_php_versions = entries.into_iter().map(|item| item.version).collect();
        self.clear_job(RuntimeKind::Php, version);
        self.reload_manager_catalog(&phlox_dir, &target)?;

        Ok(())
    }

    /// Reloads the cached set of user-defined custom PHP version labels from disk.
    fn refresh_custom_php_version_set(&mut self) {
        let Some(phlox_dir) = &self.phlox_dir else {
            return;
        };

        if let Ok(entries) = load_custom_php_runtimes(phlox_dir) {
            self.custom_php_versions = entries.into_iter().map(|item| item.version).collect();
        }
    }

    /// Rebuilds the active [`RuntimeManager`] with an updated catalog merged with custom PHP URLs.
    fn reload_manager_catalog(
        &mut self,
        phlox_dir: &std::path::Path,
        target: &str,
    ) -> Result<(), String> {
        let Some(existing) = &self.manager else {
            return Err("Runtime manager is unavailable.".to_string());
        };

        let catalog =
            RuntimeCatalog::embedded_for_phlox_dir(phlox_dir, target).map_err(|err| err.to_string())?;
        let updated = RuntimeManager::new(existing.runtimes_root().to_path_buf(), catalog)
            .with_checksum_policy(existing.checksum_policy());
        self.manager = Some(Arc::new(updated));

        Ok(())
    }

    /// Returns a reference to the underlying [`RuntimeManager`], if initialized.
    pub fn manager(&self) -> Option<&RuntimeManager> {
        self.manager.as_deref()
    }

    /// Returns the resolved platform target identifier (e.g. `"macos-aarch64"`), if initialized.
    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// Returns the initialization error message when runtime management could not start.
    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    /// Returns `true` once if any download job finished since the previous check.
    pub fn take_completed_flag(&mut self) -> bool {
        std::mem::take(&mut self.completed_since_last_check)
    }

    /// Removes any completed or failed job card for `(runtime, version)` (for example after uninstall).
    pub fn clear_job(&mut self, runtime: RuntimeKind, version: &str) {
        let key = (runtime, version.to_string());

        if self.jobs.get(&key).is_some_and(|job| job.rx.is_none()) {
            self.jobs.remove(&key);
        }
    }

    /// Drains pending progress events from all active background downloads.
    ///
    /// Returns `true` if at least one download is still running so the UI can repaint smoothly.
    pub fn poll(&mut self) -> bool {
        let mut any_active = false;

        for job in self.jobs.values_mut() {
            let Some(rx) = &job.rx else {
                continue;
            };

            let mut disconnected = false;

            loop {
                match rx.try_recv() {
                    Ok(progress) => {
                        let is_terminal =
                            matches!(progress.phase, DownloadPhase::Ready | DownloadPhase::Failed);
                        job.latest = progress;

                        if is_terminal {
                            disconnected = true;
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }

            if disconnected {
                job.rx = None;
                self.completed_since_last_check = true;
            } else {
                any_active = true;
            }
        }

        any_active
    }

    /// Returns `true` if `(runtime, version)` is already installed on disk for the current target.
    pub fn is_installed(&self, runtime: RuntimeKind, version: &str) -> bool {
        let (Some(manager), Some(target)) = (&self.manager, &self.target) else {
            return false;
        };

        manager.is_installed(runtime, version, target)
    }

    /// Returns `true` if `(runtime, version)` currently has an active background download job.
    pub fn is_downloading(&self, runtime: RuntimeKind, version: &str) -> bool {
        self.jobs
            .get(&(runtime, version.to_string()))
            .is_some_and(|job| job.rx.is_some())
    }

    /// Returns the latest [`DownloadProgress`] for `(runtime, version)`, if tracked.
    pub fn progress(&self, runtime: RuntimeKind, version: &str) -> Option<&DownloadProgress> {
        self.jobs
            .get(&(runtime, version.to_string()))
            .map(|job| &job.latest)
    }

    /// Returns the newest catalog version available for `runtime` on the current host target.
    pub fn latest_available_version(&self, runtime: RuntimeKind) -> Option<String> {
        let (Some(manager), Some(target)) = (&self.manager, &self.target) else {
            return None;
        };

        manager
            .catalog()
            .available_versions(runtime, target)
            .into_iter()
            .next()
    }

    /// Selects the highest installed compatible PHP version (7.4-8.4) for built-in DB web UIs,
    /// or returns the recommended catalog version to auto-download if none is installed.
    pub fn select_compatible_php_for_db_webui(&self) -> PhpSelection {
        let (Some(manager), Some(target)) = (&self.manager, &self.target) else {
            return PhpSelection::Unavailable;
        };

        let installed = discover_installed_php_fpm_versions(manager.runtimes_root());
        let catalog = manager.catalog().available_php_versions(target);

        select_compatible_php_version(&installed, &catalog)
    }

    /// Returns the error message if the most recent download job for `(runtime, version)` failed.
    pub fn failed_download_error(&self, runtime: RuntimeKind, version: &str) -> Option<&str> {
        let job = self.jobs.get(&(runtime, version.to_string()))?;

        if job.rx.is_none() && job.latest.phase == DownloadPhase::Failed {
            return Some(
                job.latest
                    .message
                    .as_deref()
                    .unwrap_or("runtime download failed"),
            );
        }

        None
    }

    /// Starts downloading `(runtime, version)` if it is not already installed or downloading.
    pub fn ensure_installed(&mut self, runtime: RuntimeKind, version: &str) {
        if self.is_installed(runtime, version) || self.is_downloading(runtime, version) {
            return;
        }

        self.start_install(runtime, version.to_string());
    }

    /// Spawns a background thread to download, verify, and extract `(runtime, version)`.
    pub fn start_install(&mut self, runtime: RuntimeKind, version: String) {
        let (Some(manager), Some(target)) = (&self.manager, &self.target) else {
            return;
        };

        let key = (runtime, version.clone());

        if self.jobs.get(&key).is_some_and(|job| job.rx.is_some()) {
            return;
        }

        let initial = DownloadProgress {
            runtime,
            version: version.clone(),
            artifact_label: runtime.as_str().to_string(),
            artifact_index: 1,
            artifact_count: 1,
            phase: DownloadPhase::Downloading,
            bytes_downloaded: 0,
            total_bytes: None,
            message: Some("Starting download...".to_string()),
        };

        let (tx, rx) = mpsc::channel();
        let manager = Arc::clone(manager);
        let target = target.clone();

        thread::spawn(move || {
            let result = manager.install(runtime, &version, &target, |progress| {
                let _ = tx.send(progress);
            });

            match result {
                Ok(_) => {
                    if runtime == RuntimeKind::Php {
                        if let Ok(phlox_dir) = resolve_phlox_dir(None) {
                            let _ = ensure_php_ini(&phlox_dir, &version);
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(DownloadProgress {
                        runtime,
                        version,
                        artifact_label: runtime.as_str().to_string(),
                        artifact_index: 1,
                        artifact_count: 1,
                        phase: DownloadPhase::Failed,
                        bytes_downloaded: 0,
                        total_bytes: None,
                        message: Some(err.to_string()),
                    });
                }
            }
        });

        self.jobs.insert(
            key,
            DownloadJob {
                latest: initial,
                rx: Some(rx),
            },
        );
    }

    /// Renders core runtime status (Caddy, Apache `httpd`) and any active/recent download progress bars.
    pub fn render_section(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = &self.init_error {
            theme::alert_banner(
                ui,
                StatusTone::Danger,
                &format!("Runtime manager unavailable: {err}"),
            );
            return;
        }

        self.render_core_runtimes_bar(ui);
        self.render_active_jobs(ui);
    }

    /// Renders compact install status and one-click install buttons for Caddy and Apache `httpd`
    /// only when a required core runtime is missing or currently downloading.
    fn render_core_runtimes_bar(&mut self, ui: &mut egui::Ui) {
        let all_core_ready = [RuntimeKind::Caddy, RuntimeKind::Httpd].iter().all(|&kind| {
            self.latest_available_version(kind)
                .map(|v| self.is_installed(kind, &v))
                .unwrap_or(true)
        });

        if all_core_ready {
            return;
        }

        let mut install_request: Option<(RuntimeKind, String)> = None;
        let p = theme::palette(ui);

        theme::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("Core Web Runtimes")
                        .size(13.0)
                        .strong()
                        .color(p.text_primary),
                );

                for kind in [RuntimeKind::Caddy, RuntimeKind::Httpd] {
                    theme::meta_separator(ui);

                    let Some(version) = self.latest_available_version(kind) else {
                        theme::muted_label(
                            ui,
                            format!("{}: unavailable on this target", kind.display_name()),
                        );
                        continue;
                    };

                    ui.label(
                        egui::RichText::new(format!("{} {}", kind.display_name(), version))
                            .size(12.5)
                            .color(p.text_secondary),
                    );

                    if self.is_installed(kind, &version) {
                        theme::status_badge(ui, "Installed", StatusTone::Success);
                    } else if let Some(progress) = self.progress(kind, &version) {
                        if self.is_downloading(kind, &version) {
                            theme::status_badge(ui, progress.phase.label(), StatusTone::Info);
                        } else if theme::compact_button(ui, "Retry").clicked() {
                            install_request = Some((kind, version));
                        }
                    } else if theme::tonal_button(ui, "Install", StatusTone::Accent).clicked() {
                        install_request = Some((kind, version));
                    }
                }
            });
        });

        ui.add_space(10.0);

        if let Some((kind, version)) = install_request {
            self.start_install(kind, version);
        }
    }

    /// Renders progress cards for every active, completed, or failed runtime installation job.
    pub fn render_active_jobs(&mut self, ui: &mut egui::Ui) {
        if self.jobs.is_empty() {
            return;
        }

        let p = theme::palette(ui);
        let mut dismiss_keys: Vec<(RuntimeKind, String)> = Vec::new();
        let mut retry_keys: Vec<(RuntimeKind, String)> = Vec::new();

        for (key, job) in &self.jobs {
            let progress = &job.latest;

            theme::card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} {}",
                            progress.runtime.display_name(),
                            progress.version
                        ))
                        .size(13.0)
                        .strong()
                        .color(p.text_primary),
                    );

                    if progress.artifact_count > 1 {
                        theme::muted_label(
                            ui,
                            format!(
                                "({} {}/{})",
                                progress.artifact_label,
                                progress.artifact_index,
                                progress.artifact_count
                            ),
                        );
                    }

                    let phase_tone = match progress.phase {
                        DownloadPhase::Ready => StatusTone::Success,
                        DownloadPhase::Failed => StatusTone::Danger,
                        _ => StatusTone::Info,
                    };

                    theme::status_badge(ui, progress.phase.label(), phase_tone);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if matches!(progress.phase, DownloadPhase::Ready | DownloadPhase::Failed)
                            && theme::ghost_button(ui, "Dismiss").clicked()
                        {
                            dismiss_keys.push(key.clone());
                        }

                        if progress.phase == DownloadPhase::Failed
                            && theme::compact_button(ui, "Retry").clicked()
                        {
                            retry_keys.push(key.clone());
                        }
                    });
                });

                ui.add_space(4.0);

                match progress.phase {
                    DownloadPhase::Downloading => {
                        let (fraction, text) = match progress.total_bytes {
                            Some(total) if total > 0 => {
                                let ratio = (progress.bytes_downloaded as f32 / total as f32)
                                    .clamp(0.0, 1.0);
                                (
                                    ratio,
                                    format!(
                                        "{} / {} ({:.0}%)",
                                        format_bytes(progress.bytes_downloaded),
                                        format_bytes(total),
                                        ratio * 100.0
                                    ),
                                )
                            }
                            _ => (
                                0.0,
                                format!("{} downloaded", format_bytes(progress.bytes_downloaded)),
                            ),
                        };

                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .fill(p.accent)
                                .text(text)
                                .animate(progress.total_bytes.is_none()),
                        );
                    }
                    DownloadPhase::Verifying | DownloadPhase::Extracting => {
                        ui.add(
                            egui::ProgressBar::new(1.0)
                                .fill(p.accent)
                                .text(progress.phase.label())
                                .animate(true),
                        );
                    }
                    DownloadPhase::Ready => {
                        if let Some(msg) = &progress.message {
                            theme::muted_label(ui, msg);
                        }
                    }
                    DownloadPhase::Failed => {
                        if let Some(msg) = &progress.message {
                            ui.label(egui::RichText::new(msg).size(12.0).color(p.danger));
                        }
                    }
                }
            });

            ui.add_space(6.0);
        }

        for key in dismiss_keys {
            self.jobs.remove(&key);
        }

        for (kind, version) in retry_keys {
            self.start_install(kind, version);
        }
    }
}

/// Formats a byte count into a compact human-readable string (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let value = bytes as f64;

    if value >= GB {
        return format!("{:.2} GB", value / GB);
    }

    if value >= MB {
        return format!("{:.1} MB", value / MB);
    }

    if value >= KB {
        return format!("{:.1} KB", value / KB);
    }

    format!("{bytes} B")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use phlox_core::RuntimeCatalog;

    use super::*;

    static CTRL_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temp runtimes root for download controller unit tests.
    fn temp_runtimes_root(label: &str) -> PathBuf {
        let id = CTRL_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-gui-dl-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn formats_byte_sizes_human_readably() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn background_install_reports_ready_for_preinstalled_and_failed_for_unknown() {
        let root = temp_runtimes_root("controller");
        let caddy_dir = root.join("caddy/2.11.9");
        fs::create_dir_all(&caddy_dir).expect("create fake caddy dir");
        fs::write(caddy_dir.join("caddy"), b"fake-caddy").expect("write fake caddy");

        let catalog = RuntimeCatalog::embedded().expect("embedded catalog");
        let manager = RuntimeManager::new(root.clone(), catalog);
        let mut controller =
            RuntimeDownloadController::from_manager(manager, "macos-aarch64".to_string());

        assert!(controller.is_installed(RuntimeKind::Caddy, "2.11.9"));
        assert!(!controller.is_installed(RuntimeKind::Php, "8.4.23"));

        // Trigger install for an unavailable version to verify Failed channel handling.
        controller.start_install(RuntimeKind::Php, "0.0.0".to_string());

        let deadline = Instant::now() + Duration::from_secs(5);
        while controller.poll() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        let progress = controller
            .progress(RuntimeKind::Php, "0.0.0")
            .expect("progress tracked");
        assert_eq!(progress.phase, DownloadPhase::Failed);
        assert!(!controller.is_downloading(RuntimeKind::Php, "0.0.0"));

        let _ = fs::remove_dir_all(&root);
    }
}
