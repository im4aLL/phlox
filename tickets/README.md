# Phlox - Tickets

Tracks all v1 work derived from [product.md](../product.md), sequenced in observable-first, incremental milestones.

## Status Summary

| Status | Count |
| --- | --- |
| Done | 24 |
| In Progress | 0 |
| Todo | 1 |
| Blocked | 0 |

## Milestone 0 - Product & Technical Foundation

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-001](./PHX-001-product-definition.md) | Product Definition | `Done` |
| [PHX-002](./PHX-002-research-and-verify-upstream-binary-feeds.md) | Research & Verify Upstream Binary Feeds | `Done` |
| [PHX-003](./PHX-003-bootstrap-cargo-workspace-and-gui-daemon-handshake.md) | Bootstrap Cargo Workspace & GUI-Daemon Handshake | `Done` |

## Milestone 1 - First End-to-End PHP Site

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-004](./PHX-004-sqlite-project-registry-and-basic-project-management-ui.md) | SQLite Project Registry & Basic Project Management UI | `Done` |
| [PHX-005](./PHX-005-on-demand-runtime-downloader-and-checksum-verification.md) | On-Demand Runtime Downloader & Checksum Verification | `Done` |
| [PHX-006](./PHX-006-end-to-end-site-serving-php-fpm-apache-httpd-caddy.md) | End-to-End Site Serving (`php-fpm` + Apache `httpd` + Caddy) | `Done` |
| [PHX-007](./PHX-007-shared-phpini-access-and-php-fpm-reload.md) | Shared `php.ini` Access & PHP-FPM Reload | `Done` |

## Milestone 2 - Domains, Wildcard DNS & HTTPS

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-008](./PHX-008-embedded-wildcard-dns-test-and-one-time-privileged-setup.md) | Embedded Wildcard DNS (`*.test`) & One-Time Privileged Setup | `Done` |
| [PHX-009](./PHX-009-editable-domains-custom-tld-etchosts-fallback-and-conflict-detection.md) | Editable Domains, Custom TLD `/etc/hosts` Fallback & Conflict Detection | `Done` |
| [PHX-010](./PHX-010-per-project-httphttps-toggle-and-local-ca-trust.md) | Per-Project HTTP/HTTPS Toggle & Local CA Trust | `Done` |

## Milestone 3 - Managed Databases & Web UIs

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-011](./PHX-011-mysql-and-mariadb-runtime-manager-and-mysqld-supervision.md) | MySQL & MariaDB Runtime Manager & `mysqld` Supervision | `Done` |
| [PHX-012](./PHX-012-postgresql-runtime-manager-and-postgres-supervision.md) | PostgreSQL Runtime Manager & `postgres` Supervision | `Done` |
| [PHX-013](./PHX-013-database-selection-ui-sqlite-support-and-lifecycle-safety.md) | Database Selection UI, SQLite Support & Lifecycle Safety | `Done` |
| [PHX-014](./PHX-014-built-in-phpmyadmin-pmatest-and-adminer-adminertest.md) | Built-in phpMyAdmin (`pma.test`) & Adminer (`adminer.test`) | `Done` |

## Milestone 4 - CLI Shims & Runtime Manager UI

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-015](./PHX-015-standalone-php-composer-mysql-and-psql-cli-shims.md) | Standalone `php`, `composer`, `mysql` & `psql` CLI Shims | `Done` |
| [PHX-016](./PHX-016-managed-composer-phar-and-runtime-manager-ui.md) | Managed Composer PHAR & Runtime Manager UI | `Done` |

## Milestone 5 - Logs, System Tray, Hardening & Diagnostics

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-017](./PHX-017-per-project-php-error-logs-service-logs-and-size-capped-rotation.md) | Per-Project PHP Error Logs, Service Logs & Size-Capped Rotation | `Done` |
| [PHX-018](./PHX-018-system-tray-tray-icon-and-clean-quit-confirmation.md) | System Tray (`tray-icon`) & Clean Quit Confirmation | `Done` |
| [PHX-019](./PHX-019-crashorphan-process-recovery-and-filesystem-resilience.md) | Crash/Orphan Process Recovery & Filesystem Resilience | `Done` |
| [PHX-020](./PHX-020-built-in-diagnostics-doctor-view.md) | Built-in Diagnostics / Doctor View | `Done` |

## Milestone 6 - Onboarding, Uninstall, Tests & Packaging

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-021](./PHX-021-first-run-onboarding-wizard-and-shell-path-setup.md) | First-Run Onboarding Wizard & Shell `PATH` Setup | `Done` |
| [PHX-022](./PHX-022-clean-uninstall-action-and-guide.md) | Clean Uninstall Action & Guide | `Done` |
| [PHX-023](./PHX-023-automated-test-suite.md) | Automated Test Suite | `Done` |
| [PHX-024](./PHX-024-cross-platform-packaging-and-release-pipeline.md) | Cross-Platform Packaging & Release Pipeline | `Done` |

## Milestone 7 - Desktop UI Modernization

| Ticket | Title | Status |
| --- | --- | --- |
| [PHX-025](./PHX-025-migrate-desktop-gui-to-gpui.md) | Migrate Desktop GUI to GPUI (`gpui` / `gpui-kit`) | `Todo` |
