# PHX-012 - PostgreSQL Runtime Manager & `postgres` Supervision

- **Status:** `Todo`
- **Milestone:** Milestone 3 - Managed Databases & Web UIs

## Summary

Download and supervise one shared `postgres` instance per PostgreSQL version with `initdb`, isolated `PGDATA`, isolated Unix socket (`~/.phlox/run/postgres-<ver>`), persistent auto-allocated port stored in SQLite, `postgres` local trust auth, and auto-created project database on first start.

## Verification

Start a PHP project configured with PostgreSQL, verify `pdo_pgsql` connects via `127.0.0.1:<port>` and Unix socket, restart Phlox, and confirm port persistence.
