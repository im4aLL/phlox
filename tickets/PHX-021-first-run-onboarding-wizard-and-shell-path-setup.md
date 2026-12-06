# PHX-021 - First-Run Onboarding Wizard & Shell `PATH` Setup

- **Status:** `Done`
- **Milestone:** Milestone 6 - Onboarding, Uninstall, Tests & Packaging

## Summary

Build a first-run onboarding flow guiding the user through one-time privileged setup (DNS, ports, local CA) and 1-click or guided `~/.phlox/bin` `PATH` setup for `zsh`, `bash`, and `fish`.

## Verification

Launch Phlox with a fresh `~/.phlox` directory, complete the onboarding wizard, open a new shell, and confirm `which php` resolves to `~/.phlox/bin/php`.
