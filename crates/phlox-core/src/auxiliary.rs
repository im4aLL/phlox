//! Domain types and defaults for global toggleable auxiliary services (Mailpit, Valkey, Memcached).

use std::fmt;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::catalog::RuntimeKind;
use crate::paths::runtime_install_dir;

/// Maximum time allowed for a `php -m` probe before terminating the subprocess.
const PHP_MODULES_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Default SMTP port for the managed Mailpit service.
pub const DEFAULT_MAILPIT_SMTP_PORT: u16 = 1025;

/// Default HTTP Web UI port for the managed Mailpit service.
pub const DEFAULT_MAILPIT_HTTP_PORT: u16 = 8025;

/// Default TCP port for the managed Valkey (Redis-compatible) service.
pub const DEFAULT_VALKEY_PORT: u16 = 6379;

/// Default TCP port for the managed Memcached service.
pub const DEFAULT_MEMCACHED_PORT: u16 = 11211;

/// Default memory limit (in MB) for the managed Memcached service.
pub const DEFAULT_MEMCACHED_MEMORY_MB: u32 = 64;

/// Reserved local domain used when exposing Mailpit over HTTPS via Caddy.
pub const MAILPIT_DOMAIN: &str = "mailpit.test";

/// Identifier for a global auxiliary service managed independently of active projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryServiceId {
    /// Mailpit local SMTP catcher and Web UI.
    Mailpit,
    /// Valkey (Redis-compatible) cache and queue service.
    Valkey,
    /// Memcached in-memory object caching service.
    Memcached,
}

impl AuxiliaryServiceId {
    /// All global auxiliary services in display order.
    pub const ALL: [Self; 3] = [Self::Mailpit, Self::Valkey, Self::Memcached];

    /// Returns the canonical lowercase key stored in SQLite and used in IPC/logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mailpit => "mailpit",
            Self::Valkey => "valkey",
            Self::Memcached => "memcached",
        }
    }

    /// Parses a canonical service key into an [`AuxiliaryServiceId`].
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mailpit" => Some(Self::Mailpit),
            "valkey" => Some(Self::Valkey),
            "memcached" => Some(Self::Memcached),
            _ => None,
        }
    }

    /// Returns a human-readable display name for UI labels.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Mailpit => "Mailpit",
            Self::Valkey => "Valkey",
            Self::Memcached => "Memcached",
        }
    }

    /// Maps this auxiliary service to its backing [`RuntimeKind`].
    pub fn runtime_kind(self) -> RuntimeKind {
        match self {
            Self::Mailpit => RuntimeKind::Mailpit,
            Self::Valkey => RuntimeKind::Valkey,
            Self::Memcached => RuntimeKind::Memcached,
        }
    }

    /// Returns the default persisted configuration for this auxiliary service.
    pub fn default_config(self) -> AuxiliaryServiceConfig {
        match self {
            Self::Mailpit => AuxiliaryServiceConfig {
                service_id: self,
                enabled: false,
                autostart: false,
                primary_port: DEFAULT_MAILPIT_SMTP_PORT,
                secondary_port: Some(DEFAULT_MAILPIT_HTTP_PORT),
                expose_https: false,
                memory_mb: None,
            },
            Self::Valkey => AuxiliaryServiceConfig {
                service_id: self,
                enabled: false,
                autostart: false,
                primary_port: DEFAULT_VALKEY_PORT,
                secondary_port: None,
                expose_https: false,
                memory_mb: None,
            },
            Self::Memcached => AuxiliaryServiceConfig {
                service_id: self,
                enabled: false,
                autostart: false,
                primary_port: DEFAULT_MEMCACHED_PORT,
                secondary_port: None,
                expose_https: false,
                memory_mb: Some(DEFAULT_MEMCACHED_MEMORY_MB),
            },
        }
    }
}

impl fmt::Display for AuxiliaryServiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted configuration for a global auxiliary service stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuxiliaryServiceConfig {
    /// Service identifier (e.g. `mailpit`).
    pub service_id: AuxiliaryServiceId,
    /// Whether the user has enabled this service (e.g. PHP `mail()` wiring for Mailpit).
    pub enabled: bool,
    /// Whether `phloxd` should start this service automatically when the daemon launches.
    pub autostart: bool,
    /// Primary TCP port (SMTP port for Mailpit, default `1025`).
    pub primary_port: u16,
    /// Optional secondary TCP port (HTTP Web UI port for Mailpit, default `8025`).
    #[serde(default)]
    pub secondary_port: Option<u16>,
    /// Whether to expose the service's Web UI over local HTTPS via Caddy (`mailpit.test`).
    #[serde(default)]
    pub expose_https: bool,
    /// Optional memory limit in MB (used by Memcached, default `64`).
    #[serde(default)]
    pub memory_mb: Option<u32>,
}

impl AuxiliaryServiceConfig {
    /// Returns the effective SMTP port for Mailpit.
    pub fn smtp_port(&self) -> u16 {
        self.primary_port
    }

    /// Returns the effective HTTP Web UI port for Mailpit.
    pub fn http_port(&self) -> u16 {
        self.secondary_port.unwrap_or(DEFAULT_MAILPIT_HTTP_PORT)
    }

    /// Returns the effective TCP port for Valkey.
    pub fn valkey_port(&self) -> u16 {
        self.primary_port
    }

    /// Returns the effective TCP port for Memcached.
    pub fn memcached_port(&self) -> u16 {
        self.primary_port
    }

    /// Returns the effective memory limit (in MB) for Memcached.
    pub fn memcached_memory_mb(&self) -> u32 {
        self.memory_mb
            .filter(|limit| *limit > 0)
            .unwrap_or(DEFAULT_MEMCACHED_MEMORY_MB)
    }
}

/// Live runtime state of a global auxiliary service managed by `phloxd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryServiceState {
    /// Service is not currently running.
    Stopped,
    /// Service is running and accepting connections.
    Running,
}

/// Runtime status snapshot for a global auxiliary service returned over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuxiliaryServiceStatus {
    /// Service identifier.
    pub service_id: AuxiliaryServiceId,
    /// Current runtime state (`running` or `stopped`).
    pub state: AuxiliaryServiceState,
    /// Installed runtime version string, if present on disk.
    #[serde(default)]
    pub version: Option<String>,
    /// Operating system process ID while running.
    #[serde(default)]
    pub pid: Option<u32>,
    /// Effective primary TCP port (SMTP port for Mailpit).
    pub primary_port: u16,
    /// Effective secondary TCP port (HTTP Web UI port for Mailpit).
    #[serde(default)]
    pub secondary_port: Option<u16>,
    /// Direct local Web UI URL (e.g. `http://127.0.0.1:8025`).
    #[serde(default)]
    pub web_ui_url: Option<String>,
    /// Optional HTTPS proxy URL via Caddy (e.g. `https://mailpit.test`) when enabled.
    #[serde(default)]
    pub https_url: Option<String>,
    /// Whether the service is currently configured to expose HTTPS via Caddy.
    #[serde(default)]
    pub expose_https: bool,
    /// Whether the service is enabled in persisted config.
    #[serde(default)]
    pub enabled: bool,
    /// Whether the service is configured to autostart with `phloxd`.
    #[serde(default)]
    pub autostart: bool,
    /// Configured memory limit in MB when applicable (e.g. Memcached).
    #[serde(default)]
    pub memory_mb: Option<u32>,
    /// Resident memory (RSS) in bytes when running and readable.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// Optional last runtime or port-conflict error message.
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Reports whether an installed PHP runtime has the `memcached` extension loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhpMemcachedStatus {
    /// Installed PHP runtime version string (e.g. `"8.4.23"`).
    pub version: String,
    /// Path to the resolved `php` CLI binary.
    pub binary_path: PathBuf,
    /// Whether `ext-memcached` is loaded according to `php -m`.
    pub has_extension: bool,
}

/// Returns `true` if `php -m` output contains the `memcached` extension.
pub fn parse_php_modules_has_memcached(modules_output: &str) -> bool {
    modules_output
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("memcached"))
}

/// Runs `<binary> -m` with a short timeout and returns `true` if `ext-memcached` is loaded.
pub fn php_binary_has_memcached_extension(binary: &Path) -> bool {
    php_binary_has_memcached_extension_with_timeout(binary, PHP_MODULES_PROBE_TIMEOUT)
}

/// Runs `<binary> -m` bounded by `timeout` and returns `true` if `ext-memcached` is loaded.
fn php_binary_has_memcached_extension_with_timeout(binary: &Path, timeout: Duration) -> bool {
    let mut child = match Command::new(binary)
        .arg("-m")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    };

    if !status.success() {
        return false;
    }

    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }

    parse_php_modules_has_memcached(&stdout)
}

/// Inspects installed PHP runtimes under `runtimes_dir` for `ext-memcached` availability.
pub fn inspect_php_memcached_support(runtimes_dir: &Path) -> Vec<PhpMemcachedStatus> {
    let php_root = runtimes_dir.join(RuntimeKind::Php.as_str());
    let Ok(entries) = fs::read_dir(&php_root) else {
        return Vec::new();
    };

    let mut statuses: Vec<PhpMemcachedStatus> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_dir() {
                return None;
            }
            let version = entry.file_name().to_str()?.to_string();
            if version.starts_with('.') {
                return None;
            }
            let install_dir = runtime_install_dir(runtimes_dir, RuntimeKind::Php.as_str(), &version);
            let binary_path = find_php_cli_binary(&install_dir)?;
            let has_extension = php_binary_has_memcached_extension(&binary_path);
            Some(PhpMemcachedStatus {
                version,
                binary_path,
                has_extension,
            })
        })
        .collect();

    statuses.sort_by(|left, right| left.version.cmp(&right.version));
    statuses
}

/// Locates the `php` CLI executable inside an installed PHP runtime directory.
fn find_php_cli_binary(install_dir: &Path) -> Option<PathBuf> {
    for rel in ["bin/php", "php"] {
        let candidate = install_dir.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}
