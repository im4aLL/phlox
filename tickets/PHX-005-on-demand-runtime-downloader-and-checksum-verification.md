# PHX-005 - On-Demand Runtime Downloader & Checksum Verification

- **Status:** `Todo`
- **Milestone:** Milestone 1 - First End-to-End PHP Site

## Summary

Implement on-demand tarball download, SHA-256 checksum verification, and extraction into `~/.phlox/runtimes/` for PHP (`static-php-cli` bulk), Caddy, and Apache `httpd`, with download progress feedback in the UI.

## Verification

Select an uninstalled PHP version for a project, observe download/extraction progress in the UI, and verify the extracted binaries execute from `~/.phlox/runtimes/`.
