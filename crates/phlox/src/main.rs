//! Entry point for the Phlox `egui` desktop application.

use std::process::ExitCode;

use eframe::egui;
use phlox::app::PhloxApp;
use phlox::sidecar::SidecarDaemon;
use phlox_core::paths::resolve_socket_path;

/// Default initial window dimensions for the Phlox desktop window.
const WINDOW_SIZE: [f32; 2] = [480.0, 260.0];

/// Starts the `phloxd` sidecar and runs the native `eframe` window.
fn run() -> Result<(), String> {
    let socket_path = resolve_socket_path(None).map_err(|err| err.to_string())?;

    let app = match SidecarDaemon::spawn(socket_path.clone()) {
        Ok((sidecar, status)) => PhloxApp::connected(sidecar, status),
        Err(err) => PhloxApp::startup_failed(socket_path, err.to_string()),
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size(WINDOW_SIZE),
        ..Default::default()
    };

    eframe::run_native(
        "Phlox",
        native_options,
        Box::new(move |_cc| Ok(Box::new(app))),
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
