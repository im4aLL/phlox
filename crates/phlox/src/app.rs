//! Primary GPUI desktop application state, native menu bar, shell layout, and lifecycle routing.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{EditorState, InputEvent, InputState},
    sidebar::{
        Sidebar, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu, SidebarMenuItem,
        SidebarToggleButton,
    },
    status_bar::StatusBar,
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, TitleBar,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{
    current_process_rss_bytes, DaemonStatus, DnsResponderStatus, IpcClient, PortConflict,
};

use crate::db_webui_actions::DbWebUiController;
use crate::doctor_panel::DoctorPanel;
use crate::hosts_panel::HostsController;
use crate::logs_panel::LogsPanel;
use crate::menu_bar::{NativeMenuAction, NativeMenuBar};
use crate::onboarding_wizard::OnboardingWizard;
use crate::php_ini::PhpIniController;
use crate::project_actions::ProjectLifecycleController;
use crate::projects_panel::ProjectsPanel;
use crate::runtime_downloads::{format_bytes, RuntimeDownloadController};
use crate::runtimes_panel::RuntimesPanel;
use crate::services_panel::ServicesPanel;
use crate::settings_panel::SettingsPanel;
use crate::setup_panel::SetupController;
use crate::sidecar::SidecarDaemon;
use crate::theme::{self, StatusTone};
use crate::tray::{ActiveProjectSummary, SystemTray, TrayQuitStateMachine, WindowLifecycleEffect};
use crate::uninstall_modal::UninstallModal;
use crate::update_check::UpdateChecker;

/// Interval between automatic daemon status refreshes in the GUI.
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Fast UI tick interval for polling background channels, downloads, and tray events.
const TICK_POLL_INTERVAL: Duration = Duration::from_millis(75);

/// Official Phlox website URL displayed in the About dialog.
pub const PHLOX_WEBSITE_URL: &str = "https://phlox.habibhadi.com";

/// Official Phlox GitHub repository URL displayed in the About dialog.
pub const PHLOX_GITHUB_URL: &str = "https://github.com/im4aLL/phlox";

actions!(
    phlox,
    [
        NewProject,
        RefreshAll,
        SwitchToProjects,
        SwitchToRuntimes,
        SwitchToServices,
        SwitchToLogs,
        SwitchToDoctor,
        OpenSettings,
        OpenSetupWizard,
        OpenCleanUninstall,
        MinimizeToTray,
        ShowWindow,
        QuitPhlox,
        AboutPhlox,
    ]
);

/// Active daemon connection state displayed by [`PhloxApp`].
pub(crate) enum DaemonState {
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
    /// Global auxiliary services view (Mailpit, future Valkey/Memcached).
    Services,
    /// Per-project PHP error logs and service diagnostic logs viewer.
    Logs,
    /// Built-in Diagnostics / Doctor health checks view.
    Doctor,
    /// Application settings view (database ports and local service preferences).
    Settings,
}

/// Configures native OS application menus (`Phlox`, `File`, `Edit`, `View`, `Tools`, `Window`)
/// and standard keyboard shortcuts in GPUI.
pub fn configure_app_menus_and_keybindings(cx: &mut App) {
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-n", NewProject, None),
        KeyBinding::new("cmd-r", RefreshAll, None),
        KeyBinding::new("cmd-1", SwitchToProjects, None),
        KeyBinding::new("cmd-2", SwitchToRuntimes, None),
        KeyBinding::new("cmd-3", SwitchToServices, None),
        KeyBinding::new("cmd-4", SwitchToLogs, None),
        KeyBinding::new("cmd-5", SwitchToDoctor, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-q", QuitPhlox, None),
    ]);

    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewProject, None),
        KeyBinding::new("ctrl-r", RefreshAll, None),
        KeyBinding::new("ctrl-1", SwitchToProjects, None),
        KeyBinding::new("ctrl-2", SwitchToRuntimes, None),
        KeyBinding::new("ctrl-3", SwitchToServices, None),
        KeyBinding::new("ctrl-4", SwitchToLogs, None),
        KeyBinding::new("ctrl-5", SwitchToDoctor, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-q", QuitPhlox, None),
    ]);

    cx.set_menus(vec![
        Menu {
            name: "Phlox".into(),
            items: vec![
                MenuItem::action("About Phlox", AboutPhlox),
                MenuItem::separator(),
                MenuItem::action("Settings", OpenSettings),
                MenuItem::action("Setup Wizard...", OpenSetupWizard),
                MenuItem::action("Clean Uninstall...", OpenCleanUninstall),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit Phlox", QuitPhlox),
            ],
            disabled: false,
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Project...", NewProject),
                MenuItem::separator(),
                MenuItem::action("Refresh", RefreshAll),
            ],
            disabled: false,
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Undo", gpui_kit::component::input::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", gpui_kit::component::input::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", gpui_kit::component::input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", gpui_kit::component::input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", gpui_kit::component::input::Paste, OsAction::Paste),
                MenuItem::os_action(
                    "Select All",
                    gpui_kit::component::input::SelectAll,
                    OsAction::SelectAll,
                ),
            ],
            disabled: false,
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Projects", SwitchToProjects),
                MenuItem::action("Runtimes", SwitchToRuntimes),
                MenuItem::action("Services", SwitchToServices),
                MenuItem::action("Logs", SwitchToLogs),
                MenuItem::action("Doctor", SwitchToDoctor),
                MenuItem::action("Settings", OpenSettings),
            ],
            disabled: false,
        },
        Menu {
            name: "Tools".into(),
            items: vec![
                MenuItem::action("Setup Wizard...", OpenSetupWizard),
                MenuItem::action("Run Diagnostics", SwitchToDoctor),
                MenuItem::separator(),
                MenuItem::action("Clean Uninstall...", OpenCleanUninstall),
            ],
            disabled: false,
        },
        Menu {
            name: "Window".into(),
            items: vec![
                MenuItem::action("Minimize to Tray", MinimizeToTray),
                MenuItem::action("Show Phlox", ShowWindow),
            ],
            disabled: false,
        },
    ]);
}

/// Root GPUI view for the Phlox desktop window.
pub struct PhloxApp {
    pub(crate) state: DaemonState,
    pub(crate) active_tab: ActiveTab,
    pub(crate) sidebar_collapsed: bool,
    pub(crate) projects: ProjectsPanel,
    pub(crate) runtimes: RuntimesPanel,
    pub(crate) custom_php_inputs: crate::views::runtimes::CustomPhpFormInputs,
    pub(crate) project_inputs: crate::views::project_modals::ProjectFormInputs,
    pub(crate) projects_search_input: Entity<InputState>,
    pub(crate) group_name_input: Entity<InputState>,
    pub(crate) loaded_group_form_revision: Option<u64>,
    pub(crate) logs: LogsPanel,
    pub(crate) logs_editor: Entity<EditorState>,
    pub(crate) logs_editor_synced_content: String,
    pub(crate) doctor: DoctorPanel,
    pub(crate) runtime_downloads: RuntimeDownloadController,
    pub(crate) lifecycle: ProjectLifecycleController,
    pub(crate) db_webui: DbWebUiController,
    pub(crate) php_ini: PhpIniController,
    pub(crate) setup: SetupController,
    pub(crate) hosts: HostsController,
    pub(crate) onboarding: OnboardingWizard,
    pub(crate) settings: SettingsPanel,
    pub(crate) settings_inputs: crate::views::settings::SettingsPortInputs,
    pub(crate) services: ServicesPanel,
    pub(crate) services_inputs: crate::views::services::ServicesInputs,
    pub(crate) uninstall: UninstallModal,
    update_checker: UpdateChecker,
    tray: Option<SystemTray>,
    menu_bar: Option<NativeMenuBar>,
    pub(crate) tray_state: TrayQuitStateMachine,
    app_memory_bytes: Option<u64>,
    last_poll: Instant,
    focus_handle: FocusHandle,
    _poll_task: Option<Task<()>>,
    _appearance_sub: Option<Subscription>,
    _search_sub: Subscription,
}

impl PhloxApp {
    /// Creates a [`PhloxApp`] connected to a running [`SidecarDaemon`].
    pub fn connected(
        sidecar: SidecarDaemon,
        status: DaemonStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut lifecycle = ProjectLifecycleController::new();
        let mut setup = SetupController::open_default();
        setup.sync_dns_status(&status.dns);

        if let Ok(states) = sidecar.list_project_states() {
            lifecycle.apply_states(states);
        }

        let projects = ProjectsPanel::open_default();
        let hosts = HostsController::open_default(projects.projects());

        let mut app = Self::build(
            DaemonState::Running {
                sidecar,
                status: Box::new(status),
                last_error: None,
            },
            projects,
            hosts,
            lifecycle,
            setup,
            window,
            cx,
        );
        app.init_runtime_hooks(window, cx);
        app
    }

    /// Creates a [`PhloxApp`] showing a sidecar startup failure so the user can inspect it.
    pub fn startup_failed(
        socket_path: PathBuf,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let projects = ProjectsPanel::open_default();
        let hosts = HostsController::open_default(projects.projects());

        let mut app = Self::build(
            DaemonState::StartupFailed { socket_path, error },
            projects,
            hosts,
            ProjectLifecycleController::new(),
            SetupController::open_default(),
            window,
            cx,
        );
        app.init_runtime_hooks(window, cx);
        app
    }

    /// Constructs the internal [`PhloxApp`] state prior to attaching window/background hooks.
    fn build(
        state: DaemonState,
        projects: ProjectsPanel,
        hosts: HostsController,
        lifecycle: ProjectLifecycleController,
        setup: SetupController,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let custom_php_inputs = crate::views::runtimes::CustomPhpFormInputs::new(window, cx);
        let project_inputs = crate::views::project_modals::ProjectFormInputs::new(window, cx);
        let projects_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search projects..."));
        let group_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. Client Work, SaaS, APIs"));
        let _search_sub = cx.subscribe(
            &projects_search_input,
            |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().to_string();
                    this.projects.set_search_query(query);
                    cx.notify();
                }
            },
        );
        let settings_inputs = crate::views::settings::SettingsPortInputs::new();
        let logs_editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .soft_wrap(true)
                .searchable(true);
            state.set_highlighter_factory(crate::log_highlighter::log_highlighter_factory(), cx);
            state.set_highlighter(crate::log_highlighter::LOG_HIGHLIGHTER_LANGUAGE, cx);
            state
        });
        Self {
            state,
            active_tab: ActiveTab::Projects,
            sidebar_collapsed: false,
            projects,
            runtimes: RuntimesPanel::new(),
            custom_php_inputs,
            project_inputs,
            projects_search_input,
            group_name_input,
            loaded_group_form_revision: None,
            logs: LogsPanel::open_default(),
            logs_editor,
            logs_editor_synced_content: String::new(),
            doctor: DoctorPanel::open_default(),
            runtime_downloads: RuntimeDownloadController::open_default(),
            lifecycle,
            db_webui: DbWebUiController::new(),
            php_ini: PhpIniController::open_default(),
            setup,
            hosts,
            onboarding: OnboardingWizard::open_default(),
            settings: SettingsPanel::open_default(),
            settings_inputs,
            services: ServicesPanel::open_default(),
            services_inputs: crate::views::services::ServicesInputs::new(),
            uninstall: UninstallModal::open_default(),
            update_checker: UpdateChecker::idle(),
            tray: None,
            menu_bar: None,
            tray_state: TrayQuitStateMachine::new(false),
            app_memory_bytes: current_process_rss_bytes(),
            last_poll: Instant::now(),
            focus_handle: cx.focus_handle(),
            _poll_task: None,
            _appearance_sub: None,
            _search_sub,
        }
    }

    /// Initializes system tray, OS appearance subscription, window close guard, and poll timer.
    fn init_runtime_hooks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Sync adaptive OS Light/Dark theme now and on live OS appearance changes.
        theme::sync_system_theme(window, cx);
        self._appearance_sub = Some(cx.observe_window_appearance(window, |this, window, cx| {
            theme::sync_system_theme(window, cx);
            this.logs_editor.update(cx, |state, cx| {
                state.set_highlighter(crate::log_highlighter::LOG_HIGHLIGHTER_LANGUAGE, cx);
            });
            cx.notify();
        }));

        // Initialize native system tray + unified tray menu event receiver.
        let tray = SystemTray::try_init(self.lifecycle.running_count());
        let tray_active = tray.is_some();
        self.tray_state.set_tray_active(tray_active);
        self.tray = tray;
        self.menu_bar = Some(NativeMenuBar::init());
        self.update_checker = UpdateChecker::spawn_once(env!("CARGO_PKG_VERSION"));

        // Intercept OS window close button so close-to-tray and quit confirmation work cleanly.
        let weak_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let mut allow_close = true;
            if let Some(entity) = weak_close.upgrade() {
                entity.update(cx, |this, cx| {
                    let running = this.active_project_summaries();
                    let effects = this.tray_state.on_window_close_requested(&running);
                    let canceled = effects
                        .iter()
                        .any(|e| matches!(e, WindowLifecycleEffect::CancelClose));
                    this.apply_lifecycle_effects(effects, window, cx);
                    allow_close = !canceled;
                });
            }
            allow_close
        });

        // Start periodic background ticker for daemon polling, downloads, IPC, and tray actions.
        let window_handle = window.window_handle();
        let weak = cx.weak_entity();
        self._poll_task = Some(cx.spawn(async move |_, cx| loop {
            cx.background_executor().timer(TICK_POLL_INTERVAL).await;
            match cx.update_window(window_handle, |_, window, cx| {
                if let Some(entity) = weak.upgrade() {
                    entity.update(cx, |this, cx| {
                        this.tick(window, cx);
                    });
                    true
                } else {
                    false
                }
            }) {
                Ok(true) => {}
                Ok(false) => break,
                // Skip this tick if `App` is transiently borrowed (for example during a nested
                // native event loop) instead of permanently terminating the polling loop.
                Err(err) if err.downcast_ref::<std::cell::BorrowMutError>().is_some() => continue,
                Err(_) => break,
            }
        }));
    }

    /// Periodic UI tick polling sidecar status, async controllers, DB web UIs, and tray events.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;

        if self.last_poll.elapsed() >= STATUS_POLL_INTERVAL {
            self.refresh_status();
            changed = true;
        }

        let has_active_downloads = self.runtime_downloads.poll();
        if self.runtime_downloads.take_completed_flag() {
            self.runtimes.mark_dirty();
            changed = true;
        }
        let has_pending_actions = self.lifecycle.poll();
        if self.lifecycle.take_completed_start() {
            self.projects.reload();
            changed = true;
        }
        let has_pending_db_webui = self.db_webui.poll(&self.runtime_downloads);
        let has_pending_reloads = self.php_ini.poll();
        let has_pending_setup = self.setup.poll();
        let has_pending_hosts = self.hosts.poll(self.projects.projects());
        if self.update_checker.poll() {
            changed = true;
        }

        for url in self.db_webui.drain_ready_urls() {
            cx.open_url(&url);
            changed = true;
        }

        let running = self.active_project_summaries();
        if let Some(tray) = &mut self.tray {
            tray.update_status(running.len());
        }
        self.tray_state.sync_confirmation_projects(&running);

        let menu_actions = self
            .menu_bar
            .as_ref()
            .map(NativeMenuBar::poll_actions)
            .unwrap_or_default();

        for action in menu_actions {
            self.handle_menu_action(action, window, cx);
            changed = true;
        }

        if changed
            || has_active_downloads
            || has_pending_actions
            || has_pending_db_webui
            || has_pending_reloads
            || has_pending_setup
            || has_pending_hosts
        {
            cx.notify();
        }
    }

    /// Returns a cloned [`DnsResponderStatus`] snapshot when the sidecar daemon is connected.
    pub(crate) fn dns_status(&self) -> Option<DnsResponderStatus> {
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
    pub(crate) fn port_conflicts(&self) -> Vec<PortConflict> {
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
    pub(crate) fn ipc_client(&self) -> Option<IpcClient> {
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
    pub(crate) fn refresh_status(&mut self) {
        self.last_poll = Instant::now();
        self.app_memory_bytes = current_process_rss_bytes();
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

    /// Handles actions emitted by the Clean Uninstall modal.
    pub(crate) fn handle_uninstall_action(
        &mut self,
        action: crate::uninstall_modal::UninstallModalAction,
        cx: &mut Context<Self>,
    ) {
        use crate::uninstall_modal::UninstallModalAction;
        match action {
            UninstallModalAction::ExecuteRequested => {
                self.shutdown_sidecar();
                self.lifecycle.clear_running_states();
                self.uninstall.execute_confirmed_on_host();
                self.doctor.mark_dirty();
            }
            UninstallModalAction::QuitRequested => {
                self.shutdown_sidecar();
                cx.quit();
            }
        }
        cx.notify();
    }

    /// Shuts down the managed sidecar daemon if one is running.
    pub(crate) fn shutdown_sidecar(&mut self) {
        if let DaemonState::Running { sidecar, .. } = &mut self.state {
            sidecar.shutdown();
        }
    }

    /// Collects human-readable summaries of all projects currently running under `phloxd`.
    pub(crate) fn active_project_summaries(&self) -> Vec<ActiveProjectSummary> {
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

    /// Executes window and daemon lifecycle effects emitted by [`TrayQuitStateMachine`].
    pub(crate) fn apply_lifecycle_effects(
        &mut self,
        effects: Vec<WindowLifecycleEffect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for effect in effects {
            match effect {
                WindowLifecycleEffect::CancelClose => {}
                WindowLifecycleEffect::HideWindow => {
                    cx.hide();
                }
                WindowLifecycleEffect::ShowWindow => {
                    cx.activate(true);
                    window.activate_window();
                }
                WindowLifecycleEffect::ShutdownAndClose => {
                    self.shutdown_sidecar();
                    cx.quit();
                }
            }
        }
    }

    /// Switches to the requested [`ActiveTab`] and marks lazy panels dirty when entering them.
    pub(crate) fn select_tab(&mut self, tab: ActiveTab) {
        self.active_tab = tab;
        match tab {
            ActiveTab::Projects => {}
            ActiveTab::Runtimes => self.runtimes.mark_dirty(),
            ActiveTab::Services => {
                self.services.clear_feedback();
                self.services.mark_dirty();
            }
            ActiveTab::Logs => self.logs.mark_dirty(),
            ActiveTab::Doctor => self.doctor.mark_dirty(),
            ActiveTab::Settings => {
                self.settings.clear_feedback();
                self.settings.mark_dirty();
            }
        }
    }

    /// Refreshes daemon status, projects, hosts, runtimes, logs, and diagnostics in one pass.
    pub(crate) fn refresh_all(&mut self) {
        self.refresh_status();
        self.setup.refresh_status();
        self.projects.reload();
        self.hosts.refresh(self.projects.projects());
        self.runtimes.mark_dirty();
        self.logs.mark_dirty();
        self.doctor.mark_dirty();
        self.settings.mark_dirty();
    }

    /// Dispatches a [`NativeMenuAction`] emitted by the OS menu bar, system tray, or shortcut.
    pub(crate) fn handle_menu_action(
        &mut self,
        action: NativeMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let running = self.active_project_summaries();

        match action {
            NativeMenuAction::NewProject => {
                self.select_tab(ActiveTab::Projects);
                self.projects.open_add_project_modal();
            }
            NativeMenuAction::RefreshAll => {
                self.refresh_all();
            }
            NativeMenuAction::SwitchTab(tab) => {
                self.select_tab(tab);
            }
            NativeMenuAction::OpenSetupWizard => {
                self.setup.refresh_status();
                self.onboarding.open();
            }
            NativeMenuAction::OpenSettings => {
                self.select_tab(ActiveTab::Settings);
            }
            NativeMenuAction::OpenCleanUninstall => {
                self.uninstall.open();
            }
            NativeMenuAction::MinimizeToTray => {
                let effects = self.tray_state.on_minimize_to_tray();
                self.apply_lifecycle_effects(effects, window, cx);
            }
            NativeMenuAction::ShowWindow => {
                let effects = self.tray_state.on_tray_show();
                self.apply_lifecycle_effects(effects, window, cx);
            }
            NativeMenuAction::Quit => {
                let effects = self.tray_state.on_quit_requested(&running);
                self.apply_lifecycle_effects(effects, window, cx);
            }
        }

        cx.notify();
    }

    /// Synchronizes `phloxd` and project connection details after a database port change in Settings.
    pub(crate) fn apply_db_port_change(&mut self, engine: phlox_core::DbEngine, version: &str) {
        if let DaemonState::Running { sidecar, .. } = &self.state {
            match sidecar.restart_db_instance(engine.as_str(), version) {
                Ok(status) => {
                    if status.restarted {
                        self.settings.set_feedback(Ok(status.message));
                    }
                }
                Err(err) => {
                    self.settings.set_feedback(Err(format!(
                        "Saved port in registry, but failed to restart {} {}: {err}",
                        engine.display_name(),
                        version
                    )));
                }
            }
        }

        self.projects.reload();
    }

    /// Renders the native [`TitleBar`] with sidebar toggle, app title, and quick actions.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let collapsed = self.sidebar_collapsed;

        TitleBar::new().child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .pr_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            SidebarToggleButton::new()
                                .collapsed(collapsed)
                                .accessibility_label("Toggle navigation sidebar")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar_collapsed = !this.sidebar_collapsed;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child("Phlox"),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("titlebar-refresh")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::RefreshCw))
                                .tooltip("Refresh All")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh_all();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("titlebar-wizard")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::WandSparkles))
                                .tooltip("Setup Wizard")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.setup.refresh_status();
                                    this.onboarding.open();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("titlebar-settings")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::Settings))
                                .tooltip("Settings")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.select_tab(ActiveTab::Settings);
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    /// Renders the collapsible left [`Sidebar`] with brand emblem, navigation, and daemon footer.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running_count = self.lifecycle.running_count();
        let total_projects = self.projects.projects().len();
        let collapsed = self.sidebar_collapsed;

        let version_text = match &self.state {
            DaemonState::Running { status, .. } => format!("v{}", status.version),
            DaemonState::StartupFailed { .. } => format!("v{}", env!("CARGO_PKG_VERSION")),
        };

        let project_badge = if running_count > 0 {
            Some((format!("{running_count} on"), StatusTone::Success))
        } else if total_projects > 0 {
            Some((total_projects.to_string(), StatusTone::Neutral))
        } else {
            None
        };

        let mut projects_item = SidebarMenuItem::new("Projects")
            .icon(Icon::new(LucideIcon::FolderCode))
            .active(self.active_tab == ActiveTab::Projects)
            .on_click(cx.listener(|this, _, _, cx| {
                this.select_tab(ActiveTab::Projects);
                cx.notify();
            }));

        if let Some((label, tone)) = project_badge {
            projects_item =
                projects_item.suffix(move |_, _| theme::status_tag(label.clone(), tone));
        }

        let runtimes_item = SidebarMenuItem::new("Runtimes")
            .icon(Icon::new(LucideIcon::Cpu))
            .active(self.active_tab == ActiveTab::Runtimes)
            .on_click(cx.listener(|this, _, _, cx| {
                this.select_tab(ActiveTab::Runtimes);
                cx.notify();
            }));

        let services_item = SidebarMenuItem::new("Services")
            .icon(Icon::new(LucideIcon::Mail))
            .active(self.active_tab == ActiveTab::Services)
            .on_click(cx.listener(|this, _, _, cx| {
                this.select_tab(ActiveTab::Services);
                cx.notify();
            }));

        let logs_item = SidebarMenuItem::new("Logs")
            .icon(Icon::new(LucideIcon::ScrollText))
            .active(self.active_tab == ActiveTab::Logs)
            .on_click(cx.listener(|this, _, _, cx| {
                this.select_tab(ActiveTab::Logs);
                cx.notify();
            }));

        let doctor_item = SidebarMenuItem::new("Doctor")
            .icon(Icon::new(LucideIcon::Stethoscope))
            .active(self.active_tab == ActiveTab::Doctor)
            .on_click(cx.listener(|this, _, _, cx| {
                this.select_tab(ActiveTab::Doctor);
                cx.notify();
            }));

        let settings_item = SidebarMenuItem::new("Settings")
            .icon(Icon::new(LucideIcon::Settings))
            .active(self.active_tab == ActiveTab::Settings)
            .on_click(cx.listener(|this, _, _, cx| {
                this.select_tab(ActiveTab::Settings);
                cx.notify();
            }));

        let (daemon_label, daemon_tone, daemon_sub, daemon_memory_bytes) = match &self.state {
            DaemonState::Running {
                status,
                last_error: None,
                ..
            } => (
                "Daemon Active",
                StatusTone::Success,
                format!("PID {} | {}", status.pid, format_uptime(status.uptime_secs)),
                status.memory_bytes,
            ),
            DaemonState::Running {
                last_error: Some(_),
                ..
            } => (
                "Disconnected",
                StatusTone::Danger,
                "phloxd unreachable".to_string(),
                None,
            ),
            DaemonState::StartupFailed { .. } => (
                "Startup Failed",
                StatusTone::Danger,
                "Check daemon error".to_string(),
                None,
            ),
        };

        let memory_sub = match (self.app_memory_bytes, daemon_memory_bytes) {
            (Some(app_mem), Some(svc_mem)) => Some(format!(
                "App {} | Services {}",
                format_bytes(app_mem),
                format_bytes(svc_mem)
            )),
            (Some(app_mem), None) => Some(format!("App {}", format_bytes(app_mem))),
            (None, Some(svc_mem)) => Some(format!("Services {}", format_bytes(svc_mem))),
            (None, None) => None,
        };

        Sidebar::new("phlox-sidebar")
            .collapsed(collapsed)
            .header(
                SidebarHeader::new().child(
                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .child(theme::brand_emblem(cx))
                        .when(!collapsed, |el| {
                            el.child(
                                v_flex()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .line_height(relative(1.05))
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child("Phlox"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .line_height(relative(1.0))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(version_text),
                                    ),
                            )
                        }),
                ),
            )
            .child(
                SidebarGroup::new("WORKSPACE").child(
                    SidebarMenu::new()
                        .child(projects_item)
                        .child(runtimes_item)
                        .child(services_item)
                        .child(logs_item)
                        .child(doctor_item)
                        .child(settings_item),
                ),
            )
            .footer(
                SidebarFooter::new().child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .when(!collapsed, |el| {
                            el.items_start()
                                .child(theme::status_tag(daemon_label, daemon_tone))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(daemon_sub),
                                )
                                .when_some(memory_sub, |el, mem_text| {
                                    el.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(mem_text),
                                    )
                                })
                        })
                        .when(collapsed, |el| {
                            el.items_center().child(
                                Icon::new(match daemon_tone {
                                    StatusTone::Success => IconName::CircleCheck,
                                    _ => IconName::CircleX,
                                })
                                .text_color(match daemon_tone {
                                    StatusTone::Success => cx.theme().success,
                                    _ => cx.theme().danger,
                                }),
                            )
                        }),
                ),
            )
    }

    /// Renders the bottom [`StatusBar`] showing live daemon, DNS, CA, and active project counts.
    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running_count = self.lifecycle.running_count();
        let available_update = self.update_checker.available().cloned();
        let dns_ready =
            self.setup.status().is_dns_ready() && self.dns_status().is_some_and(|dns| dns.running);
        let ca_trusted = self.setup.ca_status().is_fully_trusted();

        let projects_text = match running_count {
            0 => "All sites stopped".to_string(),
            1 => "1 site running".to_string(),
            n => format!("{n} sites running"),
        };

        StatusBar::new()
            .px_3()
            .left(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("statusbar-dns-status")
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setup.refresh_status();
                                this.onboarding.open();
                                cx.notify();
                            }))
                            .child(theme::status_tag(
                                if dns_ready { "DNS *.test" } else { "DNS Setup" },
                                if dns_ready {
                                    StatusTone::Success
                                } else {
                                    StatusTone::Warning
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("statusbar-ca-status")
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setup.refresh_status();
                                this.onboarding.open();
                                cx.notify();
                            }))
                            .child(theme::status_tag(
                                if ca_trusted {
                                    "HTTPS CA Trusted"
                                } else {
                                    "HTTPS CA Pending"
                                },
                                if ca_trusted {
                                    StatusTone::Success
                                } else {
                                    StatusTone::Neutral
                                },
                            )),
                    ),
            )
            .right(
                h_flex()
                    .items_center()
                    .gap_2()
                    .when_some(available_update, |el, update| {
                        let url = update.url;
                        let label = format!("Update v{}", update.version);
                        el.child(
                            div()
                                .id("statusbar-update-available")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&url);
                                })
                                .child(theme::status_tag(label, StatusTone::Accent)),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(projects_text),
                    )
                    .child(
                        Button::new("statusbar-uninstall")
                            .ghost()
                            .xsmall()
                            .label("Clean Uninstall")
                            .disabled(self.uninstall.is_open())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.uninstall.open();
                                cx.notify();
                            })),
                    ),
            )
    }

    /// Renders daemon error or port conflict alerts at the top of the main canvas when present.
    fn render_global_alerts(&self) -> Option<AnyElement> {
        let mut alerts = v_flex().w_full().gap_2();
        let mut any = false;

        match &self.state {
            DaemonState::Running {
                last_error: Some(err),
                ..
            } => {
                any = true;
                alerts = alerts.child(theme::status_alert(
                    "daemon-conn-error",
                    StatusTone::Danger,
                    format!("Daemon connection error: {err}"),
                ));
            }
            DaemonState::StartupFailed { socket_path, error } => {
                any = true;
                alerts = alerts.child(theme::status_alert(
                    "daemon-startup-error",
                    StatusTone::Danger,
                    format!(
                        "Daemon failed to start on {}: {error}",
                        socket_path.display()
                    ),
                ));
            }
            DaemonState::Running {
                last_error: None, ..
            } => {}
        }

        let conflicts = self.port_conflicts();
        if !conflicts.is_empty() {
            any = true;
            let details = conflicts
                .iter()
                .map(|c| {
                    format!(
                        "Port {} ({}) - {} ({})",
                        c.port, c.service, c.detail, c.guidance
                    )
                })
                .collect::<Vec<_>>()
                .join(" | ");

            alerts = alerts.child(
                theme::status_alert(
                    "port-conflicts-alert",
                    StatusTone::Danger,
                    format!("Port conflict detected: {details}"),
                )
                .title("Port Conflict Detected"),
            );
        }

        any.then(|| alerts.into_any_element())
    }
}

impl Focusable for PhloxApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PhloxApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;

        let active_body = match self.active_tab {
            ActiveTab::Projects => {
                crate::views::projects::render_projects_view(self, cx).into_any_element()
            }
            ActiveTab::Runtimes => {
                crate::views::runtimes::render_runtimes_view(self, cx).into_any_element()
            }
            ActiveTab::Services => {
                crate::views::services::render_services_view(self, window, cx).into_any_element()
            }
            ActiveTab::Logs => {
                crate::views::logs::render_logs_view(self, window, cx).into_any_element()
            }
            ActiveTab::Doctor => {
                crate::views::doctor::render_doctor_view(self, cx).into_any_element()
            }
            ActiveTab::Settings => {
                crate::views::settings::render_settings_view(self, window, cx).into_any_element()
            }
        };

        v_flex()
            .id("phlox-root")
            .relative()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(bg)
            .text_color(fg)
            .on_action(cx.listener(|this, _: &NewProject, window, cx| {
                this.handle_menu_action(NativeMenuAction::NewProject, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RefreshAll, window, cx| {
                this.handle_menu_action(NativeMenuAction::RefreshAll, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToProjects, window, cx| {
                this.handle_menu_action(
                    NativeMenuAction::SwitchTab(ActiveTab::Projects),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &SwitchToRuntimes, window, cx| {
                this.handle_menu_action(
                    NativeMenuAction::SwitchTab(ActiveTab::Runtimes),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &SwitchToServices, window, cx| {
                this.handle_menu_action(
                    NativeMenuAction::SwitchTab(ActiveTab::Services),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &SwitchToLogs, window, cx| {
                this.handle_menu_action(NativeMenuAction::SwitchTab(ActiveTab::Logs), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToDoctor, window, cx| {
                this.handle_menu_action(NativeMenuAction::SwitchTab(ActiveTab::Doctor), window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSetupWizard, window, cx| {
                this.handle_menu_action(NativeMenuAction::OpenSetupWizard, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.handle_menu_action(NativeMenuAction::OpenSettings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCleanUninstall, window, cx| {
                this.handle_menu_action(NativeMenuAction::OpenCleanUninstall, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MinimizeToTray, window, cx| {
                this.handle_menu_action(NativeMenuAction::MinimizeToTray, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowWindow, window, cx| {
                this.handle_menu_action(NativeMenuAction::ShowWindow, window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuitPhlox, window, cx| {
                this.handle_menu_action(NativeMenuAction::Quit, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AboutPhlox, window, cx| {
                use gpui_kit::component::WindowExt as _;
                let available_update = this.update_checker.available().cloned();
                window.open_dialog(cx, move |dialog, _, cx| {
                    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
                    let update_row = available_update.clone();
                    dialog
                        .title("About Phlox")
                        .w(px(440.0))
                        .child(
                            v_flex()
                                .gap_4()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_3()
                                        .child(theme::brand_icon(px(48.0)))
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .text_lg()
                                                                .font_semibold()
                                                                .text_color(cx.theme().foreground)
                                                                .child("Phlox"),
                                                        )
                                                        .child(theme::status_tag(
                                                            version,
                                                            StatusTone::Accent,
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("Local PHP development environment"),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            "Fast, native local PHP development environment with \
                                             isolated PHP-FPM, Apache httpd, Caddy, MySQL, \
                                             MariaDB, and PostgreSQL.",
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1p5()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(cx.theme().border)
                                        .when_some(update_row, |el, update| {
                                            let url = update.url;
                                            let label = format!("v{} on GitHub", update.version);
                                            el.child(
                                                h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(theme::status_tag(
                                                        "Update available",
                                                        StatusTone::Accent,
                                                    ))
                                                    .child(
                                                        Button::new("about-update-link")
                                                            .link()
                                                            .small()
                                                            .label(label)
                                                            .on_click(move |_, _, cx| {
                                                                cx.open_url(&url);
                                                            }),
                                                    ),
                                            )
                                        })
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_medium()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("Website"),
                                                )
                                                .child(
                                                    Button::new("about-website-link")
                                                        .link()
                                                        .small()
                                                        .label(PHLOX_WEBSITE_URL)
                                                        .on_click(|_, _, cx| {
                                                            cx.open_url(PHLOX_WEBSITE_URL);
                                                        }),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_medium()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("GitHub"),
                                                )
                                                .child(
                                                    Button::new("about-github-link")
                                                        .link()
                                                        .small()
                                                        .label(PHLOX_GITHUB_URL)
                                                        .on_click(|_, _, cx| {
                                                            cx.open_url(PHLOX_GITHUB_URL);
                                                        }),
                                                ),
                                        ),
                                ),
                        )
                        .footer(
                            h_flex().w_full().justify_end().child(
                                Button::new("about-close-btn")
                                    .primary()
                                    .label("Close")
                                    .on_click(|_, window, cx| {
                                        window.close_dialog(cx);
                                    }),
                            ),
                        )
                });
            }))
            .child(self.render_title_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_sidebar(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_5()
                            .gap_4()
                            .overflow_hidden()
                            .when_some(self.render_global_alerts(), |el, alerts| el.child(alerts))
                            .child(active_body),
                    ),
            )
            .child(self.render_status_bar(cx))
            .children(crate::views::project_modals::render_project_modals(
                self, window, cx,
            ))
            .children(crate::views::group_modals::render_group_modals(
                self, window, cx,
            ))
            .children(crate::views::system_modals::render_system_modals(self, cx))
    }
}

/// Formats daemon uptime seconds into a concise human-readable duration string.
pub fn format_uptime(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;

    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::format_uptime;

    #[test]
    fn formats_uptime_across_units() {
        assert_eq!(format_uptime(0), "0s");
        assert_eq!(format_uptime(45), "45s");
        assert_eq!(format_uptime(125), "2m 5s");
        assert_eq!(format_uptime(7320), "2h 2m");
    }
}
