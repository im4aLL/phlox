# Changelog

All notable changes to Phlox are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.6.0] - 2026-12-21

### Added

- **Services view & global auxiliary service supervision**: Added a dedicated Services screen in `phlox` and standalone daemon supervision in `phloxd` (with IPC control, persisted SQLite settings, port conflict checks, crash recovery, live RSS memory tracking, service logs, Doctor checks, and clean uninstall support) so auxiliary services can run independently of active projects.
- **Mailpit local email service**: Added Mailpit (`1.35.1`) to the runtime catalog and Services UI with configurable SMTP (default `1025`) and HTTP Web UI (default `8025`) ports, local `https://mailpit.test` routing via Caddy, and optional PHP `sendmail_path` wiring.
- **Valkey cache & queue service**: Added Valkey (`8.1.1`, Redis-compatible) to the runtime catalog, Services UI, and CI build pipeline (`.github/workflows/build-valkey.yml`) with configurable TCP port (default `6379`), isolated data directory, and `valkey-cli` / `redis-cli` shims in `phlox-shim`.
- **Memcached caching service**: Added Memcached (`1.6.38`) to the runtime catalog, Services UI, and CI build pipelines (`.github/workflows/build-memcached.yml` and `.github/workflows/build-php-memcached.yml` for PHP builds with `ext-memcached`) with configurable port (default `11211`), memory limit, and `ext-memcached` diagnostics.
- **Per-project Nginx web server**: Added Nginx (`1.28.0`) as an optional per-project web server alongside Apache `httpd` behind Caddy, with SQLite schema v5 migration, `nginx.conf` generation, lazy process supervision and reload/recovery in `phloxd`, web server selection in project create/edit modals, and CI build pipeline (`.github/workflows/build-nginx.yml`).

## [1.5.0] - 2026-12-11

### Added

- **Bundled MySQL 5.7.28**: Added MySQL 5.7.28 (LocalWP Lightning Services) to the built-in runtime catalog for `linux-x86_64`, `macos-x86_64`, and `macos-aarch64` (via Rosetta 2) with pinned SHA-256 checksums for legacy PHP 5.6 compatibility.

### Changed

- **macOS release signing**: Added ad-hoc signing for macOS release builds and documented the Gatekeeper installation note in `README.md`.

### Fixed

- **MySQL 5.7 startup flags**: Restricted `--mysqlx=0` in `phloxd` to MySQL 8.0+ so MySQL 5.7 instances start cleanly without aborting on an unknown variable.

## [1.4.0] - 2026-12-11

### Added

- **Multi-version Composer support**: Added Composer 2.2.34 (LTS) and 1.10.28 alongside 2.11.3 in the runtime catalog for PHP 5.x, 7.x, and 8.x compatibility, per-project Composer version selection with SQLite schema v4 persistence, PHP compatibility hints in the UI, and versioned PHAR / machine-default dispatch in `phlox-shim`.
- **Bundled legacy PHP 7.4 and 5.6**: Added PHP 7.4.30 and 5.6.39 to the built-in runtime catalog with pinned SHA-256 checksums and `sbin/php-fpm` binary resolution.
- **Syntax-highlighted searchable log viewer**: Switched the Logs view to a read-only scrollable, selectable, and searchable editor powered by `tailspin` syntax highlighting for PHP and service logs.

### Changed

- **Closable runtime and log alerts**: Made notice and error alerts in the Runtimes and Logs views dismissible via close buttons.

## [1.3.0] - 2026-12-06

### Added

- **Project groups & organization**: Added user-defined project groups (create, rename, delete, reorder, collapse), project pinning, manual drag/reorder positioning, filtering (All, Running, Group, Ungrouped), sorting (Manual, Running First, Name, Recently Started), and persisted Projects UI state across launches.
- **Stop All button**: Added a Stop All action to stop all running projects at once.

### Fixed

- **Project start after file picker**: Fixed an issue where starting a project could get stuck after using the native file picker dialog, and added auto-dismissal for lifecycle notices.

## [1.2.0] - 2026-12-06

### Added

- **Settings view**: Added a dedicated Settings page for configuring managed database TCP ports (with default port 3306 preference for MySQL/MariaDB) and System Setup (wildcard `*.test` DNS and local HTTPS CA trust).
- **Live memory usage**: Added real-time resident memory (RSS) reporting for the Phlox desktop app, daemon service stack, and running projects.

### Changed

- **System tray icon**: Replaced the embedded `P` badge with a monochrome 5-petal Phlox flower mark sized for OS menu bars.
- **Projects & Runtimes UI**: Replaced running/stopped text badges with green/grey status circles, redesigned the expandable project details drawer, moved DNS/CA configuration controls to Settings, improved Custom PHP form contrast, and tightened the sidebar header layout.

## [1.1.0] - 2026-12-06

### Added

- **Legacy PHP (`5.x` / `7.x`) support**: Added `.github/workflows/build-legacy-php.yml` to build relocatable legacy PHP CLI + PHP-FPM archives via `static-php-cli`, and enabled local archive/binary import in the Runtime Manager.

### Changed

- **Projects & Runtimes UI**: Updated project and runtime management views along with log viewer layout refinements.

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

[1.6.0]: https://github.com/im4aLL/phlox/releases/tag/1.6.0
[1.5.0]: https://github.com/im4aLL/phlox/releases/tag/1.5.0
[1.4.0]: https://github.com/im4aLL/phlox/releases/tag/1.4.0
[1.3.0]: https://github.com/im4aLL/phlox/releases/tag/1.3.0
[1.2.0]: https://github.com/im4aLL/phlox/releases/tag/1.2.0
[1.1.0]: https://github.com/im4aLL/phlox/releases/tag/1.1.0
[1.0.0]: https://github.com/im4aLL/phlox/releases/tag/1.0.0
