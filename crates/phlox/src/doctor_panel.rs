//! Dedicated Diagnostics / Doctor view for verifying ports, wildcard `*.test` DNS, local CA
//! trust, `~/.phlox/bin` `PATH` precedence, and daemon/service/log health.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Instant;

use eframe::egui;
use phlox_core::{
    is_certutil_available, resolve_phlox_dir, run_doctor, CommandRunner, DaemonStatus,
    DiagnosticCheck, DiagnosticReport, DiagnosticStatus, DoctorContext, Project,
    SystemCommandRunner, CHECK_ID_CA_TRUST, CHECK_ID_DAEMON_SERVICES, CHECK_ID_PATH_SHIMS,
    CHECK_ID_WILDCARD_DNS,
};

use crate::theme::{self, StatusTone};

/// Color used for passing diagnostic badges and status indicators.
const COLOR_PASS: egui::Color32 = egui::Color32::from_rgb(46, 160, 67);

/// Color used for warning diagnostic badges and status indicators.
const COLOR_WARN: egui::Color32 = egui::Color32::from_rgb(210, 153, 34);

/// Color used for failing diagnostic badges and status indicators.
const COLOR_FAIL: egui::Color32 = egui::Color32::from_rgb(218, 54, 51);

/// Navigation action requested by quick-action buttons inside [`DoctorPanel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorPanelAction {
    /// Switch to the Logs tab so the user can inspect service diagnostic logs.
    OpenLogsTab,
    /// Switch to the Projects tab so the user can run One-Time Setup or Trust Local CA.
    OpenProjectsTab,
    /// Open the First-Run Setup Wizard to configure CLI shims, shell PATH, DNS, or CA trust.
    OpenSetupWizard,
    /// Open the Clean Uninstall modal and manual uninstall guide.
    OpenCleanUninstall,
}

/// State and `egui` renderer for the dedicated Diagnostics / Doctor tab.
pub struct DoctorPanel {
    phlox_dir: Option<PathBuf>,
    home_dir: PathBuf,
    init_error: Option<String>,
    report: Option<DiagnosticReport>,
    expanded_checks: BTreeSet<String>,
    dirty: bool,
    last_run: Option<Instant>,
    last_notice: Option<String>,
}

impl DoctorPanel {
    /// Initializes [`DoctorPanel`] targeting the resolved host Phlox directory (`~/.phlox`).
    pub fn open_default() -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));

        match resolve_phlox_dir(None) {
            Ok(phlox_dir) => Self::with_paths(phlox_dir, home_dir),
            Err(err) => Self::with_error(err.to_string(), home_dir),
        }
    }

    /// Initializes [`DoctorPanel`] rooted at explicit `phlox_dir` and `home_dir` paths.
    pub fn with_paths(phlox_dir: PathBuf, home_dir: PathBuf) -> Self {
        Self {
            phlox_dir: Some(phlox_dir),
            home_dir,
            init_error: None,
            report: None,
            expanded_checks: BTreeSet::new(),
            dirty: true,
            last_run: None,
            last_notice: None,
        }
    }

    /// Initializes [`DoctorPanel`] in an error state when `~/.phlox` could not be resolved.
    pub fn with_error(error: String, home_dir: PathBuf) -> Self {
        Self {
            phlox_dir: None,
            home_dir,
            init_error: Some(error),
            report: None,
            expanded_checks: BTreeSet::new(),
            dirty: false,
            last_run: None,
            last_notice: None,
        }
    }

    /// Marks the diagnostic report stale so the next Doctor tab render runs fresh checks.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Returns `true` when the panel needs a fresh diagnostic run.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns the most recent [`DiagnosticReport`], if checks have been executed.
    pub fn report(&self) -> Option<&DiagnosticReport> {
        self.report.as_ref()
    }

    /// Returns the latest report formatted as Markdown, if available.
    pub fn markdown_report(&self) -> Option<String> {
        self.report.as_ref().map(DiagnosticReport::to_markdown)
    }

    /// Returns the latest report formatted as plain text, if available.
    pub fn plain_text_report(&self) -> Option<String> {
        self.report.as_ref().map(DiagnosticReport::to_plain_text)
    }

    /// Returns the latest informational notice banner text, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Returns `true` if the details section for `check_id` is currently expanded.
    pub fn is_details_expanded(&self, check_id: &str) -> bool {
        self.expanded_checks.contains(check_id)
    }

    /// Toggles the expanded details state for `check_id`.
    pub fn toggle_details(&mut self, check_id: &str) {
        if !self.expanded_checks.remove(check_id) {
            self.expanded_checks.insert(check_id.to_string());
        }
    }

    /// Executes diagnostics against an explicit injectable [`DoctorContext`] and [`CommandRunner`].
    pub fn run_with_context(&mut self, ctx: &DoctorContext, runner: &dyn CommandRunner) {
        let report = run_doctor(ctx, runner);

        // Auto-expand checks that warned or failed so issues are immediately inspectable.
        for check in &report.checks {
            if !check.status.is_pass() {
                self.expanded_checks.insert(check.id.clone());
            }
        }

        self.report = Some(report);
        self.dirty = false;
        self.last_run = Some(Instant::now());
        self.last_notice = None;
    }

    /// Builds a live host [`DoctorContext`] from current GUI state and executes all checks.
    pub fn refresh_host(
        &mut self,
        daemon_connected: bool,
        daemon_status: Option<&DaemonStatus>,
        daemon_error: Option<&str>,
        running_project_count: usize,
        projects: &[Project],
    ) {
        let Some(phlox_dir) = self.phlox_dir.clone() else {
            self.dirty = false;
            return;
        };

        let ctx = DoctorContext::from_host_runtime(phlox_core::doctor::HostRuntimeSnapshot {
            phlox_dir,
            home_dir: self.home_dir.clone(),
            daemon_connected,
            daemon_status: daemon_status.cloned(),
            daemon_error: daemon_error.map(ToOwned::to_owned),
            running_project_count,
            projects: projects.to_vec(),
            certutil_available: is_certutil_available(),
        });

        self.run_with_context(&ctx, &SystemCommandRunner);
    }

    /// Renders the Diagnostics / Doctor tab and returns an optional navigation action.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        daemon_connected: bool,
        daemon_status: Option<&DaemonStatus>,
        daemon_error: Option<&str>,
        running_project_count: usize,
        projects: &[Project],
    ) -> Option<DoctorPanelAction> {
        if self.dirty {
            self.refresh_host(
                daemon_connected,
                daemon_status,
                daemon_error,
                running_project_count,
                projects,
            );
        }

        if let Some(error) = &self.init_error {
            ui.colored_label(COLOR_FAIL, format!("Doctor could not initialize: {error}"));
            return None;
        }

        let mut action = None;

        if self.render_header(
            ctx,
            ui,
            daemon_connected,
            daemon_status,
            daemon_error,
            running_project_count,
            projects,
        ) {
            action = Some(DoctorPanelAction::OpenCleanUninstall);
        }

        if let Some(notice) = &self.last_notice {
            ui.add_space(4.0);
            ui.colored_label(COLOR_PASS, notice);
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);

        let Some(report) = self.report.clone() else {
            ui.label("Click \"Run Checks\" to run Phlox diagnostics.");
            return None;
        };

        egui::ScrollArea::vertical()
            .id_salt("doctor_checks_scroll")
            .show(ui, |ui| {
                for check in &report.checks {
                    if let Some(check_action) = self.render_check_card(ui, check) {
                        action = Some(check_action);
                    }
                    ui.add_space(8.0);
                }
            });

        action
    }

    /// Renders the Doctor header bar with overall health counts and toolbar buttons.
    ///
    /// Returns `true` when the user clicks the "Clean Uninstall..." button.
    #[allow(clippy::too_many_arguments)]
    fn render_header(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        daemon_connected: bool,
        daemon_status: Option<&DaemonStatus>,
        daemon_error: Option<&str>,
        running_project_count: usize,
        projects: &[Project],
    ) -> bool {
        let mut open_uninstall = false;
        let mut run_checks_clicked = false;
        let mut copy_md_clicked = false;
        let mut copy_txt_clicked = false;

        let subtitle = match self.last_run {
            Some(last_run) => format!(
                "System health checks  |  Last checked {}s ago",
                last_run.elapsed().as_secs()
            ),
            None => "Verify ports, DNS, CA trust, CLI shims, and daemon health".to_string(),
        };

        theme::page_header(ui, "Doctor", &subtitle, |ui| {
            if theme::primary_button(ui, "Run Checks").clicked() {
                run_checks_clicked = true;
            }

            if self.report.is_some() {
                if ui.button("Copy Report").clicked() {
                    copy_md_clicked = true;
                }
                if ui.button("Copy Plain Text").clicked() {
                    copy_txt_clicked = true;
                }
            }

            if ui.button("Clean Uninstall...").clicked() {
                open_uninstall = true;
            }
        });

        if run_checks_clicked {
            self.refresh_host(
                daemon_connected,
                daemon_status,
                daemon_error,
                running_project_count,
                projects,
            );
        }
        if copy_md_clicked {
            if let Some(report) = &self.report {
                ctx.copy_text(report.to_markdown());
                self.last_notice =
                    Some("Copied diagnostic report (Markdown) to clipboard.".to_string());
            }
        }
        if copy_txt_clicked {
            if let Some(report) = &self.report {
                ctx.copy_text(report.to_plain_text());
                self.last_notice =
                    Some("Copied diagnostic report (plain text) to clipboard.".to_string());
            }
        }

        if let Some(report) = &self.report {
            let p = theme::palette(ui);
            theme::subtle_frame(p)
                .inner_margin(egui::Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let overall = report.overall_status();
                        theme::status_badge(
                            ui,
                            &format!("Overall: {}", overall.label()),
                            status_tone(overall),
                        );
                        theme::meta_separator(ui);
                        theme::status_badge(
                            ui,
                            &format!("{} Pass", report.pass_count),
                            StatusTone::Success,
                        );
                        theme::meta_separator(ui);
                        theme::status_badge(
                            ui,
                            &format!("{} Warn", report.warn_count),
                            StatusTone::Warning,
                        );
                        theme::meta_separator(ui);
                        theme::status_badge(
                            ui,
                            &format!("{} Fail", report.fail_count),
                            StatusTone::Danger,
                        );
                    });
                });
            ui.add_space(10.0);
        }

        open_uninstall
    }

    /// Renders a single [`DiagnosticCheck`] card with badge, summary, details, and fix hints.
    fn render_check_card(
        &mut self,
        ui: &mut egui::Ui,
        check: &DiagnosticCheck,
    ) -> Option<DoctorPanelAction> {
        let p = theme::palette(ui);
        let mut action = None;
        let tone = status_tone(check.status);
        let (fg, _) = p.tone_colors(tone);
        let expanded = self.is_details_expanded(&check.id);

        theme::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                theme::status_badge(ui, check.status.badge(), tone);
                ui.label(
                    egui::RichText::new(&check.title)
                        .size(13.5)
                        .strong()
                        .color(p.text_primary),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let toggle_label = if expanded {
                        "Hide Details"
                    } else {
                        "Show Details"
                    };

                    if theme::ghost_button(ui, toggle_label).clicked() {
                        self.toggle_details(&check.id);
                    }

                    if let Some((btn_label, btn_action)) = quick_action_for_check(check) {
                        if theme::tonal_button(ui, btn_label, StatusTone::Accent).clicked() {
                            action = Some(btn_action);
                        }
                    }
                });
            });

            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(&check.summary)
                    .size(13.0)
                    .color(p.text_secondary),
            );

            if let Some(hint) = &check.fix_hint {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("Fix hint: {hint}"))
                        .size(12.0)
                        .color(fg),
                );
            }

            if expanded && !check.details.is_empty() {
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                for detail in &check.details {
                    theme::muted_label(ui, format!("- {detail}"));
                }
            }
        });

        action
    }
}

/// Maps a [`DiagnosticStatus`] to its semantic [`StatusTone`].
fn status_tone(status: DiagnosticStatus) -> StatusTone {
    match status {
        DiagnosticStatus::Pass => StatusTone::Success,
        DiagnosticStatus::Warn => StatusTone::Warning,
        DiagnosticStatus::Fail => StatusTone::Danger,
    }
}

/// Maps a [`DiagnosticStatus`] to its display badge color.
pub fn status_color(status: DiagnosticStatus) -> egui::Color32 {
    match status {
        DiagnosticStatus::Pass => COLOR_PASS,
        DiagnosticStatus::Warn => COLOR_WARN,
        DiagnosticStatus::Fail => COLOR_FAIL,
    }
}

/// Returns an optional quick-action button label and target navigation action for `check`.
pub fn quick_action_for_check(
    check: &DiagnosticCheck,
) -> Option<(&'static str, DoctorPanelAction)> {
    match check.id.as_str() {
        CHECK_ID_DAEMON_SERVICES => Some(("Open Logs", DoctorPanelAction::OpenLogsTab)),
        CHECK_ID_WILDCARD_DNS | CHECK_ID_CA_TRUST if !check.status.is_pass() => {
            Some(("Open Setup", DoctorPanelAction::OpenProjectsTab))
        }
        CHECK_ID_PATH_SHIMS if !check.status.is_pass() => {
            Some(("Setup Wizard", DoctorPanelAction::OpenSetupWizard))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use phlox_core::{
        apply_setup_plan_to_root, bin_dir_from_phlox_dir, build_setup_plan,
        caddy_local_ca_cert_path, service_log_path, CaTrustConfig, CaTrustPlatform,
        DnsResponderStatus, SetupConfig, SetupError, SetupPlatform, ShimTool,
        StartupRecoverySummary, CHECK_ID_PATH_SHIMS, CHECK_ID_PORTS,
    };

    /// Fake [`CommandRunner`] for deterministic Doctor panel state tests.
    struct MockRunner {
        succeed: bool,
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, _args: &[String]) -> Result<(), SetupError> {
            if self.succeed {
                return Ok(());
            }

            Err(SetupError::CommandFailed {
                program: program.to_string(),
                code: Some(1),
                stderr: "untrusted".to_string(),
            })
        }
    }

    /// Lightweight RAII temporary directory for isolated GUI unit tests.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        /// Creates a unique directory inside `std::env::temp_dir()`.
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(1);
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "phlox-doctor-panel-test-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        /// Returns the path of the temporary directory.
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Writes an executable placeholder script at `path`.
    fn write_executable(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, "#!/bin/sh\nexit 0\n").expect("write script");
        let mut perms = fs::metadata(path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("chmod");
    }

    /// Returns a currently free local ephemeral TCP port.
    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr")
            .port()
    }

    /// Constructs a clean [`DoctorContext`] inside `temp` (with UDP probe disabled for speed).
    fn sample_context(temp: &TempDir) -> DoctorContext {
        let phlox_dir = temp.path().join(".phlox");
        let system_root = temp.path().join("sysroot");
        let home_dir = temp.path().join("home");
        let bin_dir = bin_dir_from_phlox_dir(&phlox_dir);

        fs::create_dir_all(&phlox_dir).expect("phlox dir");
        fs::create_dir_all(&system_root).expect("sysroot");
        fs::create_dir_all(&home_dir).expect("home");

        for tool in ShimTool::ALL {
            write_executable(&bin_dir.join(tool.as_str()));
        }

        let setup_config = SetupConfig::default();
        let plan = build_setup_plan(SetupPlatform::MacOs, &setup_config);
        apply_setup_plan_to_root(&system_root, &plan, &MockRunner { succeed: true })
            .expect("apply setup");

        let ca_cert_path = caddy_local_ca_cert_path(&phlox_dir);
        fs::create_dir_all(ca_cert_path.parent().unwrap()).expect("ca dir");
        fs::write(
            &ca_cert_path,
            "-----BEGIN CERTIFICATE-----\nFAKE\n-----END CERTIFICATE-----\n",
        )
        .expect("write ca");

        let phloxd_log = service_log_path(&phlox_dir, "phloxd");
        fs::create_dir_all(phloxd_log.parent().unwrap()).expect("logs dir");
        fs::write(&phloxd_log, "INFO started\n").expect("write log");

        let daemon_status = DaemonStatus {
            pid: 1234,
            uptime_secs: 42,
            version: "0.1.0".to_string(),
            socket_path: phlox_dir.join("run/phloxd.sock").display().to_string(),
            dns: DnsResponderStatus {
                running: true,
                listen_addr: Some("127.0.0.1:53535".to_string()),
                error: None,
            },
            port_conflicts: Vec::new(),
            startup_recovery: StartupRecoverySummary::default(),
        };

        DoctorContext {
            phlox_dir,
            system_root,
            setup_platform: SetupPlatform::MacOs,
            setup_config,
            ca_platform: CaTrustPlatform::MacOs,
            ca_config: CaTrustConfig {
                ca_cert_path,
                home_dir,
                certutil_available: true,
            },
            http_port: free_port(),
            https_port: free_port(),
            caddy_admin_addr: format!("127.0.0.1:{}", free_port()),
            caddy_managed_running: false,
            daemon_connected: true,
            daemon_status: Some(daemon_status),
            daemon_error: None,
            running_project_count: 0,
            projects: Vec::new(),
            path_env: Some(std::env::join_paths([&bin_dir]).expect("join PATH")),
            probe_dns_udp: false,
            dns_probe_timeout: Duration::from_millis(100),
        }
    }

    #[test]
    fn panel_runs_checks_auto_expands_failures_and_generates_reports() {
        let temp = TempDir::new();
        let mut ctx = sample_context(&temp);
        let mut panel =
            DoctorPanel::with_paths(ctx.phlox_dir.clone(), ctx.ca_config.home_dir.clone());

        assert!(panel.is_dirty());
        assert!(panel.report().is_none());

        // Clean run: all 5 checks pass, none auto-expanded.
        panel.run_with_context(&ctx, &MockRunner { succeed: true });
        assert!(!panel.is_dirty());
        let clean = panel.report().expect("report populated");
        assert_eq!(clean.pass_count, 5);
        assert_eq!(clean.warn_count, 0);
        assert_eq!(clean.fail_count, 0);
        assert!(!panel.is_details_expanded(CHECK_ID_PORTS));

        // Toggle details manually.
        panel.toggle_details(CHECK_ID_PORTS);
        assert!(panel.is_details_expanded(CHECK_ID_PORTS));
        panel.toggle_details(CHECK_ID_PORTS);
        assert!(!panel.is_details_expanded(CHECK_ID_PORTS));

        // Broken run: missing PATH entry + occupied port -> auto-expanded and reported in Markdown.
        let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
        ctx.http_port = blocker.local_addr().unwrap().port();
        ctx.path_env = Some(OsString::from("/usr/bin"));

        panel.run_with_context(&ctx, &MockRunner { succeed: true });
        let broken = panel.report().expect("broken report");
        assert_eq!(broken.fail_count, 2);
        assert!(panel.is_details_expanded(CHECK_ID_PORTS));
        assert!(panel.is_details_expanded(CHECK_ID_PATH_SHIMS));

        let md = panel.markdown_report().expect("markdown report");
        assert!(md.contains("[FAIL]"));
        assert!(md.contains("export PATH="));

        let plain = panel.plain_text_report().expect("plain text report");
        assert!(plain.contains("Overall: Fail"));

        drop(blocker);
    }

    #[test]
    fn maps_quick_actions_for_logs_and_setup_checks() {
        let daemon_check = DiagnosticCheck {
            id: CHECK_ID_DAEMON_SERVICES.to_string(),
            title: "Daemon".to_string(),
            status: DiagnosticStatus::Warn,
            summary: "log error".to_string(),
            details: Vec::new(),
            fix_hint: None,
        };
        assert_eq!(
            quick_action_for_check(&daemon_check),
            Some(("Open Logs", DoctorPanelAction::OpenLogsTab))
        );

        let ca_fail = DiagnosticCheck {
            id: CHECK_ID_CA_TRUST.to_string(),
            title: "CA".to_string(),
            status: DiagnosticStatus::Fail,
            summary: "untrusted".to_string(),
            details: Vec::new(),
            fix_hint: None,
        };
        assert_eq!(
            quick_action_for_check(&ca_fail),
            Some(("Open Setup", DoctorPanelAction::OpenProjectsTab))
        );

        let ca_pass = DiagnosticCheck {
            status: DiagnosticStatus::Pass,
            ..ca_fail
        };
        assert_eq!(quick_action_for_check(&ca_pass), None);
    }
}
