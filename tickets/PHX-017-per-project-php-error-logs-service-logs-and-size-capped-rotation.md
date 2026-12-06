# PHX-017 - Per-Project PHP Error Logs, Service Logs & Size-Capped Rotation

- **Status:** `Todo`
- **Milestone:** Milestone 5 - Logs, System Tray, Hardening & Diagnostics

## Summary

Configure per-project PHP error logs (`~/.phlox/logs/projects/<project>.log` via FastCGI `PHP_VALUE` `error_log`) and service diagnostic logs (`caddy`, `httpd`, `php-fpm`, `mysqld`, `postgres`, `phloxd`), add a UI log viewer with clear action, and implement size-capped log rotation.

## Verification

Trigger a PHP error in a project, confirm it appears in the UI log viewer for that project only, clear the log, and verify rotation caps file growth.
