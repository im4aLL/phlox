# PHX-018 - System Tray (`tray-icon`) & Clean Quit Confirmation

- **Status:** `Done`
- **Milestone:** Milestone 5 - Logs, System Tray, Hardening & Diagnostics

## Summary

Add system tray / menu bar integration so closing or minimizing the main window keeps running sites alive in the background, and show a quit confirmation dialog when services are active before cleanly stopping `phloxd` and all child processes.

## Verification

Minimize to tray while a site is running, confirm the site remains reachable, then quit from the tray/app menu, confirm the dialog appears, and verify all child processes terminate cleanly.
