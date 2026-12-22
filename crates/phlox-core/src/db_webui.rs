//! Built-in database web UI provisioning (phpMyAdmin `pma.test` and Adminer `adminer.test`).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{RuntimeCatalog, RuntimeKind};
use crate::config::project_url;
use crate::error::CoreError;
use crate::paths::{adminer_entrypoint_path, phpmyadmin_config_path};
use crate::project::DbEngine;

/// Reserved local domain for the built-in phpMyAdmin web UI.
pub const PMA_DOMAIN: &str = "pma.test";

/// Reserved local domain for the built-in Adminer web UI.
pub const ADMINER_DOMAIN: &str = "adminer.test";

/// Minimum compatible PHP `(major, minor)` version for built-in DB Web UIs.
pub const MIN_COMPATIBLE_PHP: (u32, u32) = (7, 4);

/// Maximum compatible PHP `(major, minor)` version for built-in DB Web UIs.
pub const MAX_COMPATIBLE_PHP: (u32, u32) = (8, 4);

/// Static 32-character local development blowfish secret for phpMyAdmin cookie encryption.
const PMA_BLOWFISH_SECRET: &str = "phlox-local-dev-pma-secret-01234";

/// Built-in database administration web UI supported by Phlox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbWebUiTool {
    /// phpMyAdmin (`pma.test`) for MySQL and MariaDB instances.
    PhpMyAdmin,
    /// Adminer (`adminer.test`) for MySQL, MariaDB, and PostgreSQL instances.
    Adminer,
}

impl DbWebUiTool {
    /// Returns the canonical lowercase identifier for this tool.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PhpMyAdmin => "phpmyadmin",
            Self::Adminer => "adminer",
        }
    }

    /// Returns the human-readable UI label for this tool.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::PhpMyAdmin => "phpMyAdmin",
            Self::Adminer => "Adminer",
        }
    }

    /// Returns the reserved local `.test` domain serving this tool.
    pub fn domain(self) -> &'static str {
        match self {
            Self::PhpMyAdmin => PMA_DOMAIN,
            Self::Adminer => ADMINER_DOMAIN,
        }
    }

    /// Returns the internal virtual host slug used for Apache log naming.
    pub fn slug(self) -> &'static str {
        match self {
            Self::PhpMyAdmin => "pma",
            Self::Adminer => "adminer",
        }
    }

    /// Maps this tool to its corresponding [`RuntimeKind`].
    pub fn runtime_kind(self) -> RuntimeKind {
        match self {
            Self::PhpMyAdmin => RuntimeKind::PhpMyAdmin,
            Self::Adminer => RuntimeKind::Adminer,
        }
    }

    /// Returns `true` if this tool supports administering `engine`.
    pub fn supports_engine(self, engine: DbEngine) -> bool {
        match self {
            Self::PhpMyAdmin => engine.is_mysql_family(),
            Self::Adminer => true,
        }
    }
}

impl std::fmt::Display for DbWebUiTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Snapshot of a currently running Phlox-managed database server instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningDbInstance {
    /// Managed database engine (`MySQL`, `MariaDB`, or `PostgreSQL`).
    pub engine: DbEngine,
    /// Database version string (e.g. `"8.4.13.1"`, `"11.8.10"`, `"18.7.0"`).
    pub version: String,
    /// Loopback host where the instance listens (typically `"127.0.0.1"`).
    pub host: String,
    /// Persisted loopback TCP port allocated to this instance.
    pub port: u16,
    /// Optional Unix domain socket file (MySQL/MariaDB) or socket directory (PostgreSQL).
    pub socket: Option<PathBuf>,
    /// Default local development username (`"root"` or `"postgres"`).
    pub username: String,
}

impl RunningDbInstance {
    /// Returns a clear human-readable server label (e.g. `"MySQL 8.4.13.1"` or `"MariaDB 11.8.10"`).
    pub fn label(&self) -> String {
        format!("{} {}", self.engine.display_name(), self.version)
    }

    /// Formats the loopback `host:port` endpoint string.
    pub fn host_port(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Optional target project database context used to build a deep-link URL into phpMyAdmin or Adminer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbWebUiTarget {
    /// Managed database engine of the target project.
    pub engine: DbEngine,
    /// Database version of the target project.
    pub version: String,
    /// Loopback TCP port of the target database instance.
    pub port: u16,
    /// Optional database name to pre-select on launch.
    pub db_name: Option<String>,
}

/// Outcome of selecting a compatible PHP version (7.4-8.4) for running `pma.test` or `adminer.test`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhpSelection {
    /// Highest installed compatible PHP version already available on disk.
    Installed(String),
    /// Recommended compatible PHP version from the catalog to auto-download.
    NeedsDownload(String),
    /// No compatible PHP version is installed or available in the catalog for this target.
    Unavailable,
}

/// Returns `true` if `version` falls within the compatible PHP range (`7.4` through `8.4.x`).
pub fn is_php_version_compatible(version: &str) -> bool {
    let Some((major, minor)) = parse_major_minor(version) else {
        return false;
    };

    (major, minor) >= MIN_COMPATIBLE_PHP && (major, minor) <= MAX_COMPATIBLE_PHP
}

/// Selects the highest installed compatible PHP version (7.4-8.4), or recommends the highest
/// compatible version from `catalog_versions` to auto-download if none is installed.
pub fn select_compatible_php_version(
    installed_versions: &[String],
    catalog_versions: &[String],
) -> PhpSelection {
    if let Some(best_installed) = highest_compatible_version(installed_versions) {
        return PhpSelection::Installed(best_installed);
    }

    if let Some(recommended) = highest_compatible_version(catalog_versions) {
        return PhpSelection::NeedsDownload(recommended);
    }

    PhpSelection::Unavailable
}

/// Resolves the `php-fpm` binary inside a PHP runtime `install_dir`, supporting both
/// relocatable `sbin/php-fpm` / `bin/php-fpm` layouts and flat `php-fpm` binaries.
pub fn find_php_fpm_binary(install_dir: &Path) -> Option<PathBuf> {
    for rel in ["sbin/php-fpm", "bin/php-fpm", "php-fpm"] {
        let candidate = install_dir.join(rel);

        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Scans `<runtimes_dir>/php/` for installed PHP versions containing a `php-fpm` binary,
/// sorted from newest to oldest.
pub fn discover_installed_php_fpm_versions(runtimes_dir: &Path) -> Vec<String> {
    let php_root = runtimes_dir.join(RuntimeKind::Php.as_str());
    let Ok(entries) = fs::read_dir(&php_root) else {
        return Vec::new();
    };

    let mut versions: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() || find_php_fpm_binary(&path).is_none() {
                return None;
            }

            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }

            Some(name)
        })
        .collect();

    sort_versions_desc(&mut versions);

    versions
}

/// Selects a compatible PHP version using on-disk `runtimes_dir` installations and `catalog` for `target`.
pub fn select_compatible_php_from_runtimes(
    runtimes_dir: &Path,
    catalog: &RuntimeCatalog,
    target: &str,
) -> PhpSelection {
    let installed = discover_installed_php_fpm_versions(runtimes_dir);
    let available = catalog.available_php_versions(target);

    select_compatible_php_version(&installed, &available)
}

/// Renders a phpMyAdmin `config.inc.php` pre-configured with all running Phlox MySQL/MariaDB instances.
///
/// Uses `auth_type = 'config'` with `root`, empty password, `AllowNoPassword = true`, host `127.0.0.1`,
/// persisted port, socket path, and clear server labels (e.g. `MySQL 8.4.13.1`, `MariaDB 11.8.10`).
pub fn render_phpmyadmin_config(instances: &[RunningDbInstance], temp_dir: &Path) -> String {
    let mut out = String::new();
    let mysql_instances: Vec<&RunningDbInstance> = instances
        .iter()
        .filter(|instance| instance.engine.is_mysql_family())
        .collect();

    let _ = writeln!(out, "<?php");
    let _ = writeln!(out, "/**");
    let _ = writeln!(
        out,
        " * Generated by Phlox for pma.test - do not edit manually."
    );
    let _ = writeln!(out, " */");
    let _ = writeln!(out, "declare(strict_types=1);");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "$cfg['blowfish_secret'] = '{}';",
        escape_php_single_quoted(PMA_BLOWFISH_SECRET)
    );
    let _ = writeln!(
        out,
        "$cfg['TempDir'] = '{}';",
        escape_php_single_quoted(&temp_dir.display().to_string())
    );
    let _ = writeln!(out, "$cfg['SendErrorReports'] = 'never';");
    let _ = writeln!(out, "$cfg['VersionCheck'] = false;");
    let _ = writeln!(out, "$cfg['Servers'] = [];");

    if mysql_instances.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "// No running Phlox MySQL/MariaDB instances detected.");
        let _ = writeln!(out, "$i = 1;");
        let _ = writeln!(out, "$cfg['Servers'][$i]['verbose'] = 'Phlox Local MySQL';");
        let _ = writeln!(out, "$cfg['Servers'][$i]['auth_type'] = 'cookie';");
        let _ = writeln!(out, "$cfg['Servers'][$i]['host'] = '127.0.0.1';");
        let _ = writeln!(out, "$cfg['Servers'][$i]['AllowNoPassword'] = true;");

        return out;
    }

    for (idx, instance) in mysql_instances.iter().enumerate() {
        let server_num = idx + 1;

        let _ = writeln!(out);
        let _ = writeln!(out, "$i = {server_num};");
        let _ = writeln!(
            out,
            "$cfg['Servers'][$i]['verbose'] = '{}';",
            escape_php_single_quoted(&instance.label())
        );
        let _ = writeln!(out, "$cfg['Servers'][$i]['auth_type'] = 'config';");
        let _ = writeln!(
            out,
            "$cfg['Servers'][$i]['host'] = '{}';",
            escape_php_single_quoted(&instance.host)
        );
        let _ = writeln!(out, "$cfg['Servers'][$i]['port'] = '{}';", instance.port);
        let _ = writeln!(out, "$cfg['Servers'][$i]['connect_type'] = 'tcp';");

        if let Some(socket) = &instance.socket {
            let _ = writeln!(
                out,
                "$cfg['Servers'][$i]['socket'] = '{}';",
                escape_php_single_quoted(&socket.display().to_string())
            );
        }

        let _ = writeln!(
            out,
            "$cfg['Servers'][$i]['user'] = '{}';",
            escape_php_single_quoted(&instance.username)
        );
        let _ = writeln!(out, "$cfg['Servers'][$i]['password'] = '';");
        let _ = writeln!(out, "$cfg['Servers'][$i]['AllowNoPassword'] = true;");
    }

    out
}

/// Writes phpMyAdmin's `config.inc.php` into `install_dir` and ensures `temp_dir` exists.
///
/// # Errors
///
/// Returns [`CoreError`] if creating `temp_dir` or writing `config.inc.php` fails.
pub fn write_phpmyadmin_config(
    install_dir: &Path,
    temp_dir: &Path,
    instances: &[RunningDbInstance],
) -> Result<PathBuf, CoreError> {
    fs::create_dir_all(temp_dir).map_err(|source| CoreError::CreateDir {
        path: temp_dir.to_path_buf(),
        source,
    })?;

    let config_path = phpmyadmin_config_path(install_dir);
    let content = render_phpmyadmin_config(instances, temp_dir);

    fs::write(&config_path, content).map_err(|source| CoreError::WriteFile {
        path: config_path.clone(),
        source,
    })?;

    Ok(config_path)
}

/// Renders a lightweight Adminer wrapper `index.php` that boots `script_filename` with passwordless
/// local Phlox login support and pre-configured running Phlox database instances.
pub fn render_adminer_wrapper(script_filename: &str, instances: &[RunningDbInstance]) -> String {
    let mut out = String::new();

    let _ = writeln!(out, "<?php");
    let _ = writeln!(out, "/**");
    let _ = writeln!(
        out,
        " * Generated by Phlox for adminer.test - do not edit manually."
    );
    let _ = writeln!(out, " */");
    let _ = writeln!(out, "declare(strict_types=1);");
    let _ = writeln!(out);
    let _ = writeln!(out, "/**");
    let _ = writeln!(
        out,
        " * Returns the currently running Phlox database instances."
    );
    let _ = writeln!(out, " *");
    let _ = writeln!(out, " * @return array<int, array<string, string>>");
    let _ = writeln!(out, " */");
    let _ = writeln!(out, "function phlox_running_db_instances(): array");
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "    return [");

    for instance in instances {
        let driver = match instance.engine {
            DbEngine::Mysql | DbEngine::Mariadb => "server",
            DbEngine::Postgresql => "pgsql",
        };

        let _ = writeln!(out, "        [");
        let _ = writeln!(
            out,
            "            'label' => '{}',",
            escape_php_single_quoted(&instance.label())
        );
        let _ = writeln!(out, "            'driver' => '{driver}',");
        let _ = writeln!(
            out,
            "            'server' => '{}',",
            escape_php_single_quoted(&instance.host_port())
        );
        let _ = writeln!(
            out,
            "            'username' => '{}',",
            escape_php_single_quoted(&instance.username)
        );
        let _ = writeln!(out, "        ],");
    }

    let _ = writeln!(out, "    ];");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "/**");
    let _ = writeln!(
        out,
        " * Customizes Adminer to allow passwordless local Phlox DB connections."
    );
    let _ = writeln!(out, " *");
    let _ = writeln!(out, " * @return object");
    let _ = writeln!(out, " */");
    let _ = writeln!(out, "function adminer_object()");
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "    if (class_exists('\\\\Adminer\\\\Adminer')) {{");
    let _ = writeln!(
        out,
        "        return new class extends \\Adminer\\Adminer {{"
    );
    let _ = writeln!(out, "            /**");
    let _ = writeln!(out, "             * Returns the application heading.");
    let _ = writeln!(out, "             *");
    let _ = writeln!(out, "             * @return string");
    let _ = writeln!(out, "             */");
    let _ = writeln!(out, "            public function name()");
    let _ = writeln!(out, "            {{");
    let _ = writeln!(out, "                return 'Phlox Adminer';");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out);
    let _ = writeln!(out, "            /**");
    let _ = writeln!(
        out,
        "             * Permits empty-password local development logins."
    );
    let _ = writeln!(out, "             *");
    let _ = writeln!(out, "             * @param string $login");
    let _ = writeln!(out, "             * @param string $password");
    let _ = writeln!(out, "             * @return bool");
    let _ = writeln!(out, "             */");
    let _ = writeln!(out, "            public function login($login, $password)");
    let _ = writeln!(out, "            {{");
    let _ = writeln!(out, "                return true;");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }};");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    let _ = writeln!(out, "    return new class extends \\Adminer {{");
    let _ = writeln!(out, "        /**");
    let _ = writeln!(out, "         * Returns the application heading.");
    let _ = writeln!(out, "         *");
    let _ = writeln!(out, "         * @return string");
    let _ = writeln!(out, "         */");
    let _ = writeln!(out, "        public function name()");
    let _ = writeln!(out, "        {{");
    let _ = writeln!(out, "            return 'Phlox Adminer';");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out);
    let _ = writeln!(out, "        /**");
    let _ = writeln!(
        out,
        "         * Permits empty-password local development logins."
    );
    let _ = writeln!(out, "         *");
    let _ = writeln!(out, "         * @param string $login");
    let _ = writeln!(out, "         * @param string $password");
    let _ = writeln!(out, "         * @return bool");
    let _ = writeln!(out, "         */");
    let _ = writeln!(out, "        public function login($login, $password)");
    let _ = writeln!(out, "        {{");
    let _ = writeln!(out, "            return true;");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }};");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "require __DIR__ . '/{}';",
        escape_php_single_quoted(script_filename)
    );

    out
}

/// Writes the Adminer wrapper `index.php` into `install_dir`.
///
/// # Errors
///
/// Returns [`CoreError::WriteFile`] if writing `index.php` fails.
pub fn write_adminer_wrapper(
    install_dir: &Path,
    script_filename: &str,
    instances: &[RunningDbInstance],
) -> Result<PathBuf, CoreError> {
    let entrypoint = adminer_entrypoint_path(install_dir);
    let content = render_adminer_wrapper(script_filename, instances);

    fs::write(&entrypoint, content).map_err(|source| CoreError::WriteFile {
        path: entrypoint.clone(),
        source,
    })?;

    Ok(entrypoint)
}

/// Builds the exact phpMyAdmin (`pma.test`) URL to open, optionally targeting a specific server
/// index and database name.
pub fn build_phpmyadmin_url(
    http_port: u16,
    target: Option<&DbWebUiTarget>,
    instances: &[RunningDbInstance],
) -> String {
    let base = project_url("http", PMA_DOMAIN, http_port, 443);

    let Some(target) = target else {
        return base;
    };

    if !target.engine.is_mysql_family() {
        return base;
    }

    let mysql_instances: Vec<&RunningDbInstance> = instances
        .iter()
        .filter(|instance| instance.engine.is_mysql_family())
        .collect();

    let server_index = mysql_instances
        .iter()
        .position(|instance| instance.engine == target.engine && instance.version == target.version)
        .or_else(|| {
            mysql_instances
                .iter()
                .position(|instance| instance.port == target.port)
        })
        .map(|idx| idx + 1);

    let mut params = Vec::new();

    if let Some(index) = server_index {
        params.push(format!("server={index}"));
    }

    if let Some(db_name) = target
        .db_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        params.push(format!("db={}", url_encode_component(db_name)));
    }

    if params.is_empty() {
        return base;
    }

    format!("{base}/?{}", params.join("&"))
}

/// Builds the exact Adminer (`adminer.test`) URL to open, pre-filled with driver, loopback
/// `127.0.0.1:<port>`, default username, and optional database name.
pub fn build_adminer_url(http_port: u16, target: Option<&DbWebUiTarget>) -> String {
    let base = project_url("http", ADMINER_DOMAIN, http_port, 443);

    let Some(target) = target else {
        return base;
    };

    let endpoint = format!("127.0.0.1:{}", target.port);
    let mut params = match target.engine {
        DbEngine::Mysql | DbEngine::Mariadb => vec![
            format!("server={}", url_encode_component(&endpoint)),
            "username=root".to_string(),
        ],
        DbEngine::Postgresql => vec![
            format!("pgsql={}", url_encode_component(&endpoint)),
            "username=postgres".to_string(),
        ],
    };

    if let Some(db_name) = target
        .db_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        params.push(format!("db={}", url_encode_component(db_name)));
    }

    format!("{base}/?{}", params.join("&"))
}

/// Finds the highest semantic version within `versions` that satisfies [`is_php_version_compatible`].
fn highest_compatible_version(versions: &[String]) -> Option<String> {
    let mut compatible: Vec<String> = versions
        .iter()
        .filter(|version| is_php_version_compatible(version))
        .cloned()
        .collect();

    sort_versions_desc(&mut compatible);

    compatible.into_iter().next()
}

/// Parses `(major, minor)` from a dotted version string like `"8.4.23"` or `"7.4"`.
fn parse_major_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;

    Some((major, minor))
}

/// Sorts dotted version strings in descending numeric order.
fn sort_versions_desc(versions: &mut [String]) {
    versions.sort_by(|left, right| {
        parse_version_key(right)
            .cmp(&parse_version_key(left))
            .then_with(|| right.cmp(left))
    });
}

/// Parses a dotted numeric version string (ignoring `+...` build metadata) into numeric segments.
fn parse_version_key(version: &str) -> Vec<u32> {
    version
        .split('+')
        .next()
        .unwrap_or(version)
        .split('.')
        .map(|segment| segment.parse::<u32>().unwrap_or(0))
        .collect()
}

/// Escapes backslashes and single quotes for inclusion inside a PHP single-quoted string literal.
fn escape_php_single_quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

/// Percent-encodes a query parameter component according to RFC 3986 unreserved characters.
fn url_encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());

    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }

    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_highest_installed_compatible_php_version_within_7_4_to_8_4() {
        let catalog = vec![
            "8.5.8".to_string(),
            "8.4.23".to_string(),
            "8.3.32".to_string(),
            "8.2.32".to_string(),
            "8.1.34".to_string(),
            "8.0.30".to_string(),
        ];

        // Prefers 8.4.23 over 8.5.8 (incompatible) and 8.2.32 (lower).
        let installed = vec![
            "8.5.8".to_string(),
            "8.2.32".to_string(),
            "8.4.23".to_string(),
        ];
        assert_eq!(
            select_compatible_php_version(&installed, &catalog),
            PhpSelection::Installed("8.4.23".to_string())
        );

        // Picks 7.4.33 when it is the only compatible installed version.
        let installed_legacy = vec![
            "7.3.33".to_string(),
            "7.4.33".to_string(),
            "8.5.8".to_string(),
        ];
        assert_eq!(
            select_compatible_php_version(&installed_legacy, &catalog),
            PhpSelection::Installed("7.4.33".to_string())
        );

        // Falls back to catalog recommendation when only incompatible versions are installed.
        let installed_only_85 = vec!["8.5.8".to_string()];
        assert_eq!(
            select_compatible_php_version(&installed_only_85, &catalog),
            PhpSelection::NeedsDownload("8.4.23".to_string())
        );

        // Falls back to catalog recommendation when nothing is installed.
        assert_eq!(
            select_compatible_php_version(&[], &catalog),
            PhpSelection::NeedsDownload("8.4.23".to_string())
        );

        // Returns Unavailable when neither installed nor catalog has a compatible version.
        assert_eq!(
            select_compatible_php_version(&["8.5.8".to_string()], &["8.5.8".to_string()]),
            PhpSelection::Unavailable
        );
    }

    #[test]
    fn renders_phpmyadmin_config_with_running_mysql_and_mariadb_instances_only() {
        let instances = vec![
            RunningDbInstance {
                engine: DbEngine::Mysql,
                version: "8.4.13.1".to_string(),
                host: "127.0.0.1".to_string(),
                port: 33071,
                socket: Some(PathBuf::from("/tmp/.phlox/run/mysql-8.4.13.1.sock")),
                username: "root".to_string(),
            },
            RunningDbInstance {
                engine: DbEngine::Mariadb,
                version: "11.8.10".to_string(),
                host: "127.0.0.1".to_string(),
                port: 33072,
                socket: Some(PathBuf::from("/tmp/.phlox/run/mariadb-11.8.10.sock")),
                username: "root".to_string(),
            },
            RunningDbInstance {
                engine: DbEngine::Postgresql,
                version: "18.7.0".to_string(),
                host: "127.0.0.1".to_string(),
                port: 54321,
                socket: Some(PathBuf::from("/tmp/.phlox/run/postgres-18.7.0")),
                username: "postgres".to_string(),
            },
        ];

        let rendered =
            render_phpmyadmin_config(&instances, Path::new("/tmp/.phlox/tmp/phpmyadmin"));

        assert!(rendered.contains("$cfg['TempDir'] = '/tmp/.phlox/tmp/phpmyadmin';"));
        assert!(rendered.contains("$cfg['Servers'][$i]['verbose'] = 'MySQL 8.4.13.1';"));
        assert!(rendered.contains("$cfg['Servers'][$i]['port'] = '33071';"));
        assert!(rendered
            .contains("$cfg['Servers'][$i]['socket'] = '/tmp/.phlox/run/mysql-8.4.13.1.sock';"));
        assert!(rendered.contains("$cfg['Servers'][$i]['verbose'] = 'MariaDB 11.8.10';"));
        assert!(rendered.contains("$cfg['Servers'][$i]['port'] = '33072';"));
        assert!(rendered.contains("$cfg['Servers'][$i]['auth_type'] = 'config';"));
        assert!(rendered.contains("$cfg['Servers'][$i]['AllowNoPassword'] = true;"));
        assert!(!rendered.contains("PostgreSQL"));
        assert!(!rendered.contains("54321"));
    }

    #[test]
    fn renders_adminer_wrapper_with_all_running_instances_and_passwordless_login() {
        let instances = vec![
            RunningDbInstance {
                engine: DbEngine::Mysql,
                version: "8.4.13.1".to_string(),
                host: "127.0.0.1".to_string(),
                port: 33071,
                socket: None,
                username: "root".to_string(),
            },
            RunningDbInstance {
                engine: DbEngine::Postgresql,
                version: "18.7.0".to_string(),
                host: "127.0.0.1".to_string(),
                port: 54321,
                socket: None,
                username: "postgres".to_string(),
            },
        ];

        let rendered = render_adminer_wrapper("adminer-6.3.2.php", &instances);

        assert!(rendered.contains("function adminer_object()"));
        assert!(rendered.contains("public function login($login, $password)"));
        assert!(rendered.contains("'driver' => 'server'"));
        assert!(rendered.contains("'server' => '127.0.0.1:33071'"));
        assert!(rendered.contains("'driver' => 'pgsql'"));
        assert!(rendered.contains("'server' => '127.0.0.1:54321'"));
        assert!(rendered.contains("require __DIR__ . '/adminer-6.3.2.php';"));
    }

    #[test]
    fn builds_phpmyadmin_and_adminer_urls_for_mysql_mariadb_and_postgres() {
        let instances = vec![
            RunningDbInstance {
                engine: DbEngine::Mysql,
                version: "8.4.13.1".to_string(),
                host: "127.0.0.1".to_string(),
                port: 33071,
                socket: None,
                username: "root".to_string(),
            },
            RunningDbInstance {
                engine: DbEngine::Mariadb,
                version: "11.8.10".to_string(),
                host: "127.0.0.1".to_string(),
                port: 33072,
                socket: None,
                username: "root".to_string(),
            },
        ];

        let maria_target = DbWebUiTarget {
            engine: DbEngine::Mariadb,
            version: "11.8.10".to_string(),
            port: 33072,
            db_name: Some("shop_db".to_string()),
        };

        assert_eq!(
            build_phpmyadmin_url(80, Some(&maria_target), &instances),
            "http://pma.test/?server=2&db=shop_db"
        );
        assert_eq!(
            build_phpmyadmin_url(18080, None, &instances),
            "http://pma.test:18080"
        );

        let mysql_target = DbWebUiTarget {
            engine: DbEngine::Mysql,
            version: "8.4.13.1".to_string(),
            port: 33071,
            db_name: Some("blog_db".to_string()),
        };

        assert_eq!(
            build_adminer_url(80, Some(&mysql_target)),
            "http://adminer.test/?server=127.0.0.1%3A33071&username=root&db=blog_db"
        );

        let pg_target = DbWebUiTarget {
            engine: DbEngine::Postgresql,
            version: "18.7.0".to_string(),
            port: 54321,
            db_name: Some("pg_app".to_string()),
        };

        assert_eq!(
            build_adminer_url(8080, Some(&pg_target)),
            "http://adminer.test:8080/?pgsql=127.0.0.1%3A54321&username=postgres&db=pg_app"
        );
    }

    #[test]
    fn find_php_fpm_binary_and_discovery_support_sbin_and_flat_layouts() {
        let root = std::env::temp_dir().join(format!(
            "phlox-db-webui-fpm-layout-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);

        let php74_sbin = root.join("php/7.4.30/sbin");
        let php84_root = root.join("php/8.4.23");
        fs::create_dir_all(&php74_sbin).expect("create 7.4 sbin");
        fs::create_dir_all(&php84_root).expect("create 8.4 root");
        fs::write(php74_sbin.join("php-fpm"), b"fpm").expect("write 7.4 fpm");
        fs::write(php84_root.join("php-fpm"), b"fpm").expect("write 8.4 fpm");

        assert_eq!(
            find_php_fpm_binary(&root.join("php/7.4.30")),
            Some(php74_sbin.join("php-fpm"))
        );
        assert_eq!(
            find_php_fpm_binary(&php84_root),
            Some(php84_root.join("php-fpm"))
        );

        let discovered = discover_installed_php_fpm_versions(&root);
        assert_eq!(discovered, vec!["8.4.23".to_string(), "7.4.30".to_string()]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_version_key_strips_build_metadata() {
        assert_eq!(parse_version_key("8.4.23+memcached"), vec![8, 4, 23]);
        let mut versions = vec![
            "8.4.1".to_string(),
            "8.4.23+memcached".to_string(),
            "8.4.23".to_string(),
        ];
        sort_versions_desc(&mut versions);
        assert_eq!(versions, vec!["8.4.23+memcached", "8.4.23", "8.4.1"]);
    }
}
