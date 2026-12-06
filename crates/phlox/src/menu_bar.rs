//! Native OS menu bar integration via `muda` and unified menu event routing for Phlox.

use std::sync::{mpsc, Arc, Mutex};

use eframe::egui;
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{AboutMetadata, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

use crate::app::ActiveTab;
use crate::tray::{MENU_ID_QUIT as TRAY_MENU_ID_QUIT, MENU_ID_SHOW as TRAY_MENU_ID_SHOW};

/// Menu item identifier for opening the New Project modal.
pub const MENU_ID_NEW_PROJECT: &str = "phlox.menu.file.new_project";
/// Menu item identifier for refreshing daemon, projects, runtimes, logs, and diagnostics.
pub const MENU_ID_REFRESH_ALL: &str = "phlox.menu.file.refresh";
/// Menu item identifier for switching to the Projects view.
pub const MENU_ID_VIEW_PROJECTS: &str = "phlox.menu.view.projects";
/// Menu item identifier for switching to the Runtimes view.
pub const MENU_ID_VIEW_RUNTIMES: &str = "phlox.menu.view.runtimes";
/// Menu item identifier for switching to the Logs view.
pub const MENU_ID_VIEW_LOGS: &str = "phlox.menu.view.logs";
/// Menu item identifier for switching to the Doctor / Diagnostics view.
pub const MENU_ID_VIEW_DOCTOR: &str = "phlox.menu.view.doctor";
/// Menu item identifier for opening the Setup Wizard modal.
pub const MENU_ID_SETUP_WIZARD: &str = "phlox.menu.tools.setup_wizard";
/// Menu item identifier for opening the Clean Uninstall modal.
pub const MENU_ID_CLEAN_UNINSTALL: &str = "phlox.menu.tools.clean_uninstall";
/// Menu item identifier for hiding the main window to the system tray.
pub const MENU_ID_MINIMIZE_TO_TRAY: &str = "phlox.menu.window.minimize_to_tray";
/// Menu item identifier for restoring and focusing the main window.
pub const MENU_ID_SHOW_WINDOW: &str = "phlox.menu.window.show";
/// Menu item identifier for requesting a clean application quit.
pub const MENU_ID_QUIT: &str = "phlox.menu.app.quit";

/// Action emitted by either the native OS menu bar or the system tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeMenuAction {
    /// Open the Add Project dialog (and switch to the Projects view).
    NewProject,
    /// Refresh daemon status, projects, hosts, runtimes, logs, and diagnostics.
    RefreshAll,
    /// Switch the active primary view in the main window.
    SwitchTab(ActiveTab),
    /// Open the first-run / system Setup Wizard modal.
    OpenSetupWizard,
    /// Open the Clean Uninstall modal.
    OpenCleanUninstall,
    /// Hide the main window to the system tray while keeping `phloxd` running.
    MinimizeToTray,
    /// Restore and focus the main window.
    ShowWindow,
    /// Request a clean application quit (with confirmation if services are running).
    Quit,
}

/// Maps a `muda` menu item identifier string (OS menu bar or system tray) to a [`NativeMenuAction`].
pub fn action_from_menu_id(id: &str) -> Option<NativeMenuAction> {
    match id {
        MENU_ID_NEW_PROJECT => Some(NativeMenuAction::NewProject),
        MENU_ID_REFRESH_ALL => Some(NativeMenuAction::RefreshAll),
        MENU_ID_VIEW_PROJECTS => Some(NativeMenuAction::SwitchTab(ActiveTab::Projects)),
        MENU_ID_VIEW_RUNTIMES => Some(NativeMenuAction::SwitchTab(ActiveTab::Runtimes)),
        MENU_ID_VIEW_LOGS => Some(NativeMenuAction::SwitchTab(ActiveTab::Logs)),
        MENU_ID_VIEW_DOCTOR => Some(NativeMenuAction::SwitchTab(ActiveTab::Doctor)),
        MENU_ID_SETUP_WIZARD => Some(NativeMenuAction::OpenSetupWizard),
        MENU_ID_CLEAN_UNINSTALL => Some(NativeMenuAction::OpenCleanUninstall),
        MENU_ID_MINIMIZE_TO_TRAY => Some(NativeMenuAction::MinimizeToTray),
        MENU_ID_SHOW_WINDOW | TRAY_MENU_ID_SHOW => Some(NativeMenuAction::ShowWindow),
        MENU_ID_QUIT | TRAY_MENU_ID_QUIT => Some(NativeMenuAction::Quit),
        _ => None,
    }
}

/// Owns the native OS menu bar and the unified `muda::MenuEvent` receiver channel.
pub struct NativeMenuBar {
    #[cfg(target_os = "macos")]
    _menu: Menu,
    minimize_to_tray_item: MenuItem,
    action_rx: mpsc::Receiver<NativeMenuAction>,
}

impl NativeMenuBar {
    /// Initializes the unified menu event handler and, on macOS, installs the native OS menu bar.
    ///
    /// Always registers the single `muda::MenuEvent` handler so both the OS menu bar and the
    /// system tray menu route events cleanly without overwriting each other.
    pub fn init(ctx: &egui::Context, tray_active: bool) -> Self {
        let (action_tx, action_rx) = mpsc::channel();
        let sender = Arc::new(Mutex::new(action_tx));
        let repaint_ctx = ctx.clone();

        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if let Some(action) = action_from_menu_id(event.id().as_ref()) {
                if let Ok(tx) = sender.lock() {
                    let _ = tx.send(action);
                }
                repaint_ctx.request_repaint();
            }
        })));

        let (menu, minimize_to_tray_item) = build_os_menu_bar(tray_active);

        #[cfg(target_os = "macos")]
        {
            menu.init_for_nsapp();
        }

        #[cfg(not(target_os = "macos"))]
        let _ = menu;

        Self {
            #[cfg(target_os = "macos")]
            _menu: menu,
            minimize_to_tray_item,
            action_rx,
        }
    }

    /// Updates whether the **Minimize to Tray** menu item is enabled.
    pub fn set_tray_active(&self, tray_active: bool) {
        self.minimize_to_tray_item.set_enabled(tray_active);
    }

    /// Drains all pending [`NativeMenuAction`] events from both the OS menu bar and system tray.
    pub fn poll_actions(&self) -> Vec<NativeMenuAction> {
        let mut actions = Vec::new();
        while let Ok(action) = self.action_rx.try_recv() {
            actions.push(action);
        }
        actions
    }
}

impl Drop for NativeMenuBar {
    fn drop(&mut self) {
        MenuEvent::set_event_handler(None);
    }
}

/// Builds the complete native application menu bar hierarchy (`Phlox`, `File`, `Edit`, `View`, `Tools`, `Window`).
fn build_os_menu_bar(tray_active: bool) -> (Menu, MenuItem) {
    let primary_mod = if cfg!(target_os = "macos") {
        Modifiers::META
    } else {
        Modifiers::CONTROL
    };

    let menu = Menu::new();

    // App menu (macOS displays the first submenu under the application name).
    let app_menu = Submenu::new("Phlox", true);
    let about_meta = AboutMetadata {
        name: Some(String::from("Phlox")),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        comments: Some(String::from("Fast, native local PHP development environment.")),
        ..Default::default()
    };
    let setup_wizard_app = MenuItem::with_id(
        MENU_ID_SETUP_WIZARD,
        "Setup Wizard...",
        true,
        Some(Accelerator::new(primary_mod, Code::Comma)),
    );
    let clean_uninstall_app = MenuItem::with_id(
        MENU_ID_CLEAN_UNINSTALL,
        "Clean Uninstall...",
        true,
        None,
    );
    let quit_item = MenuItem::with_id(
        MENU_ID_QUIT,
        "Quit Phlox",
        true,
        Some(Accelerator::new(primary_mod, Code::KeyQ)),
    );

    let _ = app_menu.append_items(&[
        &PredefinedMenuItem::about(Some("About Phlox"), Some(about_meta)),
        &PredefinedMenuItem::separator(),
        &setup_wizard_app,
        &clean_uninstall_app,
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::services(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::hide(Some("Hide Phlox")),
        &PredefinedMenuItem::hide_others(None),
        &PredefinedMenuItem::show_all(None),
        &PredefinedMenuItem::separator(),
        &quit_item,
    ]);

    // File menu
    let file_menu = Submenu::new("File", true);
    let new_project = MenuItem::with_id(
        MENU_ID_NEW_PROJECT,
        "New Project...",
        true,
        Some(Accelerator::new(primary_mod, Code::KeyN)),
    );
    let refresh_all = MenuItem::with_id(
        MENU_ID_REFRESH_ALL,
        "Refresh",
        true,
        Some(Accelerator::new(primary_mod, Code::KeyR)),
    );
    let _ = file_menu.append_items(&[
        &new_project,
        &PredefinedMenuItem::separator(),
        &refresh_all,
    ]);

    // Edit menu (enables native Cut/Copy/Paste/Select All shortcuts in text inputs)
    let edit_menu = Submenu::new("Edit", true);
    let _ = edit_menu.append_items(&[
        &PredefinedMenuItem::undo(None),
        &PredefinedMenuItem::redo(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::cut(None),
        &PredefinedMenuItem::copy(None),
        &PredefinedMenuItem::paste(None),
        &PredefinedMenuItem::select_all(None),
    ]);

    // View menu
    let view_menu = Submenu::new("View", true);
    let view_projects = MenuItem::with_id(
        MENU_ID_VIEW_PROJECTS,
        "Projects",
        true,
        Some(Accelerator::new(primary_mod, Code::Digit1)),
    );
    let view_runtimes = MenuItem::with_id(
        MENU_ID_VIEW_RUNTIMES,
        "Runtimes",
        true,
        Some(Accelerator::new(primary_mod, Code::Digit2)),
    );
    let view_logs = MenuItem::with_id(
        MENU_ID_VIEW_LOGS,
        "Logs",
        true,
        Some(Accelerator::new(primary_mod, Code::Digit3)),
    );
    let view_doctor = MenuItem::with_id(
        MENU_ID_VIEW_DOCTOR,
        "Doctor",
        true,
        Some(Accelerator::new(primary_mod, Code::Digit4)),
    );
    let _ = view_menu.append_items(&[
        &view_projects,
        &view_runtimes,
        &view_logs,
        &view_doctor,
    ]);

    // Tools menu
    let tools_menu = Submenu::new("Tools", true);
    let tools_setup = MenuItem::with_id(MENU_ID_SETUP_WIZARD, "Setup Wizard...", true, None);
    let tools_doctor = MenuItem::with_id(MENU_ID_VIEW_DOCTOR, "Run Diagnostics", true, None);
    let tools_uninstall = MenuItem::with_id(
        MENU_ID_CLEAN_UNINSTALL,
        "Clean Uninstall...",
        true,
        None,
    );
    let _ = tools_menu.append_items(&[
        &tools_setup,
        &tools_doctor,
        &PredefinedMenuItem::separator(),
        &tools_uninstall,
    ]);

    // Window menu
    let window_menu = Submenu::new("Window", true);
    let minimize_to_tray = MenuItem::with_id(
        MENU_ID_MINIMIZE_TO_TRAY,
        "Minimize to Tray",
        tray_active,
        None,
    );
    let show_window = MenuItem::with_id(MENU_ID_SHOW_WINDOW, "Show Phlox", true, None);
    let _ = window_menu.append_items(&[
        &PredefinedMenuItem::minimize(None),
        &minimize_to_tray,
        &show_window,
    ]);

    let _ = menu.append_items(&[
        &app_menu,
        &file_menu,
        &edit_menu,
        &view_menu,
        &tools_menu,
        &window_menu,
    ]);

    #[cfg(target_os = "macos")]
    window_menu.set_as_windows_menu_for_nsapp();

    (menu, minimize_to_tray)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_os_menu_and_tray_ids_to_actions() {
        assert_eq!(
            action_from_menu_id(MENU_ID_NEW_PROJECT),
            Some(NativeMenuAction::NewProject)
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_REFRESH_ALL),
            Some(NativeMenuAction::RefreshAll)
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_VIEW_PROJECTS),
            Some(NativeMenuAction::SwitchTab(ActiveTab::Projects))
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_VIEW_RUNTIMES),
            Some(NativeMenuAction::SwitchTab(ActiveTab::Runtimes))
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_VIEW_LOGS),
            Some(NativeMenuAction::SwitchTab(ActiveTab::Logs))
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_VIEW_DOCTOR),
            Some(NativeMenuAction::SwitchTab(ActiveTab::Doctor))
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_SETUP_WIZARD),
            Some(NativeMenuAction::OpenSetupWizard)
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_CLEAN_UNINSTALL),
            Some(NativeMenuAction::OpenCleanUninstall)
        );
        assert_eq!(
            action_from_menu_id(MENU_ID_MINIMIZE_TO_TRAY),
            Some(NativeMenuAction::MinimizeToTray)
        );
        assert_eq!(
            action_from_menu_id(TRAY_MENU_ID_SHOW),
            Some(NativeMenuAction::ShowWindow)
        );
        assert_eq!(
            action_from_menu_id(TRAY_MENU_ID_QUIT),
            Some(NativeMenuAction::Quit)
        );
        assert_eq!(action_from_menu_id("unknown.id"), None);
    }
}
