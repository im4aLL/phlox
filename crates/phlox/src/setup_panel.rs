//! One-time privileged setup status indicator, details preview, and action controller for `phlox`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui;
use phlox_core::{
    build_setup_plan, check_setup_status, execute_privileged_plan, parse_dns_addr, CommandRunner,
    DnsResponderStatus, SetupConfig, SetupPlan, SetupPlatform, SetupStatus, SystemCommandRunner,
};

/// Manages one-time wildcard `*.test` DNS setup status checks and off-thread privileged execution.
pub struct SetupController {
    root: PathBuf,
    platform: SetupPlatform,
    config: SetupConfig,
    status: SetupStatus,
    show_details: bool,
    is_running: bool,
    tx: Sender<Result<(), String>>,
    rx: Receiver<Result<(), String>>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl SetupController {
    /// Initializes [`SetupController`] inspecting the host root `/` for the current OS platform.
    pub fn open_default() -> Self {
        let root = PathBuf::from("/");
        let platform = SetupPlatform::detect_for_current_os(&root);

        Self::with_root(root, platform, SetupConfig::default())
    }

    /// Initializes [`SetupController`] rooted at an injectable filesystem `root` and `platform`.
    pub fn with_root(root: PathBuf, platform: SetupPlatform, config: SetupConfig) -> Self {
        let (tx, rx) = mpsc::channel();
        let status = check_setup_status(&root, platform, &config);

        Self {
            root,
            platform,
            config,
            status,
            show_details: false,
            is_running: false,
            tx,
            rx,
            last_notice: None,
            last_error: None,
        }
    }

    /// Updates the expected DNS host/port from `phloxd`'s live [`DnsResponderStatus`] and
    /// re-evaluates setup status if the address changed.
    pub fn sync_dns_status(&mut self, dns: &DnsResponderStatus) {
        let Some(listen_addr) = dns.listen_addr.as_deref() else {
            return;
        };

        let Some((host, port)) = parse_dns_addr(listen_addr) else {
            return;
        };

        if self.config.dns_host != host || self.config.dns_port != port {
            self.config.dns_host = host;
            self.config.dns_port = port;
            self.refresh_status();
        }
    }

    /// Re-reads the platform DNS config file under `root` and updates [`SetupStatus`].
    pub fn refresh_status(&mut self) {
        self.status = check_setup_status(&self.root, self.platform, &self.config);
    }

    /// Returns the most recently observed [`SetupStatus`].
    pub fn status(&self) -> &SetupStatus {
        &self.status
    }

    /// Builds the current [`SetupPlan`] for inspection or execution.
    pub fn current_plan(&self) -> SetupPlan {
        build_setup_plan(self.platform, &self.config)
    }

    /// Drains any completed background setup result and returns `true` while setup is running.
    pub fn poll(&mut self) -> bool {
        while let Ok(outcome) = self.rx.try_recv() {
            self.is_running = false;
            self.refresh_status();

            match outcome {
                Ok(()) => {
                    self.last_error = None;
                    self.last_notice = Some(
                        "One-time wildcard *.test DNS setup completed.".to_string(),
                    );
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_error = Some(format!("One-time setup failed: {err}"));
                }
            }
        }

        self.is_running
    }

    /// Starts privileged one-time setup on a background thread using [`SystemCommandRunner`].
    pub fn trigger_setup(&mut self) {
        if self.is_running {
            return;
        }

        let plan = self.current_plan();
        let tx = self.tx.clone();
        self.is_running = true;
        self.last_notice = None;
        self.last_error = None;

        thread::spawn(move || {
            let runner = SystemCommandRunner;
            let result = execute_privileged_plan(&plan, &runner).map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Executes the current setup plan synchronously through an injectable [`CommandRunner`].
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if the runner fails.
    pub fn execute_with_runner(&mut self, runner: &dyn CommandRunner) -> Result<(), String> {
        let plan = self.current_plan();
        execute_privileged_plan(&plan, runner).map_err(|err| err.to_string())
    }

    /// Renders the One-Time Setup & embedded DNS status banner inside the main window.
    pub fn render_section(&mut self, ui: &mut egui::Ui, dns: Option<&DnsResponderStatus>) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Wildcard DNS (*.test):");

                match dns {
                    Some(dns_status) if dns_status.running => {
                        let addr = dns_status.listen_addr.as_deref().unwrap_or("unknown");
                        ui.colored_label(
                            egui::Color32::from_rgb(46, 160, 67),
                            format!("Responder Running ({addr})"),
                        );
                    }
                    Some(dns_status) => {
                        let msg = dns_status
                            .error
                            .as_deref()
                            .unwrap_or("Responder Stopped");
                        ui.colored_label(
                            egui::Color32::from_rgb(218, 54, 51),
                            format!("Responder Error: {msg}"),
                        );
                    }
                    None => {
                        ui.small("Daemon Offline");
                    }
                }

                ui.separator();

                if self.status.is_dns_ready() {
                    ui.colored_label(
                        egui::Color32::from_rgb(46, 160, 67),
                        "One-Time Setup: Configured",
                    );
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(210, 153, 34),
                        "One-Time Setup: Required",
                    );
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
                        self.refresh_status();
                    }

                    let setup_label = if self.is_running {
                        "Running Setup..."
                    } else if self.status.is_dns_ready() {
                        "Re-run One-Time Setup"
                    } else {
                        "Run One-Time Setup"
                    };

                    if ui
                        .add_enabled(!self.is_running, egui::Button::new(setup_label))
                        .clicked()
                    {
                        self.trigger_setup();
                    }
                });
            });

            if let Some(notice) = &self.last_notice {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(46, 160, 67), notice);
            }

            if let Some(err) = &self.last_error {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
            }

            if self.show_details {
                ui.add_space(6.0);
                ui.separator();
                self.render_details(ui);
            }
        });
        ui.add_space(8.0);
    }

    /// Renders the expandable setup details preview showing target config files and notes.
    fn render_details(&self, ui: &mut egui::Ui) {
        let plan = self.current_plan();

        ui.small(format!("Platform: {}", self.status.platform.display_name()));
        ui.small(format!(
            "DNS Config Path: {}",
            self.status.dns_config_path.display()
        ));
        ui.small(format!("Ports 80/443: {}", self.status.port_binding_note));
        ui.add_space(4.0);

        ui.small("Planned privileged script:");
        let mut script_preview = plan.render_shell_script();
        ui.add(
            egui::TextEdit::multiline(&mut script_preview)
                .font(egui::TextStyle::Monospace)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .interactive(false),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use phlox_core::{apply_setup_plan_to_root, LinuxDnsBackend, SetupError};

    use super::*;

    /// Mock [`CommandRunner`] capturing commands without invoking OS privilege elevation.
    struct MockRunner {
        commands: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl MockRunner {
        /// Creates an empty [`MockRunner`].
        fn new() -> Self {
            Self {
                commands: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
            self.commands
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn syncs_dns_status_and_tracks_configured_state_in_temp_root() {
        let root = std::env::temp_dir().join(format!(
            "phlox-gui-setup-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");

        let mut controller =
            SetupController::with_root(root.clone(), SetupPlatform::MacOs, SetupConfig::default());
        assert!(!controller.status().is_dns_ready());

        controller.sync_dns_status(&DnsResponderStatus {
            running: true,
            listen_addr: Some("127.0.0.1:54321".to_string()),
            error: None,
        });
        assert!(!controller.status().is_dns_ready());

        let plan = controller.current_plan();
        let runner = MockRunner::new();
        apply_setup_plan_to_root(&root, &plan, &runner).expect("apply plan to temp root");

        controller.refresh_status();
        assert!(controller.status().is_dns_ready());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_with_runner_invokes_platform_elevation_wrapper_without_touching_host() {
        let root = std::env::temp_dir().join(format!(
            "phlox-gui-setup-exec-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");

        let mut controller = SetupController::with_root(
            root.clone(),
            SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved),
            SetupConfig::default(),
        );
        let runner = MockRunner::new();

        controller
            .execute_with_runner(&runner)
            .expect("mock runner should succeed");

        let calls = runner.commands.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "pkexec");

        let _ = fs::remove_dir_all(&root);
    }
}
