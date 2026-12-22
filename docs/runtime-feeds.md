# Phlox - Verified Upstream Runtime Binary Feeds

This document records the verified upstream download feeds, archive layouts, checksum strategies, OS/architecture support matrices, and operational caveats for every runtime managed by Phlox. The machine-readable catalog consumed by `phlox-core` (PHX-005) lives in [feeds/catalog.json](../feeds/catalog.json).

All URLs, checksums, archive layouts, and execution checks were verified live on `2026-12-05` on `macos-aarch64` (Apple Silicon).

## OS / Architecture Support Matrix

| Runtime | Upstream Feed | `linux-x86_64` | `linux-aarch64` | `macos-x86_64` | `macos-aarch64` | Upstream Checksum |
| --- | --- | --- | --- | --- | --- | --- |
| PHP (CLI + FPM) | `dl.static-php.dev/static-php-cli/bulk/` | Yes (`8.0`-`8.5`) | Yes (`8.0`-`8.5`) | Yes (`8.0`-`8.5`) | Yes (`8.0`-`8.5`) | None upstream (pin SHA-256) |
| Caddy | `caddyserver/caddy` GitHub Releases | Yes (`2.11.9`) | Yes (`2.11.9`) | Yes (`2.11.9`) | Yes (`2.11.9`) | SHA-512 file + GitHub SHA-256 |
| Apache `httpd` | LocalWP Lightning Services (`cdn.localwp.com`) | Yes (`2.4.43`) | No (see caveats) | Yes (`2.4.43`) | Yes (`2.4.43`) | None upstream (pin SHA-256) |
| Nginx | `im4aLL/phlox` GitHub Releases (from `nginx.org`) | Yes (`1.28.0`, CI build) | Yes (`1.28.0`, CI build) | Yes (`1.28.0`, CI build) | Yes (`1.28.0`, CI build) | `.sha256` sidecar (pin SHA-256 after release) |
| MySQL 8.4 LTS | `cdn.mysql.com/Downloads/MySQL-8.4/` | Yes (`8.4.13.1`) | Yes (`8.4.13.1`) | No (see caveats) | Yes (`8.4.13.1`) | `.md5` + `.asc` (pin SHA-256) |
| MySQL 8.0 LTS | `cdn.mysql.com/Downloads/MySQL-8.0/` | Yes (`8.0.46`) | Yes (`8.0.46`) | Yes (`8.0.46`) | Yes (`8.0.46`) | `.md5` + `.asc` (pin SHA-256) |
| MariaDB | `downloads.mariadb.org/rest-api/mariadb/` | Yes (`11.8.10`, `11.4.14`) | No (see caveats) | No (see caveats) | No (see caveats) | Upstream SHA-256 (REST API) |
| PostgreSQL | `theseus-rs/postgresql-binaries` GitHub Releases | Yes (`17.12.0`, `18.7.0`, `19.0.0`) | Yes (`17.12.0`, `18.7.0`, `19.0.0`) | Yes (`17.12.0`, `18.7.0`, `19.0.0`) | Yes (`17.12.0`, `18.7.0`, `19.0.0`) | `.sha256` sidecar + GitHub SHA-256 |
| Composer | `getcomposer.org` | Platform-independent (`2.11.3`, `2.2.34`, `1.10.28`) | Platform-independent (`2.11.3`, `2.2.34`, `1.10.28`) | Platform-independent (`2.11.3`, `2.2.34`, `1.10.28`) | Platform-independent (`2.11.3`, `2.2.34`, `1.10.28`) | `.sha256sum` sidecar |
| phpMyAdmin | `files.phpmyadmin.net` | Platform-independent (`5.2.3`) | Platform-independent (`5.2.3`) | Platform-independent (`5.2.3`) | Platform-independent (`5.2.3`) | `.sha256` sidecar |
| Adminer | `vrana/adminer` GitHub Releases | Platform-independent (`6.3.2`) | Platform-independent (`6.3.2`) | Platform-independent (`6.3.2`) | Platform-independent (`6.3.2`) | GitHub SHA-256 |
| Mailpit | `axllent/mailpit` GitHub Releases | Yes (`1.35.1`) | Yes (`1.35.1`) | Yes (`1.35.1`) | Yes (`1.35.1`) | GitHub SHA-256 |
| Valkey | `im4aLL/phlox` GitHub Releases (from `valkey-io/valkey`) | Yes (`8.1.1`, CI build) | Yes (`8.1.1`, CI build) | Yes (`8.1.1`, CI build) | Yes (`8.1.1`, CI build) | `.sha256` sidecar (pin SHA-256 after release) |
| Memcached | `im4aLL/phlox` GitHub Releases (from `memcached.org`) | Yes (`1.6.38`, CI build) | Yes (`1.6.38`, CI build) | Yes (`1.6.38`, CI build) | Yes (`1.6.38`, CI build) | `.sha256` sidecar (pin SHA-256 after release) |

---

## 1. PHP (`static-php-cli` Bulk Builds)

- **Discovery Index:** `https://dl.static-php.dev/static-php-cli/bulk/?format=json`
- **Extensions Manifest:** `https://dl.static-php.dev/static-php-cli/bulk/build-extensions.json`
- **Available Minor Versions:** `8.0.30`, `8.1.34`, `8.2.32`, `8.3.32`, `8.4.23`, `8.5.8` (no PHP 7.4 builds exist in `bulk/` or `common/`).
- **URL Pattern (CLI and FPM are separate tarballs):**
  - CLI: `https://dl.static-php.dev/static-php-cli/bulk/php-<version>-cli-<os>-<arch>.tar.gz`
  - FPM: `https://dl.static-php.dev/static-php-cli/bulk/php-<version>-fpm-<os>-<arch>.tar.gz`
  - `<os>-<arch>` matches Phlox target names verbatim: `linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`.
- **Archive Layout:** Flat `.tar.gz` (`strip_components: 0`). The CLI archive contains a single `./php` executable; the FPM archive contains a single `./php-fpm` executable. Note that requests to `/static-php-cli/bulk/...` return an HTTP `302` redirect to `/down?path=...`, so the downloader must follow redirects.
- **Checksum Strategy:** Upstream `dl.static-php.dev` does not publish `.sha256` sidecar files. Phlox pins verified SHA-256 hashes in `feeds/catalog.json` when updating the catalog.
- **Important Extension Finding (`bulk` vs `common`):** Live `php -m` inspection on `php-8.4.23-cli-macos-aarch64` confirmed that `static-php-cli/bulk` includes `apcu`, `bcmath`, `bz2`, `curl`, `exif`, `fileinfo`, `gd`, `gmp`, `imagick`, `imap`, `intl`, `mbstring`, `mysqli`, `opcache`, `openssl`, `pcntl`, `PDO`, `pdo_mysql`, `pgsql`, `redis`, `soap`, `sodium`, `sqlite3`, `swoole`, `xml`, `xsl`, and `zip`, **but omits `pdo_sqlite` and `pdo_pgsql`**. Conversely, `static-php-cli/common` includes `pdo_sqlite` and `pdo_pgsql`, but omits `mysqli`, `intl`, `opcache`, and `imagick`. For v1, `bulk` remains the primary feed for broad PHP stack compatibility, and PHX-005/PHX-013 should track whether to also offer `common` or publish custom `spc` builds in CI that include `pdo_sqlite` and `pdo_pgsql` alongside `bulk`.
- **Legacy PHP (`5.x` / `7.x`) Support:**
  - **CI Build Workflow:** `.github/workflows/build-legacy-php.yml` provides a manual `workflow_dispatch` pipeline using `static-php-cli` (`spc`) to compile relocatable PHP `7.4.33` CLI + PHP-FPM `.tar.gz` archives and SHA-256 checksums across all four targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`) and optionally publish them to a GitHub Release (`legacy-php-<version>`).
  - **Local Import in Runtime Manager:** Users can also add any PHP `5.x` or `7.x` build from the **Runtimes** screen (**Add Custom PHP**) using HTTP(S) archive URLs, local `.tar.gz`/`.tar.xz`/`.zip` archive paths (`file://` or `/path/to/archive`), or existing local `php` and `php-fpm` binaries (such as Homebrew `shivammathur/php` or system packages, which are symlinked into the Phlox runtime directory).

## 2. Caddy

- **Discovery API:** `https://api.github.com/repos/caddyserver/caddy/releases/latest`
- **Verified Version:** `v2.11.9`
- **URL Pattern:**
  - `linux-x86_64`: `https://github.com/caddyserver/caddy/releases/download/v<version>/caddy_<version>_linux_amd64.tar.gz`
  - `linux-aarch64`: `https://github.com/caddyserver/caddy/releases/download/v<version>/caddy_<version>_linux_arm64.tar.gz`
  - `macos-x86_64`: `https://github.com/caddyserver/caddy/releases/download/v<version>/caddy_<version>_mac_amd64.tar.gz`
  - `macos-aarch64`: `https://github.com/caddyserver/caddy/releases/download/v<version>/caddy_<version>_mac_arm64.tar.gz`
- **Archive Layout:** Flat `.tar.gz` (`strip_components: 0`) containing `caddy`, `LICENSE`, and `README.md`.
- **Checksum Strategy:** Official `caddy_<version>_checksums.txt` provides SHA-512 hashes for all assets, and GitHub Releases API provides `digest` (SHA-256) for every asset. Both were verified against the downloaded `macos-aarch64` tarball.

## 3. Relocatable Apache `httpd`

- **Verified Upstream Source:** LocalWP Lightning Services (`https://getflywheel.github.io/local-lightning-services/site-services-v2.json`), hosting relocatable Apache `httpd` tarballs on `https://cdn.localwp.com/site-services-lightning/apache/2.4.43+11/`.
- **Verified URLs (`2.4.43+11`):**
  - `linux-x86_64`: `https://cdn.localwp.com/site-services-lightning/apache/2.4.43+11/bin-linux-2.4.43.tar.gz`
  - `macos-x86_64`: `https://cdn.localwp.com/site-services-lightning/apache/2.4.43+11/bin-darwin-2.4.43.tar.gz`
  - `macos-aarch64`: `https://cdn.localwp.com/site-services-lightning/apache/2.4.43+11/bin-darwin-arm64-2.4.43.tar.gz`
  - `linux-aarch64`: Not available in LocalWP Lightning Services.
- **Archive Layout:** Flat `.tar.gz` (`strip_components: 0`) containing `bin/httpd`, `modules/` (including `mod_proxy.so`, `mod_proxy_fcgi.so`, `mod_rewrite.so`, `mod_headers.so`, `mod_env.so`, `mod_dir.so`, `mod_mime.so`, `mod_authz_core.so`, `mod_unixd.so`), `dylibs/` (macOS), `conf/`, `htdocs/`, `error/`, and `icons/`.
- **Relocatability Verification:** `otool -L bin/httpd` on `macos-aarch64` confirmed all bundled libraries use `@loader_path/../dylibs/...` (`libpcre.1.dylib`, `libaprutil-1.0.dylib`, `libapr-1.0.dylib`) with only standard Apple system libraries (`/usr/lib/libSystem.B.dylib`, `/usr/lib/libexpat.1.dylib`, `/usr/lib/libiconv.2.dylib`), allowing `bin/httpd` to execute from any directory with zero Homebrew or system package dependencies.
- **Caveats & Alternatives Evaluated:**
  - The Apache Software Foundation (`downloads.apache.org/httpd/`) only distributes source tarballs for Linux and macOS; no official precompiled Unix binaries exist.
  - Conda-forge does not publish an `httpd` package (only third-party channels like `phenix-dev` with heavy Python/Django dependencies on `linux-64` only).
  - Homebrew bottles (`ghcr.io/v2/homebrew/core/httpd`, version `2.4.71`) exist for `macos-aarch64`, `linux-x86_64`, and `linux-aarch64` (no `macos-x86_64`), but depend on 6 separate formula bottles (`apr`, `apr-util`, `brotli`, `libnghttp2`, `openssl@4`, `pcre2`) and require `@@HOMEBREW_PREFIX@@` binary patching.
  - Because LocalWP's feed is `2.4.43` (rebuilt Dec 2024), lacks `linux-aarch64`, and publishes no upstream checksum file, Phlox pins SHA-256 hashes in `feeds/catalog.json` for v1 development and should plan a dedicated GitHub Actions workflow (in PHX-006 or PHX-024) to compile relocatable Apache `httpd 2.4.x` tarballs from official ASF source for all four targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`).

## 4. MySQL & MariaDB

### MySQL (Official CDN)

- **Base URLs:**
  - MySQL 8.4 LTS: `https://cdn.mysql.com/Downloads/MySQL-8.4/`
  - MySQL 8.0 LTS: `https://cdn.mysql.com/Downloads/MySQL-8.0/`
- **Verified Versions & URLs:**
  - `8.4.13.1` LTS:
    - `linux-x86_64`: `mysql-8.4.13.1-linux-glibc2.28-x86_64.tar.xz`
    - `linux-aarch64`: `mysql-8.4.13.1-linux-glibc2.28-aarch64.tar.xz`
    - `macos-aarch64`: `mysql-8.4.13.1-macos15-arm64.tar.gz`
    - `macos-x86_64`: Not published for 8.4.13.1 (`404`).
  - `8.0.46` LTS (all 4 targets):
    - `linux-x86_64`: `mysql-8.0.46-linux-glibc2.28-x86_64.tar.xz`
    - `linux-aarch64`: `mysql-8.0.46-linux-glibc2.28-aarch64.tar.xz`
    - `macos-x86_64`: `mysql-8.0.46-macos15-x86_64.tar.gz`
    - `macos-aarch64`: `mysql-8.0.46-macos15-arm64.tar.gz`
- **Archive Layout:** Single top-level versioned folder (`strip_components: 1`), e.g. `mysql-8.4.13.1-macos15-arm64/bin/mysqld` and `bin/mysql`. Note Linux archives are `.tar.xz` while macOS archives are `.tar.gz`.
- **Checksum Strategy:** Official `cdn.mysql.com` publishes `.md5` and `.asc` (GPG signature) sidecars, not `.sha256`. Phlox verifies `.md5`/`.asc` when updating the catalog and pins SHA-256 hashes in `feeds/catalog.json`.

### MariaDB (Official REST API)

- **Discovery API:** `https://downloads.mariadb.org/rest-api/mariadb/` (per-series endpoints such as `/11.8/` and `/11.4/` return JSON metadata including exact `sha256sum` and `file_download_url`).
- **Verified Versions & URLs:**
  - `11.8.10` LTS (`linux-x86_64`): `https://downloads.mariadb.org/rest-api/mariadb/11.8.10/mariadb-11.8.10-linux-systemd-x86_64.tar.gz`
  - `11.4.14` LTS (`linux-x86_64`): `https://downloads.mariadb.org/rest-api/mariadb/11.4.14/mariadb-11.4.14-linux-systemd-x86_64.tar.gz`
- **Archive Layout:** Single top-level folder (`strip_components: 1`), e.g. `mariadb-11.8.10-linux-systemd-x86_64/` containing `bin/mariadbd` (with `bin/mysqld` symlink/compat), `bin/mariadb` (with `bin/mysql`), `lib/`, `scripts/`, and `share/`.
- **Checksum Strategy:** Official REST API includes `checksum.sha256sum` directly.
- **Caveats:** Official MariaDB Foundation generic binary tarballs are published for **`linux-x86_64` only**. No official relocatable tarballs exist for `linux-aarch64`, `macos-x86_64`, or `macos-aarch64` (LocalWP Lightning Services also only ships MariaDB for Windows). Per `product.md` ("version choices bounded by available upstream archives per OS/arch"), MariaDB is offered on `linux-x86_64` out of the box, while macOS and `linux-aarch64` users use MySQL unless a future Phlox CI build supplies relocatable MariaDB tarballs.

## 5. PostgreSQL (`theseus-rs/postgresql-binaries`)

- **Discovery API:** `https://api.github.com/repos/theseus-rs/postgresql-binaries/releases`
- **Verified Versions:** `18.7.0`, `17.12.0` (also `19.0.0`, `16.16.0`, `15.20.0` available).
- **URL Pattern:**
  - `linux-x86_64`: `https://github.com/theseus-rs/postgresql-binaries/releases/download/<version>/postgresql-<version>-x86_64-unknown-linux-gnu.tar.gz`
  - `linux-aarch64`: `https://github.com/theseus-rs/postgresql-binaries/releases/download/<version>/postgresql-<version>-aarch64-unknown-linux-gnu.tar.gz`
  - `macos-x86_64`: `https://github.com/theseus-rs/postgresql-binaries/releases/download/<version>/postgresql-<version>-x86_64-apple-darwin.tar.gz`
  - `macos-aarch64`: `https://github.com/theseus-rs/postgresql-binaries/releases/download/<version>/postgresql-<version>-aarch64-apple-darwin.tar.gz`
- **Archive Layout:** Single top-level folder (`strip_components: 1`), e.g. `postgresql-18.7.0-aarch64-apple-darwin/` containing `bin/postgres`, `bin/psql`, `bin/initdb`, `bin/pg_ctl`, `lib/`, `share/`, and `include/`.
- **Checksum Strategy:** Every archive has a matching `.tar.gz.sha256` sidecar file and GitHub API `digest` (SHA-256), plus SBOM and provenance attestations.

## 6. Composer PHAR

- **Discovery API:** `https://getcomposer.org/versions`
- **Verified Versions:**
  - `2.11.3` (`min-php: 7.2.5`, Composer 2 stable for PHP 7.2.5+ and 8.x)
  - `2.2.34` (`min-php: 5.3.0`, Composer 2.2 LTS for PHP 5.x, 7.x, and 8.x)
  - `1.10.28` (`min-php: 5.3.0`, Composer 1.x final release for legacy PHP 5.x and 7.x projects)
- **URL Pattern:** `https://getcomposer.org/download/<version>/composer.phar`
- **Checksum URL Pattern:** `https://getcomposer.org/download/<version>/composer.phar.sha256sum`
- **Layout:** Single standalone `.phar` file executed via the project's managed `php` CLI binary.

## 7. phpMyAdmin

- **Discovery API:** `https://www.phpmyadmin.net/home_page/version.json`
- **Verified Version:** `5.2.3`
- **URL:** `https://files.phpmyadmin.net/phpMyAdmin/5.2.3/phpMyAdmin-5.2.3-all-languages.tar.gz`
- **Checksum URL:** `https://files.phpmyadmin.net/phpMyAdmin/5.2.3/phpMyAdmin-5.2.3-all-languages.tar.gz.sha256`
- **Archive Layout:** Single top-level folder (`strip_components: 1`), `phpMyAdmin-5.2.3-all-languages/`, with `index.php` and `config.sample.inc.php`.
- **PHP Compatibility Note:** Upstream `version.json` declares `php_versions: ">=7.2,<8.4"` for `5.2.3`. When PHX-014 selects a PHP runtime for `pma.test`, it should prefer PHP `8.3.x` (highest PHP `<8.4`) rather than `8.4`/`8.5` to avoid deprecation notices or compatibility issues.

## 8. Adminer

- **Discovery API:** `https://api.github.com/repos/vrana/adminer/releases/latest`
- **Verified Version:** `6.3.2`
- **URL:** `https://github.com/vrana/adminer/releases/download/v6.3.2/adminer-6.3.2.php`
- **Checksum Strategy:** GitHub Releases API `digest` (SHA-256) pinned in `feeds/catalog.json`.
- **Layout:** Single standalone PHP file (`adminer-6.3.2.php`, installed as `index.php` in the `adminer.test` document root). Supports MySQL, MariaDB, PostgreSQL, and SQLite out of the box.

## 9. Mailpit

- **Discovery API:** `https://api.github.com/repos/axllent/mailpit/releases/latest`
- **Verified Version:** `1.35.1`
- **URL Pattern:**
  - `linux-x86_64`: `https://github.com/axllent/mailpit/releases/download/v<version>/mailpit-linux-amd64.tar.gz`
  - `linux-aarch64`: `https://github.com/axllent/mailpit/releases/download/v<version>/mailpit-linux-arm64.tar.gz`
  - `macos-x86_64`: `https://github.com/axllent/mailpit/releases/download/v<version>/mailpit-darwin-amd64.tar.gz`
  - `macos-aarch64`: `https://github.com/axllent/mailpit/releases/download/v<version>/mailpit-darwin-arm64.tar.gz`
- **Archive Layout:** Flat `.tar.gz` (`strip_components: 0`) containing the static `mailpit` executable binary.
- **Checksum Strategy:** GitHub Releases API `digest` (SHA-256) pinned in `feeds/catalog.json`.

## 10. Valkey

- **Upstream Source:** `https://github.com/valkey-io/valkey` (BSD-3-Clause fork of Redis)
- **CI Build Workflow:** `.github/workflows/build-valkey.yml` (`workflow_dispatch`) compiles relocatable `valkey-server` and `valkey-cli` binaries with `USE_TLS=no MALLOC=libc`, includes the upstream `COPYING` BSD-3-Clause license notice, generates `.sha256` sidecars, and optionally publishes them to a GitHub Release (`valkey-<version>`).
- **URL Pattern:**
  - `linux-x86_64`: `https://github.com/im4aLL/phlox/releases/download/valkey-<version>/valkey-<version>-linux-x86_64.tar.gz`
  - `linux-aarch64`: `https://github.com/im4aLL/phlox/releases/download/valkey-<version>/valkey-<version>-linux-aarch64.tar.gz`
  - `macos-x86_64`: `https://github.com/im4aLL/phlox/releases/download/valkey-<version>/valkey-<version>-macos-x86_64.tar.gz`
  - `macos-aarch64`: `https://github.com/im4aLL/phlox/releases/download/valkey-<version>/valkey-<version>-macos-aarch64.tar.gz`
- **Archive Layout:** Flat `.tar.gz` (`strip_components: 0`) containing `bin/valkey-server`, `bin/valkey-cli`, and `COPYING`.
- **Checksum Strategy:** Each release artifact ships with a matching `.tar.gz.sha256` sidecar file. Pinned `sha256` entries in `feeds/catalog.json` are pending the first `valkey-8.1.1` CI release publication.

## 11. Memcached

- **Upstream Source:** `https://memcached.org/` (BSD-3-Clause in-memory object caching daemon)
- **CI Build Workflow:** `.github/workflows/build-memcached.yml` (`workflow_dispatch`) compiles `libevent` statically, builds relocatable `memcached` binaries with zero external Homebrew/system `libevent` dependency, includes the upstream `COPYING` BSD-3-Clause license notice, generates `.sha256` sidecars, and optionally publishes them to a GitHub Release (`memcached-<version>`).
- **URL Pattern:**
  - `linux-x86_64`: `https://github.com/im4aLL/phlox/releases/download/memcached-<version>/memcached-<version>-linux-x86_64.tar.gz`
  - `linux-aarch64`: `https://github.com/im4aLL/phlox/releases/download/memcached-<version>/memcached-<version>-linux-aarch64.tar.gz`
  - `macos-x86_64`: `https://github.com/im4aLL/phlox/releases/download/memcached-<version>/memcached-<version>-macos-x86_64.tar.gz`
  - `macos-aarch64`: `https://github.com/im4aLL/phlox/releases/download/memcached-<version>/memcached-<version>-macos-aarch64.tar.gz`
- **Archive Layout:** Flat `.tar.gz` (`strip_components: 0`) containing `bin/memcached` and `COPYING`.
- **Checksum Strategy:** Each release artifact ships with a matching `.tar.gz.sha256` sidecar file. Pinned `sha256` entries in `feeds/catalog.json` are pending the first `memcached-1.6.38` CI release publication.
- **PHP Extension Note:** Upstream `static-php-cli/bulk` omits `ext-memcached`. Phlox Doctor and the Services panel detect installed PHP runtimes with `ext-memcached` loaded via `php -m` and guide users to install a Phlox `+memcached` PHP variant (once published) or configure a custom PHP build.

### Phlox-Built `+memcached` PHP Variant

- **CI Build Workflow:** `.github/workflows/build-php-memcached.yml` (`workflow_dispatch`) compiles static PHP CLI and PHP-FPM binaries with `static-php-cli` (`spc`, default `2.8.6`) including `memcached`, `igbinary`, `msgpack`, and the standard extension set across all 4 targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`).
- **Why Static Builds:** Both Linux and macOS receive identical self-contained static binaries with `ext-memcached` compiled in, requiring zero `pecl` compilation or manual `php.ini` extension loading.
- **Tag & Archive Naming:** Uses `-memcached` in release tags and filenames (`php-<version>-memcached`, `php-<version>-memcached-cli-<target>.tar.gz`, `php-<version>-memcached-fpm-<target>.tar.gz`) to avoid `+` URL encoding issues; the workflow summary outputs a ready-to-paste `feeds/catalog.json` snippet keyed as `<version>+memcached`.
- **How to Trigger:** Run **Actions -> Build PHP Runtimes with Memcached** with the desired `php_version`, `spc_version`, and `extensions` (set `publish_release: true` to publish the GitHub Release and `.sha256` sidecars).
- **Catalog Pinning Policy:** Only add `<version>+memcached` entries to `feeds/catalog.json` after the GitHub Release is published and all four targets have verified pinned SHA-256 digests.

## 8. Nginx (Per-Project Web Server Behind Caddy)

- **CI Build Workflow:** `.github/workflows/build-nginx.yml` (`workflow_dispatch`) compiles relocatable Nginx (`1.28.0`) from official `nginx.org` source tarballs with statically linked PCRE2 (`10.45`) and zlib (`1.3.1`), HTTP, FastCGI, gzip, and rewrite modules across all 4 targets (`linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64`).
- **Release Tag & Archive Naming:** `nginx-<version>` with assets `nginx-<version>-<target>.tar.gz` and matching `.tar.gz.sha256` sidecars containing `bin/nginx` and BSD-2-Clause `LICENSE`.
- **Checksum Strategy:** Pinned `sha256` digests in `feeds/catalog.json` are pending the first `nginx-1.28.0` CI release publication.
- **Runtime Isolation:** Phlox runs Nginx with `-p ~/.phlox/run/nginx -c ~/.phlox/config/nginx.conf -g "daemon off;"` on internal loopback port `18081` behind Caddy, keeping all PID, lock, temp, and log files isolated under `~/.phlox/` so it coexists cleanly with any system-installed Nginx.

---

## Local Verification Log (`macos-aarch64`, 2026-12-05)

All 8 runtime types were downloaded to `/tmp/phlox-feed-verify`, checksum-verified, extracted, tested, and cleaned up afterward:

1. **PHP (`static-php-cli` bulk `8.4.23` CLI + FPM):** Downloaded both tarballs, computed SHA-256, extracted `php` and `php-fpm`, verified `PHP 8.4.23 (cli)`, `PHP 8.4.23 (fpm-fcgi)`, and inspected full extension list via `php -m`.
2. **Caddy (`2.11.9`):** Downloaded `caddy_2.11.9_mac_arm64.tar.gz`, verified SHA-512 against `caddy_2.11.9_checksums.txt` and SHA-256 against GitHub API `digest`, extracted `caddy`, verified `./caddy version` -> `v2.11.9`.
3. **Apache `httpd` (`2.4.43` LocalWP):** Downloaded `bin-darwin-arm64-2.4.43.tar.gz`, computed SHA-256, extracted, verified `@loader_path/../dylibs` relocatability via `otool -L`, confirmed `mod_proxy_fcgi.so` and `mod_rewrite.so` present, verified `./bin/httpd -v` -> `Server version: Apache/2.4.43 (Unix)`.
4. **MySQL (`8.4.13.1`) & MariaDB (`11.8.10`):** Downloaded `mysql-8.4.13.1-macos15-arm64.tar.gz`, verified MD5 against `.md5` sidecar, computed SHA-256, extracted, verified `./bin/mysqld --version` and `./bin/mysql --version` (`Ver 8.4.13 for macos15 on arm64`). Also downloaded `mariadb-11.8.10-linux-systemd-x86_64.tar.gz`, verified SHA-256 against MariaDB REST API (`15ca4027...`), and inspected archive layout (`bin/mariadbd`, `bin/mysqld`, `bin/mariadb`, `bin/mysql`).
5. **PostgreSQL (`18.7.0` `theseus-rs/postgresql-binaries`):** Downloaded `postgresql-18.7.0-aarch64-apple-darwin.tar.gz`, verified SHA-256 against `.tar.gz.sha256` sidecar, extracted, verified `postgres (PostgreSQL) 18.7`, `psql (PostgreSQL) 18.7`, and `initdb (PostgreSQL) 18.7`.
6. **Composer (`2.11.3`):** Downloaded `composer.phar`, verified SHA-256 against `composer.phar.sha256sum`, executed with the downloaded `static-php-cli` `php` binary -> `Composer version 2.11.3`.
7. **phpMyAdmin (`5.2.3`):** Downloaded `phpMyAdmin-5.2.3-all-languages.tar.gz`, verified SHA-256 against `.tar.gz.sha256`, extracted, verified `php -l index.php` -> `No syntax errors detected`.
8. **Adminer (`6.3.2`):** Downloaded `adminer-6.3.2.php`, verified SHA-256 against GitHub API `digest`, verified `php -l adminer-6.3.2.php` -> `No syntax errors detected`.
