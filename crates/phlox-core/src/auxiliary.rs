//! Domain types and defaults for global toggleable auxiliary services (starting with Mailpit).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::catalog::RuntimeKind;

/// Default SMTP port for the managed Mailpit service.
pub const DEFAULT_MAILPIT_SMTP_PORT: u16 = 1025;

/// Default HTTP Web UI port for the managed Mailpit service.
pub const DEFAULT_MAILPIT_HTTP_PORT: u16 = 8025;

/// Default TCP port for the managed Valkey (Redis-compatible) service.
pub const DEFAULT_VALKEY_PORT: u16 = 6379;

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
}

impl AuxiliaryServiceId {
    /// All global auxiliary services in display order.
    pub const ALL: [Self; 2] = [Self::Mailpit, Self::Valkey];

    /// Returns the canonical lowercase key stored in SQLite and used in IPC/logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mailpit => "mailpit",
            Self::Valkey => "valkey",
        }
    }

    /// Parses a canonical service key into an [`AuxiliaryServiceId`].
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mailpit" => Some(Self::Mailpit),
            "valkey" => Some(Self::Valkey),
            _ => None,
        }
    }

    /// Returns a human-readable display name for UI labels.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Mailpit => "Mailpit",
            Self::Valkey => "Valkey",
        }
    }

    /// Maps this auxiliary service to its backing [`RuntimeKind`].
    pub fn runtime_kind(self) -> RuntimeKind {
        match self {
            Self::Mailpit => RuntimeKind::Mailpit,
            Self::Valkey => RuntimeKind::Valkey,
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
            },
            Self::Valkey => AuxiliaryServiceConfig {
                service_id: self,
                enabled: false,
                autostart: false,
                primary_port: DEFAULT_VALKEY_PORT,
                secondary_port: None,
                expose_https: false,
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
    /// Resident memory (RSS) in bytes when running and readable.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    /// Optional last runtime or port-conflict error message.
    #[serde(default)]
    pub last_error: Option<String>,
}
