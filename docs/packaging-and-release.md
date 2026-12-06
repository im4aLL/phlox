# Packaging & Release Guide

This document describes how Phlox is packaged for macOS (`aarch64`, `x86_64`) and Linux (`x86_64`, `aarch64`), how the GitHub Actions release pipeline works, which secrets are required for macOS code signing and notarization, and how to run local dry-run builds and end-to-end release verification.

## Packaged Artifacts

Every release builds three Rust binaries from the workspace (`phlox`, `phloxd`, and `phlox-shim`) and packages them side-by-side so `phlox` can locate its `phloxd` sidecar and `phlox-shim` binary reliably:

| Platform | Architecture | Artifact(s) | Binary Layout |
| --- | --- | --- | --- |
| macOS | `aarch64`, `x86_64` | `Phlox-<ver>-macos-<arch>.dmg` containing `Phlox.app` | `Phlox.app/Contents/MacOS/{phlox,phloxd,phlox-shim}` |
| Linux | `x86_64`, `aarch64` | `Phlox-<ver>-linux-<arch>.AppImage` | `Phlox.AppDir/usr/bin/{phlox,phloxd,phlox-shim}` |
| Linux | `x86_64`, `aarch64` | `phlox_<ver>_<amd64\|arm64>.deb` | `/usr/bin/{phlox,phloxd,phlox-shim}` |
| Linux | `x86_64`, `aarch64` | `phlox-<ver>-1.<x86_64\|aarch64>.rpm` | `/usr/bin/{phlox,phloxd,phlox-shim}` |
| All | All | `SHA256SUMS.txt` | SHA-256 checksums for all release files |

## Repository Packaging Layout

- `packaging/icons/`: Brand icon assets (`phlox.svg`, `phlox.png`, `phlox.icns`).
- `packaging/macos/`: `Info.plist.template` and hardened-runtime `entitlements.plist`.
- `packaging/linux/`: FreeDesktop `phlox.desktop`, AppStream `dev.phlox.Phlox.metainfo.xml`, `AppRun`, and `phlox.spec`.
- `packaging/scripts/`: Self-contained packaging scripts (`package-macos.sh`, `package-linux-appimage.sh`, `package-linux-deb.sh`, `package-linux-rpm.sh`).
- `.github/workflows/release.yml`: Tag-triggered (`v*`) and `workflow_dispatch` CI release pipeline.

## GitHub Actions Release Pipeline

The workflow in `.github/workflows/release.yml` runs on:

- Pushing a version tag matching `v*` (for example `v0.1.0`), which builds all targets, generates `SHA256SUMS.txt`, and publishes a GitHub Release.
- Manual `workflow_dispatch` (with an optional `version` override), which runs the full matrix and uploads all packages and `SHA256SUMS.txt` as workflow artifacts without publishing a GitHub Release.

### Required Secrets for macOS Signing and Notarization

Configure the following repository secrets in GitHub (`Settings -> Secrets and variables -> Actions`) to enable signed and notarized macOS `.dmg` builds:

| Secret | Description |
| --- | --- |
| `APPLE_CERTIFICATE_P12` | Base64-encoded Developer ID Application `.p12` certificate exported from Keychain Access (`base64 -i cert.p12 \| pbcopy`). |
| `APPLE_CERTIFICATE_PASSWORD` | Password used to protect the `.p12` certificate export. |
| `APPLE_SIGNING_IDENTITY` | Exact signing identity string, e.g. `Developer ID Application: Your Name (TEAMID1234)`. |
| `APPLE_ID` | Apple ID email used with `xcrun notarytool`. |
| `APPLE_TEAM_ID` | 10-character Apple Developer Team ID. |
| `APPLE_APP_PASSWORD` | App-specific password generated at `appleid.apple.com` for `notarytool`. |

If any of these secrets are absent (such as on forks, PR builds, or local dry runs), `release.yml` and `packaging/scripts/package-macos.sh` log a clear message and gracefully skip certificate import, `codesign`, and `notarytool` to produce an unsigned `.app` and `.dmg`.

## Local Dry-Run Packaging Commands

### macOS (Unsigned `.app` and `.dmg`)

Build the release binaries and run the macOS packaging script into a temporary directory outside the repository:

```bash
cargo build --release --workspace
./packaging/scripts/package-macos.sh \
  --bin-dir target/release \
  --out-dir /tmp/phlox-pkg-verify
```

To build only `Phlox.app` without creating a `.dmg`, pass `--skip-dmg`. To test a signed build locally, export `APPLE_SIGNING_IDENTITY` (and optionally `APPLE_ID`, `APPLE_TEAM_ID`, and `APPLE_APP_PASSWORD`) before invoking the script.

### Linux (AppImage, `.deb`, and `.rpm`)

Install the Linux GUI and packaging dependencies (`libgtk-3-dev`, `libayatana-appindicator3-dev`, `libxdo-dev`, `libxcb-*-dev`, `libxkbcommon-dev`, `rpm`, `desktop-file-utils`, `appstream`), build the release binaries, and run the Linux packaging scripts:

```bash
cargo build --release --workspace

# Validate desktop entry and AppStream metadata
desktop-file-validate packaging/linux/phlox.desktop
appstreamcli validate --no-net packaging/linux/dev.phlox.Phlox.metainfo.xml

# AppDir dry run (or omit --dir-only when appimagetool is installed)
./packaging/scripts/package-linux-appimage.sh \
  --bin-dir target/release \
  --out-dir /tmp/phlox-pkg-verify \
  --dir-only

# Debian package (.deb)
./packaging/scripts/package-linux-deb.sh \
  --bin-dir target/release \
  --out-dir /tmp/phlox-pkg-verify

# RPM package (.rpm)
./packaging/scripts/package-linux-rpm.sh \
  --bin-dir target/release \
  --out-dir /tmp/phlox-pkg-verify
```

## Release Verification Checklist

Run this checklist on clean macOS and Linux environments before announcing a release.

### Clean macOS Verification

1. Download `Phlox-<ver>-macos-<arch>.dmg` and `SHA256SUMS.txt` and verify `shasum -a 256 -c SHA256SUMS.txt --ignore-missing`.
2. Mount the `.dmg`, drag `Phlox.app` to `/Applications`, and verify Gatekeeper acceptance (`spctl --assess --type execute --verbose /Applications/Phlox.app` on signed builds).
3. Launch `Phlox.app` and confirm `phloxd` starts automatically (GUI status indicator shows daemon connected).
4. Complete the First-Run Onboarding Wizard: one-time privileged setup (`*.test` DNS via `/etc/resolver/test`, port `80`/`443` binding, local CA trust) and `~/.phlox/bin` shell `PATH` configuration.
5. Add a PHP project, start it, and verify HTTP/HTTPS access on `https://<project>.test` with `.htaccess` rewriting and no browser TLS warnings.
6. Run `php -v` and `composer --version` inside the project directory to confirm `phlox-shim` resolves the project's configured runtime.
7. Run the Diagnostics / Doctor view and confirm all checks pass, then test quitting Phlox with confirmation and clean `phloxd` shutdown.

### Clean Linux Verification

1. Download the `.AppImage`, `.deb` (Debian/Ubuntu), or `.rpm` (Fedora/RHEL) alongside `SHA256SUMS.txt` and verify `sha256sum -c SHA256SUMS.txt --ignore-missing`.
2. Install the package (`chmod +x *.AppImage && ./*.AppImage`, `sudo apt install ./phlox_*.deb`, or `sudo dnf install ./phlox-*.rpm`) and verify the desktop launcher appears with the Phlox icon.
3. Launch Phlox and confirm `phloxd` connects cleanly and the system tray icon appears.
4. Complete the First-Run Onboarding Wizard (`*.test` DNS via `systemd-resolved` or NetworkManager, `CAP_NET_BIND_SERVICE` for ports `80`/`443`, OS + Firefox NSS CA trust, and `~/.phlox/bin` `PATH` setup).
5. Add and start a PHP project, verify `https://<project>.test` loads cleanly, and confirm `php -v` inside the project directory uses the Phlox runtime.
6. Run Diagnostics / Doctor and verify clean quit and Clean Uninstall flow.
