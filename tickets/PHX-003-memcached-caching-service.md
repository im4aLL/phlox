# PHX-003 - Memcached In-Memory Caching Service

- **Status:** `Todo`
- **Milestone:** Milestone 1 - Global Auxiliary Services

## Summary

Add Memcached (`https://docs.memcached.org/`) as a global toggleable auxiliary service in Phlox for projects that rely on Memcached for object or session caching. Relocatable `memcached` binaries will be built and published via Phlox GitHub Actions releases across all four targets, and this ticket also addresses the `ext-memcached` PHP extension gap in the default `static-php-cli/bulk` PHP feed.

## Scope

- **CI Relocatable Binary Pipeline (`.github/workflows/`):**
  - Add a GitHub Actions workflow to compile relocatable `memcached` binaries (statically linking or bundling `libevent` with `@loader_path` / `$ORIGIN` rpath handling) across all 4 targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`), generate `.sha256` checksums, and publish them to a GitHub Release.
- **Runtime Catalog & Installer (`crates/phlox-core`):**
  - Add `RuntimeKind::Memcached` to `RuntimeCatalog`, `RuntimeInventory`, `feeds/catalog.json`, and `docs/runtime-feeds.md` with pinned SHA-256 verification.
  - Expose Memcached install/update/remove controls in the Runtimes panel (`crates/phlox/src/runtimes_panel.rs`).
- **Process Supervision & Configuration (`crates/phlox-core` & `crates/phloxd`):**
  - Plug Memcached into the global auxiliary service supervisor established in PHX-001 (`crates/phloxd/src/supervisor.rs`), running `probe_port_conflict` before start (guiding the user to change the port in Settings or leave Phlox Memcached off if a system/Homebrew Memcached already occupies `11211`), launching `memcached -l 127.0.0.1 -p <port> -m <memory_mb>` with TCP readiness checks, graceful `SIGTERM` shutdown, `TrackedProcessRecord` crash recovery, and log streaming to `~/.phlox/logs/services/memcached.log`. Keep Phlox's binary and lifecycle isolated under `~/.phlox/` without touching system services.
  - Register default port `11211` in `RESERVED_INFRA_PORTS` / `RESERVED_DB_PORTS` and persist configurable port and memory limit (default `64` MB) in SQLite.
- **PHP `ext-memcached` Extension Compatibility:**
  - Because upstream `static-php-cli/bulk` omits `ext-memcached`, either extend Phlox's `spc` PHP CI build workflow to provide PHP builds including `memcached` (plus `igbinary`/`msgpack`) or surface clear extension detection in `doctor.rs` and the Services UI indicating which installed PHP runtimes have `ext-memcached` loaded (with guidance for using a custom PHP build).
- **UI, Diagnostics & Uninstall:**
  - Add Memcached controls to the Services UI (start/stop toggle, live status, configurable port and memory limit, and quick copy of `127.0.0.1:<port>`).
  - Integrate Memcached into `total_stack_memory_bytes`, `logs.rs`, `doctor.rs`, and `uninstall.rs`.

## Verification

- `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- CI workflow produces verified relocatable `memcached` tarballs with zero external Homebrew/system `libevent` dependency across all 4 targets.
- Install Memcached in Phlox, toggle it on from the Services UI, and verify TCP connectivity (e.g. `stats` command on `127.0.0.1:11211`).
- Verify a PHP runtime with `ext-memcached` can set and retrieve keys via `new Memcached()`, and verify `doctor` / Services UI accurately reports when the active PHP runtime lacks `ext-memcached`.
- Change the port and memory limit in Settings, restart Memcached, and confirm the updated settings persist across a Phlox restart.
