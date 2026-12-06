# PHX-023 - Automated Test Suite

- **Status:** `Todo`
- **Milestone:** Milestone 6 - Onboarding, Uninstall, Tests & Packaging

## Summary

Add unit tests for `phlox-core` (SQLite registry, port allocation, config generation, shim path resolution) and integration tests covering `phloxd` IPC, process lifecycle, and database initialization.

## Verification

`cargo test --workspace` passes cleanly on both Linux and macOS CI targets.
