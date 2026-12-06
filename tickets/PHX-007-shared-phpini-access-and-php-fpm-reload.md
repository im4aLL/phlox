# PHX-007 - Shared `php.ini` Access & PHP-FPM Reload

- **Status:** `Todo`
- **Milestone:** Milestone 1 - First End-to-End PHP Site

## Summary

Provision a shared `php.ini` per installed PHP version, display its exact file path in the UI with "Reveal / Copy Path" actions, and add a "Reload PHP" action to apply `php.ini` edits to the running `php-fpm` master.

## Verification

Edit a setting in a version's `php.ini` (e.g., `memory_limit`), click "Reload PHP", and confirm `phpinfo()` reflects the updated value.
