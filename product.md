# Phlox - Product Definition

## Overview

Phlox is a pure-Rust, open-source desktop application and CLI shim suite for running PHP projects locally on Linux and macOS using native processes (no containers or Docker required). Users point Phlox to any project directory on their disk, choose the required PHP version and optional database engine (MySQL, MariaDB, PostgreSQL, or built-in SQLite), and run the project in isolation with full `.htaccess` support.

## Core Principles

- **Native Processes Only:** Runs `caddy`, `httpd` (Apache), `php-fpm`, `mysqld`, and `postgres` directly as native OS processes with zero container overhead.
- **Self-Contained Runtimes:** Downloads and manages versioned, relocatable tarballs in an isolated app directory without relying on Homebrew, apt, or system packages.
- **Pure Rust:** Single native GUI + sidecar daemon + CLI shims with no Node.js or WebView dependencies.
- **Cross-Platform:** Targets Linux (`x86_64`, `aarch64`) and macOS (`aarch64`, `x86_64`).
- **Any Directory:** Projects can live anywhere on internal or external drives; no forced workspace folder.

## Planned Architecture

- **GUI (`phlox`):** Pure Rust desktop app (`egui`) + system tray (`tray-icon`).
- **Sidecar Daemon (`phloxd`):** GUI-managed background daemon spawned on app launch that owns `caddy`, `httpd`, `php-fpm`, `mysqld`, `postgres`, and the embedded local DNS responder, communicating with the GUI over a local Unix domain socket. Stays alive while the GUI is minimized to the system tray and stops cleanly along with all child services when the user quits Phlox.
- **Core (`phlox-core`):** Shared library for runtime downloads, checksum verification, config generation, persistent port/socket allocation, SQLite project registry, and process supervision.
- **CLI Shims (`php`, `composer`, `mysql`, `psql`):** Standalone binaries in `~/.phlox/bin` that read the SQLite project registry directly (working even when the GUI/daemon is off) and resolve the current working directory to the configured project runtime.

## Features (v1)

### 1. Project Management
- Add a project by providing:
  - **Project Name** (defaults to folder name, editable).
  - **Project Root Path** (any directory on disk; used as the matching boundary for CLI shims).
  - **Public Subfolder (Document Root)** (optional relative path; defaults to the project root and auto-detects `/public` or `/web` if present so frameworks like Laravel, Symfony, and Bedrock work while CLI shims still match the parent project root).
  - **PHP Version** (required, bounded by available upstream builds per OS/arch).
  - **Database Engine & Version** (optional: None / SQLite, MySQL, MariaDB, or PostgreSQL, with version choices bounded by available upstream archives per OS/arch).
- **PHP Configuration:** Uses a shared `php.ini` per PHP version (no per-project `php.ini` overrides). Includes a "Reload PHP" action in the UI to apply `php.ini` edits to the running `php-fpm` pool.
- **Lifecycle:** Start, stop, and restart individual projects manually; projects do not auto-start on app launch or OS reboot.
- **Filesystem Resilience:** Gracefully surfaces missing or disconnected project directories (e.g., unmounted external drives) without crashing or losing project metadata.
- **Persistence:** Project definitions are stored in Phlox's local SQLite registry; removing a project from Phlox does not delete files on disk.

### 2. Runtime Management & CLI Shims
- **Third-Party Binary Feeds:** Downloads and extracts relocatable runtimes on-demand directly from existing third-party upstream feeds (e.g., `static-php-cli` "bulk" builds, official MySQL/MariaDB archives, relocatable PostgreSQL archives, Caddy, and Apache `httpd`) with checksum verification and support for uninstalling unused versions.
- **Bundled PHP Extensions:** Uses upstream `static-php-cli` "bulk" builds with popular extensions already baked in (`pdo_mysql`, `mysqli`, `pdo_pgsql`, `pgsql`, `pdo_sqlite`, `sqlite3`, `gd`, `intl`, `mbstring`, `zip`, `curl`, `opcache`, `redis`, `imagick`, etc.) so common PHP stacks work out of the box with zero extra setup.
- **Isolated Runtimes:** Phlox runtimes live inside Phlox's own app directory (`~/.phlox`) and do not modify or conflict with any PHP, MySQL, PostgreSQL, or Composer already installed on the host OS.
- **`php.ini` Access:** Each PHP version has its own `php.ini` file; the UI displays its exact file path (with a quick "Reveal / Copy Path" action) so the user can edit it directly in their preferred editor.
- **CLI Shims (`PATH` Isolation):** Phlox installs standalone `php`, `composer` (managed PHAR executed via the project's PHP), `mysql`, and `psql` shims in `~/.phlox/bin`. Inside any registered Phlox project folder (resolved via symlink canonicalization and longest-prefix match, even when the GUI/daemon is off), the shims automatically execute using that project's configured runtime. Outside registered project folders, the shims transparently fall back to the host's system binaries.

### 3. Reverse Proxy, Apache `.htaccess` & Domains
- **Reverse Proxy + Apache Backend:** A single native Caddy process handles ports `80`/`443`, TLS termination, and zero-downtime route updates via Caddy's local Admin API (`localhost:2019`), proxying PHP projects to a managed native Apache (`httpd`) backend connected to `php-fpm` via `mod_proxy_fcgi` for 100% real `.htaccess` support.
- **One-Time Wildcard DNS (`*.test`):** Projects default to `<project-slug>.test` on standard ports (`80`/`443`). One-time setup configures an embedded lightweight local DNS responder for `*.test` (`/etc/resolver/test` on macOS; `systemd-resolved` or NetworkManager on Linux) plus port binding capability so adding or editing `.test` domains never prompts for elevated permissions again.
- **Editable Domain & Custom TLDs:** Users can customize the domain per project (e.g., `api.myapp.test`). Non-`.test` custom TLDs fall back to `/etc/hosts` management with explicit elevation prompts when needed.
- **Protocol Toggle & Local CA:** Users can choose `HTTP` or `HTTPS` per project. HTTPS uses Caddy's local internal CA, installed into both the OS trust store and Firefox's NSS trust store during one-time setup.
- **Conflict Detection:** Detects and clearly reports conflicts on ports `80`, `443`, and `2019` (or duplicate project domains) instead of failing silently.

### 4. Database Management
- **Supported Engines:**
  - **SQLite (Out of the Box):** Requires no background service; every PHP runtime ships with `pdo_sqlite` and `sqlite3` baked in, so projects selecting `None / SQLite` work immediately.
  - **MySQL / MariaDB & PostgreSQL (Managed Services):** Users can select either MySQL/MariaDB or PostgreSQL with a specific version per project.
- **Shared Instance Per Engine & Version:** Projects using the same database engine and version share a single server process (`mysqld` or `postgres`), with a separate database per project.
- **Zero Host Conflict & Stable Ports:** Each Phlox database instance uses an isolated data directory (`--datadir` / `PGDATA`), its own Unix socket (`~/.phlox/run/mysql-<ver>.sock` or `~/.phlox/run/postgres-<ver>`), and a free port allocated once and persisted in SQLite per engine/version so project `.env` / config files do not break across restarts (never colliding with host MySQL on `3306` or host PostgreSQL on `5432`).
- **Seamless Localhost & TCP Connectivity:** For MySQL/MariaDB, sets per-project `mysqli.default_socket` and `pdo_mysql.default_socket` via FastCGI `PHP_VALUE` so PHP apps connecting to `localhost` hit the project's configured MySQL version even when multiple projects share a PHP version, while `127.0.0.1:<port>` works over TCP for both MySQL/MariaDB and PostgreSQL.
- **Default Credentials & DB Lifecycle:** Initialized with local dev defaults (`root` with an empty password for MySQL/MariaDB; `postgres` with local trust auth / empty password for PostgreSQL); auto-creates a database for the project on first start; displays host, port, socket, and database name in the UI. Removing a project preserves its database by default (with an optional "Also drop database" checkbox). Switching a project's database engine or version warns the user instead of attempting automatic data migration.
- **Built-in Database Web UIs (phpMyAdmin & Adminer):**
  - **MySQL / MariaDB projects:** Offer both **phpMyAdmin** (`pma.test`) and **Adminer** (`adminer.test`) from the UI.
  - **PostgreSQL projects:** Offer **Adminer** (`adminer.test`) from the UI.
  - Both reserved domains (`pma.test`, `adminer.test`) are pre-configured with running Phlox database instances and automatically run on the highest installed compatible PHP version (e.g., 7.4-8.4), prompting/auto-downloading a compatible PHP version on first launch if none is installed.

### 5. Process Supervision, Logs, Diagnostics & GUI UX
- **PHP-FPM Pooling:** Runs one shared `php-fpm` master process per active PHP version (started on demand when a project using that version starts, stopped when no projects need it).
- **Crash & Orphan Recovery:** On daemon startup, automatically detects and cleans up stale PID files, orphaned sockets, and leftover processes from previous unclean exits.
- **Logs & Rotation:** Saves per-project PHP error logs (e.g., `~/.phlox/logs/projects/<project>.log` via FastCGI `PHP_VALUE` `error_log`) as well as service diagnostic logs (`caddy`, `httpd`, `php-fpm`, `mysqld`, `postgres`, `phloxd`), all viewable/clearable in the UI with size-capped log rotation to prevent unbounded disk growth.
- **Diagnostics / Doctor View:** Built-in health check screen verifying ports (`80`/`443`/`2019`), wildcard DNS, local CA trust, `~/.phlox/bin` `PATH` precedence, and service logs.
- **System Tray & Quit Behavior:** Users can minimize Phlox to the system tray (menu bar) to keep running sites alive; quitting the app shows a confirmation dialog when services are running and stops `phloxd` and all child processes cleanly.

### 6. Onboarding, Packaging & Uninstall
- **First-Run Onboarding Wizard:** Guides the user through one-time privileged setup (wildcard `*.test` DNS, port `80`/`443` binding, local CA trust) and guided or 1-click `~/.phlox/bin` `PATH` configuration for `zsh`, `bash`, and `fish`.
- **Packaging & Distribution:** Distributed as a signed and notarized `.dmg` on macOS, and AppImage plus `.deb`/`.rpm` packages on Linux.
- **Clean Uninstall:** Provides a built-in Clean Uninstall guide/action to cleanly remove `~/.phlox`, local DNS / `/etc/hosts` entries, the local CA certificate, and shell `PATH` entries.

## Non-Goals (Deferred to Post-v1)

- Windows support.
- Dynamic `.so` PHP extension downloader/installer.
- Built-in Xdebug UI toggle.
- Mailpit or local email catching service.
- Redis, Memcached, or other auxiliary services.
- Node.js runtime management or background queue workers.
- Full CLI project management (`phlox add/start/stop`, enabled later via `phlox-core` without rewriting core logic).
- Built-in app auto-updater.
