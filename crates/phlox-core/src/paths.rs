//! Filesystem path resolution helpers for Phlox runtime state.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CoreError;

/// Environment variable that overrides the default Phlox data directory (`~/.phlox`).
pub const PHLOX_DATA_DIR_ENV: &str = "PHLOX_DATA_DIR";

/// Alias environment variable that overrides the default Phlox home directory (`~/.phlox`).
pub const PHLOX_HOME_ENV: &str = "PHLOX_HOME";

/// Environment variable that overrides the default `phloxd` Unix domain socket path.
pub const PHLOX_SOCKET_ENV: &str = "PHLOX_SOCKET_PATH";

/// Environment variable that overrides the default SQLite project registry database path.
pub const PHLOX_DB_ENV: &str = "PHLOX_DB_PATH";

/// Environment variable that overrides the default extracted runtimes root directory.
pub const PHLOX_RUNTIMES_ENV: &str = "PHLOX_RUNTIMES_DIR";

/// Default Phlox application directory name under the user's home directory.
pub const PHLOX_DIR_NAME: &str = ".phlox";

/// Subdirectory under `~/.phlox` for standalone CLI shim binaries (`~/.phlox/bin`).
pub const BIN_DIR_NAME: &str = "bin";

/// Subdirectory under `~/.phlox` for runtime sockets and PID files.
pub const RUN_DIR_NAME: &str = "run";

/// Subdirectory under `~/.phlox` for generated service configuration files.
pub const CONFIG_DIR_NAME: &str = "config";

/// Subdirectory under `~/.phlox` for service and project log files.
pub const LOGS_DIR_NAME: &str = "logs";

/// Subdirectory under `~/.phlox/logs` for per-project PHP error logs (`~/.phlox/logs/projects`).
pub const PROJECT_LOGS_DIR_NAME: &str = "projects";

/// Subdirectory under `~/.phlox/logs` for managed service and daemon logs (`~/.phlox/logs/services`).
pub const SERVICE_LOGS_DIR_NAME: &str = "services";

/// Subdirectory under `~/.phlox` for extracted runtime binaries (`~/.phlox/runtimes`).
pub const RUNTIMES_DIR_NAME: &str = "runtimes";

/// Subdirectory under `~/.phlox` for isolated database data directories (`~/.phlox/data`).
pub const DATA_DIR_NAME: &str = "data";

/// Subdirectory under `~/.phlox` for Caddy's persistent data and local PKI (`~/.phlox/caddy`).
pub const CADDY_DIR_NAME: &str = "caddy";

/// Subdirectory under `~/.phlox` for temporary runtime data (`~/.phlox/tmp`).
pub const TMP_DIR_NAME: &str = "tmp";

/// Relative path under Caddy's data directory to Caddy's local root CA certificate.
pub const CADDY_LOCAL_CA_REL_PATH: &str = "pki/authorities/local/root.crt";

/// Default filename for the `phloxd` Unix domain socket.
pub const DAEMON_SOCKET_FILE_NAME: &str = "phloxd.sock";

/// Default filename for the Phlox SQLite registry database.
pub const DB_FILE_NAME: &str = "phlox.db";

/// Default filename for persisted first-run onboarding state (`~/.phlox/onboarding.json`).
pub const ONBOARDING_FILE_NAME: &str = "onboarding.json";

/// Default filename for persisted Projects UI state (`~/.phlox/ui-state.json`).
pub const UI_STATE_FILE_NAME: &str = "ui-state.json";

/// Default filename for user-defined custom PHP runtime URLs (`~/.phlox/custom-php-runtimes.json`).
pub const CUSTOM_PHP_RUNTIMES_FILE_NAME: &str = "custom-php-runtimes.json";

/// Default filename for a shared per-version PHP configuration file.
pub const PHP_INI_FILE_NAME: &str = "php.ini";

/// Subdirectory under `~/.phlox/runtimes` for the managed Composer PHAR.
pub const COMPOSER_DIR_NAME: &str = "composer";

/// Default filename for the managed Composer PHAR archive.
pub const COMPOSER_PHAR_FILE_NAME: &str = "composer.phar";

/// Resolves the Phlox data directory (`<home>/.phlox`) from an explicit home directory path.
pub fn phlox_dir_from_home(home: &Path) -> PathBuf {
    home.join(PHLOX_DIR_NAME)
}

/// Resolves the default `phloxd` socket path (`<home>/.phlox/run/phloxd.sock`) from a home path.
pub fn socket_path_from_home(home: &Path) -> PathBuf {
    phlox_dir_from_home(home)
        .join(RUN_DIR_NAME)
        .join(DAEMON_SOCKET_FILE_NAME)
}

/// Resolves the default SQLite database path (`<home>/.phlox/phlox.db`) from a home path.
pub fn db_path_from_home(home: &Path) -> PathBuf {
    phlox_dir_from_home(home).join(DB_FILE_NAME)
}

/// Resolves the default runtimes root directory (`<home>/.phlox/runtimes`) from a home path.
pub fn runtimes_dir_from_home(home: &Path) -> PathBuf {
    phlox_dir_from_home(home).join(RUNTIMES_DIR_NAME)
}

/// Returns the installation directory `<runtimes_root>/<runtime>/<version>` for a runtime version.
pub fn runtime_install_dir(runtimes_root: &Path, runtime: &str, version: &str) -> PathBuf {
    runtimes_root.join(runtime).join(version)
}

/// Returns the CLI shims directory (`<phlox_dir>/bin`).
pub fn bin_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(BIN_DIR_NAME)
}

/// Returns the onboarding state file path (`<phlox_dir>/onboarding.json`).
pub fn onboarding_state_path(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(ONBOARDING_FILE_NAME)
}

/// Returns the Projects UI state file path (`<phlox_dir>/ui-state.json`).
pub fn ui_state_path_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(UI_STATE_FILE_NAME)
}

/// Resolves the Projects UI state file path, using `override_dir` if provided or resolving the
/// effective Phlox data directory otherwise.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if `override_dir` is `None`, no Phlox directory env
/// override is set, and `HOME` is unset.
pub fn resolve_ui_state_path(override_dir: Option<&Path>) -> Result<PathBuf, CoreError> {
    if let Some(dir) = override_dir {
        return Ok(ui_state_path_from_phlox_dir(dir));
    }

    let phlox_dir = resolve_phlox_dir(None)?;

    Ok(ui_state_path_from_phlox_dir(&phlox_dir))
}

/// Returns the user-defined custom PHP runtimes file path (`<phlox_dir>/custom-php-runtimes.json`).
pub fn custom_php_runtimes_path(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(CUSTOM_PHP_RUNTIMES_FILE_NAME)
}

/// Returns the managed Composer PHAR path (`<runtimes_root>/composer/composer.phar`).
pub fn composer_phar_path(runtimes_root: &Path) -> PathBuf {
    runtimes_root
        .join(COMPOSER_DIR_NAME)
        .join(COMPOSER_PHAR_FILE_NAME)
}

/// Returns the versioned Composer PHAR path (`<runtimes_root>/composer/<version>/composer.phar`).
pub fn composer_version_phar_path(runtimes_root: &Path, version: &str) -> PathBuf {
    runtime_install_dir(runtimes_root, COMPOSER_DIR_NAME, version).join(COMPOSER_PHAR_FILE_NAME)
}

/// Returns the managed Composer PHAR path (`<phlox_dir>/runtimes/composer/composer.phar`).
pub fn composer_phar_path_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    composer_phar_path(&phlox_dir.join(RUNTIMES_DIR_NAME))
}

/// Returns the runtime state directory (`<phlox_dir>/run`) for sockets and PID files.
pub fn run_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(RUN_DIR_NAME)
}

/// Returns the generated configuration directory (`<phlox_dir>/config`).
pub fn config_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(CONFIG_DIR_NAME)
}

/// Returns the logs directory (`<phlox_dir>/logs`).
pub fn logs_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(LOGS_DIR_NAME)
}

/// Returns the per-project PHP error logs directory (`<phlox_dir>/logs/projects`).
pub fn project_logs_dir(phlox_dir: &Path) -> PathBuf {
    logs_dir_from_phlox_dir(phlox_dir).join(PROJECT_LOGS_DIR_NAME)
}

/// Returns the managed service diagnostic logs directory (`<phlox_dir>/logs/services`).
pub fn service_logs_dir(phlox_dir: &Path) -> PathBuf {
    logs_dir_from_phlox_dir(phlox_dir).join(SERVICE_LOGS_DIR_NAME)
}

/// Returns the per-project PHP error log path (`<phlox_dir>/logs/projects/<project_slug>.log`).
pub fn project_error_log_path(phlox_dir: &Path, project_slug: &str) -> PathBuf {
    project_logs_dir(phlox_dir).join(format!("{project_slug}.log"))
}

/// Returns a service diagnostic log path (`<phlox_dir>/logs/services/<service_name>.log`).
pub fn service_log_path(phlox_dir: &Path, service_name: &str) -> PathBuf {
    service_logs_dir(phlox_dir).join(format!("{service_name}.log"))
}

/// Returns the Caddy service diagnostic log path (`<phlox_dir>/logs/services/caddy.log`).
pub fn caddy_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "caddy")
}

/// Returns the Apache `httpd` service diagnostic log path (`<phlox_dir>/logs/services/httpd.log`).
pub fn httpd_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "httpd")
}

/// Returns the Nginx service diagnostic log path (`<phlox_dir>/logs/services/nginx.log`).
pub fn nginx_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "nginx")
}

/// Returns the `php-fpm` diagnostic log path (`<phlox_dir>/logs/services/php-fpm-<php_version>.log`).
pub fn php_fpm_log_path(phlox_dir: &Path, php_version: &str) -> PathBuf {
    service_log_path(phlox_dir, &format!("php-fpm-{php_version}"))
}

/// Returns the database service diagnostic log path (`<phlox_dir>/logs/services/<engine>-<version>.log`).
pub fn db_service_log_path(phlox_dir: &Path, engine: &str, version: &str) -> PathBuf {
    service_log_path(phlox_dir, &format!("{engine}-{version}"))
}

/// Returns the `phloxd` daemon diagnostic log path (`<phlox_dir>/logs/services/phloxd.log`).
pub fn phloxd_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "phloxd")
}

/// Returns the Mailpit service diagnostic log path (`<phlox_dir>/logs/services/mailpit.log`).
pub fn mailpit_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "mailpit")
}

/// Returns the Valkey service diagnostic log path (`<phlox_dir>/logs/services/valkey.log`).
pub fn valkey_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "valkey")
}

/// Returns the generated Valkey configuration path (`<phlox_dir>/config/valkey.conf`).
pub fn valkey_conf_path(phlox_dir: &Path) -> PathBuf {
    config_dir_from_phlox_dir(phlox_dir).join("valkey.conf")
}

/// Returns the isolated Valkey persistence directory (`<phlox_dir>/data/valkey`).
pub fn valkey_data_dir(phlox_dir: &Path) -> PathBuf {
    data_dir_from_phlox_dir(phlox_dir).join("valkey")
}

/// Returns the Valkey PID file path (`<run_dir>/valkey.pid`).
pub fn valkey_pid_path(run_dir: &Path) -> PathBuf {
    run_dir.join("valkey.pid")
}

/// Returns the Memcached service diagnostic log path (`<phlox_dir>/logs/services/memcached.log`).
pub fn memcached_log_path(phlox_dir: &Path) -> PathBuf {
    service_log_path(phlox_dir, "memcached")
}

/// Returns the Memcached PID file path (`<run_dir>/memcached.pid`).
pub fn memcached_pid_path(run_dir: &Path) -> PathBuf {
    run_dir.join("memcached.pid")
}

/// Returns Caddy's persistent data directory (`<phlox_dir>/caddy`).
pub fn caddy_data_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(CADDY_DIR_NAME)
}

/// Returns the Phlox temporary working directory (`<phlox_dir>/tmp`).
pub fn tmp_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(TMP_DIR_NAME)
}

/// Returns phpMyAdmin's writable temporary cache directory (`<phlox_dir>/tmp/phpmyadmin`).
pub fn phpmyadmin_temp_dir(phlox_dir: &Path) -> PathBuf {
    tmp_dir_from_phlox_dir(phlox_dir).join("phpmyadmin")
}

/// Returns the generated phpMyAdmin configuration file path (`<install_dir>/config.inc.php`).
pub fn phpmyadmin_config_path(install_dir: &Path) -> PathBuf {
    install_dir.join("config.inc.php")
}

/// Returns the generated Adminer wrapper entrypoint path (`<install_dir>/index.php`).
pub fn adminer_entrypoint_path(install_dir: &Path) -> PathBuf {
    install_dir.join("index.php")
}

/// Returns the isolated database data root directory (`<phlox_dir>/data`).
pub fn data_dir_from_phlox_dir(phlox_dir: &Path) -> PathBuf {
    phlox_dir.join(DATA_DIR_NAME)
}

/// Returns the isolated database data directory (`<phlox_dir>/data/<engine>-<version>`).
pub fn db_data_dir(phlox_dir: &Path, engine: &str, version: &str) -> PathBuf {
    data_dir_from_phlox_dir(phlox_dir).join(format!("{engine}-{version}"))
}

/// Returns the Unix domain socket path (`<run_dir>/<engine>-<version>.sock`) for a database instance.
pub fn db_socket_path(run_dir: &Path, engine: &str, version: &str) -> PathBuf {
    run_dir.join(format!("{engine}-{version}.sock"))
}

/// Returns the PID file path (`<run_dir>/<engine>-<version>.pid`) for a database instance.
pub fn db_pid_path(run_dir: &Path, engine: &str, version: &str) -> PathBuf {
    run_dir.join(format!("{engine}-{version}.pid"))
}

/// Returns the isolated PostgreSQL `PGDATA` directory (`<phlox_dir>/data/postgres-<version>`).
pub fn postgres_data_dir(phlox_dir: &Path, version: &str) -> PathBuf {
    db_data_dir(phlox_dir, "postgres", version)
}

/// Returns the isolated PostgreSQL Unix socket directory (`<run_dir>/postgres-<version>`).
pub fn postgres_socket_dir(run_dir: &Path, version: &str) -> PathBuf {
    run_dir.join(format!("postgres-{version}"))
}

/// Returns the Unix domain socket file path (`<run_dir>/postgres-<version>/.s.PGSQL.<port>`).
pub fn postgres_socket_file(run_dir: &Path, version: &str, port: u16) -> PathBuf {
    postgres_socket_dir(run_dir, version).join(format!(".s.PGSQL.{port}"))
}

/// Returns Caddy's local root CA certificate path (`<phlox_dir>/caddy/pki/authorities/local/root.crt`).
pub fn caddy_local_ca_cert_path(phlox_dir: &Path) -> PathBuf {
    caddy_data_dir_from_phlox_dir(phlox_dir).join(CADDY_LOCAL_CA_REL_PATH)
}

/// Returns the Unix domain socket path (`<run_dir>/php-fpm-<php_version>.sock`) for a PHP version.
pub fn php_fpm_socket_path(run_dir: &Path, php_version: &str) -> PathBuf {
    run_dir.join(format!("php-fpm-{php_version}.sock"))
}

/// Returns the PID file path (`<run_dir>/php-fpm-<php_version>.pid`) for a PHP version.
pub fn php_fpm_pid_path(run_dir: &Path, php_version: &str) -> PathBuf {
    run_dir.join(format!("php-fpm-{php_version}.pid"))
}

/// Returns the PID file path (`<run_dir>/httpd.pid`) for the managed Apache `httpd` process.
pub fn httpd_pid_path(run_dir: &Path) -> PathBuf {
    run_dir.join("httpd.pid")
}

/// Returns the isolated runtime prefix directory (`<run_dir>/nginx`) for managed Nginx temp/pid/lock files.
pub fn nginx_run_dir(run_dir: &Path) -> PathBuf {
    run_dir.join("nginx")
}

/// Returns the PID file path (`<run_dir>/nginx/nginx.pid`) for the managed Nginx process.
pub fn nginx_pid_path(run_dir: &Path) -> PathBuf {
    nginx_run_dir(run_dir).join("nginx.pid")
}

/// Returns the generated Nginx configuration path (`<phlox_dir>/config/nginx.conf`).
pub fn nginx_conf_path(phlox_dir: &Path) -> PathBuf {
    config_dir_from_phlox_dir(phlox_dir).join("nginx.conf")
}

/// Returns the shared `php.ini` path (`<config_dir>/php/<php_version>/php.ini`) for a PHP version.
pub fn php_ini_path(config_dir: &Path, php_version: &str) -> PathBuf {
    config_dir
        .join("php")
        .join(php_version)
        .join(PHP_INI_FILE_NAME)
}

/// Returns the shared `php.ini` path (`<phlox_dir>/config/php/<php_version>/php.ini`) for a PHP version.
pub fn php_ini_path_from_phlox_dir(phlox_dir: &Path, php_version: &str) -> PathBuf {
    php_ini_path(&config_dir_from_phlox_dir(phlox_dir), php_version)
}

/// Resolves the effective Phlox data directory with precedence:
/// 1. Explicit path (`explicit`), if provided.
/// 2. `PHLOX_DATA_DIR` environment variable, if set and non-empty.
/// 3. `PHLOX_HOME` environment variable, if set and non-empty.
/// 4. Default path (`~/.phlox`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if neither an explicit path nor an env override
/// is provided and `HOME` is unset.
pub fn resolve_phlox_dir(explicit: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    let env_override = std::env::var_os(PHLOX_DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os(PHLOX_HOME_ENV));

    resolve_phlox_dir_with_env(explicit, env_override)
}

/// Pure helper that resolves the Phlox data directory using explicit input and an injected env value.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if falling back to the default path and `HOME` is unset.
pub fn resolve_phlox_dir_with_env(
    explicit: Option<PathBuf>,
    env_override: Option<OsString>,
) -> Result<PathBuf, CoreError> {
    if let Some(path) = explicit {
        return Ok(path);
    }

    if let Some(raw_env) = env_override {
        if !raw_env.is_empty() {
            return Ok(PathBuf::from(raw_env));
        }
    }

    default_phlox_dir()
}

/// Returns the default Phlox data directory (`~/.phlox`) using the `HOME` environment variable.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if `HOME` is unset or empty.
pub fn default_phlox_dir() -> Result<PathBuf, CoreError> {
    let home = read_home_dir()?;

    Ok(phlox_dir_from_home(&home))
}

/// Returns the default CLI shims directory (`~/.phlox/bin`) using the `HOME` environment variable.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if `HOME` is unset or empty.
pub fn default_bin_dir() -> Result<PathBuf, CoreError> {
    let phlox_dir = default_phlox_dir()?;

    Ok(bin_dir_from_phlox_dir(&phlox_dir))
}

/// Returns the default `phloxd` Unix domain socket path (`~/.phlox/run/phloxd.sock`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if `HOME` is unset or empty.
pub fn default_socket_path() -> Result<PathBuf, CoreError> {
    let home = read_home_dir()?;

    Ok(socket_path_from_home(&home))
}

/// Returns the default SQLite project registry database path (`~/.phlox/phlox.db`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if `HOME` is unset or empty.
pub fn default_db_path() -> Result<PathBuf, CoreError> {
    let home = read_home_dir()?;

    Ok(db_path_from_home(&home))
}

/// Returns the default extracted runtimes root directory (`~/.phlox/runtimes`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if `HOME` is unset or empty.
pub fn default_runtimes_dir() -> Result<PathBuf, CoreError> {
    let home = read_home_dir()?;

    Ok(runtimes_dir_from_home(&home))
}

/// Resolves the effective runtimes root directory with precedence:
/// 1. Explicit path (`explicit`), if provided.
/// 2. `PHLOX_RUNTIMES_DIR` environment variable, if set and non-empty.
/// 3. Default path (`~/.phlox/runtimes`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if neither an explicit path nor `PHLOX_RUNTIMES_DIR`
/// is provided and `HOME` is unset.
pub fn resolve_runtimes_dir(explicit: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    let env_override = std::env::var_os(PHLOX_RUNTIMES_ENV);

    resolve_runtimes_dir_with_env(explicit, env_override)
}

/// Pure helper that resolves the runtimes directory using explicit input and an injected env value.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if falling back to the default path and `HOME` is unset.
pub fn resolve_runtimes_dir_with_env(
    explicit: Option<PathBuf>,
    env_override: Option<OsString>,
) -> Result<PathBuf, CoreError> {
    if let Some(path) = explicit {
        return Ok(path);
    }

    if let Some(raw_env) = env_override {
        if !raw_env.is_empty() {
            return Ok(PathBuf::from(raw_env));
        }
    }

    default_runtimes_dir()
}

/// Resolves the effective SQLite database path with precedence:
/// 1. Explicit path (`explicit`), if provided.
/// 2. `PHLOX_DB_PATH` environment variable, if set and non-empty.
/// 3. Default path (`~/.phlox/phlox.db`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if neither an explicit path nor `PHLOX_DB_PATH`
/// is provided and `HOME` is unset.
pub fn resolve_db_path(explicit: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    let env_override = std::env::var_os(PHLOX_DB_ENV);

    resolve_db_path_with_env(explicit, env_override)
}

/// Pure helper that resolves the database path using explicit input and an injected env value.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if falling back to the default path and `HOME` is unset.
pub fn resolve_db_path_with_env(
    explicit: Option<PathBuf>,
    env_override: Option<OsString>,
) -> Result<PathBuf, CoreError> {
    if let Some(path) = explicit {
        return Ok(path);
    }

    if let Some(raw_env) = env_override {
        if !raw_env.is_empty() {
            return Ok(PathBuf::from(raw_env));
        }
    }

    default_db_path()
}

/// Resolves the effective `phloxd` socket path with precedence:
/// 1. Explicit CLI argument (`explicit`), if provided.
/// 2. `PHLOX_SOCKET_PATH` environment variable, if set and non-empty.
/// 3. Default path (`~/.phlox/run/phloxd.sock`).
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if neither an explicit path nor `PHLOX_SOCKET_PATH`
/// is provided and `HOME` is unset.
pub fn resolve_socket_path(explicit: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    let env_override = std::env::var_os(PHLOX_SOCKET_ENV);

    resolve_socket_path_with_env(explicit, env_override)
}

/// Pure helper that resolves the socket path using explicit input and an injected env value.
///
/// # Errors
///
/// Returns [`CoreError::MissingHomeDir`] if falling back to the default path and `HOME` is unset.
pub fn resolve_socket_path_with_env(
    explicit: Option<PathBuf>,
    env_override: Option<OsString>,
) -> Result<PathBuf, CoreError> {
    if let Some(path) = explicit {
        return Ok(path);
    }

    if let Some(raw_env) = env_override {
        if !raw_env.is_empty() {
            return Ok(PathBuf::from(raw_env));
        }
    }

    default_socket_path()
}

/// Ensures the parent directory of `path` exists, creating missing directories as needed.
///
/// # Errors
///
/// Returns [`CoreError::CreateDir`] if directory creation fails.
pub fn ensure_parent_dir(path: &Path) -> Result<(), CoreError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };

    if parent.as_os_str().is_empty() {
        return Ok(());
    }

    fs::create_dir_all(parent).map_err(|source| CoreError::CreateDir {
        path: parent.to_path_buf(),
        source,
    })
}

/// Reads the `HOME` environment variable and validates that it is non-empty.
fn read_home_dir() -> Result<PathBuf, CoreError> {
    let Some(home) = std::env::var_os("HOME") else {
        return Err(CoreError::MissingHomeDir);
    };

    if home.is_empty() {
        return Err(CoreError::MissingHomeDir);
    }

    Ok(PathBuf::from(home))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_default_paths_from_home() {
        let home = Path::new("/tmp/phlox-test-home");

        assert_eq!(
            phlox_dir_from_home(home),
            PathBuf::from("/tmp/phlox-test-home/.phlox")
        );
        assert_eq!(
            socket_path_from_home(home),
            PathBuf::from("/tmp/phlox-test-home/.phlox/run/phloxd.sock")
        );
        assert_eq!(
            db_path_from_home(home),
            PathBuf::from("/tmp/phlox-test-home/.phlox/phlox.db")
        );
        assert_eq!(
            runtimes_dir_from_home(home),
            PathBuf::from("/tmp/phlox-test-home/.phlox/runtimes")
        );
        assert_eq!(
            runtime_install_dir(
                Path::new("/tmp/phlox-test-home/.phlox/runtimes"),
                "php",
                "8.4.23"
            ),
            PathBuf::from("/tmp/phlox-test-home/.phlox/runtimes/php/8.4.23")
        );
    }

    #[test]
    fn resolves_runtimes_dir_precedence() {
        let explicit = Some(PathBuf::from("/tmp/explicit-runtimes"));
        let env_val = Some(OsString::from("/tmp/env-runtimes"));

        assert_eq!(
            resolve_runtimes_dir_with_env(explicit, env_val.clone()).expect("explicit wins"),
            PathBuf::from("/tmp/explicit-runtimes")
        );
        assert_eq!(
            resolve_runtimes_dir_with_env(None, env_val).expect("env wins"),
            PathBuf::from("/tmp/env-runtimes")
        );
        assert!(resolve_runtimes_dir_with_env(None, Some(OsString::new()))
            .expect("empty env falls back")
            .ends_with(".phlox/runtimes"));
    }

    #[test]
    fn explicit_db_path_takes_precedence_over_env() {
        let explicit = Some(PathBuf::from("/tmp/explicit.db"));
        let env_val = Some(OsString::from("/tmp/env.db"));

        let resolved = resolve_db_path_with_env(explicit, env_val).expect("resolve db path");

        assert_eq!(resolved, PathBuf::from("/tmp/explicit.db"));
    }

    #[test]
    fn env_db_path_is_used_when_explicit_is_none() {
        let env_val = Some(OsString::from("/tmp/env.db"));

        let resolved = resolve_db_path_with_env(None, env_val).expect("resolve db path");

        assert_eq!(resolved, PathBuf::from("/tmp/env.db"));
    }

    #[test]
    fn empty_db_env_override_falls_back_to_default() {
        let resolved = resolve_db_path_with_env(None, Some(OsString::new()))
            .expect("resolve fallback db path");

        assert!(resolved.ends_with(".phlox/phlox.db"));
    }

    #[test]
    fn explicit_socket_path_takes_precedence_over_env() {
        let explicit = Some(PathBuf::from("/tmp/explicit.sock"));
        let env_val = Some(OsString::from("/tmp/env.sock"));

        let resolved = resolve_socket_path_with_env(explicit, env_val).expect("resolve path");

        assert_eq!(resolved, PathBuf::from("/tmp/explicit.sock"));
    }

    #[test]
    fn env_socket_path_is_used_when_explicit_is_none() {
        let env_val = Some(OsString::from("/tmp/env.sock"));

        let resolved = resolve_socket_path_with_env(None, env_val).expect("resolve path");

        assert_eq!(resolved, PathBuf::from("/tmp/env.sock"));
    }

    #[test]
    fn empty_env_override_falls_back_to_default() {
        let resolved = resolve_socket_path_with_env(None, Some(OsString::new()))
            .expect("resolve fallback path");

        assert!(resolved.ends_with(".phlox/run/phloxd.sock"));
    }

    #[test]
    fn resolves_service_state_and_phlox_dir_paths() {
        let phlox_dir = Path::new("/tmp/phlox-state");
        let run_dir = run_dir_from_phlox_dir(phlox_dir);

        assert_eq!(run_dir, PathBuf::from("/tmp/phlox-state/run"));
        assert_eq!(
            config_dir_from_phlox_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/config")
        );
        assert_eq!(
            logs_dir_from_phlox_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/logs")
        );
        assert_eq!(
            project_logs_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/logs/projects")
        );
        assert_eq!(
            service_logs_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/logs/services")
        );
        assert_eq!(
            project_error_log_path(phlox_dir, "my-blog"),
            PathBuf::from("/tmp/phlox-state/logs/projects/my-blog.log")
        );
        assert_eq!(
            caddy_log_path(phlox_dir),
            PathBuf::from("/tmp/phlox-state/logs/services/caddy.log")
        );
        assert_eq!(
            httpd_log_path(phlox_dir),
            PathBuf::from("/tmp/phlox-state/logs/services/httpd.log")
        );
        assert_eq!(
            php_fpm_log_path(phlox_dir, "8.4.23"),
            PathBuf::from("/tmp/phlox-state/logs/services/php-fpm-8.4.23.log")
        );
        assert_eq!(
            db_service_log_path(phlox_dir, "mysql", "8.4.13.1"),
            PathBuf::from("/tmp/phlox-state/logs/services/mysql-8.4.13.1.log")
        );
        assert_eq!(
            db_service_log_path(phlox_dir, "mariadb", "11.8.10"),
            PathBuf::from("/tmp/phlox-state/logs/services/mariadb-11.8.10.log")
        );
        assert_eq!(
            db_service_log_path(phlox_dir, "postgres", "18.7.0"),
            PathBuf::from("/tmp/phlox-state/logs/services/postgres-18.7.0.log")
        );
        assert_eq!(
            phloxd_log_path(phlox_dir),
            PathBuf::from("/tmp/phlox-state/logs/services/phloxd.log")
        );
        assert_eq!(
            php_fpm_socket_path(&run_dir, "8.4.23"),
            PathBuf::from("/tmp/phlox-state/run/php-fpm-8.4.23.sock")
        );
        assert_eq!(
            php_fpm_pid_path(&run_dir, "8.4.23"),
            PathBuf::from("/tmp/phlox-state/run/php-fpm-8.4.23.pid")
        );
        assert_eq!(
            httpd_pid_path(&run_dir),
            PathBuf::from("/tmp/phlox-state/run/httpd.pid")
        );
        assert_eq!(
            php_ini_path(&config_dir_from_phlox_dir(phlox_dir), "8.4.23"),
            PathBuf::from("/tmp/phlox-state/config/php/8.4.23/php.ini")
        );
        assert_eq!(
            php_ini_path_from_phlox_dir(phlox_dir, "8.4.23"),
            PathBuf::from("/tmp/phlox-state/config/php/8.4.23/php.ini")
        );
        assert_eq!(
            caddy_data_dir_from_phlox_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/caddy")
        );
        assert_eq!(
            caddy_local_ca_cert_path(phlox_dir),
            PathBuf::from("/tmp/phlox-state/caddy/pki/authorities/local/root.crt")
        );
        assert_eq!(
            data_dir_from_phlox_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/data")
        );
        assert_eq!(
            db_data_dir(phlox_dir, "mysql", "8.4.13.1"),
            PathBuf::from("/tmp/phlox-state/data/mysql-8.4.13.1")
        );
        assert_eq!(
            db_socket_path(&run_dir, "mysql", "8.4.13.1"),
            PathBuf::from("/tmp/phlox-state/run/mysql-8.4.13.1.sock")
        );
        assert_eq!(
            db_pid_path(&run_dir, "mariadb", "11.8.10"),
            PathBuf::from("/tmp/phlox-state/run/mariadb-11.8.10.pid")
        );
        assert_eq!(
            postgres_data_dir(phlox_dir, "18.7.0"),
            PathBuf::from("/tmp/phlox-state/data/postgres-18.7.0")
        );
        assert_eq!(
            postgres_socket_dir(&run_dir, "18.7.0"),
            PathBuf::from("/tmp/phlox-state/run/postgres-18.7.0")
        );
        assert_eq!(
            postgres_socket_file(&run_dir, "18.7.0", 54321),
            PathBuf::from("/tmp/phlox-state/run/postgres-18.7.0/.s.PGSQL.54321")
        );
        assert_eq!(
            phpmyadmin_temp_dir(phlox_dir),
            PathBuf::from("/tmp/phlox-state/tmp/phpmyadmin")
        );
        assert_eq!(
            phpmyadmin_config_path(Path::new("/tmp/phlox-state/runtimes/phpmyadmin/5.2.3")),
            PathBuf::from("/tmp/phlox-state/runtimes/phpmyadmin/5.2.3/config.inc.php")
        );
        assert_eq!(
            adminer_entrypoint_path(Path::new("/tmp/phlox-state/runtimes/adminer/6.3.2")),
            PathBuf::from("/tmp/phlox-state/runtimes/adminer/6.3.2/index.php")
        );

        let explicit = Some(PathBuf::from("/tmp/explicit-phlox"));
        let env_val = Some(OsString::from("/tmp/env-phlox"));
        assert_eq!(
            resolve_phlox_dir_with_env(explicit, env_val.clone()).expect("explicit wins"),
            PathBuf::from("/tmp/explicit-phlox")
        );
        assert_eq!(
            resolve_phlox_dir_with_env(None, env_val).expect("env wins"),
            PathBuf::from("/tmp/env-phlox")
        );
        assert!(resolve_phlox_dir_with_env(None, Some(OsString::new()))
            .expect("empty env falls back")
            .ends_with(".phlox"));
    }
}
