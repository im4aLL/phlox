<p align="center">
  <img src="packaging/icons/phlox.png" alt="Phlox" width="84" height="84" />
</p>

<h1 align="center">Phlox</h1>

<p align="center">
  Fast, native local PHP development environment for macOS and Linux - no Docker or containers required.
</p>

<p align="center">
  <a href="https://phlox.habibhadi.com">Website</a> -
  <a href="https://github.com/im4aLL/phlox/releases">Releases</a> -
  <a href="docs/packaging-and-release.md">Packaging &amp; Release Guide</a>
</p>

## Overview

Phlox is a pure-Rust desktop application and CLI shim suite that runs PHP projects locally using native OS processes. Point Phlox at any project directory, pick a PHP version and optional database engine, and serve sites over local `*.test` domains with automatic HTTPS.

## Key Features

- **Native runtime isolation**: Manages isolated PHP-FPM, Apache httpd, and Caddy processes without Docker or virtual machines.
- **Local `*.test` domains & HTTPS**: Built-in DNS responder and local CA trust for clean `https://<project>.test` URLs.
- **Database engines**: Optional SQLite, MySQL, MariaDB, and PostgreSQL per project, plus quick web UI access.
- **Project-aware CLI shims**: Run `php` and `composer` in any project directory and automatically resolve that project's configured runtime.
- **Logs & Diagnostics**: Inspect per-project PHP/service logs and run built-in Doctor health checks from the desktop UI.

## Download

Prebuilt packages for macOS (`.dmg`) and Linux (`.AppImage`, `.deb`, `.rpm`) are available on the [GitHub Releases](https://github.com/im4aLL/phlox/releases) page or at [phlox.habibhadi.com](https://phlox.habibhadi.com).

> **macOS note:** Prebuilt macOS releases are currently ad-hoc signed and not notarized by Apple. If macOS says *"Phlox.app is damaged and can't be opened"* after moving it to `/Applications`, clear the download quarantine flag once:
>
> ```bash
> xattr -cr /Applications/Phlox.app
> ```

## Building from Source

Requires the Rust toolchain (`cargo`).

```bash
cargo build --release --workspace
cargo run -p phlox
```

See [docs/packaging-and-release.md](docs/packaging-and-release.md) for macOS and Linux packaging instructions.

## License

MIT
