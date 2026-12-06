//! Native OS menu bar integration via `muda` and unified menu event routing for Phlox.

use std::sync::{mpsc, Arc, Mutex};

use muda::MenuEvent;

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
/// Menu item identifier for switching to the Settings view.
pub const MENU_ID_SETTINGS: &str = "phlox.menu.app.settings";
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
    /// Switch to the Settings view.
    OpenSettings,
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
        MENU_ID_SETTINGS => Some(NativeMenuAction::OpenSettings),
        MENU_ID_CLEAN_UNINSTALL => Some(NativeMenuAction::OpenCleanUninstall),
        MENU_ID_MINIMIZE_TO_TRAY => Some(NativeMenuAction::MinimizeToTray),
        MENU_ID_SHOW_WINDOW | TRAY_MENU_ID_SHOW => Some(NativeMenuAction::ShowWindow),
        MENU_ID_QUIT | TRAY_MENU_ID_QUIT => Some(NativeMenuAction::Quit),
        _ => None,
    }
}

/// Owns the unified `muda::MenuEvent` receiver channel for system tray menu clicks.
///
/// The native OS application menu bar is managed directly by GPUI (`cx.set_menus`), while
/// `tray-icon` continues to emit `muda::MenuEvent`s routed through this receiver.
pub struct NativeMenuBar {
    action_rx: mpsc::Receiver<NativeMenuAction>,
}

impl NativeMenuBar {
    /// Initializes the unified `muda::MenuEvent` handler for system tray actions.
    pub fn init() -> Self {
        let (action_tx, action_rx) = mpsc::channel();
        let sender = Arc::new(Mutex::new(action_tx));

        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if let Some(action) = action_from_menu_id(event.id().as_ref()) {
                if let Ok(tx) = sender.lock() {
                    let _ = tx.send(action);
                }
            }
        })));

        Self { action_rx }
    }

    /// Drains all pending [`NativeMenuAction`] events from the system tray menu.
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
            action_from_menu_id(MENU_ID_SETTINGS),
            Some(NativeMenuAction::OpenSettings)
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
