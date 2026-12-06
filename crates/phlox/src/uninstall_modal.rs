//! Clean Uninstall confirmation modal and manual guide viewer for Phlox (`egui`).
//!
//! Displays a 6-step checklist of detected Phlox artifacts, reassures the user that project
//! source files on disk are never deleted, provides a copyable Markdown Clean Uninstall Guide,
//! enforces an explicit confirmation checkbox before executing automated cleanup, and renders
//! a clear completion summary.

use std::path::{Path, PathBuf};

use eframe::egui;
use phlox_core::{
    apply_uninstall_plan_to_root, build_uninstall_plan, execute_uninstall_plan, resolve_phlox_dir,
    resolve_socket_path, CommandRunner, SystemCommandRunner, UninstallChecklistItem,
    UninstallConfig, UninstallPlan, UninstallReport, PROJECT_FILES_PRESERVED_NOTICE,
};

use crate::theme::{self, StatusTone};

/// Color used for positive/safe reassurance and completed steps.
const COLOR_OK: egui::Color32 = egui::Color32::from_rgb(46, 160, 67);

/// Color used for detected items and warnings.
const COLOR_WARN: egui::Color32 = egui::Color32::from_rgb(210, 153, 34);

/// Color used for destructive action warnings and errors.
const COLOR_DANGER: egui::Color32 = egui::Color32::from_rgb(218, 54, 51);

/// High-level action emitted by [`UninstallModal::show`] for [`crate::app::PhloxApp`] to handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UninstallModalAction {
    /// User confirmed and clicked "Run Clean Uninstall"; the app should stop `phloxd` cleanly
    /// and then invoke [`UninstallModal::execute_confirmed_on_host`].
    ExecuteRequested,
    /// User clicked "Quit Phlox" after Clean Uninstall completed.
    QuitRequested,
}

/// State and `egui` modal controller for Clean Uninstall.
pub struct UninstallModal {
    config: UninstallConfig,
    is_open: bool,
    confirmed: bool,
    show_guide: bool,
    plan: Option<UninstallPlan>,
    plan_error: Option<String>,
    report: Option<UninstallReport>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl UninstallModal {
    /// Initializes [`UninstallModal`] targeting the resolved host Phlox directory (`~/.phlox`).
    pub fn open_default() -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let phlox_dir = resolve_phlox_dir(None).unwrap_or_else(|_| home_dir.join(".phlox"));
        let socket_path = resolve_socket_path(None).ok();
        let config = UninstallConfig::from_host_defaults(phlox_dir, home_dir, socket_path);

        Self::with_config(config)
    }

    /// Initializes [`UninstallModal`] with an explicit injectable [`UninstallConfig`].
    pub fn with_config(config: UninstallConfig) -> Self {
        Self {
            config,
            is_open: false,
            confirmed: false,
            show_guide: false,
            plan: None,
            plan_error: None,
            report: None,
            last_notice: None,
            last_error: None,
        }
    }

    /// Opens the Clean Uninstall modal, resets the confirmation checkbox, and refreshes the plan.
    pub fn open(&mut self) {
        self.is_open = true;
        self.confirmed = false;
        self.report = None;
        self.last_notice = None;
        self.last_error = None;
        self.refresh_plan();
    }

    /// Closes the Clean Uninstall modal and resets transient confirmation state.
    pub fn close(&mut self) {
        self.is_open = false;
        self.confirmed = false;
    }

    /// Returns `true` while the Clean Uninstall modal is visible.
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// Returns `true` when the user has checked the explicit confirmation checkbox.
    pub fn is_confirmed(&self) -> bool {
        self.confirmed
    }

    /// Sets the explicit confirmation checkbox state (primarily used in UI state tests).
    pub fn set_confirmed(&mut self, confirmed: bool) {
        self.confirmed = confirmed;
    }

    /// Returns `true` only when the confirmation checkbox is checked, a valid plan exists,
    /// and uninstall has not already completed in this modal session.
    pub fn can_execute(&self) -> bool {
        self.confirmed && self.plan.is_some() && self.report.is_none()
    }

    /// Returns the most recently built [`UninstallPlan`], if available.
    pub fn plan(&self) -> Option<&UninstallPlan> {
        self.plan.as_ref()
    }

    /// Returns the checklist items for the current plan, or an empty vector if planning failed.
    pub fn checklist_items(&self) -> Vec<UninstallChecklistItem> {
        self.plan
            .as_ref()
            .map(UninstallPlan::checklist_items)
            .unwrap_or_default()
    }

    /// Returns the copyable Markdown **Clean Uninstall Guide** for the current plan, if available.
    pub fn manual_guide(&self) -> Option<String> {
        self.plan
            .as_ref()
            .map(UninstallPlan::render_uninstall_guide)
    }

    /// Returns the completion [`UninstallReport`] after Clean Uninstall has finished.
    pub fn report(&self) -> Option<&UninstallReport> {
        self.report.as_ref()
    }

    /// Returns the latest error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Rebuilds the [`UninstallPlan`] from the current [`UninstallConfig`].
    pub fn refresh_plan(&mut self) {
        match build_uninstall_plan(&self.config) {
            Ok(plan) => {
                self.plan = Some(plan);
                self.plan_error = None;
            }
            Err(err) => {
                self.plan = None;
                self.plan_error = Some(err.to_string());
            }
        }
    }

    /// Executes the planned Clean Uninstall on the real host OS using [`SystemCommandRunner`].
    ///
    /// Refuses to execute unless [`Self::can_execute`] is `true`.
    pub fn execute_confirmed_on_host(&mut self) -> bool {
        self.execute_confirmed_with_runner(&SystemCommandRunner)
    }

    /// Executes the planned Clean Uninstall using an injectable [`CommandRunner`].
    ///
    /// Refuses to execute unless [`Self::can_execute`] is `true`.
    pub fn execute_confirmed_with_runner(&mut self, runner: &dyn CommandRunner) -> bool {
        if !self.confirmed {
            self.last_error = Some(
                "Please check the confirmation box before running Clean Uninstall.".to_string(),
            );
            return false;
        }

        let Some(plan) = self.plan.clone() else {
            self.last_error = Some("No uninstall plan is available to execute.".to_string());
            return false;
        };

        match execute_uninstall_plan(&plan, runner) {
            Ok(report) => {
                self.report = Some(report);
                self.confirmed = false;
                self.last_error = None;
                self.last_notice = Some("Clean Uninstall finished successfully.".to_string());
                true
            }
            Err(err) => {
                self.last_error = Some(format!("Clean Uninstall failed: {err}"));
                false
            }
        }
    }

    /// Executes the planned Clean Uninstall non-privileged against an injectable filesystem `root`
    /// and [`CommandRunner`] (intended for automated UI tests).
    ///
    /// Refuses to execute unless [`Self::can_execute`] is `true`.
    pub fn execute_confirmed_to_root(&mut self, root: &Path, runner: &dyn CommandRunner) -> bool {
        if !self.confirmed {
            self.last_error = Some(
                "Please check the confirmation box before running Clean Uninstall.".to_string(),
            );
            return false;
        }

        let Some(plan) = self.plan.clone() else {
            self.last_error = Some("No uninstall plan is available to execute.".to_string());
            return false;
        };

        match apply_uninstall_plan_to_root(root, &plan, runner) {
            Ok(report) => {
                self.report = Some(report);
                self.confirmed = false;
                self.last_error = None;
                self.last_notice = Some("Clean Uninstall finished successfully.".to_string());
                true
            }
            Err(err) => {
                self.last_error = Some(format!("Clean Uninstall failed: {err}"));
                false
            }
        }
    }

    /// Renders the Clean Uninstall `egui` modal window when open and returns an optional action.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<UninstallModalAction> {
        if !self.is_open {
            return None;
        }

        let mut action = None;
        let mut keep_open = self.is_open;
        let mut cancel_clicked = false;

        egui::Window::new("Clean Uninstall Phlox")
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut keep_open)
            .show(ctx, |ui| {
                theme::alert_banner(ui, StatusTone::Success, PROJECT_FILES_PRESERVED_NOTICE);

                if let Some(err) = &self.plan_error {
                    theme::alert_banner(
                        ui,
                        StatusTone::Danger,
                        &format!("Could not inspect uninstall targets: {err}"),
                    );
                }

                if let Some(report) = &self.report {
                    self.render_completion_summary(ui, report, &mut action);
                    return;
                }

                if let Some(plan) = self.plan.clone() {
                    self.render_checklist(ui, &plan);
                    ui.add_space(8.0);
                    self.render_manual_guide_section(ctx, ui, &plan);
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    ui.checkbox(
                        &mut self.confirmed,
                        "I understand this will stop Phlox services and permanently remove ~/.phlox, local DNS/hosts/CA config, and shell PATH entries (project source files are kept).",
                    );

                    if let Some(notice) = &self.last_notice {
                        ui.add_space(4.0);
                        ui.colored_label(COLOR_OK, notice);
                    }

                    if let Some(error) = &self.last_error {
                        ui.add_space(4.0);
                        ui.colored_label(COLOR_DANGER, error);
                    }

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.confirmed = false;
                            cancel_clicked = true;
                        }

                        if ui.button("Refresh").clicked() {
                            self.refresh_plan();
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled_ui(self.can_execute(), |ui| {
                                    theme::danger_button(ui, "Run Clean Uninstall")
                                })
                                .inner
                                .clicked()
                            {
                                action = Some(UninstallModalAction::ExecuteRequested);
                            }
                        });
                    });
                }
            });

        if !keep_open || cancel_clicked {
            self.close();
        }

        action
    }

    /// Renders the 6-item checklist of what Clean Uninstall will remove.
    fn render_checklist(&self, ui: &mut egui::Ui, plan: &UninstallPlan) {
        ui.strong("What will be removed:");
        ui.add_space(4.0);

        theme::subtle_frame(theme::palette(ui)).show(ui, |ui| {
            ui.set_width(ui.available_width());

            for item in plan.checklist_items() {
                ui.horizontal_wrapped(|ui| {
                    let (badge, color) = if item.detected {
                        ("[Detected]", COLOR_WARN)
                    } else {
                        ("[Clean]", COLOR_OK)
                    };

                    ui.colored_label(color, badge);
                    ui.strong(format!("{}. {}", item.step_number, item.title));

                    if item.requires_elevation {
                        ui.small("(requires admin prompt)");
                    }
                });
                ui.small(&item.summary);
                ui.add_space(4.0);
            }
        });
    }

    /// Renders the collapsible, copyable manual Clean Uninstall Guide.
    fn render_manual_guide_section(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        plan: &UninstallPlan,
    ) {
        let guide = plan.render_uninstall_guide();

        ui.horizontal(|ui| {
            let toggle_label = if self.show_guide {
                "Hide Manual Clean Uninstall Guide"
            } else {
                "Show Manual Clean Uninstall Guide"
            };

            if ui.button(toggle_label).clicked() {
                self.show_guide = !self.show_guide;
            }

            if ui.button("Copy Manual Guide").clicked() {
                ctx.copy_text(guide.clone());
                self.last_notice =
                    Some("Copied Clean Uninstall Guide (Markdown) to clipboard.".to_string());
            }
        });

        if self.show_guide {
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("clean_uninstall_guide_scroll")
                .max_height(200.0)
                .show(ui, |ui| {
                    let mut guide_view = guide;
                    ui.add(
                        egui::TextEdit::multiline(&mut guide_view)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                });
        }
    }

    /// Renders the post-uninstall completion summary and Close / Quit buttons.
    fn render_completion_summary(
        &self,
        ui: &mut egui::Ui,
        report: &UninstallReport,
        action: &mut Option<UninstallModalAction>,
    ) {
        ui.colored_label(COLOR_OK, "Clean Uninstall completed.");
        ui.add_space(6.0);

        theme::subtle_frame(theme::palette(ui)).show(ui, |ui| {
            ui.set_width(ui.available_width());

            for step in &report.steps {
                let (badge, color) = if step.completed {
                    ("[OK]", COLOR_OK)
                } else {
                    ("[WARN]", COLOR_WARN)
                };

                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color, badge);
                    ui.strong(format!("{}. {}", step.step_number, step.title));
                });
                ui.small(&step.detail);
                ui.add_space(3.0);
            }

            if !report.warnings.is_empty() {
                ui.add_space(4.0);
                ui.colored_label(COLOR_WARN, "Warnings:");
                for warning in &report.warnings {
                    ui.small(format!("- {warning}"));
                }
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Quit Phlox").clicked() {
                *action = Some(UninstallModalAction::QuitRequested);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{
        apply_shell_path_setup, caddy_local_ca_cert_path, render_macos_resolver_config,
        CaTrustPlatform, SetupError, SetupPlatform, ShellKind, CADDY_LOCAL_AUTHORITY_CN,
        MACOS_RESOLVER_REL_PATH,
    };

    use super::*;

    /// Fake [`CommandRunner`] recording commands for modal state tests.
    struct MockRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl MockRunner {
        /// Creates an empty [`MockRunner`].
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    /// Creates a unique isolated temp directory for modal unit tests.
    fn temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "phlox-uninstall-modal-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn confirmation_gate_blocks_execution_until_checked_and_produces_completion_summary() {
        let ws = temp_dir("gate");
        let sysroot = ws.join("sysroot");
        let home = ws.join("home");
        let phlox_dir = home.join(".phlox");
        fs::create_dir_all(&sysroot).expect("sysroot");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(&phlox_dir).expect("phlox_dir");

        let resolver = sysroot.join(MACOS_RESOLVER_REL_PATH);
        fs::create_dir_all(resolver.parent().unwrap()).expect("resolver dir");
        fs::write(&resolver, render_macos_resolver_config("127.0.0.1", 53535))
            .expect("write resolver");

        let ca_cert = caddy_local_ca_cert_path(&phlox_dir);
        fs::create_dir_all(ca_cert.parent().unwrap()).expect("ca dir");
        fs::write(
            &ca_cert,
            "-----BEGIN CERTIFICATE-----\nFAKE\n-----END CERTIFICATE-----\n",
        )
        .expect("write ca");

        apply_shell_path_setup(&home, ShellKind::Zsh, true).expect("apply zsh path");

        let config = UninstallConfig {
            system_root: sysroot.clone(),
            home_dir: home.clone(),
            phlox_dir: phlox_dir.clone(),
            socket_path: None,
            hosts_path: sysroot.join("etc/hosts"),
            setup_platform: SetupPlatform::MacOs,
            ca_platform: CaTrustPlatform::MacOs,
            certutil_available: false,
        };

        let mut modal = UninstallModal::with_config(config);
        assert!(!modal.is_open());
        assert!(!modal.can_execute());

        modal.open();
        assert!(modal.is_open());
        assert!(!modal.is_confirmed());
        assert!(!modal.can_execute());
        assert_eq!(modal.checklist_items().len(), 6);

        // Unconfirmed execution must be refused and leave files intact.
        let runner = MockRunner::new();
        assert!(!modal.execute_confirmed_to_root(&sysroot, &runner));
        assert!(modal.last_error().is_some());
        assert!(phlox_dir.exists());
        assert!(resolver.exists());
        assert!(runner.calls.borrow().is_empty());

        // Checking confirmation unlocks execution.
        modal.set_confirmed(true);
        assert!(modal.can_execute());

        assert!(modal.execute_confirmed_to_root(&sysroot, &runner));
        assert!(modal.last_error().is_none());
        assert!(!modal.can_execute()); // Disabled again once completed.
        assert!(!phlox_dir.exists());
        assert!(!resolver.exists());

        let report = modal.report().expect("completion report recorded");
        assert!(report.phlox_dir_removed);
        assert_eq!(report.steps.len(), 6);
        assert!(report
            .summary_text()
            .contains(PROJECT_FILES_PRESERVED_NOTICE));

        // Re-opening resets confirmation and report.
        modal.open();
        assert!(!modal.is_confirmed());
        assert!(modal.report().is_none());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn manual_guide_contains_all_six_steps_and_project_preservation_notice() {
        let ws = temp_dir("guide");
        let config = UninstallConfig {
            system_root: ws.join("sysroot"),
            home_dir: ws.join("home"),
            phlox_dir: ws.join("home/.phlox"),
            socket_path: None,
            hosts_path: ws.join("sysroot/etc/hosts"),
            setup_platform: SetupPlatform::MacOs,
            ca_platform: CaTrustPlatform::MacOs,
            certutil_available: true,
        };

        let mut modal = UninstallModal::with_config(config);
        modal.open();

        let guide = modal.manual_guide().expect("manual guide rendered");
        assert!(guide.contains("# Phlox Clean Uninstall Guide"));
        assert!(guide.contains(PROJECT_FILES_PRESERVED_NOTICE));
        assert!(guide.contains("## 1. Stop running Phlox services"));
        assert!(guide.contains("## 2. Remove local wildcard `*.test` DNS config"));
        assert!(guide.contains("## 3. Remove managed `/etc/hosts` block"));
        assert!(guide.contains("## 4. Remove local CA certificate from OS & Firefox trust stores"));
        assert!(guide.contains("## 5. Remove shell `PATH` entries"));
        assert!(guide.contains("## 6. Remove Phlox data directory (`~/.phlox`)"));
        assert!(guide.contains(CADDY_LOCAL_AUTHORITY_CN));

        let _ = fs::remove_dir_all(&ws);
    }
}
