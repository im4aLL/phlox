//! TCP port conflict detection for Caddy HTTP, HTTPS, and Admin API ports.

use std::io::ErrorKind;
use std::net::TcpListener;

use serde::{Deserialize, Serialize};

use crate::setup::parse_dns_addr;

/// Structured report describing a local TCP port already occupied by another process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortConflict {
    /// Human-readable service name that requires the port (e.g. `"Caddy HTTP"`).
    pub service: String,
    /// Host or IP address checked (e.g. `"127.0.0.1"` or `"0.0.0.0"`).
    pub host: String,
    /// TCP port number that is currently occupied.
    pub port: u16,
    /// Underlying OS error description (e.g. `"Address already in use"`).
    pub detail: String,
    /// Actionable troubleshooting guidance for the user.
    pub guidance: String,
}

impl PortConflict {
    /// Formats a concise, actionable single-line summary suitable for error banners and logs.
    pub fn summary(&self) -> String {
        format!(
            "Port {} ({}) is already in use on {}: {}. {}",
            self.port, self.service, self.host, self.detail, self.guidance
        )
    }
}

/// Flags controlling which Caddy ports are probed during a conflict check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortCheckOptions {
    /// Whether to probe Caddy's configured HTTP port (default `80`).
    pub check_http: bool,
    /// Whether to probe Caddy's configured HTTPS port (default `443`).
    pub check_https: bool,
    /// Whether to probe Caddy's configured Admin API port (default `2019`).
    pub check_admin: bool,
}

impl PortCheckOptions {
    /// Probes all three Caddy ports (HTTP, HTTPS, and Admin API).
    pub const ALL: Self = Self {
        check_http: true,
        check_https: true,
        check_admin: true,
    };
}

/// Checks whether a local TCP port is occupied by another process.
///
/// When `check_wildcard` is `true`, probes both `host` (typically `127.0.0.1`) and `0.0.0.0`
/// so listeners bound exclusively to loopback or to all interfaces are detected reliably on
/// both macOS and Linux. Only `ErrorKind::AddrInUse` is reported as a port conflict.
pub fn probe_port_conflict(
    service: &str,
    host: &str,
    port: u16,
    check_wildcard: bool,
) -> Option<PortConflict> {
    if let Err(err) = TcpListener::bind((host, port)) {
        if err.kind() == ErrorKind::AddrInUse {
            return Some(build_conflict(service, host, port, &err));
        }

        return None;
    }

    if check_wildcard && host != "0.0.0.0" {
        if let Err(err) = TcpListener::bind(("0.0.0.0", port)) {
            if err.kind() == ErrorKind::AddrInUse {
                return Some(build_conflict(service, "0.0.0.0", port, &err));
            }
        }
    }

    None
}

/// Probes Caddy's configured HTTP, HTTPS, and Admin API ports according to `options`.
pub fn check_caddy_ports(
    http_port: u16,
    https_port: u16,
    caddy_admin_addr: &str,
    options: PortCheckOptions,
) -> Vec<PortConflict> {
    let mut conflicts = Vec::new();

    if options.check_http {
        if let Some(conflict) = probe_port_conflict("Caddy HTTP", "127.0.0.1", http_port, true) {
            conflicts.push(conflict);
        }
    }

    if options.check_https {
        if let Some(conflict) = probe_port_conflict("Caddy HTTPS", "127.0.0.1", https_port, true) {
            conflicts.push(conflict);
        }
    }

    if options.check_admin {
        let (admin_host, admin_port) = parse_admin_host_port(caddy_admin_addr);

        if let Some(conflict) =
            probe_port_conflict("Caddy Admin API", &admin_host, admin_port, false)
        {
            conflicts.push(conflict);
        }
    }

    conflicts
}

/// Probes Mailpit's configured SMTP and HTTP Web UI ports on `127.0.0.1`.
pub fn check_mailpit_ports(smtp_port: u16, http_port: u16) -> Vec<PortConflict> {
    let mut conflicts = Vec::new();

    if let Some(conflict) = probe_port_conflict("Mailpit SMTP", "127.0.0.1", smtp_port, true) {
        conflicts.push(conflict);
    }

    if let Some(conflict) = probe_port_conflict("Mailpit HTTP UI", "127.0.0.1", http_port, true) {
        conflicts.push(conflict);
    }

    conflicts
}

/// Probes Valkey's configured TCP port on `127.0.0.1`.
pub fn check_valkey_ports(port: u16) -> Vec<PortConflict> {
    let mut conflicts = Vec::new();

    if let Some(conflict) = probe_port_conflict("Valkey", "127.0.0.1", port, true) {
        conflicts.push(conflict);
    }

    conflicts
}

/// Probes Memcached's configured TCP port on `127.0.0.1`.
pub fn check_memcached_ports(port: u16) -> Vec<PortConflict> {
    let mut conflicts = Vec::new();

    if let Some(conflict) = probe_port_conflict("Memcached", "127.0.0.1", port, true) {
        conflicts.push(conflict);
    }

    conflicts
}

/// Probes Nginx's internal loopback TCP port on `127.0.0.1`.
pub fn check_nginx_port(port: u16) -> Option<PortConflict> {
    probe_port_conflict("Nginx", "127.0.0.1", port, false)
}

/// Parses `caddy_admin_addr` (with optional `http://` prefix) into `(host, port)`.
fn parse_admin_host_port(addr: &str) -> (String, u16) {
    let stripped = addr
        .trim()
        .trim_start_matches("http://")
        .trim_end_matches('/');

    if let Some((host, port)) = parse_dns_addr(stripped) {
        let normalized_host = if host.eq_ignore_ascii_case("localhost") {
            "127.0.0.1".to_string()
        } else {
            host
        };

        return (normalized_host, port);
    }

    ("127.0.0.1".to_string(), 2019)
}

/// Constructs an actionable [`PortConflict`] from an `AddrInUse` I/O error.
fn build_conflict(service: &str, host: &str, port: u16, err: &std::io::Error) -> PortConflict {
    let guidance = match service {
        "Caddy Admin API" => format!(
            "Another Caddy instance or process is occupying port {port}. Inspect it with `lsof -i :{port}` and stop the conflicting process."
        ),
        "Mailpit SMTP" | "Mailpit HTTP UI" => format!(
            "Another process (such as a system or Homebrew Mailpit instance) is occupying port {port}. Inspect it with `lsof -i :{port}`, stop the conflicting process, or change Mailpit's port in Settings."
        ),
        "Valkey" => format!(
            "Another process (such as a system or Homebrew Valkey or Redis instance) is occupying port {port}. Inspect it with `lsof -i :{port}`, stop the conflicting process, change Valkey's port in Services settings, or leave Phlox Valkey off."
        ),
        "Memcached" => format!(
            "Another process (such as a system or Homebrew Memcached instance) is occupying port {port}. Inspect it with `lsof -i :{port}`, stop the conflicting process, change Memcached's port in Services settings, or leave Phlox Memcached off."
        ),
        "Nginx" => format!(
            "Another process is occupying Phlox's internal Nginx loopback port {port}. Inspect it with `lsof -i :{port}` and stop the conflicting process or override PHLOX_NGINX_PORT."
        ),
        _ => format!(
            "Another local web server (such as Apache, Nginx, Caddy, or Docker) is occupying port {port}. Inspect it with `lsof -i :{port}` and stop it before starting Phlox sites."
        ),
    };

    PortConflict {
        service: service.to_string(),
        host: host.to_string(),
        port,
        detail: err.to_string(),
        guidance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_occupied_http_https_and_admin_ports_and_passes_free_ports() {
        let http_blocker = TcpListener::bind("127.0.0.1:0").expect("bind dummy HTTP listener");
        let https_blocker = TcpListener::bind("127.0.0.1:0").expect("bind dummy HTTPS listener");
        let admin_blocker = TcpListener::bind("127.0.0.1:0").expect("bind dummy Admin listener");

        let http_port = http_blocker.local_addr().unwrap().port();
        let https_port = https_blocker.local_addr().unwrap().port();
        let admin_port = admin_blocker.local_addr().unwrap().port();
        let admin_addr = format!("127.0.0.1:{admin_port}");

        let conflicts =
            check_caddy_ports(http_port, https_port, &admin_addr, PortCheckOptions::ALL);

        assert_eq!(conflicts.len(), 3);
        assert_eq!(conflicts[0].service, "Caddy HTTP");
        assert_eq!(conflicts[0].port, http_port);
        assert!(conflicts[0].summary().contains(&http_port.to_string()));
        assert_eq!(conflicts[1].service, "Caddy HTTPS");
        assert_eq!(conflicts[1].port, https_port);
        assert_eq!(conflicts[2].service, "Caddy Admin API");
        assert_eq!(conflicts[2].port, admin_port);

        drop(http_blocker);
        drop(https_blocker);
        drop(admin_blocker);

        let cleared = check_caddy_ports(http_port, https_port, &admin_addr, PortCheckOptions::ALL);
        assert!(cleared.is_empty());
    }
}
