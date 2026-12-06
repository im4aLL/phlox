//! System tray integration, embedded monochrome icon generation, and close/tray/quit state machine.

use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{BadIcon, Icon, TrayIcon, TrayIconBuilder};

/// Width and height in pixels of the embedded RGBA system tray icon.
pub const TRAY_ICON_SIZE: u32 = 32;

/// Menu item identifier for restoring and focusing the main Phlox window.
pub const MENU_ID_SHOW: &str = "phlox.tray.show";

/// Menu item identifier for the non-interactive running-services status line.
const MENU_ID_STATUS: &str = "phlox.tray.status";

/// Menu item identifier for requesting a clean Phlox application quit.
pub const MENU_ID_QUIT: &str = "phlox.tray.quit";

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

/// Generates a crisp 32x32 embedded monochrome RGBA icon depicting the 5-petal Phlox flower mark.
///
/// Mirrors the geometry in `packaging/icons/phlox.svg` (five rotated petal ellipses around a
/// circular center cutout) with 4x4 supersampled anti-aliasing. Foreground pixels use white RGB
/// (`255, 255, 255`) with coverage-driven alpha so the icon works cleanly both as a macOS template
/// image (alpha-driven) and on dark desktop panels on Linux.
pub fn build_embedded_tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    let size = TRAY_ICON_SIZE as usize;
    let mut rgba = vec![0u8; size * size * 4];
    let samples_per_axis: usize = 4;
    let total_samples = (samples_per_axis * samples_per_axis) as f32;

    for y in 0..size {
        for x in 0..size {
            let mut covered = 0u32;

            for sy in 0..samples_per_axis {
                for sx in 0..samples_per_axis {
                    let fx = x as f32 + (sx as f32 + 0.5) / samples_per_axis as f32;
                    let fy = y as f32 + (sy as f32 + 0.5) / samples_per_axis as f32;
                    if is_phlox_flower_sample(fx, fy, size as f32) {
                        covered += 1;
                    }
                }
            }

            if covered > 0 {
                let alpha = ((covered as f32 / total_samples) * 255.0).round() as u8;
                let offset = (y * size + x) * 4;
                rgba[offset] = 255;
                rgba[offset + 1] = 255;
                rgba[offset + 2] = 255;
                rgba[offset + 3] = alpha;
            }
        }
    }

    (rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
}

/// Evaluates whether subpixel sample `(fx, fy)` falls inside the monochrome Phlox flower mark.
fn is_phlox_flower_sample(fx: f32, fy: f32, size: f32) -> bool {
    const PETAL_COUNT: usize = 5;
    const PETAL_CY: f32 = -98.0;
    const PETAL_RX: f32 = 46.0;
    const PETAL_RY: f32 = 74.0;
    const CENTER_CUTOUT_RADIUS: f32 = 44.0;
    // Optical vertical offset so the 5-petal silhouette sits balanced inside the square canvas.
    const OPTICAL_Y_OFFSET: f32 = -13.5;
    const MAX_HALF_EXTENT: f32 = 165.0;
    const CANVAS_MARGIN_PX: f32 = 5.0;

    let half = size / 2.0;
    let svg_units_per_px = MAX_HALF_EXTENT / (half - CANVAS_MARGIN_PX);

    let vx = (fx - half) * svg_units_per_px;
    let vy = (fy - half) * svg_units_per_px + OPTICAL_Y_OFFSET;

    if vx * vx + vy * vy < CENTER_CUTOUT_RADIUS * CENTER_CUTOUT_RADIUS {
        return false;
    }

    for petal_index in 0..PETAL_COUNT {
        let angle = (petal_index as f32) * (std::f32::consts::TAU / PETAL_COUNT as f32);
        let (sin_a, cos_a) = angle.sin_cos();

        let lx = vx * cos_a + vy * sin_a;
        let ly = -vx * sin_a + vy * cos_a;

        let ex = lx / PETAL_RX;
        let ey = (ly - PETAL_CY) / PETAL_RY;
        if ex * ex + ey * ey <= 1.0 {
            return true;
        }
    }

    false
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

/// Owns the native OS system tray icon and dynamic status menu item.
///
/// Menu click events are dispatched through the unified `muda::MenuEvent` handler owned by
/// [`crate::menu_bar::NativeMenuBar`].
pub struct SystemTray {
    _tray_icon: TrayIcon,
    status_item: MenuItem,
    last_status_text: String,
}

impl SystemTray {
    /// Attempts to initialize the native OS system tray icon and menu.
    ///
    /// Returns `None` and logs a warning to `stderr` if tray initialization fails (for example in
    /// headless CI or Linux environments without an AppIndicator host), allowing the application
    /// to fall back cleanly to standard window behavior.
    pub fn try_init(initial_running_count: usize) -> Option<Self> {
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
            }),
            Err(err) => {
                eprintln!(
                    "phlox: system tray unavailable, falling back to standard window behavior: {err}"
                );
                None
            }
        }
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

        let opaque_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 255)
            .count();
        let transparent_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 0)
            .count();
        assert!(opaque_pixels > 0);
        assert!(transparent_pixels > 0);

        // Flower mark is left-right symmetric and leaves a transparent hollow center.
        let size = TRAY_ICON_SIZE as usize;
        for y in 0..size {
            for x in 0..(size / 2) {
                let left_alpha = rgba[(y * size + x) * 4 + 3];
                let right_alpha = rgba[(y * size + (size - 1 - x)) * 4 + 3];
                assert_eq!(left_alpha, right_alpha);
            }
        }
        let center_y = (size / 2) + 1;
        let center_x = size / 2;
        assert_eq!(rgba[(center_y * size + center_x) * 4 + 3], 0);

        assert!(build_embedded_tray_icon().is_ok());
    }
}
