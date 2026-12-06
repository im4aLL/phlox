//! Runtime Manager view for inspecting, installing, and uninstalling managed Phlox runtimes.

use eframe::egui;
use phlox_core::{CustomPhpRuntime, Project, RuntimeKind, RuntimeProjectRef, RuntimeVersionInfo};

use crate::project_actions::ProjectLifecycleController;
use crate::runtime_downloads::{format_bytes, RuntimeDownloadController};
use crate::theme::{self, StatusTone};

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

/// Editable form state for adding a custom PHP runtime archive URL (e.g. PHP 7.4 or 5.6).
#[derive(Debug, Clone, Default)]
struct CustomPhpFormState {
    open: bool,
    version: String,
    cli_url: String,
    fpm_url: String,
    cli_sha256: String,
    fpm_sha256: String,
}

/// State and `egui` renderer for the dedicated Runtime Manager tab.
pub struct RuntimesPanel {
    entries: Vec<RuntimeVersionInfo>,
    dirty: bool,
    catalog_changed: bool,
    last_projects_fingerprint: Vec<ProjectRuntimeFingerprint>,
    last_notice: Option<String>,
    last_error: Option<String>,
    custom_php_form: CustomPhpFormState,
}

impl RuntimesPanel {
    /// Creates a new [`RuntimesPanel`] scheduled to inspect runtimes on first render.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            dirty: true,
            catalog_changed: false,
            last_projects_fingerprint: Vec::new(),
            last_notice: None,
            last_error: None,
            custom_php_form: CustomPhpFormState::default(),
        }
    }

    /// Returns `true` once if custom PHP URLs were added or removed since the previous check.
    pub fn take_catalog_changed_flag(&mut self) -> bool {
        std::mem::take(&mut self.catalog_changed)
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
            theme::alert_banner(
                ui,
                StatusTone::Danger,
                &format!("Runtime manager unavailable: {err}"),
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
        let mut remove_custom_php_request: Option<String> = None;
        let mut submit_custom_php: Option<bool> = None;

        let subtitle = match downloads.target() {
            Some(target) => format!(
                "{} installed  |  {} on disk  |  {target}",
                self.installed_count(),
                format_bytes(self.total_disk_usage_bytes())
            ),
            None => format!(
                "{} installed  |  {} on disk",
                self.installed_count(),
                format_bytes(self.total_disk_usage_bytes())
            ),
        };

        theme::page_header(ui, "Runtimes", &subtitle, |ui| {
            if ui.button("Refresh").clicked() {
                refresh_requested = true;
            }

            let toggle_label = if self.custom_php_form.open {
                "Close Custom PHP"
            } else {
                "+ Custom PHP URL"
            };

            if theme::primary_button(ui, toggle_label).clicked() {
                self.custom_php_form.open = !self.custom_php_form.open;
            }
        });

        if self.custom_php_form.open {
            render_custom_php_form(ui, &mut self.custom_php_form, &mut submit_custom_php);
            ui.add_space(10.0);
        }

        if let Some(notice) = &self.last_notice {
            theme::alert_banner(ui, StatusTone::Success, notice);
        }

        if let Some(err) = &self.last_error {
            theme::alert_banner(ui, StatusTone::Danger, err);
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
                        &mut remove_custom_php_request,
                    );
                    ui.add_space(8.0);
                }
            });

        if let Some(install_now) = submit_custom_php {
            let entry = CustomPhpRuntime {
                version: self.custom_php_form.version.clone(),
                cli_url: self.custom_php_form.cli_url.clone(),
                fpm_url: (!self.custom_php_form.fpm_url.trim().is_empty())
                    .then(|| self.custom_php_form.fpm_url.clone()),
                cli_sha256: (!self.custom_php_form.cli_sha256.trim().is_empty())
                    .then(|| self.custom_php_form.cli_sha256.clone()),
                fpm_sha256: (!self.custom_php_form.fpm_sha256.trim().is_empty())
                    .then(|| self.custom_php_form.fpm_sha256.clone()),
            };

            match downloads.add_custom_php_runtime(entry) {
                Ok(version) => {
                    self.custom_php_form = CustomPhpFormState::default();
                    self.catalog_changed = true;
                    self.last_error = None;
                    self.last_notice = Some(format!(
                        "Added custom PHP {version}.{}",
                        if install_now {
                            " Starting download..."
                        } else {
                            ""
                        }
                    ));
                    self.refresh(downloads, projects);

                    if install_now {
                        downloads.start_install(RuntimeKind::Php, version);
                    }
                }
                Err(err) => {
                    self.last_error = Some(err);
                    self.last_notice = None;
                }
            }
        }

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

        if let Some(version) = remove_custom_php_request {
            match downloads.remove_custom_php_runtime(&version) {
                Ok(()) => {
                    self.catalog_changed = true;
                    self.last_error = None;
                    self.last_notice = Some(format!("Removed custom PHP {version} URL."));
                    self.refresh(downloads, projects);
                }
                Err(err) => {
                    self.last_error = Some(err);
                    self.last_notice = None;
                }
            }
        }
    }
}

impl Default for RuntimesPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders the inline form for registering a custom PHP runtime archive URL (e.g. PHP 7.4 or 5.6).
fn render_custom_php_form(
    ui: &mut egui::Ui,
    form: &mut CustomPhpFormState,
    submit_custom_php: &mut Option<bool>,
) {
    let p = theme::palette(ui);

    theme::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_heading(ui, "Add Custom PHP Runtime by URL (e.g. PHP 7.4, 7.3, 5.6)");
        theme::muted_label(
            ui,
            "Provide a .tar.gz, .tar.xz, or .zip archive containing `php` and `php-fpm`. Leave the PHP-FPM URL blank if the CLI archive contains both binaries.",
        );
        ui.add_space(8.0);

        egui::Grid::new("phlox_custom_php_form_grid")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                ui.label("Version:");
                ui.add(
                    egui::TextEdit::singleline(&mut form.version)
                        .hint_text("e.g. 7.4.33 or 5.6.40")
                        .desired_width(220.0),
                );
                ui.end_row();

                ui.label("PHP CLI Archive URL:");
                ui.add(
                    egui::TextEdit::singleline(&mut form.cli_url)
                        .hint_text("https://example.com/php-7.4.33-cli.tar.gz")
                        .desired_width(440.0),
                );
                ui.end_row();

                ui.label("PHP-FPM Archive URL (optional):");
                ui.add(
                    egui::TextEdit::singleline(&mut form.fpm_url)
                        .hint_text("Leave blank if CLI archive includes both php and php-fpm")
                        .desired_width(440.0),
                );
                ui.end_row();

                ui.label("CLI SHA-256 (optional):");
                ui.add(
                    egui::TextEdit::singleline(&mut form.cli_sha256)
                        .hint_text("64-char hex digest (optional)")
                        .desired_width(440.0),
                );
                ui.end_row();

                ui.label("FPM SHA-256 (optional):");
                ui.add(
                    egui::TextEdit::singleline(&mut form.fpm_sha256)
                        .hint_text("64-char hex digest (optional)")
                        .desired_width(440.0),
                );
                ui.end_row();
            });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if theme::primary_button(ui, "Add & Install").clicked() {
                *submit_custom_php = Some(true);
            }
            if ui.button("Add to List").clicked() {
                *submit_custom_php = Some(false);
            }
            if ui.button("Cancel").clicked() {
                *form = CustomPhpFormState::default();
            }
        });
    });
}

/// Renders one categorized runtime section card (e.g., PHP, Databases, Composer, Core & Tools).
#[allow(clippy::too_many_arguments)]
fn render_section_group(
    ui: &mut egui::Ui,
    section: RuntimeSection,
    entries: &[RuntimeVersionInfo],
    downloads: &RuntimeDownloadController,
    has_running_projects: bool,
    install_request: &mut Option<(RuntimeKind, String)>,
    uninstall_request: &mut Option<(RuntimeKind, String)>,
    remove_custom_php_request: &mut Option<String>,
) {
    let p = theme::palette(ui);

    theme::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_heading(ui, section.title());
        ui.add_space(6.0);

        for &kind in section.kinds() {
            let matching: Vec<&RuntimeVersionInfo> = entries
                .iter()
                .filter(|entry| entry.runtime == kind)
                .collect();

            if matching.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(kind.display_name());
                    theme::muted_label(ui, "No upstream builds available for this platform.");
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
                    remove_custom_php_request,
                );
                ui.add_space(2.0);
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
    remove_custom_php_request: &mut Option<String>,
) {
    let p = theme::palette(ui);
    let is_downloading = downloads.is_downloading(entry.runtime, &entry.version);
    let is_custom_php = entry.runtime == RuntimeKind::Php
        && downloads.is_custom_php_version(&entry.version);
    let block_reason =
        RuntimesPanel::uninstall_block_reason(entry, is_downloading, has_running_projects);

    ui.horizontal(|ui| {
        let dot_tone = if is_downloading {
            StatusTone::Info
        } else if entry.installed {
            StatusTone::Success
        } else {
            StatusTone::Neutral
        };
        theme::status_dot(ui, dot_tone, 3.5);

        let name_color = if entry.installed {
            p.text_primary
        } else {
            p.text_secondary
        };
        ui.label(
            egui::RichText::new(format!(
                "{} {}",
                entry.runtime.display_name(),
                entry.version
            ))
            .size(13.0)
            .strong()
            .color(name_color),
        );

        if is_custom_php {
            theme::tag_pill(ui, "Custom URL");
        }

        if is_downloading {
            let phase_label = downloads
                .progress(entry.runtime, &entry.version)
                .map(|progress| progress.phase.label())
                .unwrap_or("Downloading");
            theme::status_badge(ui, phase_label, StatusTone::Info);
        } else if entry.installed {
            theme::meta_separator(ui);
            theme::muted_label(ui, format_bytes(entry.disk_usage_bytes));
        }

        render_in_use_badge(ui, entry, has_running_projects);

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_downloading {
                ui.add_enabled_ui(false, |ui| theme::compact_button(ui, "Installing..."));
            } else if entry.installed {
                let can_uninstall = block_reason.is_none();
                let mut button = ui
                    .add_enabled_ui(can_uninstall, |ui| theme::compact_button(ui, "Uninstall"))
                    .inner;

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

                if theme::tonal_button(ui, label, StatusTone::Accent).clicked() {
                    *install_request = Some((entry.runtime, entry.version.clone()));
                }

                if is_custom_php
                    && entry.referencing_projects.is_empty()
                    && theme::ghost_danger_button(ui, "Remove URL").clicked()
                {
                    *remove_custom_php_request = Some(entry.version.clone());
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
        let response = theme::status_badge(ui, &label, StatusTone::Warning);
        response.on_hover_text(format_project_ref_list(&entry.referencing_projects));
        return;
    }

    if matches!(entry.runtime, RuntimeKind::Caddy | RuntimeKind::Httpd)
        && has_running_projects
        && entry.installed
    {
        theme::status_badge(ui, "In use by running sites", StatusTone::Warning);
        return;
    }

    if entry.installed {
        theme::muted_label(ui, "Unused");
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
