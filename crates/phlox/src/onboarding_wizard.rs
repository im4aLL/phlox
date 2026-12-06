//! Multi-step First-Run Onboarding Wizard for Phlox (`egui`).
//!
//! Automatically opens on first run (when `<phlox_dir>/onboarding.json` is absent or pending) to
//! guide the user through:
//! 1. Welcome overview (native processes, isolated runtimes, zero Docker).
//! 2. One-Time System Setup (wildcard `*.test` DNS, ports `80`/`443`, local CA trust).
//! 3. CLI Shims (`~/.phlox/bin`) & Shell `PATH` setup (`zsh`, `bash`, `fish`).
//! 4. Ready summary and completion persistence.

use std::path::PathBuf;

use eframe::egui;
use phlox_core::{
    apply_shell_path_setup, are_shims_installed, bin_dir_from_phlox_dir, detect_current_shell,
    inspect_all_shells, install_shims_for_phlox_dir, load_onboarding_state,
    mark_onboarding_completed, mark_onboarding_skipped, resolve_phlox_dir, DnsResponderStatus,
    OnboardingState, ShellKind, ShellPathStatus,
};

use crate::setup_panel::SetupController;

/// Optional environment variable overriding the `phlox-shim` binary path.
pub const PHLOX_SHIM_BIN_ENV: &str = "PHLOX_SHIM_BIN";

/// Name of the sibling multi-call CLI shim executable located alongside `phlox`.
const SHIM_BIN_NAME: &str = "phlox-shim";

/// Color used for positive/configured status labels.
const COLOR_OK: egui::Color32 = egui::Color32::from_rgb(46, 160, 67);

/// Color used for pending/action-needed status labels.
const COLOR_WARN: egui::Color32 = egui::Color32::from_rgb(210, 153, 34);

/// Color used for error messages.
const COLOR_ERR: egui::Color32 = egui::Color32::from_rgb(218, 54, 51);

/// Ordered steps in the First-Run Onboarding Wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    /// Step 1: Welcome and product overview.
    Welcome,
    /// Step 2: One-time wildcard `*.test` DNS, ports `80`/`443`, and local CA trust.
    SystemSetup,
    /// Step 3: CLI shims installation and shell `PATH` configuration (`zsh`, `bash`, `fish`).
    CliShimsAndPath,
    /// Step 4: Summary of configured components and completion action.
    Ready,
}

impl OnboardingStep {
    /// All onboarding steps in presentation order.
    pub const ALL: [Self; 4] = [
        Self::Welcome,
        Self::SystemSetup,
        Self::CliShimsAndPath,
        Self::Ready,
    ];

    /// Returns the 0-based index of this step.
    pub fn index(self) -> usize {
        match self {
            Self::Welcome => 0,
            Self::SystemSetup => 1,
            Self::CliShimsAndPath => 2,
            Self::Ready => 3,
        }
    }

    /// Returns the step title displayed in the wizard progress header.
    pub fn label(self) -> &'static str {
        match self {
            Self::Welcome => "1. Welcome",
            Self::SystemSetup => "2. System Setup",
            Self::CliShimsAndPath => "3. CLI Shims & PATH",
            Self::Ready => "4. Ready",
        }
    }

    /// Returns the next step, or `None` when already on [`Self::Ready`].
    pub fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::SystemSetup),
            Self::SystemSetup => Some(Self::CliShimsAndPath),
            Self::CliShimsAndPath => Some(Self::Ready),
            Self::Ready => None,
        }
    }

    /// Returns the previous step, or `None` when already on [`Self::Welcome`].
    pub fn prev(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::SystemSetup => Some(Self::Welcome),
            Self::CliShimsAndPath => Some(Self::SystemSetup),
            Self::Ready => Some(Self::CliShimsAndPath),
        }
    }
}

/// State and `egui` modal controller for the First-Run Onboarding Wizard.
pub struct OnboardingWizard {
    phlox_dir: PathBuf,
    home_dir: PathBuf,
    is_macos: bool,
    shim_binary: Option<PathBuf>,
    is_open: bool,
    step: OnboardingStep,
    state: OnboardingState,
    detected_shell: ShellKind,
    selected_shell: ShellKind,
    shell_statuses: Vec<ShellPathStatus>,
    shims_installed: bool,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl OnboardingWizard {
    /// Initializes [`OnboardingWizard`] from the host environment (`~/.phlox`, `$HOME`, `$SHELL`).
    pub fn open_default() -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let phlox_dir = resolve_phlox_dir(None).unwrap_or_else(|_| home_dir.join(".phlox"));
        let detected_shell = detect_current_shell();
        let shim_binary = resolve_shim_binary();

        Self::with_paths(
            phlox_dir,
            home_dir,
            cfg!(target_os = "macos"),
            detected_shell,
            shim_binary,
        )
    }

    /// Initializes [`OnboardingWizard`] with explicit injectable paths and shell detection inputs.
    pub fn with_paths(
        phlox_dir: PathBuf,
        home_dir: PathBuf,
        is_macos: bool,
        detected_shell: ShellKind,
        shim_binary: Option<PathBuf>,
    ) -> Self {
        let (state, load_error) = match load_onboarding_state(&phlox_dir) {
            Ok(loaded) => (loaded, None),
            Err(err) => (OnboardingState::default(), Some(err.to_string())),
        };
        let is_open = state.should_auto_open();
        let shell_statuses = inspect_all_shells(&home_dir, is_macos);
        let shims_installed = are_shims_installed(&phlox_dir);

        Self {
            phlox_dir,
            home_dir,
            is_macos,
            shim_binary,
            is_open,
            step: OnboardingStep::Welcome,
            state,
            detected_shell,
            selected_shell: detected_shell,
            shell_statuses,
            shims_installed,
            last_notice: None,
            last_error: load_error,
        }
    }

    /// Returns `true` while the onboarding wizard modal is visible.
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// Returns the active [`OnboardingStep`].
    pub fn step(&self) -> OnboardingStep {
        self.step
    }

    /// Returns the last loaded or saved [`OnboardingState`].
    pub fn state(&self) -> &OnboardingState {
        &self.state
    }

    /// Returns the login shell detected from `$SHELL`.
    pub fn detected_shell(&self) -> ShellKind {
        self.detected_shell
    }

    /// Returns the shell currently selected in Step 3 (`CLI Shims & PATH`).
    pub fn selected_shell(&self) -> ShellKind {
        self.selected_shell
    }

    /// Changes the selected shell in Step 3 and clears transient status banners.
    pub fn select_shell(&mut self, shell: ShellKind) {
        self.selected_shell = shell;
        self.last_notice = None;
        self.last_error = None;
    }

    /// Returns the inspected [`ShellPathStatus`] list across `zsh`, `bash`, and `fish`.
    pub fn shell_statuses(&self) -> &[ShellPathStatus] {
        &self.shell_statuses
    }

    /// Returns the [`ShellPathStatus`] for [`Self::selected_shell`].
    pub fn selected_shell_status(&self) -> Option<&ShellPathStatus> {
        self.shell_statuses
            .iter()
            .find(|status| status.shell == self.selected_shell)
    }

    /// Returns the canonical names of all shells currently configured with the Phlox `PATH` block.
    pub fn configured_shell_names(&self) -> Vec<String> {
        self.shell_statuses
            .iter()
            .filter(|status| status.configured)
            .map(|status| status.shell.as_str().to_string())
            .collect()
    }

    /// Returns `true` when all four CLI shims (`php`, `composer`, `mysql`, `psql`) exist in
    /// `<phlox_dir>/bin`.
    pub fn shims_installed(&self) -> bool {
        self.shims_installed
    }

    /// Returns the latest success notice message, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Returns the latest error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Opens (or reopens) the onboarding wizard at Step 1 and refreshes CLI/shell status.
    pub fn open(&mut self) {
        self.refresh_cli_status();
        self.step = OnboardingStep::Welcome;
        self.last_notice = None;
        self.last_error = None;
        self.is_open = true;
    }

    /// Advances to the next step if one exists.
    pub fn next_step(&mut self) {
        if let Some(next) = self.step.next() {
            self.step = next;
            self.last_notice = None;
            self.last_error = None;
            self.refresh_cli_status();
        }
    }

    /// Moves back to the previous step if one exists.
    pub fn prev_step(&mut self) {
        if let Some(prev) = self.step.prev() {
            self.step = prev;
            self.last_notice = None;
            self.last_error = None;
        }
    }

    /// Jumps directly to `step` and refreshes CLI status.
    pub fn go_to_step(&mut self, step: OnboardingStep) {
        self.step = step;
        self.last_notice = None;
        self.last_error = None;
        self.refresh_cli_status();
    }

    /// Re-inspects `<phlox_dir>/bin` shim installation and all shell rc/config files.
    pub fn refresh_cli_status(&mut self) {
        self.shell_statuses = inspect_all_shells(&self.home_dir, self.is_macos);
        self.shims_installed = are_shims_installed(&self.phlox_dir);
    }

    /// Installs `php`, `composer`, `mysql`, and `psql` shims into `<phlox_dir>/bin`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if `phlox-shim` cannot be located or installation fails.
    pub fn install_cli_shims(&mut self) -> Result<usize, String> {
        let Some(shim_bin) = self.shim_binary.clone() else {
            let msg = "Could not locate the `phlox-shim` executable next to `phlox`. Build or reinstall Phlox with `phlox-shim` included.".to_string();
            self.last_notice = None;
            self.last_error = Some(msg.clone());
            return Err(msg);
        };

        match install_shims_for_phlox_dir(&shim_bin, &self.phlox_dir) {
            Ok(installed) => {
                self.refresh_cli_status();
                let count = installed.len();
                self.last_error = None;
                self.last_notice = Some(format!(
                    "Installed {count} CLI shims (php, composer, mysql, psql) into {}.",
                    bin_dir_from_phlox_dir(&self.phlox_dir).display()
                ));
                Ok(count)
            }
            Err(err) => {
                let msg = format!("Failed to install CLI shims: {err}");
                self.last_notice = None;
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Applies 1-click Phlox `PATH` configuration to the currently selected shell's rc/config file.
    ///
    /// Returns `Ok(true)` if the shell was already configured, or `Ok(false)` if updated now.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if updating the shell config file fails.
    pub fn configure_selected_shell_path(&mut self) -> Result<bool, String> {
        let shell = self.selected_shell;

        match apply_shell_path_setup(&self.home_dir, shell, self.is_macos) {
            Ok(result) => {
                self.refresh_cli_status();
                self.last_error = None;
                self.last_notice = Some(if result.already_configured {
                    format!(
                        "{} PATH is already configured in {}.",
                        shell.display_name(),
                        result.config_path.display()
                    )
                } else {
                    format!(
                        "Added Phlox PATH block to {}. Open a new terminal for changes to take effect.",
                        result.config_path.display()
                    )
                });
                Ok(result.already_configured)
            }
            Err(err) => {
                let msg = format!("Failed to configure {} PATH: {err}", shell.display_name());
                self.last_notice = None;
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Marks onboarding as skipped in `<phlox_dir>/onboarding.json` and closes the wizard.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if persisting `onboarding.json` fails.
    pub fn skip_wizard(&mut self) -> Result<(), String> {
        match mark_onboarding_skipped(&self.phlox_dir) {
            Ok(saved) => {
                self.state = saved;
                self.is_open = false;
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                let msg = format!("Failed to save onboarding state: {err}");
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Marks onboarding as completed in `<phlox_dir>/onboarding.json` and closes the wizard.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if persisting `onboarding.json` fails.
    pub fn finish_wizard(&mut self) -> Result<(), String> {
        self.refresh_cli_status();
        let configured_shells = self.configured_shell_names();

        match mark_onboarding_completed(&self.phlox_dir, configured_shells, self.shims_installed) {
            Ok(saved) => {
                self.state = saved;
                self.is_open = false;
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                let msg = format!("Failed to save onboarding state: {err}");
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Renders the First-Run Onboarding Wizard modal when open.
    ///
    /// Returns `true` if the user performed an action that modified CLI shims or shell `PATH`
    /// (allowing the caller to mark Diagnostics/Doctor stale).
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        setup: &mut SetupController,
        dns_status: Option<&DnsResponderStatus>,
    ) -> bool {
        if !self.is_open {
            return false;
        }

        let mut modified_cli_state = false;

        egui::Window::new("Welcome to Phlox - Setup Wizard")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([620.0, 440.0])
            .show(ctx, |ui| {
                self.render_step_indicator(ui);
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .id_salt("onboarding_wizard_body")
                    .max_height(320.0)
                    .show(ui, |ui| match self.step {
                        OnboardingStep::Welcome => self.render_welcome_step(ui),
                        OnboardingStep::SystemSetup => {
                            self.render_system_setup_step(ui, setup, dns_status);
                        }
                        OnboardingStep::CliShimsAndPath => {
                            if self.render_cli_shims_step(ctx, ui) {
                                modified_cli_state = true;
                            }
                        }
                        OnboardingStep::Ready => self.render_ready_step(ui, setup),
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                self.render_footer(ui);
            });

        modified_cli_state
    }

    /// Renders the clickable step progress bar at the top of the wizard.
    fn render_step_indicator(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for (idx, step) in OnboardingStep::ALL.iter().enumerate() {
                if idx > 0 {
                    ui.small("->");
                }

                let is_current = self.step == *step;
                let text = if is_current {
                    egui::RichText::new(step.label()).strong()
                } else {
                    egui::RichText::new(step.label())
                };

                if ui.selectable_label(is_current, text).clicked() {
                    self.go_to_step(*step);
                }
            }
        });
    }

    /// Renders Step 1: Welcome overview.
    fn render_welcome_step(&self, ui: &mut egui::Ui) {
        ui.heading("Fast, Native Local PHP Development");
        ui.add_space(6.0);
        ui.label(
            "Phlox runs your PHP projects using native OS processes (Caddy, Apache httpd, php-fpm, MySQL/MariaDB, and PostgreSQL) with zero Docker or container overhead.",
        );
        ui.add_space(10.0);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("What makes Phlox different:");
            ui.add_space(4.0);
            ui.label("- Isolated self-contained runtimes inside ~/.phlox (never conflicts with Homebrew, apt, or host services).");
            ui.label("- Full Apache .htaccess support behind Caddy with automatic *.test domains and local HTTPS.");
            ui.label("- Project-aware CLI shims (php, composer, mysql, psql) that switch versions per directory automatically.");
        });

        ui.add_space(10.0);
        ui.label(
            "This quick wizard helps you configure one-time wildcard *.test DNS, local HTTPS CA trust, and your shell PATH. You can skip any step and reopen this wizard anytime from the top bar.",
        );
    }

    /// Renders Step 2: One-Time System Setup reusing [`SetupController`].
    fn render_system_setup_step(
        &mut self,
        ui: &mut egui::Ui,
        setup: &mut SetupController,
        dns_status: Option<&DnsResponderStatus>,
    ) {
        ui.heading("One-Time System Setup");
        ui.add_space(4.0);
        ui.label(
            "Configure wildcard *.test local DNS, ports 80/443 capability, and local HTTPS CA trust once so adding projects later requires zero password prompts.",
        );
        ui.add_space(8.0);

        // Card 1: Wildcard *.test DNS + Ports 80/443
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong("1. Wildcard *.test DNS & Ports 80/443");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let running = setup.is_setup_running();
                    let label = if running {
                        "Running Setup..."
                    } else if setup.status().is_dns_ready() {
                        "Re-run Setup"
                    } else {
                        "Run One-Time Setup"
                    };

                    if ui.add_enabled(!running, egui::Button::new(label)).clicked() {
                        setup.trigger_setup();
                    }

                    if ui.button("Recheck").clicked() {
                        setup.refresh_status();
                    }
                });
            });

            ui.add_space(4.0);
            if setup.status().is_dns_ready() {
                ui.colored_label(
                    COLOR_OK,
                    format!(
                        "Configured ({})",
                        setup.status().dns_config_path.display()
                    ),
                );
            } else {
                ui.colored_label(
                    COLOR_WARN,
                    format!(
                        "Not configured yet ({})",
                        setup.status().dns_config_path.display()
                    ),
                );
            }

            if let Some(dns) = dns_status {
                if dns.running {
                    let addr = dns.listen_addr.as_deref().unwrap_or("127.0.0.1:53535");
                    ui.small(format!("Embedded DNS responder active on {addr}."));
                } else if let Some(err) = &dns.error {
                    ui.colored_label(COLOR_ERR, format!("Embedded DNS responder error: {err}"));
                }
            }

            ui.small(&setup.status().port_binding_note);

            if let Some(notice) = setup.last_notice() {
                ui.add_space(2.0);
                ui.colored_label(COLOR_OK, notice);
            }

            if let Some(err) = setup.last_error() {
                ui.add_space(2.0);
                ui.colored_label(COLOR_ERR, err);
            }
        });

        ui.add_space(8.0);

        // Card 2: Local CA Trust (HTTPS)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let ca = setup.ca_status().clone();

            ui.horizontal(|ui| {
                ui.strong("2. Local CA Trust (HTTPS)");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let running = setup.is_ca_trust_running();
                    let label = if running {
                        "Trusting CA..."
                    } else if ca.is_fully_trusted() {
                        "Re-trust Local CA"
                    } else {
                        "Trust Local CA"
                    };
                    let can_trust = ca.ca_cert_exists && !running;

                    if ui.add_enabled(can_trust, egui::Button::new(label)).clicked() {
                        setup.trigger_ca_trust();
                    }
                });
            });

            ui.add_space(4.0);
            if !ca.ca_cert_exists {
                ui.colored_label(
                    COLOR_WARN,
                    "Caddy's local CA certificate will be generated the first time you start an HTTPS project. You can skip this for now and click 'Trust Local CA' from the Projects tab later.",
                );
            } else if ca.is_fully_trusted() {
                ui.colored_label(COLOR_OK, "Local CA is trusted in your OS and Firefox trust stores.");
            } else {
                ui.colored_label(
                    COLOR_WARN,
                    "Local CA certificate exists but is not yet trusted. Click 'Trust Local CA' to install it.",
                );
            }

            if let Some(notice) = setup.ca_last_notice() {
                ui.add_space(2.0);
                ui.colored_label(COLOR_OK, notice);
            }

            if let Some(err) = setup.ca_last_error() {
                ui.add_space(2.0);
                ui.colored_label(COLOR_ERR, err);
            }
        });

        ui.add_space(6.0);
        if ui.button("Skip system setup for now ->").clicked() {
            self.next_step();
        }
    }

    /// Renders Step 3: CLI Shims installation and shell `PATH` setup.
    ///
    /// Returns `true` if shims or shell `PATH` were modified.
    fn render_cli_shims_step(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) -> bool {
        let mut modified = false;
        let bin_dir = bin_dir_from_phlox_dir(&self.phlox_dir);

        ui.heading("CLI Shims & Shell PATH");
        ui.add_space(4.0);
        ui.label(
            "Install project-aware php, composer, mysql, and psql shims into ~/.phlox/bin and prepend it to your shell PATH.",
        );
        ui.add_space(8.0);

        // Section 1: Install CLI shims
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong("1. CLI Shims (~/.phlox/bin)");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn_label = if self.shims_installed {
                        "Reinstall CLI Shims"
                    } else {
                        "Install CLI Shims"
                    };

                    if ui.button(btn_label).clicked() && self.install_cli_shims().is_ok() {
                        modified = true;
                    }
                });
            });

            ui.add_space(4.0);
            if self.shims_installed {
                ui.colored_label(
                    COLOR_OK,
                    format!(
                        "Installed (php, composer, mysql, psql) in {}",
                        bin_dir.display()
                    ),
                );
            } else {
                ui.colored_label(
                    COLOR_WARN,
                    format!(
                        "Shims not installed yet in {}",
                        bin_dir.display()
                    ),
                );
            }
        });

        ui.add_space(8.0);

        // Section 2: Shell PATH configuration
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong("2. Shell PATH:");
                ui.small(format!("Detected: {}", self.detected_shell.display_name()));
                ui.separator();

                for shell in ShellKind::ALL {
                    let configured = self
                        .shell_statuses
                        .iter()
                        .find(|s| s.shell == shell)
                        .is_some_and(|s| s.configured);
                    let label = if configured {
                        format!("{} (Configured)", shell.display_name())
                    } else {
                        shell.display_name().to_string()
                    };

                    if ui
                        .selectable_label(self.selected_shell == shell, label)
                        .clicked()
                    {
                        self.select_shell(shell);
                    }
                }
            });

            ui.add_space(6.0);

            if let Some(status) = self.selected_shell_status().cloned() {
                ui.horizontal(|ui| {
                    if status.configured {
                        ui.colored_label(
                            COLOR_OK,
                            format!("Configured in {}", status.config_path.display()),
                        );
                    } else {
                        ui.colored_label(
                            COLOR_WARN,
                            format!("Not configured in {}", status.config_path.display()),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let apply_label = if status.configured {
                            "Re-apply Shell PATH"
                        } else {
                            "Configure Shell PATH"
                        };

                        if ui.button(apply_label).clicked()
                            && self.configure_selected_shell_path().is_ok()
                        {
                            modified = true;
                        }
                    });
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.small("Or copy this snippet into your shell config manually:");

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Copy Snippet").clicked() {
                            ctx.copy_text(status.manual_snippet.clone());
                            self.last_error = None;
                            self.last_notice = Some(format!(
                                "Copied {} PATH snippet to clipboard.",
                                status.shell.display_name()
                            ));
                        }
                    });
                });

                let mut snippet = status.manual_snippet;
                ui.add(
                    egui::TextEdit::multiline(&mut snippet)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .interactive(false),
                );
            }
        });

        if let Some(notice) = &self.last_notice {
            ui.add_space(6.0);
            ui.colored_label(COLOR_OK, notice);
        }

        if let Some(err) = &self.last_error {
            ui.add_space(6.0);
            ui.colored_label(COLOR_ERR, err);
        }

        modified
    }

    /// Renders Step 4: Summary of configured components and final call-to-action.
    fn render_ready_step(&self, ui: &mut egui::Ui, setup: &SetupController) {
        ui.heading("You're Ready to Use Phlox");
        ui.add_space(6.0);
        ui.label("Here is a summary of your current setup:");
        ui.add_space(8.0);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());

            let dns_ready = setup.status().is_dns_ready();
            ui.horizontal(|ui| {
                ui.strong("Wildcard *.test DNS:");
                if dns_ready {
                    ui.colored_label(COLOR_OK, "Configured");
                } else {
                    ui.colored_label(COLOR_WARN, "Not configured yet (can run from Projects tab)");
                }
            });

            let ca_ready = setup.ca_status().is_fully_trusted();
            ui.horizontal(|ui| {
                ui.strong("Local HTTPS CA Trust:");
                if ca_ready {
                    ui.colored_label(COLOR_OK, "Trusted");
                } else {
                    ui.colored_label(COLOR_WARN, "Pending (available after first HTTPS project)");
                }
            });

            ui.horizontal(|ui| {
                ui.strong("CLI Shims (~/.phlox/bin):");
                if self.shims_installed {
                    ui.colored_label(COLOR_OK, "Installed (php, composer, mysql, psql)");
                } else {
                    ui.colored_label(COLOR_WARN, "Not installed yet");
                }
            });

            let configured_shells = self.configured_shell_names();
            ui.horizontal(|ui| {
                ui.strong("Shell PATH:");
                if configured_shells.is_empty() {
                    ui.colored_label(COLOR_WARN, "Not configured yet");
                } else {
                    ui.colored_label(
                        COLOR_OK,
                        format!("Configured ({})", configured_shells.join(", ")),
                    );
                }
            });
        });

        ui.add_space(10.0);
        ui.label(
            "Tip: Open a new terminal window and run `which php` to confirm it resolves to ~/.phlox/bin/php. You can reopen this Setup Wizard anytime from the top bar.",
        );

        if let Some(err) = &self.last_error {
            ui.add_space(6.0);
            ui.colored_label(COLOR_ERR, err);
        }
    }

    /// Renders the bottom navigation bar (`Skip Setup`, `Back`, `Next`, `Finish & Open Phlox`).
    fn render_footer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.step != OnboardingStep::Ready && ui.button("Skip Setup").clicked() {
                let _ = self.skip_wizard();
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.step == OnboardingStep::Ready {
                    if ui.button("Finish & Open Phlox").clicked() {
                        let _ = self.finish_wizard();
                    }
                } else if ui.button("Next ->").clicked() {
                    self.next_step();
                }

                if self.step.prev().is_some() && ui.button("<- Back").clicked() {
                    self.prev_step();
                }
            });
        });
    }
}

/// Resolves the `phlox-shim` binary path via `PHLOX_SHIM_BIN` or sibling executable lookup.
pub fn resolve_shim_binary() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os(PHLOX_SHIM_BIN_ENV) {
        if !env_bin.is_empty() {
            let path = PathBuf::from(env_bin);

            if path.is_file() {
                return Some(path);
            }
        }
    }

    let current_exe = std::env::current_exe().ok()?;
    let exe_dir = current_exe.parent()?;
    let sibling = exe_dir.join(SHIM_BIN_NAME);

    if sibling.is_file() {
        return Some(sibling);
    }

    // When running tests from `target/debug/deps/`, `phlox-shim` may live one directory up.
    let parent_sibling = exe_dir.parent().map(|dir| dir.join(SHIM_BIN_NAME))?;

    if parent_sibling.is_file() {
        return Some(parent_sibling);
    }

    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{
        OnboardingStatus, FISH_PATH_ADD_LINE, PHLOX_PATH_BEGIN_MARKER, POSIX_PATH_EXPORT_LINE,
    };

    use super::*;

    /// Lightweight RAII temporary directory for isolated onboarding wizard unit tests.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        /// Creates a unique directory inside `std::env::temp_dir()`.
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "phlox-wizard-test-{label}-{}-{id}",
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

    /// Writes a fake executable `phlox-shim` binary for testing shim installation.
    fn write_fake_shim(path: &Path) {
        fs::write(path, "#!/bin/sh\nexit 0\n").expect("write fake shim");
        let mut perms = fs::metadata(path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("chmod");
    }

    #[test]
    fn wizard_auto_opens_on_fresh_phlox_dir_navigates_steps_and_persists_finish() {
        let temp = TempDir::new("finish");
        let home = temp.path().join("home");
        let phlox_dir = home.join(".phlox");
        let fake_shim = temp.path().join("phlox-shim");

        fs::create_dir_all(&home).expect("create home");
        fs::write(home.join(".zshrc"), "# existing zshrc\n").expect("seed .zshrc");
        write_fake_shim(&fake_shim);

        let mut wizard = OnboardingWizard::with_paths(
            phlox_dir.clone(),
            home.clone(),
            true,
            ShellKind::Zsh,
            Some(fake_shim.clone()),
        );

        // Fresh ~/.phlox auto-opens on Welcome.
        assert!(wizard.is_open());
        assert_eq!(wizard.step(), OnboardingStep::Welcome);
        assert_eq!(wizard.detected_shell(), ShellKind::Zsh);
        assert_eq!(wizard.selected_shell(), ShellKind::Zsh);
        assert!(!wizard.shims_installed());

        // Navigate forward and backward across steps.
        wizard.prev_step();
        assert_eq!(wizard.step(), OnboardingStep::Welcome);

        wizard.next_step();
        assert_eq!(wizard.step(), OnboardingStep::SystemSetup);

        wizard.next_step();
        assert_eq!(wizard.step(), OnboardingStep::CliShimsAndPath);

        // Install CLI shims and configure zsh + fish PATH in tempdir home.
        let installed_count = wizard.install_cli_shims().expect("install shims");
        assert_eq!(installed_count, 4);
        assert!(wizard.shims_installed());

        let first_zsh = wizard
            .configure_selected_shell_path()
            .expect("configure zsh");
        assert!(!first_zsh);
        let second_zsh = wizard
            .configure_selected_shell_path()
            .expect("re-configure zsh");
        assert!(second_zsh);

        wizard.select_shell(ShellKind::Fish);
        let first_fish = wizard
            .configure_selected_shell_path()
            .expect("configure fish");
        assert!(!first_fish);

        let zsh_contents = fs::read_to_string(home.join(".zshrc")).expect("read .zshrc");
        assert!(zsh_contents.contains("# existing zshrc"));
        assert!(zsh_contents.contains(POSIX_PATH_EXPORT_LINE));
        assert_eq!(zsh_contents.matches(PHLOX_PATH_BEGIN_MARKER).count(), 1);

        let fish_contents =
            fs::read_to_string(home.join(".config/fish/config.fish")).expect("read config.fish");
        assert!(fish_contents.contains(FISH_PATH_ADD_LINE));

        assert_eq!(
            wizard.configured_shell_names(),
            vec!["zsh".to_string(), "fish".to_string()]
        );

        // Advance to Ready and finish.
        wizard.next_step();
        assert_eq!(wizard.step(), OnboardingStep::Ready);
        wizard.next_step();
        assert_eq!(wizard.step(), OnboardingStep::Ready);

        wizard.finish_wizard().expect("finish wizard");
        assert!(!wizard.is_open());
        assert_eq!(wizard.state().status, OnboardingStatus::Completed);

        // Restarting Phlox with the same ~/.phlox stays dismissed, while open() reopens manually.
        let mut restarted = OnboardingWizard::with_paths(
            phlox_dir,
            home,
            true,
            ShellKind::Zsh,
            Some(fake_shim),
        );
        assert!(!restarted.is_open());
        assert!(restarted.shims_installed());

        restarted.open();
        assert!(restarted.is_open());
        assert_eq!(restarted.step(), OnboardingStep::Welcome);
    }

    #[test]
    fn wizard_skip_persists_dismissal_and_reports_missing_shim_binary_cleanly() {
        let temp = TempDir::new("skip");
        let home = temp.path().join("home");
        let phlox_dir = home.join(".phlox");
        fs::create_dir_all(&home).expect("create home");

        let mut wizard = OnboardingWizard::with_paths(
            phlox_dir.clone(),
            home.clone(),
            false,
            ShellKind::Bash,
            None,
        );
        assert!(wizard.is_open());

        // Missing phlox-shim binary returns a clear error without panicking.
        let err = wizard
            .install_cli_shims()
            .expect_err("missing shim binary should error");
        assert!(err.contains("phlox-shim"));
        assert!(wizard.last_error().is_some());

        // Skipping persists Skipped state and suppresses auto-open on restart.
        wizard.skip_wizard().expect("skip wizard");
        assert!(!wizard.is_open());
        assert_eq!(wizard.state().status, OnboardingStatus::Skipped);

        let restarted = OnboardingWizard::with_paths(
            phlox_dir,
            home,
            false,
            ShellKind::Bash,
            None,
        );
        assert!(!restarted.is_open());
        assert_eq!(restarted.state().status, OnboardingStatus::Skipped);
    }
}
