//! Library surface for `phloxd`, exposed for integration testing and reuse.

pub mod caddy_client;
pub mod config;
pub mod dns;
pub mod mailpit;
pub mod memcached;
pub mod mysql;
pub mod postgres;
pub mod process;
pub mod recovery;
pub mod server;
pub mod supervisor;
pub mod valkey;

pub use caddy_client::{CaddyAdminClient, CaddyApiError};
pub use config::{
    parse_port, ConfigError, DaemonConfig, DaemonConfigOverrides, PHLOX_APACHE_PORT_ENV,
    PHLOX_CADDY_ADMIN_ADDR_ENV, PHLOX_DNS_ADDR_ENV, PHLOX_HTTPS_PORT_ENV, PHLOX_HTTP_PORT_ENV,
};
pub use dns::{
    build_dns_response, is_wildcard_test_domain, DnsError, DnsResponder, QCLASS_ANY, QCLASS_IN,
    QTYPE_A, QTYPE_AAAA, RCODE_NOERROR, RCODE_REFUSED,
};
pub use recovery::{
    cmdline_matches_tracked_record, process_cmdline, recover_orphaned_state, tracked_pid_path,
    write_tracked_pid_file, TrackedProcessRecord, PHLOX_PID_MARKER, TRACKED_PID_SUFFIX,
};
pub use server::{DaemonError, DaemonServer};
pub use supervisor::{ProcessSupervisor, SupervisorError};
