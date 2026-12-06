//! Entry point for the Phlox `egui` desktop application.

use std::process::ExitCode;

use eframe::egui;
use phlox::app::PhloxApp;
use phlox::sidecar::SidecarDaemon;
use phlox_core::paths::resolve_socket_path;

/// Default initial window dimensions for the Phlox desktop window.
const WINDOW_SIZE: [f32; 2] = [780.0, 560.0];

/// Minimum window dimensions so the project list and modals remain readable.
const MIN_WINDOW_SIZE: [f32; 2] = [600.0, 420.0];

/// Starts the `phloxd` sidecar and runs the native `eframe` window.
fn run() -> Result<(), String> {
    let socket_path = resolve_socket_path(None).map_err(|err| err.to_string())?;

    let mut app = match SidecarDaemon::spawn(socket_path.clone()) {
        Ok((sidecar, status)) => PhloxApp::connected(sidecar, status),
        Err(err) => PhloxApp::startup_failed(socket_path, err.to_string()),
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE),
        ..Default::default()
    };

    eframe::run_native(
        "Phlox",
        native_options,
        Box::new(move |cc| {
            app.init_tray(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| format!("failed to start Phlox GUI: {err}"))
}

/// Process entry point for the `phlox` desktop application.
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("phlox error: {err}");
            ExitCode::FAILURE
        }
    }
}
