# Changelog

All notable changes to Phlox are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.0] - 2026-12-06

Initial release of Phlox - a native local PHP development environment for macOS and Linux without Docker or containers.

### Added

- **Desktop application (`phlox`)**: Native Rust GUI built with GPUI, featuring adaptive Light/Dark OS theming, native OS menu bar, About dialog, system tray integration (minimize-to-tray and active-service quit confirmation), and a one-shot startup update check linking to GitHub Releases.
- **Process supervisor daemon (`phloxd`)**: Sidecar daemon managing isolated per-project PHP-FPM, Apache httpd, and Caddy web server processes with automatic crash recovery and IPC control.
- **Local `*.test` domains and automatic HTTPS**: Built-in DNS responder, custom hosts sync, and local CA trust setup for zero-warning `https://<project>.test` development URLs.
- **Database engine management**: Support for SQLite, MySQL, MariaDB, and PostgreSQL per project, with isolated data directories, connection details, and one-click database web UI access.
- **Runtime Manager**: Built-in downloads, disk usage inspection, custom PHP support, shared `php.ini` editing, and runtime uninstallation.
- **Project-aware CLI shims (`phlox-shim`)**: Automatically resolves the active project's configured `php` and `composer` runtimes from any terminal.
- **Onboarding, logs, diagnostics, and uninstall**: Guided First-Run Onboarding Wizard, live per-project and service log viewer, built-in Doctor health checks, and Clean Uninstall workflow.
- **Cross-platform packaging**: Automated macOS (`.dmg` for `aarch64`/`x86_64`) and Linux (`.AppImage`, `.deb`, `.rpm` for `x86_64`/`aarch64`) packaging scripts and GitHub Actions release pipeline.

[1.0.0]: https://github.com/im4aLL/phlox/releases/tag/v1.0.0
