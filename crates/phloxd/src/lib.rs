//! Library surface for `phloxd`, exposed for integration testing and reuse.

pub mod caddy_client;
pub mod config;
pub mod process;
pub mod server;
pub mod supervisor;

pub use caddy_client::{CaddyAdminClient, CaddyApiError};
pub use config::{
    parse_port, ConfigError, DaemonConfig, DaemonConfigOverrides, PHLOX_APACHE_PORT_ENV,
    PHLOX_CADDY_ADMIN_ADDR_ENV, PHLOX_HTTPS_PORT_ENV, PHLOX_HTTP_PORT_ENV,
};
pub use server::{DaemonError, DaemonServer};
pub use supervisor::{ProcessSupervisor, SupervisorError};
