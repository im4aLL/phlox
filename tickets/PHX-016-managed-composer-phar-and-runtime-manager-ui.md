# PHX-016 - Managed Composer PHAR & Runtime Manager UI

- **Status:** `Todo`
- **Milestone:** Milestone 4 - CLI Shims & Runtime Manager UI

## Summary

Provision a managed Composer PHAR executed via each project's configured PHP runtime, and build the Runtime Manager view in `egui` to install, view disk usage of, and uninstall unused PHP, MySQL/MariaDB, and PostgreSQL versions.

## Verification

Run `composer install` in a registered project without host Composer installed; install and uninstall a runtime version in the Runtime Manager UI and confirm disk cleanup.
