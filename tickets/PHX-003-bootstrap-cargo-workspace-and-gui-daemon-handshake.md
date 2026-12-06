# PHX-003 - Bootstrap Cargo Workspace & GUI-Daemon Handshake

- **Status:** `Todo`
- **Milestone:** Milestone 0 - Product & Technical Foundation

## Summary

Initialize Rust workspace (`phlox`, `phloxd`, `phlox-core`, `phlox-shim`). Launch an `egui` desktop window that spawns `phloxd` as a sidecar, connects over a local Unix domain socket (`~/.phlox/run/phloxd.sock`), displays daemon status, and cleanly shuts down `phloxd` on exit.

## Verification

Run `cargo run -p phlox`, confirm the window renders daemon status as connected, quit the app, and confirm no `phloxd` process or stale socket remains.
