# PHX-006 - End-to-End Site Serving (`php-fpm` + Apache `httpd` + Caddy)

- **Status:** `Todo`
- **Milestone:** Milestone 1 - First End-to-End PHP Site

## Summary

Implement `phloxd` process supervision and config generation to run one shared `php-fpm` master per active PHP version, a managed Apache `httpd` backend (`mod_proxy_fcgi` -> `php-fpm` for full `.htaccess` support), and Caddy via its local Admin API (`localhost:2019`). Wire manual Start, Stop, and Restart actions per project (no auto-start on launch).

## Verification

Start a real PHP project containing an `.htaccess` rewrite rule from the UI, visit it in a browser, confirm PHP executes and `.htaccess` rewrites work, then stop the project and confirm child processes shut down cleanly.
