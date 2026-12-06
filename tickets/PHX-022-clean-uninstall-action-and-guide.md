# PHX-022 - Clean Uninstall Action & Guide

- **Status:** `Done`
- **Milestone:** Milestone 6 - Onboarding, Uninstall, Tests & Packaging

## Summary

Add a Clean Uninstall action/guide that stops all services and cleanly removes `~/.phlox`, local DNS / `/etc/hosts` entries, the local CA certificate from OS/Firefox trust stores, and shell `PATH` entries.

## Verification

Run Clean Uninstall on a test setup and confirm no Phlox files, DNS rules, CA certs, or `PATH` entries remain.
