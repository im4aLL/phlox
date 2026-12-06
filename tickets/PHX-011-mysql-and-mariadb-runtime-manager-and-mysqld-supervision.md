# PHX-011 - MySQL & MariaDB Runtime Manager & `mysqld` Supervision

- **Status:** `Todo`
- **Milestone:** Milestone 3 - Managed Databases & Web UIs

## Summary

Download and supervise one shared `mysqld` instance per MySQL/MariaDB version with isolated `--datadir`, isolated Unix socket (`~/.phlox/run/mysql-<ver>.sock`), persistent auto-allocated port stored in SQLite, `root` empty-password init, auto-created project database on first start, and per-project FastCGI `PHP_VALUE` socket binding (`mysqli.default_socket`, `pdo_mysql.default_socket`) for `localhost`.

## Verification

Start two projects on the same PHP version using different MySQL versions, verify both connect via `localhost` and `127.0.0.1:<port>`, restart Phlox, and confirm assigned ports remain unchanged.
