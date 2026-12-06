//! Entry point for the Phlox GPUI desktop application.

use std::process::ExitCode;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::TitleBar;
use gpui_kit::*;
use phlox::app::{configure_app_menus_and_keybindings, PhloxApp};
use phlox::sidecar::SidecarDaemon;
use phlox_core::paths::resolve_socket_path;

/// Default initial window width in logical pixels.
const WINDOW_WIDTH: f32 = 1120.0;

/// Default initial window height in logical pixels.
const WINDOW_HEIGHT: f32 = 720.0;

/// Minimum window width so the sidebar, project list, and modals remain readable.
const MIN_WINDOW_WIDTH: f32 = 800.0;

/// Minimum window height so the sidebar, project list, and modals remain readable.
const MIN_WINDOW_HEIGHT: f32 = 540.0;

/// Starts the `phloxd` sidecar and runs the native GPUI application window.
fn run() -> Result<(), String> {
    let socket_path = resolve_socket_path(None).map_err(|err| err.to_string())?;
    let sidecar_boot = SidecarDaemon::spawn(socket_path.clone());

    gpui_kit::application()
        .with_assets(AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            configure_app_menus_and_keybindings(cx);

            let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);

            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
                ..TitleBar::window_options()
            };

            let mut boot = Some(sidecar_boot);
            let sock = socket_path.clone();

            let _ = gpui_kit::open_window(window_options, cx, move |window, cx| {
                cx.new(|cx| match boot.take() {
                    Some(Ok((sidecar, status))) => PhloxApp::connected(sidecar, status, window, cx),
                    Some(Err(err)) => PhloxApp::startup_failed(sock, err.to_string(), window, cx),
                    None => PhloxApp::startup_failed(
                        sock,
                        "Phlox sidecar bootstrap already consumed.".to_string(),
                        window,
                        cx,
                    ),
                })
            });

            cx.activate(true);
        });

    Ok(())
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
