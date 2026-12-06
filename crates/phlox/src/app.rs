//! Primary `egui` desktop application state and rendering for Phlox.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use phlox_core::DaemonStatus;

use crate::sidecar::SidecarDaemon;

/// Interval between automatic daemon status refreshes in the GUI.
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Active daemon connection state displayed by [`PhloxApp`].
enum DaemonState {
    /// Sidecar daemon is running and managed by the GUI.
    Running {
        sidecar: SidecarDaemon,
        status: DaemonStatus,
        last_error: Option<String>,
    },
    /// Sidecar daemon failed to start or connect on launch.
    StartupFailed {
        socket_path: PathBuf,
        error: String,
    },
}

/// Root `eframe::App` implementation for the Phlox desktop window.
pub struct PhloxApp {
    state: DaemonState,
    last_poll: Instant,
}

impl PhloxApp {
    /// Creates a [`PhloxApp`] connected to a running [`SidecarDaemon`].
    pub fn connected(sidecar: SidecarDaemon, status: DaemonStatus) -> Self {
        Self {
            state: DaemonState::Running {
                sidecar,
                status,
                last_error: None,
            },
            last_poll: Instant::now(),
        }
    }

    /// Creates a [`PhloxApp`] showing a sidecar startup failure so the user can inspect it.
    pub fn startup_failed(socket_path: PathBuf, error: String) -> Self {
        Self {
            state: DaemonState::StartupFailed { socket_path, error },
            last_poll: Instant::now(),
        }
    }

    /// Queries the sidecar for fresh [`DaemonStatus`] and updates UI state.
    fn refresh_status(&mut self) {
        self.last_poll = Instant::now();

        if let DaemonState::Running {
            sidecar,
            status,
            last_error,
        } = &mut self.state
        {
            match sidecar.status() {
                Ok(next_status) => {
                    *status = next_status;
                    *last_error = None;
                }
                Err(err) => {
                    *last_error = Some(err.to_string());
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
}

impl eframe::App for PhloxApp {
    /// Renders the Phlox status window and periodically refreshes daemon status.
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.last_poll.elapsed() >= STATUS_POLL_INTERVAL {
            self.refresh_status();
        }

        ctx.request_repaint_after(STATUS_POLL_INTERVAL);

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Phlox");
            ui.add_space(8.0);

            match &self.state {
                DaemonState::Running {
                    status,
                    last_error: None,
                    ..
                } => {
                    ui.horizontal(|ui| {
                        ui.label("Daemon Status:");
                        ui.colored_label(egui::Color32::from_rgb(46, 160, 67), "Connected");
                    });

                    ui.add_space(10.0);
                    render_status_details(ui, status);
                }
                DaemonState::Running {
                    status,
                    last_error: Some(err),
                    ..
                } => {
                    ui.horizontal(|ui| {
                        ui.label("Daemon Status:");
                        ui.colored_label(egui::Color32::from_rgb(218, 54, 51), "Disconnected");
                    });

                    ui.add_space(6.0);
                    ui.label(format!("Last error: {err}"));
                    ui.add_space(10.0);
                    render_status_details(ui, status);
                }
                DaemonState::StartupFailed { socket_path, error } => {
                    ui.horizontal(|ui| {
                        ui.label("Daemon Status:");
                        ui.colored_label(egui::Color32::from_rgb(218, 54, 51), "Failed to Start");
                    });

                    ui.add_space(6.0);
                    ui.label(format!("Socket Path: {}", socket_path.display()));
                    ui.label(format!("Error: {error}"));
                }
            }

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                if ui.button("Refresh").clicked() {
                    self.refresh_status();
                }

                if ui.button("Quit").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }

    /// Ensures `phloxd` is shut down cleanly before the GUI exits.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_sidecar();
    }
}

/// Renders the daemon metadata key-value grid inside the central panel.
fn render_status_details(ui: &mut egui::Ui, status: &DaemonStatus) {
    egui::Grid::new("daemon_status_grid")
        .num_columns(2)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            ui.strong("PID:");
            ui.label(status.pid.to_string());
            ui.end_row();

            ui.strong("Uptime:");
            ui.label(format_uptime(status.uptime_secs));
            ui.end_row();

            ui.strong("Version:");
            ui.label(&status.version);
            ui.end_row();

            ui.strong("Socket:");
            ui.label(&status.socket_path);
            ui.end_row();
        });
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
