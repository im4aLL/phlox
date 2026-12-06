# PHX-013 - Database Selection UI, SQLite Support & Lifecycle Safety

- **Status:** `Done`
- **Milestone:** Milestone 3 - Managed Databases & Web UIs

## Summary

Add database engine/version selection (`None / SQLite`, MySQL, MariaDB, PostgreSQL) to project settings, display connection details (host, port, socket, database name) in the UI, preserve databases by default when removing a project (with an optional "Also drop database" checkbox), and display a warning dialog when switching database engine or version.

## Verification

Verify a `None / SQLite` project runs SQLite queries with no DB daemon running; verify removing a project keeps its DB unless the drop checkbox is checked; verify switching engine/version triggers the warning.
