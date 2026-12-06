//! Logs view for inspecting, refreshing, copying, revealing, and clearing per-project PHP error
//! logs and managed service diagnostic logs (`caddy`, `httpd`, `php-fpm`, `mysqld`, `postgres`,
//! `phloxd`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use eframe::egui;
use phlox_core::{
    clear_log, list_log_sources, read_log_tail, resolve_phlox_dir, LogCategory, LogSource, LogTail,
    Project, DEFAULT_LOG_TAIL_MAX_BYTES, DEFAULT_LOG_TAIL_MAX_LINES,
};

use crate::php_ini::reveal_command_for_path;
use crate::runtime_downloads::format_bytes;
use crate::theme::{self, StatusTone};

/// Automatic refresh interval while the Logs tab is visible and auto-refresh is enabled.
const LOG_AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Width of the left log-source selector sidebar in logical pixels.
const SIDEBAR_WIDTH: f32 = 240.0;

/// State and `egui` renderer for the dedicated Logs tab.
pub struct LogsPanel {
    phlox_dir: Option<PathBuf>,
    init_error: Option<String>,
    sources: Vec<LogSource>,
    selected_key: Option<(LogCategory, String)>,
    tail: LogTail,
    auto_refresh: bool,
    dirty: bool,
    last_refresh: Instant,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl LogsPanel {
    /// Initializes [`LogsPanel`] rooted at the resolved Phlox data directory (`~/.phlox`).
    pub fn open_default() -> Self {
        match resolve_phlox_dir(None) {
            Ok(dir) => Self::with_phlox_dir(dir),
            Err(err) => Self::with_error(err.to_string()),
        }
    }

    /// Initializes [`LogsPanel`] rooted at an explicit `phlox_dir`.
    pub fn with_phlox_dir(phlox_dir: PathBuf) -> Self {
        Self {
            phlox_dir: Some(phlox_dir),
            init_error: None,
            sources: Vec::new(),
            selected_key: None,
            tail: empty_tail(),
            auto_refresh: true,
            dirty: true,
            last_refresh: Instant::now(),
            last_notice: None,
            last_error: None,
        }
    }

    /// Initializes [`LogsPanel`] in an error state when `~/.phlox` could not be resolved.
    pub fn with_error(error: String) -> Self {
        Self {
            phlox_dir: None,
            init_error: Some(error),
            sources: Vec::new(),
            selected_key: None,
            tail: empty_tail(),
            auto_refresh: true,
            dirty: false,
            last_refresh: Instant::now(),
            last_notice: None,
            last_error: None,
        }
    }

    /// Marks the log list and viewer content stale so the next render reloads from disk.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Returns all currently discovered project and service log sources.
    pub fn sources(&self) -> &[LogSource] {
        &self.sources
    }

    /// Returns the currently selected [`LogSource`], if any.
    pub fn selected_source(&self) -> Option<&LogSource> {
        let (category, id) = self.selected_key.as_ref()?;

        self.sources
            .iter()
            .find(|source| source.category == *category && source.id == *id)
    }

    /// Returns the loaded [`LogTail`] snapshot for the currently selected log.
    pub fn tail(&self) -> &LogTail {
        &self.tail
    }

    /// Returns the latest informational or success banner message, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Returns the latest error banner message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Re-scans available project and service log files and reloads the active log tail.
    pub fn refresh(&mut self, projects: &[Project]) {
        self.dirty = false;
        self.last_refresh = Instant::now();

        let Some(phlox_dir) = &self.phlox_dir else {
            self.sources.clear();
            self.tail = empty_tail();
            return;
        };

        self.sources = list_log_sources(phlox_dir, projects);

        let selection_valid = self.selected_source().is_some();

        if !selection_valid {
            self.selected_key = self
                .sources
                .first()
                .map(|source| (source.category, source.id.clone()));
        }

        self.reload_selected_tail();
    }

    /// Selects a specific project or service log source and immediately reloads its tail.
    pub fn select_source(&mut self, category: LogCategory, id: impl Into<String>) {
        self.selected_key = Some((category, id.into()));
        self.last_notice = None;
        self.last_error = None;
        self.reload_selected_tail();
    }

    /// Truncates the currently selected log file and deletes all rotated backups, then refreshes.
    pub fn clear_selected_log(&mut self, projects: &[Project]) {
        let Some(source) = self.selected_source().cloned() else {
            self.last_notice = None;
            self.last_error = Some("No log file is currently selected.".to_string());
            return;
        };

        match clear_log(&source.path) {
            Ok(()) => {
                self.last_error = None;
                self.last_notice = Some(format!("Cleared log for {}.", source.label));
                self.refresh(projects);
            }
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!("Failed to clear {}: {err}", source.label));
            }
        }
    }

    /// Copies the currently displayed log text (or the file path if empty) to the clipboard.
    pub fn copy_selected_log(&mut self, ctx: &egui::Context) {
        let Some(source) = self.selected_source().cloned() else {
            self.last_notice = None;
            self.last_error = Some("No log file is currently selected.".to_string());
            return;
        };

        if self.tail.content.is_empty() {
            ctx.copy_text(source.path.display().to_string());
            self.last_error = None;
            self.last_notice = Some(format!(
                "Log is empty; copied path ({}) to clipboard.",
                source.path.display()
            ));
        } else {
            ctx.copy_text(self.tail.content.clone());
            self.last_error = None;
            self.last_notice = Some(format!(
                "Copied {} log content ({} lines) to clipboard.",
                source.label, self.tail.line_count
            ));
        }
    }

    /// Reveals the selected log file (or its parent directory if not yet created) in the OS file manager.
    pub fn reveal_selected_log(&mut self) {
        let Some(source) = self.selected_source().cloned() else {
            self.last_notice = None;
            self.last_error = Some("No log file is currently selected.".to_string());
            return;
        };

        let target = if source.path.exists() {
            source.path.clone()
        } else if let Some(parent) = source.path.parent() {
            let _ = fs::create_dir_all(parent);
            parent.to_path_buf()
        } else {
            source.path.clone()
        };

        match launch_file_manager(&target) {
            Ok(()) => {
                self.last_error = None;
                self.last_notice = Some(format!("Revealed {}.", target.display()));
            }
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!("Failed to reveal {}: {err}", target.display()));
            }
        }
    }

    /// Renders the Logs view with selector sidebar, metadata header, actions, and monospace viewer.
    pub fn show(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, projects: &[Project]) {
        if let Some(err) = &self.init_error {
            theme::alert_banner(ui, StatusTone::Danger, &format!("Logs unavailable: {err}"));
            return;
        }

        if self.dirty
            || (self.auto_refresh && self.last_refresh.elapsed() >= LOG_AUTO_REFRESH_INTERVAL)
        {
            self.refresh(projects);
        }

        let has_selection = self.selected_source().is_some();
        let mut clear_clicked = false;
        let mut reveal_clicked = false;
        let mut copy_clicked = false;
        let mut refresh_clicked = false;

        theme::page_header(
            ui,
            "Logs",
            "Inspect per-project PHP error logs and service diagnostics",
            |ui| {
                if ui
                    .add_enabled(has_selection, egui::Button::new("Clear Log"))
                    .clicked()
                {
                    clear_clicked = true;
                }

                if ui
                    .add_enabled(has_selection, egui::Button::new("Reveal"))
                    .clicked()
                {
                    reveal_clicked = true;
                }

                if ui
                    .add_enabled(has_selection, egui::Button::new("Copy"))
                    .clicked()
                {
                    copy_clicked = true;
                }

                if ui.button("Refresh").clicked() {
                    refresh_clicked = true;
                }

                ui.checkbox(&mut self.auto_refresh, "Auto-refresh");
            },
        );

        if clear_clicked {
            self.clear_selected_log(projects);
        }
        if reveal_clicked {
            self.reveal_selected_log();
        }
        if copy_clicked {
            self.copy_selected_log(ctx);
        }
        if refresh_clicked {
            self.refresh(projects);
        }

        if let Some(notice) = &self.last_notice {
            theme::alert_banner(ui, StatusTone::Success, notice);
        }

        if let Some(err) = &self.last_error {
            theme::alert_banner(ui, StatusTone::Danger, err);
        }

        let p = theme::palette(ui);
        let available_height = ui.available_height().max(260.0);
        let mut next_selection: Option<(LogCategory, String)> = None;

        ui.horizontal_top(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(SIDEBAR_WIDTH, (available_height - 28.0).max(200.0)),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("phlox_logs_sidebar")
                            .show(ui, |ui| {
                                self.render_source_group(
                                    ui,
                                    "PROJECT PHP LOGS",
                                    LogCategory::Project,
                                    &mut next_selection,
                                );

                                ui.add_space(14.0);

                                self.render_source_group(
                                    ui,
                                    "SERVICE LOGS",
                                    LogCategory::Service,
                                    &mut next_selection,
                                );
                            });
                    },
                );
            });

            ui.add_space(10.0);

            theme::card_frame(p).show(ui, |ui| {
                ui.set_min_size(egui::vec2(
                    ui.available_width().max(220.0),
                    (available_height - 28.0).max(200.0),
                ));
                ui.vertical(|ui| {
                    self.render_log_viewer(ui);
                });
            });
        });

        if let Some((category, id)) = next_selection {
            self.select_source(category, id);
        }
    }

    /// Renders one category group of selectable log entries inside the left sidebar.
    fn render_source_group(
        &self,
        ui: &mut egui::Ui,
        heading: &str,
        category: LogCategory,
        next_selection: &mut Option<(LogCategory, String)>,
    ) {
        let p = theme::palette(ui);
        ui.label(
            egui::RichText::new(heading)
                .size(10.5)
                .strong()
                .color(p.text_muted),
        );
        ui.add_space(6.0);

        let group_sources: Vec<&LogSource> = self
            .sources
            .iter()
            .filter(|source| source.category == category)
            .collect();

        if group_sources.is_empty() {
            theme::muted_label(ui, "No logs available yet.");
            return;
        }

        for source in group_sources {
            let is_selected = self
                .selected_key
                .as_ref()
                .is_some_and(|(cat, id)| *cat == source.category && *id == source.id);

            let size_badge = (source.size_bytes > 0).then(|| format_bytes(source.size_bytes));
            if theme::sidebar_nav_button(
                ui,
                &source.label,
                is_selected,
                size_badge
                    .as_deref()
                    .map(|text| (text, StatusTone::Neutral)),
            )
            .clicked()
            {
                *next_selection = Some((source.category, source.id.clone()));
            }
        }
    }

    /// Renders the selected log's metadata strip and scrollable monospace content viewer.
    fn render_log_viewer(&self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);

        let Some(source) = self.selected_source() else {
            theme::muted_label(
                ui,
                "Select a project or service log on the left to inspect its output.",
            );
            return;
        };

        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&source.label)
                    .size(14.5)
                    .strong()
                    .color(p.text_primary),
            );
            theme::tag_pill(ui, &format_bytes(source.size_bytes));

            if source.total_bytes > source.size_bytes {
                theme::muted_label(
                    ui,
                    format!("Total with backups: {}", format_bytes(source.total_bytes)),
                );
            }

            if self.tail.truncated {
                theme::status_badge(
                    ui,
                    &format!("Last {} lines", self.tail.line_count),
                    StatusTone::Warning,
                );
            }
        });

        theme::muted_label(ui, source.path.display().to_string());
        ui.add_space(8.0);

        if self.tail.content.is_empty() {
            let empty_msg = if source.exists {
                "Log file is currently empty."
            } else {
                "No log file created yet. Output will appear here once entries are written."
            };
            theme::muted_label(ui, empty_msg);
            return;
        }

        let mut display_text = self.tail.content.as_str();

        egui::ScrollArea::both()
            .id_salt("phlox_logs_viewer")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut display_text)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .frame(true),
                );
            });
    }

    /// Reads the bounded tail of the currently selected log file into `self.tail`.
    fn reload_selected_tail(&mut self) {
        let Some(path) = self.selected_source().map(|source| source.path.clone()) else {
            self.tail = empty_tail();
            return;
        };

        match read_log_tail(
            &path,
            DEFAULT_LOG_TAIL_MAX_BYTES,
            DEFAULT_LOG_TAIL_MAX_LINES,
        ) {
            Ok(tail) => {
                self.tail = tail;
            }
            Err(err) => {
                self.tail = empty_tail();
                self.last_error = Some(format!("Failed to read {}: {err}", path.display()));
            }
        }
    }
}

/// Returns an empty [`LogTail`] value.
fn empty_tail() -> LogTail {
    LogTail {
        content: String::new(),
        file_size_bytes: 0,
        truncated: false,
        line_count: 0,
    }
}

/// Spawns the platform file manager to reveal `path` without blocking the GUI thread.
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
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{
        append_log_line, caddy_log_path, php_fpm_log_path, project_error_log_path,
        rotate_log_if_needed, rotated_backup_path, LogRotationPolicy,
    };

    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates an isolated temporary `~/.phlox` directory for [`LogsPanel`] unit tests.
    fn temp_phlox_dir(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-logs-panel-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp phlox dir");
        dir
    }

    /// Constructs a sample [`Project`] for UI state tests.
    fn sample_project(id: i64, name: &str, slug: &str) -> Project {
        Project {
            id,
            name: name.to_string(),
            slug: slug.to_string(),
            domain: format!("{slug}.test"),
            protocol: "http".to_string(),
            root_path: PathBuf::from(format!("/tmp/sites/{slug}")),
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            db_engine: None,
            db_version: None,
            db_name: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
        }
    }

    #[test]
    fn switches_between_isolated_project_logs_and_service_logs() {
        let phlox_dir = temp_phlox_dir("switch");
        let projects = vec![
            sample_project(1, "Alpha", "alpha"),
            sample_project(2, "Beta", "beta"),
        ];

        append_log_line(
            &project_error_log_path(&phlox_dir, "alpha"),
            "PHP Fatal error: alpha-only boom",
            LogRotationPolicy::default(),
        )
        .expect("write alpha log");
        append_log_line(
            &project_error_log_path(&phlox_dir, "beta"),
            "PHP Notice: beta-only notice",
            LogRotationPolicy::default(),
        )
        .expect("write beta log");
        append_log_line(
            &caddy_log_path(&phlox_dir),
            "caddy server started",
            LogRotationPolicy::default(),
        )
        .expect("write caddy log");
        append_log_line(
            &php_fpm_log_path(&phlox_dir, "8.4.23"),
            "php-fpm 8.4.23 pool ready",
            LogRotationPolicy::default(),
        )
        .expect("write fpm log");

        let mut panel = LogsPanel::with_phlox_dir(phlox_dir.clone());
        panel.refresh(&projects);

        // Default selection is first project ("alpha") and must NOT contain beta's error.
        let selected = panel.selected_source().expect("default selected source");
        assert_eq!(selected.category, LogCategory::Project);
        assert_eq!(selected.id, "alpha");
        assert!(panel.tail().content.contains("alpha-only boom"));
        assert!(!panel.tail().content.contains("beta-only notice"));

        // Switch to project "beta".
        panel.select_source(LogCategory::Project, "beta");
        assert!(panel.tail().content.contains("beta-only notice"));
        assert!(!panel.tail().content.contains("alpha-only boom"));

        // Switch to service logs ("caddy" and "php-fpm-8.4.23").
        panel.select_source(LogCategory::Service, "caddy");
        assert!(panel.tail().content.contains("caddy server started"));

        panel.select_source(LogCategory::Service, "php-fpm-8.4.23");
        assert!(panel.tail().content.contains("php-fpm 8.4.23 pool ready"));

        let _ = fs::remove_dir_all(&phlox_dir);
    }

    #[test]
    fn clear_selected_log_truncates_active_file_removes_backups_and_updates_ui_state() {
        let phlox_dir = temp_phlox_dir("clear");
        let projects = vec![sample_project(1, "Blog", "blog")];
        let blog_log = project_error_log_path(&phlox_dir, "blog");

        fs::create_dir_all(blog_log.parent().expect("parent")).expect("create project logs dir");
        fs::write(&blog_log, "E".repeat(120)).expect("write oversized log");
        rotate_log_if_needed(&blog_log, LogRotationPolicy::new(50, 2)).expect("rotate");
        append_log_line(
            &blog_log,
            "PHP Warning: newest error",
            LogRotationPolicy::default(),
        )
        .expect("write active");

        assert!(rotated_backup_path(&blog_log, 1).exists());

        let mut panel = LogsPanel::with_phlox_dir(phlox_dir.clone());
        panel.refresh(&projects);
        assert!(panel.tail().content.contains("PHP Warning: newest error"));
        assert!(panel.selected_source().expect("selected").total_bytes > 0);

        panel.clear_selected_log(&projects);

        assert!(panel.tail().content.is_empty());
        assert_eq!(panel.selected_source().expect("selected").size_bytes, 0);
        assert_eq!(panel.selected_source().expect("selected").total_bytes, 0);
        assert!(!rotated_backup_path(&blog_log, 1).exists());
        assert!(panel
            .last_notice()
            .is_some_and(|msg| msg.contains("Cleared log")));
        assert!(panel.last_error().is_none());

        let _ = fs::remove_dir_all(&phlox_dir);
    }
}
