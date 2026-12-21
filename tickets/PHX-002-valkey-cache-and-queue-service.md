# PHX-002 - Valkey (Redis-Compatible) Cache & Queue Service

- **Status:** `Todo`
- **Milestone:** Milestone 1 - Global Auxiliary Services

## Summary

Add Valkey (`https://valkey.io/`, the Linux Foundation BSD-3-Clause fork of Redis) as a global toggleable auxiliary service in Phlox for local caching, sessions, and queue workers (e.g. Laravel Horizon/Queues, WordPress object cache). Relocatable Valkey binaries will be built and published via Phlox GitHub Actions releases across all four supported targets, and PHP projects can connect immediately because Valkey is wire-compatible with Redis and `static-php-cli/bulk` already bundles `ext-redis`.

## Scope

- **CI Relocatable Binary Pipeline (`.github/workflows/`):**
  - Add a GitHub Actions workflow to compile relocatable Valkey tarballs (`valkey-server` and `valkey-cli`) from official `valkey-io/valkey` source across all 4 targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`), generate `.sha256` checksums, and publish them to a GitHub Release.
  - Include upstream BSD-3-Clause license notices (`COPYING`) in release artifacts.
- **Runtime Catalog & Installer (`crates/phlox-core`):**
  - Add `RuntimeKind::Valkey` to `RuntimeCatalog`, `RuntimeInventory`, `feeds/catalog.json`, and `docs/runtime-feeds.md` with pinned SHA-256 verification.
  - Expose Valkey install/update/remove controls in the Runtimes panel (`crates/phlox/src/runtimes_panel.rs`).
- **Config Generation & Process Supervision (`crates/phlox-core` & `crates/phloxd`):**
  - Add `render_valkey_conf` in `crates/phlox-core/src/config.rs` writing `~/.phlox/config/valkey.conf` bound to `127.0.0.1`, using isolated data directory `~/.phlox/data/valkey`, configurable port (default `6379`), and safe local persistence defaults (e.g. RDB/AOF toggle or clean shutdown `SAVE`).
  - Plug Valkey into the global auxiliary service supervisor established in PHX-001 (`crates/phloxd/src/supervisor.rs`) with pre-start `probe_port_conflict` checks (guiding the user to change the port in Settings or leave Phlox Valkey off if a system/Homebrew Valkey or Redis already occupies `6379`), TCP readiness checks, graceful `SIGTERM` shutdown, `TrackedProcessRecord` crash recovery, and log streaming to `~/.phlox/logs/services/valkey.log`. Keep Phlox's binary, config, and data fully isolated under `~/.phlox/` without touching system services.
  - Register `6379` in `RESERVED_INFRA_PORTS` / `RESERVED_DB_PORTS` and persist configurable port settings in SQLite.
- **CLI Shim, UI, Diagnostics & Uninstall:**
  - Add a `valkey-cli` shim (and `redis-cli` compatibility shim) in `crates/phlox-shim` (`~/.phlox/bin/valkey-cli`, `~/.phlox/bin/redis-cli`) that targets the active Phlox Valkey port when Phlox Valkey is running, and falls back to any system `valkey-cli` / `redis-cli` on `PATH` when Phlox Valkey is stopped so existing local setups are not disrupted.
  - Add Valkey controls to the Services UI (start/stop toggle, live status, port display/edit, and quick copy of connection info `127.0.0.1:<port>`).
  - Integrate Valkey into `total_stack_memory_bytes`, `logs.rs`, `doctor.rs` (port conflict checks), and `uninstall.rs` (data/config/runtime cleanup).

## Verification

- `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- CI workflow produces verified relocatable `valkey-server` and `valkey-cli` tarballs for `linux-x86_64`, `linux-aarch64`, `macos-x86_64`, and `macos-aarch64`.
- Install Valkey in Phlox, toggle it on from the Services UI, and confirm `valkey-cli ping` (and `redis-cli ping`) returns `PONG`.
- Connect from a running Phlox PHP project using `new Redis()` (`ext-redis`), write and read a key, restart Valkey, and verify configured port and data persistence behave as expected.
- Stop Valkey and confirm the `valkey-server` process exits cleanly and releases its port.
