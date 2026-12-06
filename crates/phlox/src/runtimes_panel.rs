//! Runtime Manager view for inspecting, installing, and uninstalling managed Phlox runtimes.

use eframe::egui;
use phlox_core::{Project, RuntimeKind, RuntimeProjectRef, RuntimeVersionInfo};

use crate::project_actions::ProjectLifecycleController;
use crate::runtime_downloads::{format_bytes, RuntimeDownloadController};

/// Visual grouping of managed runtime kinds inside the Runtime Manager view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeSection {
    /// PHP CLI + PHP-FPM runtimes.
    Php,
    /// Managed database engines (MySQL, MariaDB, PostgreSQL).
    Databases,
    /// Managed Composer PHAR executed via each project's PHP runtime.
    Composer,
    /// Core web server runtimes (Caddy, Apache `httpd`) and built-in DB web UIs.
    CoreAndTools,
}

impl RuntimeSection {
    /// All Runtime Manager sections in display order.
    const ALL: [Self; 4] = [
        Self::Php,
        Self::Databases,
        Self::Composer,
        Self::CoreAndTools,
    ];

    /// Returns the heading title rendered for this section.
    fn title(self) -> &'static str {
        match self {
            Self::Php => "PHP",
            Self::Databases => "Databases",
            Self::Composer => "Composer",
            Self::CoreAndTools => "Core Web Runtimes & Tools",
        }
    }

    /// Returns the runtime kinds belonging to this section.
    fn kinds(self) -> &'static [RuntimeKind] {
        match self {
            Self::Php => &[RuntimeKind::Php],
            Self::Databases => &[
                RuntimeKind::Mysql,
                RuntimeKind::Mariadb,
                RuntimeKind::Postgres,
            ],
            Self::Composer => &[RuntimeKind::Composer],
            Self::CoreAndTools => &[
                RuntimeKind::Caddy,
                RuntimeKind::Httpd,
                RuntimeKind::PhpMyAdmin,
                RuntimeKind::Adminer,
            ],
        }
    }
}

/// Fingerprint of project runtime references used to detect when cached inventory must refresh.
type ProjectRuntimeFingerprint = (i64, String, Option<String>, Option<String>);

/// State and `egui` renderer for the dedicated Runtime Manager tab.
pub struct RuntimesPanel {
    entries: Vec<RuntimeVersionInfo>,
    dirty: bool,
    last_projects_fingerprint: Vec<ProjectRuntimeFingerprint>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl RuntimesPanel {
    /// Creates a new [`RuntimesPanel`] scheduled to inspect runtimes on first render.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            dirty: true,
            last_projects_fingerprint: Vec::new(),
            last_notice: None,
            last_error: None,
        }
    }

    /// Marks the cached runtime inventory as stale so disk usage and install status are re-scanned.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Re-scans installed runtimes, recursive disk usage, and project references immediately.
    pub fn refresh(&mut self, downloads: &RuntimeDownloadController, projects: &[Project]) {
        self.last_projects_fingerprint = build_projects_fingerprint(projects);
        self.dirty = false;

        let (Some(manager), Some(target)) = (downloads.manager(), downloads.target()) else {
            self.entries.clear();
            return;
        };

        self.entries = manager.inspect_all_runtimes(target, projects);
    }

    /// Returns the cached runtime version inspection entries.
    pub fn entries(&self) -> &[RuntimeVersionInfo] {
        &self.entries
    }

    /// Returns the number of currently installed runtime versions across all categories.
    pub fn installed_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.installed).count()
    }

    /// Returns the combined recursive disk usage in bytes of all installed runtime versions.
    pub fn total_disk_usage_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|entry| entry.installed)
            .fold(0u64, |acc, entry| {
                acc.saturating_add(entry.disk_usage_bytes)
            })
    }

    /// Returns the latest success notice produced by a Runtime Manager action, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Returns the latest error message produced by a Runtime Manager action, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Returns a human-readable reason why `entry` cannot currently be uninstalled, or `None`
    /// when it is safe to uninstall.
    pub fn uninstall_block_reason(
        entry: &RuntimeVersionInfo,
        is_downloading: bool,
        has_running_projects: bool,
    ) -> Option<String> {
        if !entry.installed {
            return Some("Not installed".to_string());
        }

        if is_downloading {
            return Some("Download in progress".to_string());
        }

        if !entry.referencing_projects.is_empty() {
            return Some(format!(
                "In use by {}",
                format_project_ref_list(&entry.referencing_projects)
            ));
        }

        if matches!(entry.runtime, RuntimeKind::Caddy | RuntimeKind::Httpd) && has_running_projects
        {
            return Some("Stop running projects before uninstalling".to_string());
        }

        None
    }

    /// Safely uninstalls `(runtime, version)` if unused, updating feedback banners and refreshing
    /// the cached inventory.
    ///
    /// Returns `true` when the runtime directory was deleted from disk.
    pub fn uninstall(
        &mut self,
        runtime: RuntimeKind,
        version: &str,
        downloads: &mut RuntimeDownloadController,
        projects: &[Project],
        has_running_projects: bool,
    ) -> bool {
        if downloads.is_downloading(runtime, version) {
            self.last_error = Some(format!(
                "Cannot uninstall {} {version} while a download is in progress.",
                runtime.display_name()
            ));
            self.last_notice = None;
            return false;
        }

        if matches!(runtime, RuntimeKind::Caddy | RuntimeKind::Httpd) && has_running_projects {
            self.last_error = Some(format!(
                "Cannot uninstall {} {version}: stop running projects first.",
                runtime.display_name()
            ));
            self.last_notice = None;
            return false;
        }

        let outcome = {
            let Some(manager) = downloads.manager() else {
                self.last_error = Some("Runtime manager is unavailable.".to_string());
                self.last_notice = None;
                return false;
            };

            manager.uninstall_runtime(runtime, version, projects)
        };

        match outcome {
            Ok(outcome) => {
                downloads.clear_job(runtime, version);
                self.last_notice = Some(format!(
                    "Uninstalled {} {} (reclaimed {}).",
                    runtime.display_name(),
                    version,
                    format_bytes(outcome.reclaimed_bytes)
                ));
                self.last_error = None;
                self.refresh(downloads, projects);
                true
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                self.last_notice = None;
                false
            }
        }
    }

    /// Renders the Runtime Manager tab inside `ui`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        downloads: &mut RuntimeDownloadController,
        projects: &[Project],
        lifecycle: &ProjectLifecycleController,
    ) {
        if let Some(err) = downloads.init_error() {
            ui.colored_label(
                egui::Color32::from_rgb(218, 54, 51),
                format!("Runtime manager unavailable: {err}"),
            );
            return;
        }

        let current_fingerprint = build_projects_fingerprint(projects);

        if self.dirty || current_fingerprint != self.last_projects_fingerprint {
            self.refresh(downloads, projects);
        }

        let has_running_projects = lifecycle.has_running_projects();
        let mut refresh_requested = false;
        let mut install_request: Option<(RuntimeKind, String)> = None;
        let mut uninstall_request: Option<(RuntimeKind, String)> = None;

        ui.horizontal(|ui| {
            ui.heading("Runtimes");
            ui.separator();
            ui.small(format!(
                "{} installed | {} on disk",
                self.installed_count(),
                format_bytes(self.total_disk_usage_bytes())
            ));

            if let Some(target) = downloads.target() {
                ui.separator();
                ui.small(format!("Target: {target}"));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Refresh Disk Usage").clicked() {
                    refresh_requested = true;
                }
            });
        });

        ui.add_space(6.0);

        if let Some(notice) = &self.last_notice {
            ui.colored_label(egui::Color32::from_rgb(46, 160, 67), notice);
            ui.add_space(4.0);
        }

        if let Some(err) = &self.last_error {
            ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
            ui.add_space(4.0);
        }

        downloads.render_active_jobs(ui);

        egui::ScrollArea::vertical()
            .id_salt("phlox_runtimes_scroll")
            .show(ui, |ui| {
                for section in RuntimeSection::ALL {
                    render_section_group(
                        ui,
                        section,
                        &self.entries,
                        downloads,
                        has_running_projects,
                        &mut install_request,
                        &mut uninstall_request,
                    );
                    ui.add_space(8.0);
                }
            });

        if refresh_requested {
            self.refresh(downloads, projects);
        }

        if let Some((runtime, version)) = install_request {
            self.last_error = None;
            self.last_notice = None;
            downloads.start_install(runtime, version);
        }

        if let Some((runtime, version)) = uninstall_request {
            self.uninstall(runtime, &version, downloads, projects, has_running_projects);
        }
    }
}

impl Default for RuntimesPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders one categorized runtime section card (e.g., PHP, Databases, Composer, Core & Tools).
fn render_section_group(
    ui: &mut egui::Ui,
    section: RuntimeSection,
    entries: &[RuntimeVersionInfo],
    downloads: &RuntimeDownloadController,
    has_running_projects: bool,
    install_request: &mut Option<(RuntimeKind, String)>,
    uninstall_request: &mut Option<(RuntimeKind, String)>,
) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.strong(section.title());
        ui.add_space(4.0);

        for &kind in section.kinds() {
            let matching: Vec<&RuntimeVersionInfo> = entries
                .iter()
                .filter(|entry| entry.runtime == kind)
                .collect();

            if matching.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(kind.display_name());
                    ui.small("No upstream builds available for this platform.");
                });
                continue;
            }

            for entry in matching {
                render_runtime_row(
                    ui,
                    entry,
                    downloads,
                    has_running_projects,
                    install_request,
                    uninstall_request,
                );
            }
        }
    });
}

/// Renders a single runtime version row with install state, disk usage, in-use indicator, and actions.
fn render_runtime_row(
    ui: &mut egui::Ui,
    entry: &RuntimeVersionInfo,
    downloads: &RuntimeDownloadController,
    has_running_projects: bool,
    install_request: &mut Option<(RuntimeKind, String)>,
    uninstall_request: &mut Option<(RuntimeKind, String)>,
) {
    let is_downloading = downloads.is_downloading(entry.runtime, &entry.version);
    let block_reason =
        RuntimesPanel::uninstall_block_reason(entry, is_downloading, has_running_projects);

    ui.horizontal(|ui| {
        ui.label(format!(
            "{} {}",
            entry.runtime.display_name(),
            entry.version
        ));
        ui.separator();

        if is_downloading {
            let phase_label = downloads
                .progress(entry.runtime, &entry.version)
                .map(|progress| progress.phase.label())
                .unwrap_or("Downloading");
            ui.colored_label(egui::Color32::from_rgb(56, 139, 253), phase_label);
        } else if entry.installed {
            ui.colored_label(egui::Color32::from_rgb(46, 160, 67), "Installed");
        } else {
            ui.small("Not Installed");
        }

        ui.separator();

        if entry.installed {
            ui.small(format_bytes(entry.disk_usage_bytes));
        } else {
            ui.small("-");
        }

        ui.separator();

        render_in_use_badge(ui, entry, has_running_projects);

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_downloading {
                ui.add_enabled(false, egui::Button::new("Installing...").small());
            } else if entry.installed {
                let can_uninstall = block_reason.is_none();
                let mut button =
                    ui.add_enabled(can_uninstall, egui::Button::new("Uninstall").small());

                if let Some(reason) = &block_reason {
                    button = button.on_disabled_hover_text(reason);
                }

                if can_uninstall && button.clicked() {
                    *uninstall_request = Some((entry.runtime, entry.version.clone()));
                }
            } else if entry.available_in_catalog {
                let label = if downloads
                    .failed_download_error(entry.runtime, &entry.version)
                    .is_some()
                {
                    "Retry"
                } else {
                    "Install"
                };

                if ui.small_button(label).clicked() {
                    *install_request = Some((entry.runtime, entry.version.clone()));
                }
            }
        });
    });
}

/// Renders the project usage indicator for a runtime version row.
fn render_in_use_badge(ui: &mut egui::Ui, entry: &RuntimeVersionInfo, has_running_projects: bool) {
    let count = entry.referencing_projects.len();

    if count > 0 {
        let label = format!(
            "In use by {count} project{}",
            if count == 1 { "" } else { "s" }
        );
        let response = ui.colored_label(egui::Color32::from_rgb(210, 153, 34), label);
        response.on_hover_text(format_project_ref_list(&entry.referencing_projects));
        return;
    }

    if matches!(entry.runtime, RuntimeKind::Caddy | RuntimeKind::Httpd)
        && has_running_projects
        && entry.installed
    {
        ui.colored_label(
            egui::Color32::from_rgb(210, 153, 34),
            "In use by running sites",
        );
        return;
    }

    if entry.installed {
        ui.small("Unused");
    }
}

/// Formats a comma-separated list of project names from [`RuntimeProjectRef`] entries.
fn format_project_ref_list(refs: &[RuntimeProjectRef]) -> String {
    refs.iter()
        .map(|project_ref| project_ref.project_name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Builds a lightweight fingerprint of project runtime assignments for cache invalidation.
fn build_projects_fingerprint(projects: &[Project]) -> Vec<ProjectRuntimeFingerprint> {
    projects
        .iter()
        .map(|project| {
            (
                project.id,
                project.php_version.clone(),
                project.db_engine.clone(),
                project.db_version.clone(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{composer_phar_path, DbEngine, RuntimeCatalog, RuntimeManager};

    use super::*;

    static PANEL_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temporary runtimes root for Runtime Manager UI tests.
    fn temp_runtimes_root(label: &str) -> PathBuf {
        let id = PANEL_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-runtimes-panel-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Builds a sample registered [`Project`] referencing the given PHP and optional DB versions.
    fn sample_project(
        id: i64,
        name: &str,
        php_version: &str,
        db_engine: Option<DbEngine>,
        db_version: Option<&str>,
    ) -> Project {
        Project {
            id,
            name: name.to_string(),
            slug: name.to_ascii_lowercase().replace(' ', "-"),
            domain: format!("{}.test", name.to_ascii_lowercase().replace(' ', "-")),
            protocol: "http".to_string(),
            root_path: PathBuf::from(format!("/tmp/{name}")),
            public_subfolder: Some("public".to_string()),
            php_version: php_version.to_string(),
            db_engine: db_engine.map(|engine| engine.as_str().to_string()),
            db_version: db_version.map(str::to_string),
            db_name: db_engine.map(|_| format!("db_{id}")),
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn refresh_reports_installed_disk_usage_and_project_usage_and_guards_uninstall() {
        let root = temp_runtimes_root("state");
        let php_84 = root.join("php/8.4.23");
        let php_82 = root.join("php/8.2.32");
        let caddy_dir = root.join("caddy/2.11.9");
        let composer_dir = root.join("composer/2.11.3");

        fs::create_dir_all(&php_84).expect("create php 8.4");
        fs::write(php_84.join("php"), vec![0u8; 2048]).expect("write php 8.4 cli");
        fs::write(php_84.join("php-fpm"), vec![0u8; 1024]).expect("write php 8.4 fpm");

        fs::create_dir_all(&php_82).expect("create php 8.2");
        fs::write(php_82.join("php"), vec![0u8; 4096]).expect("write php 8.2 cli");
        fs::write(php_82.join("php-fpm"), vec![0u8; 4096]).expect("write php 8.2 fpm");

        fs::create_dir_all(&caddy_dir).expect("create caddy");
        fs::write(caddy_dir.join("caddy"), vec![0u8; 512]).expect("write caddy");

        fs::create_dir_all(&composer_dir).expect("create composer");
        fs::write(composer_dir.join("composer.phar"), vec![0u8; 1536]).expect("write composer");
        #[cfg(unix)]
        std::os::unix::fs::symlink("2.11.3/composer.phar", composer_phar_path(&root))
            .expect("link composer");
        #[cfg(not(unix))]
        fs::copy(
            composer_dir.join("composer.phar"),
            composer_phar_path(&root),
        )
        .expect("copy composer");

        let catalog = RuntimeCatalog::embedded().expect("embedded catalog");
        let manager = RuntimeManager::new(root.clone(), catalog);
        let mut downloads =
            RuntimeDownloadController::from_manager(manager, "macos-aarch64".to_string());
        let projects = vec![sample_project(1, "Storefront", "8.4.23", None, None)];

        let mut panel = RuntimesPanel::new();
        panel.refresh(&downloads, &projects);

        assert_eq!(panel.installed_count(), 4);
        assert_eq!(panel.total_disk_usage_bytes(), 3072 + 8192 + 512 + 1536);

        let php84_entry = panel
            .entries()
            .iter()
            .find(|e| e.runtime == RuntimeKind::Php && e.version == "8.4.23")
            .expect("php 8.4 entry");
        assert!(
            RuntimesPanel::uninstall_block_reason(php84_entry, false, false)
                .as_deref()
                .is_some_and(|reason| reason.contains("Storefront"))
        );

        let caddy_entry = panel
            .entries()
            .iter()
            .find(|e| e.runtime == RuntimeKind::Caddy && e.version == "2.11.9")
            .expect("caddy entry");
        assert!(RuntimesPanel::uninstall_block_reason(caddy_entry, false, true).is_some());
        assert!(RuntimesPanel::uninstall_block_reason(caddy_entry, false, false).is_none());

        // Attempting to uninstall in-use PHP 8.4.23 fails cleanly and preserves files.
        assert!(!panel.uninstall(RuntimeKind::Php, "8.4.23", &mut downloads, &projects, false));
        assert!(panel.last_error().is_some());
        assert!(php_84.is_dir());

        // Attempting to uninstall Caddy while projects are running is blocked cleanly.
        assert!(!panel.uninstall(
            RuntimeKind::Caddy,
            "2.11.9",
            &mut downloads,
            &projects,
            true
        ));
        assert!(panel
            .last_error()
            .is_some_and(|err| err.contains("stop running projects")));
        assert!(caddy_dir.is_dir());

        // Uninstalling unused PHP 8.2.32 succeeds, deletes dir, and updates totals.
        assert!(panel.uninstall(RuntimeKind::Php, "8.2.32", &mut downloads, &projects, false));
        assert!(!php_82.exists());
        assert!(panel
            .last_notice()
            .is_some_and(|msg| msg.contains("Uninstalled PHP 8.2.32") && msg.contains("8.0 KB")));
        assert_eq!(panel.installed_count(), 3);
        assert_eq!(panel.total_disk_usage_bytes(), 3072 + 512 + 1536);

        // Uninstalling unused Composer 2.11.3 succeeds and removes composer.phar link.
        assert!(panel.uninstall(
            RuntimeKind::Composer,
            "2.11.3",
            &mut downloads,
            &projects,
            false
        ));
        assert!(!composer_dir.exists());
        assert!(fs::symlink_metadata(composer_phar_path(&root)).is_err());
        assert_eq!(panel.installed_count(), 2);

        let _ = fs::remove_dir_all(&root);
    }
}
