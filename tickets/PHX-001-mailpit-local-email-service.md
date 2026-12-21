# PHX-001 - Mailpit Local Email Catching Service

- **Status:** `Todo`
- **Milestone:** Milestone 1 - Global Auxiliary Services

## Summary

Add Mailpit (`https://mailpit.axllent.org/`) as Phlox's first global toggleable auxiliary service so developers can capture and inspect outgoing local emails via SMTP and a local Web UI without Docker or external installs. Because Phlox currently tears down all supervised services when no projects are running, this ticket also introduces the reusable global auxiliary service lifecycle in `phloxd`, IPC, and the desktop UI that Valkey (PHX-002) and Memcached (PHX-003) will build on.

## Scope

- **Runtime Catalog & Installer (`crates/phlox-core`):**
  - Add `RuntimeKind::Mailpit` to `RuntimeCatalog`, `RuntimeInventory`, `feeds/catalog.json`, and `docs/runtime-feeds.md` using official `axllent/mailpit` GitHub Releases static binaries across all 4 targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`) with SHA-256 verification.
  - Expose Mailpit install/update/remove controls in the Runtimes panel (`crates/phlox/src/runtimes_panel.rs`).
- **Global Auxiliary Service Supervision (`crates/phloxd` & `crates/phlox-core`):**
  - Extend `ProcessSupervisor` (`crates/phloxd/src/supervisor.rs`) to manage global standalone services independently of `has_active_sites()` (so Mailpit stays running even when all projects are stopped) while still participating in `TrackedProcessRecord` crash recovery, `total_stack_memory_bytes`, and daemon shutdown.
  - Add IPC requests/responses (`crates/phlox-core/src/ipc.rs`, `crates/phloxd/src/server.rs`) for starting, stopping, restarting, and querying status/ports of global auxiliary services.
  - Persist service configuration (enabled/autostart state, SMTP port default `1025`, HTTP UI port default `8025`) in SQLite and register default ports in `RESERVED_INFRA_PORTS` / `RESERVED_DB_PORTS`.
- **Mailpit Runtime, Routing & PHP Wiring:**
  - Spawn `mailpit` bound to `127.0.0.1:<smtp_port>` and `127.0.0.1:<http_port>`, run `probe_port_conflict` before start (surfacing clear guidance to stop the conflicting process or change the port in Settings if a system/Homebrew Mailpit is already running), verify readiness via TCP probe, and stream stdout/stderr to `~/.phlox/logs/services/mailpit.log`.
  - Keep Phlox's Mailpit binary, config, and lifecycle isolated under `~/.phlox/` without touching any user-installed system service.
  - Optionally expose the Mailpit Web UI over local HTTPS via Caddy under a reserved domain (`mailpit.test` in `RESERVED_DOMAINS`, starting Caddy lazily if needed) alongside direct `http://127.0.0.1:<http_port>` access.
  - Wire optional `sendmail_path = "<mailpit_bin> sendmail --smtp-addr 127.0.0.1:<smtp_port>"` into managed `php.ini` generation (`crates/phlox-core/src/config.rs`) so PHP `mail()` works automatically when Mailpit is enabled.
- **Desktop UI, Diagnostics & Uninstall (`crates/phlox` & `crates/phlox-core`):**
  - Add a Services UI section/tab in `crates/phlox` with a Mailpit start/stop toggle, live status, SMTP/UI port display, editable port settings, and an "Open Web UI" button.
  - Integrate Mailpit port conflict checks and log visibility into `crates/phlox-core/src/doctor.rs`, `logs.rs`, and `uninstall.rs`.

## Verification

- `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Install Mailpit from the Runtimes screen and confirm SHA-256 verification succeeds and the binary installs under `~/.phlox/runtimes/mailpit/<version>`.
- Start Mailpit with zero projects running, confirm it stays active, send a test email via PHP `mail()` and via SMTP (`127.0.0.1:1025`), and verify the message appears in the Mailpit Web UI (`http://127.0.0.1:8025` and `https://mailpit.test`).
- Change the SMTP/HTTP ports in Settings, restart Mailpit, and verify the new ports persist across a Phlox restart.
- Kill `phloxd` unexpectedly, relaunch Phlox, and confirm orphan recovery cleans up any leftover `mailpit` process.
