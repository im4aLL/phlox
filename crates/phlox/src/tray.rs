//! System tray integration, embedded monochrome icon generation, and close/tray/quit state machine.

use std::sync::{mpsc, Arc, Mutex};

use eframe::egui;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{BadIcon, Icon, TrayIcon, TrayIconBuilder};

/// Width and height in pixels of the embedded RGBA system tray icon.
pub const TRAY_ICON_SIZE: u32 = 32;

/// Menu item identifier for restoring and focusing the main Phlox window.
const MENU_ID_SHOW: &str = "phlox.tray.show";

/// Menu item identifier for the non-interactive running-services status line.
const MENU_ID_STATUS: &str = "phlox.tray.status";

/// Menu item identifier for requesting a clean Phlox application quit.
const MENU_ID_QUIT: &str = "phlox.tray.quit";

/// Summary of an actively running project displayed in the quit confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveProjectSummary {
    /// SQLite project identifier.
    pub id: i64,
    /// Human-readable project name.
    pub name: String,
    /// Configured primary domain (for example `blog.test`).
    pub domain: String,
}

/// Action emitted when the user activates an interactive item in the system tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    /// Restore and focus the main desktop window.
    ShowWindow,
    /// Initiate a clean application quit (with confirmation if services are running).
    Quit,
}

/// Side effect produced by [`TrayQuitStateMachine`] for the `eframe` viewport layer to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLifecycleEffect {
    /// Cancel an OS-initiated viewport close request (`ViewportCommand::CancelClose`).
    CancelClose,
    /// Hide the main window to the system tray while keeping `phloxd` alive.
    HideWindow,
    /// Restore, unminimize, and focus the main window.
    ShowWindow,
    /// Shut down `phloxd` cleanly and allow the viewport to close.
    ShutdownAndClose,
}

/// Active state of the quit confirmation modal when one or more services are running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuitConfirmationState {
    /// Snapshot of currently running projects listed in the confirmation dialog.
    pub running_projects: Vec<ActiveProjectSummary>,
}

/// User choice returned by [`render_quit_confirmation_dialog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitDialogChoice {
    /// Dismiss the dialog and keep Phlox and its services running.
    Cancel,
    /// Dismiss the dialog and hide the window to the system tray.
    MinimizeToTray,
    /// Stop `phloxd` and all child services, then exit Phlox.
    ConfirmShutdown,
}

/// Pure, display-server-independent state machine governing close-to-tray and quit confirmation.
#[derive(Debug, Clone)]
pub struct TrayQuitStateMachine {
    tray_active: bool,
    window_hidden: bool,
    allow_close: bool,
    quit_confirmation: Option<QuitConfirmationState>,
}

impl TrayQuitStateMachine {
    /// Creates a new [`TrayQuitStateMachine`] configured for whether the system tray is active.
    pub fn new(tray_active: bool) -> Self {
        Self {
            tray_active,
            window_hidden: false,
            allow_close: false,
            quit_confirmation: None,
        }
    }

    /// Returns `true` when the native system tray icon is active and available.
    pub fn is_tray_active(&self) -> bool {
        self.tray_active
    }

    /// Updates whether the native system tray icon is active.
    pub fn set_tray_active(&mut self, tray_active: bool) {
        self.tray_active = tray_active;
    }

    /// Returns `true` when the main window is currently hidden in the system tray.
    pub fn is_window_hidden(&self) -> bool {
        self.window_hidden
    }

    /// Returns `true` once a clean quit has been approved and the viewport may close.
    pub fn is_close_allowed(&self) -> bool {
        self.allow_close
    }

    /// Returns the active [`QuitConfirmationState`] when the quit confirmation dialog is open.
    pub fn quit_confirmation(&self) -> Option<&QuitConfirmationState> {
        self.quit_confirmation.as_ref()
    }

    /// Handles an OS window close button (X) / viewport close request.
    ///
    /// When the tray is active, cancels the close and hides the window without stopping `phloxd`.
    /// When the tray is unavailable, either shuts down immediately (0 running projects) or cancels
    /// the close and opens the quit confirmation dialog.
    pub fn on_window_close_requested(
        &mut self,
        running_projects: &[ActiveProjectSummary],
    ) -> Vec<WindowLifecycleEffect> {
        if self.allow_close {
            return Vec::new();
        }

        if self.tray_active {
            self.window_hidden = true;
            self.quit_confirmation = None;
            return vec![
                WindowLifecycleEffect::CancelClose,
                WindowLifecycleEffect::HideWindow,
            ];
        }

        if running_projects.is_empty() {
            self.allow_close = true;
            self.quit_confirmation = None;
            return vec![WindowLifecycleEffect::ShutdownAndClose];
        }

        self.quit_confirmation = Some(QuitConfirmationState {
            running_projects: running_projects.to_vec(),
        });

        vec![WindowLifecycleEffect::CancelClose]
    }

    /// Handles an explicit user request to minimize the window to the system tray.
    ///
    /// Returns no effects if the system tray is unavailable.
    pub fn on_minimize_to_tray(&mut self) -> Vec<WindowLifecycleEffect> {
        if !self.tray_active {
            return Vec::new();
        }

        self.window_hidden = true;
        self.quit_confirmation = None;
        vec![WindowLifecycleEffect::HideWindow]
    }

    /// Handles the tray menu **Show Phlox** action, restoring and focusing the main window.
    pub fn on_tray_show(&mut self) -> Vec<WindowLifecycleEffect> {
        self.window_hidden = false;
        vec![WindowLifecycleEffect::ShowWindow]
    }

    /// Handles an explicit **Quit Phlox** request from the tray menu or top bar.
    ///
    /// If no projects are running, immediately requests shutdown and viewport close. Otherwise
    /// restores the main window (so the modal is visible) and opens the quit confirmation dialog.
    pub fn on_quit_requested(
        &mut self,
        running_projects: &[ActiveProjectSummary],
    ) -> Vec<WindowLifecycleEffect> {
        if running_projects.is_empty() {
            self.quit_confirmation = None;
            self.allow_close = true;
            return vec![WindowLifecycleEffect::ShutdownAndClose];
        }

        self.quit_confirmation = Some(QuitConfirmationState {
            running_projects: running_projects.to_vec(),
        });
        self.window_hidden = false;

        vec![WindowLifecycleEffect::ShowWindow]
    }

    /// Handles a [`TrayMenuAction`] received from the native system tray menu.
    pub fn handle_tray_action(
        &mut self,
        action: TrayMenuAction,
        running_projects: &[ActiveProjectSummary],
    ) -> Vec<WindowLifecycleEffect> {
        match action {
            TrayMenuAction::ShowWindow => self.on_tray_show(),
            TrayMenuAction::Quit => self.on_quit_requested(running_projects),
        }
    }

    /// Confirms stopping all services and exiting the application from the quit confirmation modal.
    pub fn on_quit_confirmed(&mut self) -> Vec<WindowLifecycleEffect> {
        self.quit_confirmation = None;
        self.allow_close = true;
        vec![WindowLifecycleEffect::ShutdownAndClose]
    }

    /// Dismisses the quit confirmation modal while keeping Phlox and all running services alive.
    pub fn on_quit_cancelled(&mut self) {
        self.quit_confirmation = None;
    }

    /// Refreshes the running project list shown inside an already-open quit confirmation dialog.
    pub fn sync_confirmation_projects(&mut self, running_projects: &[ActiveProjectSummary]) {
        if let Some(confirmation) = &mut self.quit_confirmation {
            confirmation.running_projects = running_projects.to_vec();
        }
    }
}

/// Formats the non-interactive status summary line displayed in the system tray menu.
pub fn format_tray_status_summary(running_count: usize) -> String {
    match running_count {
        0 => String::from("All services stopped"),
        1 => String::from("1 project running"),
        count => format!("{count} projects running"),
    }
}

/// Generates a crisp 32x32 embedded monochrome RGBA icon depicting a rounded Phlox `P` emblem.
///
/// Foreground pixels use opaque white (`255, 255, 255, 255`) on a transparent background so the
/// icon works both as a macOS template image (alpha-driven) and on dark desktop panels on Linux.
pub fn build_embedded_tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    let size = TRAY_ICON_SIZE as usize;
    let mut rgba = vec![0u8; size * size * 4];

    for y in 0..size {
        for x in 0..size {
            if is_tray_emblem_pixel(x, y, size) {
                let offset = (y * size + x) * 4;
                rgba[offset] = 255;
                rgba[offset + 1] = 255;
                rgba[offset + 2] = 255;
                rgba[offset + 3] = 255;
            }
        }
    }

    (rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
}

/// Evaluates whether pixel `(x, y)` belongs to the monochrome Phlox `P` badge silhouette.
fn is_tray_emblem_pixel(x: usize, y: usize, size: usize) -> bool {
    let fx = x as f32 + 0.5;
    let fy = y as f32 + 0.5;
    let half = size as f32 / 2.0;

    let dx = (fx - half).abs();
    let dy = (fy - half).abs();

    // Outer rounded-square ring (2px margin, corner radius 6px, stroke width 2.4px).
    let outer_half = half - 2.0;
    let corner_radius = 6.0;
    let outer_dist = rounded_box_sdf(dx, dy, outer_half, corner_radius);

    if (-2.4..=0.0).contains(&outer_dist) {
        return true;
    }

    // Inner stylized "P" glyph: vertical stem + upper rounded bowl.
    let in_stem = (10.0..=13.5).contains(&fx) && (7.5..=24.5).contains(&fy);
    let in_top_bar = (10.0..=18.5).contains(&fx) && (7.5..=10.8).contains(&fy);
    let in_mid_bar = (10.0..=18.5).contains(&fx) && (15.2..=18.4).contains(&fy);

    // Semi-circular bowl cap on the right side of the P.
    let bowl_cx = 18.2;
    let bowl_cy = 12.95;
    let bowl_r = ((fx - bowl_cx).powi(2) + (fy - bowl_cy).powi(2)).sqrt();
    let in_bowl_arc = fx >= bowl_cx && (2.2..=5.45).contains(&bowl_r);

    in_stem || in_top_bar || in_mid_bar || in_bowl_arc
}

/// Computes the signed distance from point `(dx, dy)` in the first quadrant to a rounded square.
fn rounded_box_sdf(dx: f32, dy: f32, half_extent: f32, radius: f32) -> f32 {
    let qx = dx - (half_extent - radius);
    let qy = dy - (half_extent - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);

    outside + inside - radius
}

/// Builds a [`tray_icon::Icon`] from the embedded monochrome RGBA emblem.
///
/// # Errors
///
/// Returns [`BadIcon`] if the generated RGBA buffer dimensions are rejected by `tray-icon`.
pub fn build_embedded_tray_icon() -> Result<Icon, BadIcon> {
    let (rgba, width, height) = build_embedded_tray_icon_rgba();
    Icon::from_rgba(rgba, width, height)
}

/// Owns the native OS system tray icon, dynamic status menu item, and menu event channel.
pub struct SystemTray {
    _tray_icon: TrayIcon,
    status_item: MenuItem,
    last_status_text: String,
    action_rx: mpsc::Receiver<TrayMenuAction>,
}

impl SystemTray {
    /// Attempts to initialize the native OS system tray icon and menu.
    ///
    /// Returns `None` and logs a warning to `stderr` if tray initialization fails (for example in
    /// headless CI or Linux environments without an AppIndicator host), allowing the application
    /// to fall back cleanly to standard window behavior.
    pub fn try_init(ctx: &egui::Context, initial_running_count: usize) -> Option<Self> {
        let icon = match build_embedded_tray_icon() {
            Ok(icon) => icon,
            Err(err) => {
                eprintln!("phlox: failed to build embedded tray icon: {err}");
                return None;
            }
        };

        let initial_status_text = format_tray_status_summary(initial_running_count);
        let show_item = MenuItem::with_id(MENU_ID_SHOW, "Show Phlox", true, None);
        let status_item = MenuItem::with_id(MENU_ID_STATUS, &initial_status_text, false, None);
        let separator = PredefinedMenuItem::separator();
        let quit_item = MenuItem::with_id(MENU_ID_QUIT, "Quit Phlox", true, None);

        let menu = Menu::new();
        if let Err(err) = menu.append_items(&[&show_item, &status_item, &separator, &quit_item]) {
            eprintln!(
                "phlox: system tray menu initialization failed, falling back to standard window behavior: {err}"
            );
            return None;
        }

        let (action_tx, action_rx) = mpsc::channel();
        let sender = Arc::new(Mutex::new(action_tx));
        let repaint_ctx = ctx.clone();

        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let action = match event.id().as_ref() {
                MENU_ID_SHOW => Some(TrayMenuAction::ShowWindow),
                MENU_ID_QUIT => Some(TrayMenuAction::Quit),
                _ => None,
            };

            if let Some(action) = action {
                if let Ok(tx) = sender.lock() {
                    let _ = tx.send(action);
                }
                repaint_ctx.request_repaint();
            }
        })));

        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Phlox");

        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);

        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);

        match builder.build() {
            Ok(tray_icon) => Some(Self {
                _tray_icon: tray_icon,
                status_item,
                last_status_text: initial_status_text,
                action_rx,
            }),
            Err(err) => {
                MenuEvent::set_event_handler(None);
                eprintln!(
                    "phlox: system tray unavailable, falling back to standard window behavior: {err}"
                );
                None
            }
        }
    }

    /// Drains all pending [`TrayMenuAction`] events received from the native tray menu.
    pub fn poll_actions(&self) -> Vec<TrayMenuAction> {
        let mut actions = Vec::new();

        while let Ok(action) = self.action_rx.try_recv() {
            actions.push(action);
        }

        actions
    }

    /// Updates the tray menu status summary line whenever the running project count changes.
    pub fn update_status(&mut self, running_count: usize) {
        let next_text = format_tray_status_summary(running_count);

        if next_text != self.last_status_text {
            self.status_item.set_text(&next_text);
            self.last_status_text = next_text;
        }
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        MenuEvent::set_event_handler(None);
    }
}

/// Renders the quit confirmation modal dialog listing currently active projects.
///
/// Returns `Some(QuitDialogChoice)` when the user clicks one of the dialog actions.
pub fn render_quit_confirmation_dialog(
    ctx: &egui::Context,
    confirmation: &QuitConfirmationState,
    tray_active: bool,
) -> Option<QuitDialogChoice> {
    let mut choice = None;

    egui::Window::new("Quit Phlox?")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(380.0);

            let count = confirmation.running_projects.len();
            let heading = match count {
                0 => String::from("No projects are currently running."),
                1 => String::from("1 project is currently running:"),
                n => format!("{n} projects are currently running:"),
            };

            ui.strong(heading);
            ui.add_space(6.0);

            if !confirmation.running_projects.is_empty() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for project in &confirmation.running_projects {
                        ui.label(format!("- {} ({})", project.name, project.domain));
                    }
                });
                ui.add_space(8.0);
            }

            ui.label(
                "Quitting Phlox will cleanly stop phloxd and all active PHP, web server, and database services.",
            );
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    choice = Some(QuitDialogChoice::Cancel);
                }

                if tray_active && ui.button("Minimize to Tray").clicked() {
                    choice = Some(QuitDialogChoice::MinimizeToTray);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let quit_button = egui::Button::new(
                        egui::RichText::new("Stop Services & Quit")
                            .color(egui::Color32::WHITE)
                            .strong(),
                    )
                    .fill(egui::Color32::from_rgb(200, 48, 48));

                    if ui.add(quit_button).clicked() {
                        choice = Some(QuitDialogChoice::ConfirmShutdown);
                    }
                });
            });
        });

    choice
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper creating a sample [`ActiveProjectSummary`] for state machine unit tests.
    fn sample_project(id: i64, name: &str, domain: &str) -> ActiveProjectSummary {
        ActiveProjectSummary {
            id,
            name: name.to_string(),
            domain: domain.to_string(),
        }
    }

    #[test]
    fn window_close_with_tray_active_cancels_close_and_hides_without_stopping_daemon() {
        let mut machine = TrayQuitStateMachine::new(true);
        let running = vec![sample_project(1, "Blog", "blog.test")];

        let effects = machine.on_window_close_requested(&running);

        assert_eq!(
            effects,
            vec![
                WindowLifecycleEffect::CancelClose,
                WindowLifecycleEffect::HideWindow,
            ]
        );
        assert!(machine.is_window_hidden());
        assert!(!machine.is_close_allowed());
        assert!(machine.quit_confirmation().is_none());
    }

    #[test]
    fn tray_show_restores_hidden_window() {
        let mut machine = TrayQuitStateMachine::new(true);
        let _ = machine.on_minimize_to_tray();
        assert!(machine.is_window_hidden());

        let effects = machine.handle_tray_action(TrayMenuAction::ShowWindow, &[]);

        assert_eq!(effects, vec![WindowLifecycleEffect::ShowWindow]);
        assert!(!machine.is_window_hidden());
        assert!(!machine.is_close_allowed());
    }

    #[test]
    fn quit_with_zero_running_projects_shuts_down_immediately() {
        let mut machine = TrayQuitStateMachine::new(true);

        let effects = machine.handle_tray_action(TrayMenuAction::Quit, &[]);

        assert_eq!(effects, vec![WindowLifecycleEffect::ShutdownAndClose]);
        assert!(machine.is_close_allowed());
        assert!(machine.quit_confirmation().is_none());

        // Subsequent viewport close event is allowed through without re-canceling.
        let followup = machine.on_window_close_requested(&[]);
        assert!(followup.is_empty());
    }

    #[test]
    fn quit_with_running_projects_shows_confirmation_then_supports_cancel_minimize_and_confirm() {
        let mut machine = TrayQuitStateMachine::new(true);
        let running = vec![
            sample_project(1, "Blog", "blog.test"),
            sample_project(2, "Shop", "shop.test"),
        ];

        // Hide first, then trigger Quit from tray menu.
        let _ = machine.on_minimize_to_tray();
        assert!(machine.is_window_hidden());

        let effects = machine.handle_tray_action(TrayMenuAction::Quit, &running);
        assert_eq!(effects, vec![WindowLifecycleEffect::ShowWindow]);
        assert!(!machine.is_window_hidden());
        assert!(!machine.is_close_allowed());
        assert_eq!(
            machine
                .quit_confirmation()
                .map(|c| c.running_projects.len()),
            Some(2)
        );

        // Cancel dismisses dialog and keeps services alive.
        machine.on_quit_cancelled();
        assert!(machine.quit_confirmation().is_none());
        assert!(!machine.is_close_allowed());

        // Trigger Quit again, then choose Minimize to Tray.
        let _ = machine.on_quit_requested(&running);
        assert!(machine.quit_confirmation().is_some());
        let hide_effects = machine.on_minimize_to_tray();
        assert_eq!(hide_effects, vec![WindowLifecycleEffect::HideWindow]);
        assert!(machine.is_window_hidden());
        assert!(machine.quit_confirmation().is_none());

        // Trigger Quit a third time and confirm shutdown.
        let _ = machine.on_quit_requested(&running);
        let confirm_effects = machine.on_quit_confirmed();
        assert_eq!(
            confirm_effects,
            vec![WindowLifecycleEffect::ShutdownAndClose]
        );
        assert!(machine.is_close_allowed());
        assert!(machine.quit_confirmation().is_none());
    }

    #[test]
    fn tray_unavailable_fallback_closes_immediately_when_idle_and_confirms_when_running() {
        let mut machine = TrayQuitStateMachine::new(false);
        let running = vec![sample_project(1, "API", "api.test")];

        // Minimize to tray is a no-op when tray is unavailable.
        assert!(machine.on_minimize_to_tray().is_empty());
        assert!(!machine.is_window_hidden());

        // Window close with running services cancels close and opens confirmation dialog.
        let effects = machine.on_window_close_requested(&running);
        assert_eq!(effects, vec![WindowLifecycleEffect::CancelClose]);
        assert!(!machine.is_close_allowed());
        assert_eq!(
            machine
                .quit_confirmation()
                .map(|c| c.running_projects.len()),
            Some(1)
        );

        // Cancel and then close with 0 running projects -> immediate shutdown.
        machine.on_quit_cancelled();
        let idle_effects = machine.on_window_close_requested(&[]);
        assert_eq!(idle_effects, vec![WindowLifecycleEffect::ShutdownAndClose]);
        assert!(machine.is_close_allowed());
    }

    #[test]
    fn formats_tray_status_summary_across_counts() {
        assert_eq!(format_tray_status_summary(0), "All services stopped");
        assert_eq!(format_tray_status_summary(1), "1 project running");
        assert_eq!(format_tray_status_summary(3), "3 projects running");
    }

    #[test]
    fn builds_valid_embedded_rgba_tray_icon() {
        let (rgba, width, height) = build_embedded_tray_icon_rgba();
        assert_eq!(width, TRAY_ICON_SIZE);
        assert_eq!(height, TRAY_ICON_SIZE);
        assert_eq!(rgba.len(), (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize);

        let opaque_pixels = rgba.chunks_exact(4).filter(|px| px[3] == 255).count();
        let transparent_pixels = rgba.chunks_exact(4).filter(|px| px[3] == 0).count();
        assert!(opaque_pixels > 0);
        assert!(transparent_pixels > 0);

        assert!(build_embedded_tray_icon().is_ok());
    }
}
