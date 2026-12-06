# PHX-020 - Built-in Diagnostics / Doctor View

- **Status:** `Todo`
- **Milestone:** Milestone 5 - Logs, System Tray, Hardening & Diagnostics

## Summary

Build a Diagnostics/Doctor view in `egui` that checks and reports status (with fix hints) for ports `80`/`443`/`2019`, wildcard `*.test` DNS resolution, local CA trust (OS + Firefox NSS), `~/.phlox/bin` `PATH` precedence, and running service health/logs.

## Verification

Open the Doctor view on a clean setup and on a deliberately broken setup (e.g., missing `PATH` entry or occupied port) and confirm accurate pass/fail diagnostics.
