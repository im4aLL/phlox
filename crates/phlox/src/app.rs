//! Primary `egui` desktop application state and rendering for Phlox.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use phlox_core::{DaemonStatus, DnsResponderStatus, IpcClient, PortConflict};

use crate::db_webui_actions::DbWebUiController;
use crate::doctor_panel::{DoctorPanel, DoctorPanelAction};
use crate::hosts_panel::HostsController;
use crate::logs_panel::LogsPanel;
use crate::onboarding_wizard::OnboardingWizard;
use crate::php_ini::PhpIniController;
use crate::project_actions::ProjectLifecycleController;
use crate::projects_panel::ProjectsPanel;
use crate::runtime_downloads::RuntimeDownloadController;
use crate::runtimes_panel::RuntimesPanel;
use crate::setup_panel::SetupController;
use crate::sidecar::SidecarDaemon;
use crate::tray::{
    render_quit_confirmation_dialog, ActiveProjectSummary, QuitDialogChoice, SystemTray,
    TrayQuitStateMachine, WindowLifecycleEffect,
};
use crate::uninstall_modal::{UninstallModal, UninstallModalAction};

/// Interval between automatic daemon status refreshes in the GUI.
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Fast repaint interval while one or more runtime downloads are actively progressing.
const DOWNLOAD_REPAINT_INTERVAL: Duration = Duration::from_millis(50);

/// Active daemon connection state displayed by [`PhloxApp`].
enum DaemonState {
    /// Sidecar daemon is running and managed by the GUI.
    Running {
        sidecar: SidecarDaemon,
        status: Box<DaemonStatus>,
        last_error: Option<String>,
    },
    /// Sidecar daemon failed to start or connect on launch.
    StartupFailed { socket_path: PathBuf, error: String },
}

/// Active primary view tab in the Phlox desktop window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    /// Registered PHP projects list and lifecycle controls.
    Projects,
    /// Runtime Manager view for installing, inspecting disk usage of, and uninstalling runtimes.
    Runtimes,
    /// Per-project PHP error logs and service diagnostic logs viewer.
    Logs,
    /// Built-in Diagnostics / Doctor health checks view.
    Doctor,
}

/// Root `eframe::App` implementation for the Phlox desktop window.
pub struct PhloxApp {
    state: DaemonState,
    active_tab: ActiveTab,
    projects: ProjectsPanel,
    runtimes: RuntimesPanel,
    logs: LogsPanel,
    doctor: DoctorPanel,
    runtime_downloads: RuntimeDownloadController,
    lifecycle: ProjectLifecycleController,
    db_webui: DbWebUiController,
    php_ini: PhpIniController,
    setup: SetupController,
    hosts: HostsController,
    onboarding: OnboardingWizard,
    uninstall: UninstallModal,
    tray: Option<SystemTray>,
    tray_state: TrayQuitStateMachine,
    last_poll: Instant,
}

impl PhloxApp {
    /// Creates a [`PhloxApp`] connected to a running [`SidecarDaemon`].
    pub fn connected(sidecar: SidecarDaemon, status: DaemonStatus) -> Self {
        let mut lifecycle = ProjectLifecycleController::new();
        let mut setup = SetupController::open_default();
        setup.sync_dns_status(&status.dns);

        if let Ok(states) = sidecar.list_project_states() {
            lifecycle.apply_states(states);
        }

        let projects = ProjectsPanel::open_default();
        let hosts = HostsController::open_default(projects.projects());

        Self {
            state: DaemonState::Running {
                sidecar,
                status: Box::new(status),
                last_error: None,
            },
            active_tab: ActiveTab::Projects,
            projects,
            runtimes: RuntimesPanel::new(),
            logs: LogsPanel::open_default(),
            doctor: DoctorPanel::open_default(),
            runtime_downloads: RuntimeDownloadController::open_default(),
            lifecycle,
            db_webui: DbWebUiController::new(),
            php_ini: PhpIniController::open_default(),
            setup,
            hosts,
            onboarding: OnboardingWizard::open_default(),
            uninstall: UninstallModal::open_default(),
            tray: None,
            tray_state: TrayQuitStateMachine::new(false),
            last_poll: Instant::now(),
        }
    }

    /// Creates a [`PhloxApp`] showing a sidecar startup failure so the user can inspect it.
    pub fn startup_failed(socket_path: PathBuf, error: String) -> Self {
        let projects = ProjectsPanel::open_default();
        let hosts = HostsController::open_default(projects.projects());

        Self {
            state: DaemonState::StartupFailed { socket_path, error },
            active_tab: ActiveTab::Projects,
            projects,
            runtimes: RuntimesPanel::new(),
            logs: LogsPanel::open_default(),
            doctor: DoctorPanel::open_default(),
            runtime_downloads: RuntimeDownloadController::open_default(),
            lifecycle: ProjectLifecycleController::new(),
            db_webui: DbWebUiController::new(),
            php_ini: PhpIniController::open_default(),
            setup: SetupController::open_default(),
            hosts,
            onboarding: OnboardingWizard::open_default(),
            uninstall: UninstallModal::open_default(),
            tray: None,
            tray_state: TrayQuitStateMachine::new(false),
            last_poll: Instant::now(),
        }
    }

    /// Attempts to initialize the native OS system tray icon on the active `eframe` UI thread.
    ///
    /// Falls back cleanly to standard window close behavior when tray initialization fails.
    pub fn init_tray(&mut self, ctx: &egui::Context) {
        let tray = SystemTray::try_init(ctx, self.lifecycle.running_count());
        self.tray_state.set_tray_active(tray.is_some());
        self.tray = tray;
    }

    /// Returns a cloned [`DnsResponderStatus`] snapshot when the sidecar daemon is connected.
    fn dns_status(&self) -> Option<DnsResponderStatus> {
        match &self.state {
            DaemonState::Running {
                status,
                last_error: None,
                ..
            } => Some(status.dns.clone()),
            _ => None,
        }
    }

    /// Returns active port conflicts reported by the connected sidecar daemon, if any.
    fn port_conflicts(&self) -> Vec<PortConflict> {
        match &self.state {
            DaemonState::Running {
                status,
                last_error: None,
                ..
            } => status.port_conflicts.clone(),
            _ => Vec::new(),
        }
    }

    /// Returns a cloned [`IpcClient`] when the sidecar daemon is currently connected.
    fn ipc_client(&self) -> Option<IpcClient> {
        match &self.state {
            DaemonState::Running {
                sidecar,
                last_error: None,
                ..
            } => Some(sidecar.ipc_client()),
            _ => None,
        }
    }

    /// Queries the sidecar for fresh [`DaemonStatus`], running project states, and project disk health.
    fn refresh_status(&mut self) {
        self.last_poll = Instant::now();
        self.projects.refresh_path_health();

        if let DaemonState::Running {
            sidecar,
            status,
            last_error,
        } = &mut self.state
        {
            match sidecar.status() {
                Ok(next_status) => {
                    self.setup.sync_dns_status(&next_status.dns);
                    **status = next_status;
                    *last_error = None;

                    if let Ok(project_states) = sidecar.list_project_states() {
                        self.lifecycle.apply_states(project_states);
                    }
                }
                Err(err) => {
                    *last_error = Some(err.to_string());
                    self.lifecycle.clear_running_states();
                }
            }
        }
    }

    /// Shuts down the managed sidecar daemon if one is running.
    fn shutdown_sidecar(&mut self) {
        if let DaemonState::Running { sidecar, .. } = &mut self.state {
            sidecar.shutdown();
        }
    }

    /// Collects human-readable summaries of all projects currently running under `phloxd`.
    fn active_project_summaries(&self) -> Vec<ActiveProjectSummary> {
        let registered = self.projects.projects();

        self.lifecycle
            .running_states()
            .map(|state| {
                let name = registered
                    .iter()
                    .find(|project| project.id == state.project_id)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| state.domain.clone());

                ActiveProjectSummary {
                    id: state.project_id,
                    name,
                    domain: state.domain.clone(),
                }
            })
            .collect()
    }

    /// Executes viewport and daemon lifecycle effects emitted by [`TrayQuitStateMachine`].
    fn apply_lifecycle_effects(
        &mut self,
        ctx: &egui::Context,
        effects: Vec<WindowLifecycleEffect>,
    ) {
        for effect in effects {
            match effect {
                WindowLifecycleEffect::CancelClose => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                WindowLifecycleEffect::HideWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                WindowLifecycleEffect::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                WindowLifecycleEffect::ShutdownAndClose => {
                    self.shutdown_sidecar();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    /// Polls system tray menu events, syncs tray status text, and intercepts window close events.
    fn poll_tray_and_window_lifecycle(&mut self, ctx: &egui::Context) {
        let running = self.active_project_summaries();

        if let Some(tray) = &mut self.tray {
            tray.update_status(running.len());
        }

        self.tray_state.sync_confirmation_projects(&running);

        let tray_actions = self
            .tray
            .as_ref()
            .map(SystemTray::poll_actions)
            .unwrap_or_default();

        for action in tray_actions {
            let effects = self.tray_state.handle_tray_action(action, &running);
            self.apply_lifecycle_effects(ctx, effects);
        }

        if ctx.input(|input| input.viewport().close_requested()) {
            let effects = self.tray_state.on_window_close_requested(&running);
            self.apply_lifecycle_effects(ctx, effects);
        }
    }

    /// Renders the quit confirmation modal if a quit was requested while services are running.
    fn render_quit_confirmation_if_open(&mut self, ctx: &egui::Context) {
        let Some(confirmation) = self.tray_state.quit_confirmation().cloned() else {
            return;
        };

        let Some(choice) =
            render_quit_confirmation_dialog(ctx, &confirmation, self.tray_state.is_tray_active())
        else {
            return;
        };

        match choice {
            QuitDialogChoice::Cancel => {
                self.tray_state.on_quit_cancelled();
            }
            QuitDialogChoice::MinimizeToTray => {
                let effects = self.tray_state.on_minimize_to_tray();
                self.apply_lifecycle_effects(ctx, effects);
            }
            QuitDialogChoice::ConfirmShutdown => {
                let effects = self.tray_state.on_quit_confirmed();
                self.apply_lifecycle_effects(ctx, effects);
            }
        }
    }

    /// Renders the top status bar with daemon health summary and window actions.
    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("phlox_top_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading("Phlox");
                ui.separator();

                ui.selectable_value(&mut self.active_tab, ActiveTab::Projects, "Projects");
                if ui
                    .selectable_value(&mut self.active_tab, ActiveTab::Runtimes, "Runtimes")
                    .clicked()
                {
                    self.runtimes.mark_dirty();
                }
                if ui
                    .selectable_value(&mut self.active_tab, ActiveTab::Logs, "Logs")
                    .clicked()
                {
                    self.logs.mark_dirty();
                }
                if ui
                    .selectable_value(&mut self.active_tab, ActiveTab::Doctor, "Doctor")
                    .clicked()
                {
                    self.doctor.mark_dirty();
                }

                ui.separator();

                match &self.state {
                    DaemonState::Running {
                        status,
                        last_error: None,
                        ..
                    } => {
                        ui.colored_label(egui::Color32::from_rgb(46, 160, 67), "Daemon Connected");
                        ui.small(format!(
                            "PID {} | Uptime {} | v{}",
                            status.pid,
                            format_uptime(status.uptime_secs),
                            status.version
                        ));
                    }
                    DaemonState::Running {
                        last_error: Some(_),
                        ..
                    } => {
                        ui.colored_label(
                            egui::Color32::from_rgb(218, 54, 51),
                            "Daemon Disconnected",
                        );
                    }
                    DaemonState::StartupFailed { .. } => {
                        ui.colored_label(
                            egui::Color32::from_rgb(218, 54, 51),
                            "Daemon Failed to Start",
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Quit").clicked() {
                        let running = self.active_project_summaries();
                        let effects = self.tray_state.on_quit_requested(&running);
                        self.apply_lifecycle_effects(ctx, effects);
                    }

                    if self.tray_state.is_tray_active() && ui.button("Minimize to Tray").clicked() {
                        let effects = self.tray_state.on_minimize_to_tray();
                        self.apply_lifecycle_effects(ctx, effects);
                    }

                    if ui.button("Refresh").clicked() {
                        self.refresh_status();
                        self.setup.refresh_status();
                        self.projects.reload();
                        self.hosts.refresh(self.projects.projects());
                        self.runtimes.mark_dirty();
                        self.logs.mark_dirty();
                        self.doctor.mark_dirty();
                    }

                    if ui.button("Setup Wizard").clicked() {
                        self.setup.refresh_status();
                        self.onboarding.open();
                    }

                    if ui.button("Uninstall").clicked() {
                        self.uninstall.open();
                    }
                });
            });
            ui.add_space(4.0);
        });
    }
}

impl eframe::App for PhloxApp {
    /// Renders the Phlox desktop window and periodically refreshes daemon status.
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.last_poll.elapsed() >= STATUS_POLL_INTERVAL {
            self.refresh_status();
        }

        let has_active_downloads = self.runtime_downloads.poll();
        if self.runtime_downloads.take_completed_flag() {
            self.runtimes.mark_dirty();
        }
        let has_pending_actions = self.lifecycle.poll();
        let has_pending_db_webui = self.db_webui.poll(&self.runtime_downloads);
        let has_pending_reloads = self.php_ini.poll();
        let has_pending_setup = self.setup.poll();
        let has_pending_hosts = self.hosts.poll(self.projects.projects());

        for url in self.db_webui.drain_ready_urls() {
            ctx.open_url(egui::OpenUrl::new_tab(url));
        }

        self.poll_tray_and_window_lifecycle(ctx);

        if has_active_downloads
            || has_pending_actions
            || has_pending_db_webui
            || has_pending_reloads
            || has_pending_setup
            || has_pending_hosts
        {
            ctx.request_repaint_after(DOWNLOAD_REPAINT_INTERVAL);
        } else {
            ctx.request_repaint_after(STATUS_POLL_INTERVAL);
        }

        let ipc_client = self.ipc_client();
        let dns_status = self.dns_status();
        let port_conflicts = self.port_conflicts();

        self.render_top_bar(ctx);

        egui::CentralPanel::default().show(ctx, |ui| {
            match &self.state {
                DaemonState::Running {
                    last_error: Some(err),
                    ..
                } => {
                    ui.colored_label(
                        egui::Color32::from_rgb(218, 54, 51),
                        format!("Daemon connection error: {err}"),
                    );
                    ui.add_space(8.0);
                }
                DaemonState::StartupFailed { socket_path, error } => {
                    ui.colored_label(
                        egui::Color32::from_rgb(218, 54, 51),
                        format!(
                            "Daemon failed to start on {}: {error}",
                            socket_path.display()
                        ),
                    );
                    ui.add_space(8.0);
                }
                DaemonState::Running {
                    last_error: None, ..
                } => {}
            }

            render_port_conflicts_banner(ui, &port_conflicts);

            match self.active_tab {
                ActiveTab::Projects => {
                    self.setup.render_section(ui, dns_status.as_ref());
                    self.hosts.render_section(ui, self.projects.projects());
                    self.runtime_downloads.render_section(ui);
                    self.projects.show(
                        ctx,
                        ui,
                        &mut self.runtime_downloads,
                        &mut self.lifecycle,
                        &mut self.db_webui,
                        &mut self.php_ini,
                        &mut self.hosts,
                        ipc_client.as_ref(),
                    );
                }
                ActiveTab::Runtimes => {
                    self.runtimes.show(
                        ui,
                        &mut self.runtime_downloads,
                        self.projects.projects(),
                        &self.lifecycle,
                    );
                    if self.runtimes.take_catalog_changed_flag() {
                        self.projects.reload_available_php_versions();
                    }
                }
                ActiveTab::Logs => {
                    self.logs.show(ctx, ui, self.projects.projects());
                }
                ActiveTab::Doctor => {
                    let (daemon_connected, daemon_status, daemon_error) = match &self.state {
                        DaemonState::Running {
                            status,
                            last_error: None,
                            ..
                        } => (true, Some(status.as_ref()), None),
                        DaemonState::Running {
                            last_error: Some(err),
                            ..
                        } => (false, None, Some(err.as_str())),
                        DaemonState::StartupFailed { error, .. } => {
                            (false, None, Some(error.as_str()))
                        }
                    };

                    if let Some(action) = self.doctor.show(
                        ctx,
                        ui,
                        daemon_connected,
                        daemon_status,
                        daemon_error,
                        self.lifecycle.running_count(),
                        self.projects.projects(),
                    ) {
                        match action {
                            DoctorPanelAction::OpenLogsTab => {
                                self.active_tab = ActiveTab::Logs;
                                self.logs.mark_dirty();
                            }
                            DoctorPanelAction::OpenProjectsTab => {
                                self.active_tab = ActiveTab::Projects;
                            }
                            DoctorPanelAction::OpenSetupWizard => {
                                self.setup.refresh_status();
                                self.onboarding.open();
                            }
                            DoctorPanelAction::OpenCleanUninstall => {
                                self.uninstall.open();
                            }
                        }
                    }
                }
            }
        });

        if self
            .onboarding
            .show(ctx, &mut self.setup, dns_status.as_ref())
        {
            self.doctor.mark_dirty();
        }

        if let Some(uninstall_action) = self.uninstall.show(ctx) {
            match uninstall_action {
                UninstallModalAction::ExecuteRequested => {
                    self.shutdown_sidecar();
                    self.lifecycle.clear_running_states();
                    self.uninstall.execute_confirmed_on_host();
                    self.doctor.mark_dirty();
                }
                UninstallModalAction::QuitRequested => {
                    self.shutdown_sidecar();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        self.render_quit_confirmation_if_open(ctx);
    }

    /// Ensures `phloxd` is shut down cleanly before the GUI exits.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_sidecar();
    }
}

/// Renders an actionable warning banner when required Caddy ports (`80`, `443`, `2019`) are occupied.
fn render_port_conflicts_banner(ui: &mut egui::Ui, conflicts: &[PortConflict]) {
    if conflicts.is_empty() {
        return;
    }

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            egui::Color32::from_rgb(218, 54, 51),
            format!(
                "Port Conflict Detected ({} port{} occupied by another service):",
                conflicts.len(),
                if conflicts.len() == 1 { "" } else { "s" }
            ),
        );

        for conflict in conflicts {
            ui.add_space(2.0);
            ui.colored_label(
                egui::Color32::from_rgb(218, 54, 51),
                format!("- {}", conflict.summary()),
            );
        }
    });
    ui.add_space(8.0);
}

/// Formats an elapsed duration in seconds into a compact human-readable string.
pub fn format_uptime(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        return format!("{hours}h {minutes:02}m {seconds:02}s");
    }

    if minutes > 0 {
        return format!("{minutes}m {seconds:02}s");
    }

    format!("{seconds}s")
}

#[cfg(test)]
mod tests {
    use super::format_uptime;

    #[test]
    fn formats_uptime_across_units() {
        assert_eq!(format_uptime(0), "0s");
        assert_eq!(format_uptime(45), "45s");
        assert_eq!(format_uptime(65), "1m 05s");
        assert_eq!(format_uptime(3661), "1h 01m 01s");
    }
}
