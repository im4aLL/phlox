# PHX-014 - Built-in phpMyAdmin (`pma.test`) & Adminer (`adminer.test`)

- **Status:** `Todo`
- **Milestone:** Milestone 3 - Managed Databases & Web UIs

## Summary

Provision built-in phpMyAdmin (reserved `pma.test`) and Adminer (reserved `adminer.test`). Show both phpMyAdmin and Adminer buttons for MySQL/MariaDB projects and Adminer for PostgreSQL projects, pre-configured with running Phlox database instances. Automatically execute them on the highest installed compatible PHP version (7.4-8.4), prompting/auto-downloading one on first launch if none is installed.

## Verification

Open `pma.test` and `adminer.test` from the UI for a running MySQL project, and `adminer.test` for a running PostgreSQL project, confirming login and table inspection work.
