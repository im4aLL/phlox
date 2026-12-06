# PHX-025 - Migrate Desktop GUI to GPUI (`gpui` / `gpui-kit`)

- **Status:** `Todo`
- **Milestone:** Milestone 7 - Desktop UI Modernization

## Summary

Replace the `eframe` / `egui` presentation layer in `crates/phlox` with GPUI (`gpui` + `gpui-kit` or `gpui-component`) to achieve native-grade typography (CoreText on macOS), Flexbox layout, native titlebar/menu integration, and polished desktop components while keeping `phlox-core`, `phloxd`, `phlox-shim`, and existing non-UI controllers intact.

## Scope

- Extract or decouple any remaining `egui` types from `crates/phlox` controllers (`sidecar`, `project_actions`, `runtime_downloads`, `db_connection`, `db_webui_actions`, `php_ini`, `tray` state machine) so business logic and unit tests remain reusable.
- Bootstrap the GPUI application shell with adaptive OS Light/Dark theming, native macOS menu bar (`Phlox`, `File`, `Edit`, `View`, `Tools`, `Window` + standard shortcuts), system tray integration, and left sidebar navigation.
- Port all primary views: Projects (with expandable `php.ini` / DB details drawer and quiet system status strip), Runtimes (including Custom PHP URL form and live download progress), Logs (source sidebar + monospace tail viewer), and Doctor (health checks + copyable reports).
- Port all modal flows: Add/Edit Project, Database Switch Confirmation, Remove Project Confirmation, First-Run Setup Wizard, Clean Uninstall, and Quit Confirmation.
- Update packaging and CI dependencies in `.github/` and `packaging/` for macOS and Linux GPUI builds.

## Verification

- `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Launch `phlox` on macOS (Light and Dark modes) and verify native OS menu bar shortcuts, system tray close/restore/quit confirmation, adding/starting/stopping a PHP site with HTTPS and a managed database, runtime downloads, logs, doctor checks, setup wizard, and clean uninstall.
