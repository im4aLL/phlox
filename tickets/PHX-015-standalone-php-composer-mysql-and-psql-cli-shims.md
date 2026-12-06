# PHX-015 - Standalone `php`, `composer`, `mysql` & `psql` CLI Shims

- **Status:** `Todo`
- **Milestone:** Milestone 4 - CLI Shims & Runtime Manager UI

## Summary

Build and install lightweight `php`, `composer`, `mysql`, and `psql` shim binaries in `~/.phlox/bin` that read the SQLite project registry directly (working even when `phlox`/`phloxd` are stopped), resolve the working directory using symlink canonicalization and longest-prefix matching against registered project roots, and fall back transparently to host binaries outside registered projects.

## Verification

Run `php -v`, `composer --version`, `mysql --version`, and `psql --version` inside nested project folders and outside registered folders (with Phlox closed) and verify correct version resolution and host fallback.
