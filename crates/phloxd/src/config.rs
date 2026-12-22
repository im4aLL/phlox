//! Runtime configuration and environment variable resolution for `phloxd`.

use std::path::{Path, PathBuf};

use phlox_core::config::{
    DEFAULT_APACHE_PORT, DEFAULT_CADDY_ADMIN_ADDR, DEFAULT_HTTPS_PORT, DEFAULT_HTTP_PORT,
    DEFAULT_NGINX_PORT,
};
use phlox_core::paths::{
    caddy_data_dir_from_phlox_dir, caddy_local_ca_cert_path, config_dir_from_phlox_dir,
    data_dir_from_phlox_dir, logs_dir_from_phlox_dir, phloxd_log_path, project_logs_dir,
    resolve_db_path, resolve_phlox_dir, resolve_runtimes_dir, resolve_socket_path,
    run_dir_from_phlox_dir, service_logs_dir,
};
use phlox_core::setup::DEFAULT_DNS_ADDR;
use phlox_core::CoreError;
use thiserror::Error;

/// Environment variable overriding the HTTP port bound by Caddy (default `80`).
pub const PHLOX_HTTP_PORT_ENV: &str = "PHLOX_HTTP_PORT";

/// Environment variable overriding the HTTPS port bound by Caddy (default `443`).
pub const PHLOX_HTTPS_PORT_ENV: &str = "PHLOX_HTTPS_PORT";

/// Environment variable overriding the Caddy Admin API listen address (default `127.0.0.1:2019`).
pub const PHLOX_CADDY_ADMIN_ADDR_ENV: &str = "PHLOX_CADDY_ADMIN_ADDR";

/// Environment variable overriding the internal Apache `httpd` listen port (default `18080`).
pub const PHLOX_APACHE_PORT_ENV: &str = "PHLOX_APACHE_PORT";

/// Environment variable overriding the internal Nginx listen port (default `18081`).
pub const PHLOX_NGINX_PORT_ENV: &str = "PHLOX_NGINX_PORT";

/// Environment variable overriding the embedded `*.test` UDP DNS responder bind address
/// (default `127.0.0.1:53535`).
pub const PHLOX_DNS_ADDR_ENV: &str = "PHLOX_DNS_ADDR";

/// Errors returned while resolving [`DaemonConfig`] from CLI flags and environment variables.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Resolving a default Phlox path failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// An environment variable or flag contained an invalid port number.
    #[error("invalid port value for {name}: `{value}`")]
    InvalidPort {
        /// Environment variable or flag name.
        name: String,
        /// Raw invalid value.
        value: String,
    },
}

/// Optional explicit overrides supplied via CLI arguments or tests when building [`DaemonConfig`].
#[derive(Debug, Clone, Default)]
pub struct DaemonConfigOverrides {
    /// Explicit Unix domain socket path for `phloxd` IPC.
    pub socket_path: Option<PathBuf>,
    /// Explicit Phlox data directory (`~/.phlox`).
    pub phlox_dir: Option<PathBuf>,
    /// Explicit SQLite project registry path.
    pub db_path: Option<PathBuf>,
    /// Explicit extracted runtimes root directory.
    pub runtimes_dir: Option<PathBuf>,
    /// Explicit Caddy HTTP port.
    pub http_port: Option<u16>,
    /// Explicit Caddy HTTPS port.
    pub https_port: Option<u16>,
    /// Explicit Caddy Admin API address (e.g. `127.0.0.1:2019`).
    pub caddy_admin_addr: Option<String>,
    /// Explicit internal Apache `httpd` port.
    pub apache_port: Option<u16>,
    /// Explicit internal Nginx port.
    pub nginx_port: Option<u16>,
    /// Explicit embedded `*.test` UDP DNS responder bind address (e.g. `127.0.0.1:53535` or `127.0.0.1:0`).
    pub dns_addr: Option<String>,
}

/// Effective runtime paths and network ports used by `phloxd` and its process supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    /// Unix domain socket path bound by the IPC server.
    pub socket_path: PathBuf,
    /// Root Phlox data directory (`~/.phlox`) holding `run/`, `config/`, and `logs/`.
    pub phlox_dir: PathBuf,
    /// SQLite project registry database path.
    pub db_path: PathBuf,
    /// Root directory containing extracted runtimes (`php`, `httpd`, `caddy`).
    pub runtimes_dir: PathBuf,
    /// HTTP port listened on by Caddy.
    pub http_port: u16,
    /// HTTPS port listened on by Caddy.
    pub https_port: u16,
    /// Listen address for Caddy's local Admin API.
    pub caddy_admin_addr: String,
    /// Internal loopback port listened on by Apache `httpd`.
    pub apache_port: u16,
    /// Internal loopback port listened on by Nginx.
    pub nginx_port: u16,
    /// UDP bind address for the embedded `*.test` local DNS responder.
    pub dns_addr: String,
}

impl DaemonConfig {
    /// Resolves [`DaemonConfig`] using explicit CLI/test overrides, then environment variables,
    /// then standard Phlox defaults.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if path resolution fails or a port env var cannot be parsed.
    pub fn resolve(overrides: DaemonConfigOverrides) -> Result<Self, ConfigError> {
        let socket_path = resolve_socket_path(overrides.socket_path)?;
        let phlox_dir = resolve_phlox_dir(overrides.phlox_dir)?;
        let db_path = resolve_db_path(overrides.db_path)?;
        let runtimes_dir = resolve_runtimes_dir(overrides.runtimes_dir)?;

        let http_port = resolve_port(overrides.http_port, PHLOX_HTTP_PORT_ENV, DEFAULT_HTTP_PORT)?;
        let https_port = resolve_port(
            overrides.https_port,
            PHLOX_HTTPS_PORT_ENV,
            DEFAULT_HTTPS_PORT,
        )?;
        let apache_port = resolve_port(
            overrides.apache_port,
            PHLOX_APACHE_PORT_ENV,
            DEFAULT_APACHE_PORT,
        )?;
        let nginx_port = resolve_port(
            overrides.nginx_port,
            PHLOX_NGINX_PORT_ENV,
            DEFAULT_NGINX_PORT,
        )?;
        let caddy_admin_addr = resolve_string(
            overrides.caddy_admin_addr,
            PHLOX_CADDY_ADMIN_ADDR_ENV,
            DEFAULT_CADDY_ADMIN_ADDR,
        );
        let dns_addr = resolve_string(overrides.dns_addr, PHLOX_DNS_ADDR_ENV, DEFAULT_DNS_ADDR);

        Ok(Self {
            socket_path,
            phlox_dir,
            db_path,
            runtimes_dir,
            http_port,
            https_port,
            caddy_admin_addr,
            apache_port,
            nginx_port,
            dns_addr,
        })
    }

    /// Returns the runtime state directory (`<phlox_dir>/run`) for sockets and PID files.
    pub fn run_dir(&self) -> PathBuf {
        run_dir_from_phlox_dir(&self.phlox_dir)
    }

    /// Returns the generated configuration directory (`<phlox_dir>/config`).
    pub fn config_dir(&self) -> PathBuf {
        config_dir_from_phlox_dir(&self.phlox_dir)
    }

    /// Returns the service logs directory (`<phlox_dir>/logs`).
    pub fn logs_dir(&self) -> PathBuf {
        logs_dir_from_phlox_dir(&self.phlox_dir)
    }

    /// Returns the per-project PHP error logs directory (`<phlox_dir>/logs/projects`).
    pub fn project_logs_dir(&self) -> PathBuf {
        project_logs_dir(&self.phlox_dir)
    }

    /// Returns the managed service diagnostic logs directory (`<phlox_dir>/logs/services`).
    pub fn service_logs_dir(&self) -> PathBuf {
        service_logs_dir(&self.phlox_dir)
    }

    /// Returns the `phloxd` daemon diagnostic log path (`<phlox_dir>/logs/services/phloxd.log`).
    pub fn phloxd_log_path(&self) -> PathBuf {
        phloxd_log_path(&self.phlox_dir)
    }

    /// Returns Caddy's persistent data directory (`<phlox_dir>/caddy`).
    pub fn caddy_data_dir(&self) -> PathBuf {
        caddy_data_dir_from_phlox_dir(&self.phlox_dir)
    }

    /// Returns the isolated database data root directory (`<phlox_dir>/data`).
    pub fn data_dir(&self) -> PathBuf {
        data_dir_from_phlox_dir(&self.phlox_dir)
    }

    /// Returns Caddy's local root CA certificate path (`<phlox_dir>/caddy/pki/authorities/local/root.crt`).
    pub fn caddy_local_ca_cert_path(&self) -> PathBuf {
        caddy_local_ca_cert_path(&self.phlox_dir)
    }

    /// Returns the internal loopback upstream address (`127.0.0.1:<apache_port>`) for Caddy.
    pub fn apache_upstream(&self) -> String {
        format!("127.0.0.1:{}", self.apache_port)
    }

    /// Returns the internal loopback upstream address (`127.0.0.1:<nginx_port>`) for Caddy.
    pub fn nginx_upstream(&self) -> String {
        format!("127.0.0.1:{}", self.nginx_port)
    }

    /// Returns the Unix domain socket path bound by `phloxd`.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

/// Resolves a TCP port from explicit override, environment variable, or default.
fn resolve_port(explicit: Option<u16>, env_name: &str, default: u16) -> Result<u16, ConfigError> {
    if let Some(port) = explicit {
        return Ok(port);
    }

    let Some(raw) = std::env::var_os(env_name) else {
        return Ok(default);
    };

    let text = raw.to_string_lossy();
    let trimmed = text.trim();

    if trimmed.is_empty() {
        return Ok(default);
    }

    parse_port(env_name, trimmed)
}

/// Parses a non-zero TCP port number string.
pub fn parse_port(name: &str, value: &str) -> Result<u16, ConfigError> {
    let parsed = value.parse::<u16>().map_err(|_| ConfigError::InvalidPort {
        name: name.to_string(),
        value: value.to_string(),
    })?;

    if parsed == 0 {
        return Err(ConfigError::InvalidPort {
            name: name.to_string(),
            value: value.to_string(),
        });
    }

    Ok(parsed)
}

/// Resolves a string setting from explicit override, environment variable, or default.
fn resolve_string(explicit: Option<String>, env_name: &str, default: &str) -> String {
    if let Some(value) = explicit {
        let trimmed = value.trim();

        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    if let Some(raw) = std::env::var_os(env_name) {
        let text = raw.to_string_lossy();
        let trimmed = text.trim();

        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    default.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_ports_and_rejects_zero_or_garbage() {
        assert_eq!(parse_port("PHLOX_HTTP_PORT", "8080").unwrap(), 8080);
        assert!(parse_port("PHLOX_HTTP_PORT", "0").is_err());
        assert!(parse_port("PHLOX_HTTP_PORT", "abc").is_err());
        assert!(parse_port("PHLOX_HTTP_PORT", "70000").is_err());
    }

    #[test]
    fn resolves_explicit_overrides_without_touching_host_defaults() {
        let config = DaemonConfig::resolve(DaemonConfigOverrides {
            socket_path: Some(PathBuf::from("/tmp/test-phloxd.sock")),
            phlox_dir: Some(PathBuf::from("/tmp/test-phlox-data")),
            db_path: Some(PathBuf::from("/tmp/test-phlox.db")),
            runtimes_dir: Some(PathBuf::from("/tmp/test-runtimes")),
            http_port: Some(18000),
            https_port: Some(18443),
            caddy_admin_addr: Some("127.0.0.1:12019".to_string()),
            apache_port: Some(18080),
            nginx_port: Some(18081),
            dns_addr: Some("127.0.0.1:0".to_string()),
        })
        .expect("resolve explicit config");

        assert_eq!(config.http_port, 18000);
        assert_eq!(config.https_port, 18443);
        assert_eq!(config.caddy_admin_addr, "127.0.0.1:12019");
        assert_eq!(config.dns_addr, "127.0.0.1:0");
        assert_eq!(config.apache_upstream(), "127.0.0.1:18080");
        assert_eq!(config.nginx_upstream(), "127.0.0.1:18081");
        assert_eq!(config.run_dir(), PathBuf::from("/tmp/test-phlox-data/run"));
        assert_eq!(
            config.config_dir(),
            PathBuf::from("/tmp/test-phlox-data/config")
        );
        assert_eq!(
            config.logs_dir(),
            PathBuf::from("/tmp/test-phlox-data/logs")
        );
        assert_eq!(
            config.caddy_data_dir(),
            PathBuf::from("/tmp/test-phlox-data/caddy")
        );
        assert_eq!(
            config.caddy_local_ca_cert_path(),
            PathBuf::from("/tmp/test-phlox-data/caddy/pki/authorities/local/root.crt")
        );
    }
}
