# PHX-004 - Nginx Per-Project Web Server Behind Caddy

- **Status:** `Todo`
- **Milestone:** Milestone 2 - Per-Project Web Servers

## Summary

Add Nginx (`https://nginx.org/`) as an optional per-project web server alongside Apache `httpd`, sitting behind Caddy (`Caddy (80/443) -> Apache or Nginx -> php-fpm`). Caddy continues to own local HTTPS/PKI, `*.test` routing, and zero-downtime route reloads, while each project can choose either Apache (default, `.htaccess` support) or Nginx (faster static/FastCGI handling and Nginx rewrite parity).

## Scope

- **CI Relocatable Binary Pipeline (`.github/workflows/`):**
  - Add a GitHub Actions workflow to compile relocatable `nginx` binaries (including standard HTTP, FastCGI, gzip, rewrite, and PCRE2/zlib support) across all 4 targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`), generate `.sha256` checksums, and publish them to a GitHub Release.
- **Runtime Catalog & Installer (`crates/phlox-core`):**
  - Add `RuntimeKind::Nginx` to `RuntimeCatalog`, `RuntimeInventory`, `feeds/catalog.json`, and `docs/runtime-feeds.md` with pinned SHA-256 verification.
  - Expose Nginx install/update/remove controls in the Runtimes panel (`crates/phlox/src/runtimes_panel.rs`).
- **Project Model & SQLite Migration (`crates/phlox-core`):**
  - Add `WebServer` enum (`Apache`, `Nginx`, default `Apache`) to `crates/phlox-core/src/project.rs`.
  - Bump SQLite `SCHEMA_VERSION` from `4` to `5` in `crates/phlox-core/src/registry.rs`, adding a `web_server` column to `projects` with safe migration defaulting existing projects to `apache`.
- **Per-Route Caddy Upstream & Nginx Config Generation (`crates/phlox-core/src/config.rs`):**
  - Refactor `CaddyConfig` and `CaddyRouteConfig` so each route specifies its own upstream (`127.0.0.1:18080` for Apache or `127.0.0.1:18081` for Nginx) instead of a single global `apache_upstream`.
  - Reserve Nginx's internal loopback port (`18081`) in `DaemonConfig`, `RESERVED_INFRA_PORTS`, and `RESERVED_DB_PORTS`.
  - Implement `render_nginx_conf` writing `~/.phlox/config/nginx.conf` (with isolated temp/pid dirs under `~/.phlox/run/nginx/`), per-project `server` blocks matching the project domain and document root, `try_files $uri $uri/ /index.php?$query_string;`, `fastcgi_pass unix:<php_fpm_sock>;`, and per-project `fastcgi_param PHP_VALUE` overrides (DB Unix socket, project PHP error log) matching Apache `httpd` behavior.
- **Nginx Supervision (`crates/phloxd/src/supervisor.rs`):**
  - Implement `sync_nginx` in `ProcessSupervisor` to start `nginx -p <prefix> -c ~/.phlox/config/nginx.conf -g "daemon off;"` lazily only when at least one active Nginx project is running (probing internal port `18081` first and keeping binaries/config/temp dirs isolated under `~/.phlox/` so it coexists cleanly with any system-installed Nginx), reload cleanly (`SIGHUP` or `nginx -s reload`) on route changes, and stop Nginx when no Nginx projects are active.
  - Ensure Apache `httpd` is likewise only started when at least one active Apache project or DB Web UI requires it.
  - Integrate Nginx with `TrackedProcessRecord` crash recovery, `total_stack_memory_bytes`, `~/.phlox/logs/services/nginx.log`, `doctor.rs`, and `uninstall.rs`.
- **Desktop UI (`crates/phlox`):**
  - Add a Web Server selector (`Apache` / `Nginx`) in the Create Project and Edit Project flows, with a brief hint that `.htaccess` files are only evaluated by Apache.
  - Show the selected web server badge on project cards/rows and prompt/auto-install Nginx if a user selects Nginx before installing the runtime.

## Verification

- `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass (including unit tests for SQLite v4 -> v5 migration, per-route Caddy JSON generation, and `render_nginx_conf`).
- CI workflow produces verified relocatable `nginx` tarballs across all 4 targets.
- Start one Apache project and one Nginx project simultaneously on different `*.test` domains over HTTPS; verify both serve PHP pages, route cleanly through Caddy, connect to their configured databases, and write PHP errors to their respective project log files.
- Switch an existing project from Apache to Nginx (and back), verify Caddy routes update without downtime and unused Apache/Nginx processes stop cleanly.
- Verify stopping all projects shuts down both Apache and Nginx and cleans up PID/temp files.
