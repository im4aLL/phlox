# PHX-010 - Per-Project HTTP/HTTPS Toggle & Local CA Trust

- **Status:** `Done`
- **Milestone:** Milestone 2 - Domains, Wildcard DNS & HTTPS

## Summary

Add per-project `HTTP` / `HTTPS` toggle using Caddy's local internal CA, and install/trust the local CA certificate in both OS trust stores (macOS Keychain, Linux system CA store) and Firefox's NSS trust store during one-time setup.

## Verification

Toggle a project to HTTPS and load `https://<slug>.test` in Chrome/Safari and Firefox with zero certificate warnings.
