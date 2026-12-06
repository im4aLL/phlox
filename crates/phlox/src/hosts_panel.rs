//! Non-`.test` `/etc/hosts` fallback status indicator, preview, and privileged sync controller.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui;
use phlox_core::{
    build_hosts_sync_plan, desired_hosts_domains, execute_privileged_hosts_plan,
    inspect_hosts_status, CommandRunner, HostsSyncPlan, HostsSyncStatus, Project, SetupPlatform,
    SystemCommandRunner, DEFAULT_HOSTS_PATH,
};

use crate::theme::{self, StatusTone};

/// Manages `/etc/hosts` fallback status checks and explicit elevated syncs for non-`.test` TLDs.
pub struct HostsController {
    hosts_path: PathBuf,
    platform: SetupPlatform,
    status: Option<HostsSyncStatus>,
    inspect_error: Option<String>,
    show_details: bool,
    is_syncing: bool,
    tx: Sender<Result<(), String>>,
    rx: Receiver<Result<(), String>>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl HostsController {
    /// Initializes [`HostsController`] targeting the host OS `/etc/hosts` file.
    pub fn open_default(projects: &[Project]) -> Self {
        let root = PathBuf::from("/");
        let platform = SetupPlatform::detect_for_current_os(&root);

        Self::with_hosts_path(PathBuf::from(DEFAULT_HOSTS_PATH), platform, projects)
    }

    /// Initializes [`HostsController`] targeting an injectable `hosts_path` and `platform`.
    pub fn with_hosts_path(
        hosts_path: PathBuf,
        platform: SetupPlatform,
        projects: &[Project],
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut controller = Self {
            hosts_path,
            platform,
            status: None,
            inspect_error: None,
            show_details: false,
            is_syncing: false,
            tx,
            rx,
            last_notice: None,
            last_error: None,
        };

        controller.refresh(projects);
        controller
    }

    /// Re-inspects `hosts_path` against the current registered `projects`.
    pub fn refresh(&mut self, projects: &[Project]) {
        let desired = desired_hosts_domains(projects);

        match inspect_hosts_status(&self.hosts_path, &desired) {
            Ok(status) => {
                self.status = Some(status);
                self.inspect_error = None;
            }
            Err(err) => {
                self.status = None;
                self.inspect_error = Some(err.to_string());
            }
        }
    }

    /// Returns the most recently observed [`HostsSyncStatus`], if available.
    pub fn status(&self) -> Option<&HostsSyncStatus> {
        self.status.as_ref()
    }

    /// Returns `true` when `domain` is currently present in the managed `/etc/hosts` block.
    pub fn is_domain_synced(&self, domain: &str) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.is_domain_synced(domain))
    }

    /// Builds the current [`HostsSyncPlan`] for `projects`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if inspecting the hosts file fails.
    pub fn current_plan(&self, projects: &[Project]) -> Result<HostsSyncPlan, String> {
        let desired = desired_hosts_domains(projects);

        build_hosts_sync_plan(&self.hosts_path, self.platform, &desired)
            .map_err(|err| err.to_string())
    }

    /// Drains any completed background `/etc/hosts` sync result and returns `true` while syncing.
    pub fn poll(&mut self, projects: &[Project]) -> bool {
        let mut finished = false;

        while let Ok(outcome) = self.rx.try_recv() {
            self.is_syncing = false;
            finished = true;

            match outcome {
                Ok(()) => {
                    self.last_error = None;
                    self.last_notice = Some(
                        "Updated Phlox managed entries in /etc/hosts successfully.".to_string(),
                    );
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_error = Some(format!("Failed to sync /etc/hosts: {err}"));
                }
            }
        }

        if finished {
            self.refresh(projects);
        }

        self.is_syncing
    }

    /// Launches the explicit privileged `/etc/hosts` sync on a background thread.
    pub fn trigger_sync(&mut self, projects: &[Project]) {
        if self.is_syncing {
            return;
        }

        let plan = match self.current_plan(projects) {
            Ok(plan) => plan,
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!("Unable to build /etc/hosts sync plan: {err}"));
                return;
            }
        };

        let tx = self.tx.clone();
        self.is_syncing = true;
        self.last_notice = None;
        self.last_error = None;

        thread::spawn(move || {
            let runner = SystemCommandRunner;
            let result =
                execute_privileged_hosts_plan(&plan, &runner).map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Executes the current `/etc/hosts` sync plan synchronously through an injectable runner.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if planning or running fails.
    pub fn execute_with_runner(
        &mut self,
        projects: &[Project],
        runner: &dyn CommandRunner,
    ) -> Result<(), String> {
        let plan = self.current_plan(projects)?;

        execute_privileged_hosts_plan(&plan, runner).map_err(|err| err.to_string())
    }

    /// Renders the `/etc/hosts` fallback banner when custom non-`.test` TLDs or stale entries exist.
    pub fn render_section(&mut self, ui: &mut egui::Ui, projects: &[Project]) {
        let should_show = self.inspect_error.is_some()
            || self.last_error.is_some()
            || self.last_notice.is_some()
            || self
                .status
                .as_ref()
                .is_some_and(|status| status.needs_sync || !status.desired_domains.is_empty());

        if !should_show {
            return;
        }

        let p = theme::palette(ui);

        theme::card_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("Custom TLD (/etc/hosts)")
                        .size(13.0)
                        .strong()
                        .color(p.text_primary),
                );

                if let Some(err) = &self.inspect_error {
                    theme::status_badge(
                        ui,
                        &format!("Inspection error: {err}"),
                        StatusTone::Danger,
                    );
                } else if let Some(status) = &self.status {
                    if status.needs_sync {
                        let summary = format_sync_delta(status);
                        theme::status_badge(
                            ui,
                            &format!("Sync Required ({summary})"),
                            StatusTone::Warning,
                        );
                    } else {
                        theme::status_badge(
                            ui,
                            &format!(
                                "Synced ({} custom domain{})",
                                status.desired_domains.len(),
                                if status.desired_domains.len() == 1 {
                                    ""
                                } else {
                                    "s"
                                }
                            ),
                            StatusTone::Success,
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let details_label = if self.show_details {
                        "Hide Details"
                    } else {
                        "Details"
                    };

                    if ui.button(details_label).clicked() {
                        self.show_details = !self.show_details;
                    }

                    if ui.button("Recheck").clicked() {
                        self.refresh(projects);
                    }

                    let needs_sync = self.status.as_ref().is_some_and(|status| status.needs_sync);
                    let sync_label = if self.is_syncing {
                        "Syncing /etc/hosts..."
                    } else if needs_sync {
                        "Sync /etc/hosts..."
                    } else {
                        "Re-sync /etc/hosts..."
                    };

                    let btn = if needs_sync {
                        ui.add_enabled_ui(!self.is_syncing, |ui| {
                            theme::primary_button(ui, sync_label)
                        })
                        .inner
                    } else {
                        ui.add_enabled(!self.is_syncing, egui::Button::new(sync_label))
                    };

                    if btn.clicked() {
                        self.trigger_sync(projects);
                    }
                });
            });

            if let Some(notice) = &self.last_notice {
                ui.add_space(6.0);
                theme::alert_banner(ui, StatusTone::Success, notice);
            }

            if let Some(err) = &self.last_error {
                ui.add_space(6.0);
                theme::alert_banner(ui, StatusTone::Danger, err);
            }

            if self.show_details {
                ui.add_space(6.0);
                ui.separator();
                self.render_details(ui, projects);
            }
        });
        ui.add_space(10.0);
    }

    /// Renders the expandable `/etc/hosts` sync preview showing the planned privileged script.
    fn render_details(&self, ui: &mut egui::Ui, projects: &[Project]) {
        ui.small(format!("Hosts File: {}", self.hosts_path.display()));
        ui.small("Phlox only updates entries inside `# BEGIN PHLOX MANAGED HOSTS` ... `# END PHLOX MANAGED HOSTS`.");
        ui.add_space(4.0);

        match self.current_plan(projects) {
            Ok(plan) => {
                ui.small("Planned privileged script:");
                let mut preview = plan.render_shell_script();
                ui.add(
                    egui::TextEdit::multiline(&mut preview)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY)
                        .interactive(false),
                );
            }
            Err(err) => {
                ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
            }
        }
    }
}

/// Formats a compact summary of missing and stale domains for the `/etc/hosts` status banner.
fn format_sync_delta(status: &HostsSyncStatus) -> String {
    let mut parts = Vec::new();

    if !status.missing_domains.is_empty() {
        parts.push(format!("add: {}", status.missing_domains.join(", ")));
    }

    if !status.stale_domains.is_empty() {
        parts.push(format!("remove: {}", status.stale_domains.join(", ")));
    }

    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;

    use phlox_core::{apply_hosts_plan_to_path, SetupError};

    use super::*;

    /// Mock [`CommandRunner`] recording elevated `/etc/hosts` commands without touching the host OS.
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

    /// Creates a minimal [`Project`] fixture with the requested `domain`.
    fn project_with_domain(id: i64, domain: &str) -> Project {
        Project {
            id,
            name: format!("Site {id}"),
            slug: format!("site-{id}"),
            domain: domain.to_string(),
            protocol: "http".to_string(),
            root_path: PathBuf::from(format!("/tmp/site-{id}")),
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            db_engine: None,
            db_version: None,
            db_name: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn detects_unsynced_custom_tlds_and_executes_elevated_plan_via_runner() {
        let dir = std::env::temp_dir().join(format!("phlox-gui-hosts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let hosts_path = dir.join("hosts");
        fs::write(&hosts_path, "127.0.0.1 localhost\n").expect("write temp hosts");

        let projects = vec![
            project_with_domain(1, "api.app.test"),
            project_with_domain(2, "shop.local"),
        ];

        let mut controller =
            HostsController::with_hosts_path(hosts_path.clone(), SetupPlatform::MacOs, &projects);

        let status = controller.status().expect("status available");
        assert!(status.needs_sync);
        assert_eq!(status.missing_domains, vec!["shop.local"]);
        assert!(!controller.is_domain_synced("shop.local"));

        let runner = MockRunner::new();
        controller
            .execute_with_runner(&projects, &runner)
            .expect("mock runner should succeed");

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "osascript");

        // Apply plan directly to tempdir file to verify post-sync status refresh.
        let plan = controller.current_plan(&projects).expect("build plan");
        apply_hosts_plan_to_path(&hosts_path, &plan).expect("apply plan to temp hosts");
        controller.refresh(&projects);

        let synced = controller.status().expect("synced status");
        assert!(!synced.needs_sync);
        assert!(controller.is_domain_synced("shop.local"));

        let _ = fs::remove_dir_all(&dir);
    }
}
