# PHX-008 - Embedded Wildcard DNS (`*.test`) & One-Time Privileged Setup

- **Status:** `Todo`
- **Milestone:** Milestone 2 - Domains, Wildcard DNS & HTTPS

## Summary

Implement the embedded lightweight local DNS responder for `*.test` in `phloxd` and the one-time privileged setup helper (`/etc/resolver/test` on macOS, `systemd-resolved` or NetworkManager config on Linux, plus port `80`/`443` binding capability).

## Verification

Run one-time setup, start a project at `<slug>.test`, confirm `http://<slug>.test` resolves to `127.0.0.1` and loads on port `80` without additional sudo prompts when adding new `.test` projects.
