# PHX-019 - Crash/Orphan Process Recovery & Filesystem Resilience

- **Status:** `Todo`
- **Milestone:** Milestone 5 - Logs, System Tray, Hardening & Diagnostics

## Summary

On `phloxd` startup, detect and clean up stale PID files, stale sockets, and orphaned child processes from prior crashes. Gracefully flag moved, deleted, or unmounted project directories in the UI without crashing or deleting project settings.

## Verification

Force-kill (`SIGKILL`) `phloxd` while services are running, relaunch `phlox`, and confirm clean recovery; temporarily rename a project folder and confirm the UI shows a clear missing-path state.
