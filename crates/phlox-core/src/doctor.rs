//! Built-in Diagnostics / Doctor engine for Phlox.
//!
//! Evaluates local ports (`80`, `443`, `2019`), wildcard `*.test` DNS configuration and UDP
//! responder health, local CA trust (OS + Firefox NSS), `~/.phlox/bin` `PATH` precedence and CLI
//! shims, and daemon/service/log health using injectable inputs so automated tests never touch the
//! host OS or require `sudo`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Read as _;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::auxiliary::{
    inspect_php_memcached_support, AuxiliaryServiceId, AuxiliaryServiceState,
};
use crate::ca_trust::{check_ca_trust_status, CaTrustConfig, CaTrustPlatform};
use crate::config::{DEFAULT_CADDY_ADMIN_ADDR, DEFAULT_HTTPS_PORT, DEFAULT_HTTP_PORT};
use crate::ipc::DaemonStatus;
use crate::logs::{list_log_sources, read_log_tail, LogCategory};
use crate::paths::{
    bin_dir_from_phlox_dir, caddy_local_ca_cert_path, DB_FILE_NAME, PHLOX_RUNTIMES_ENV,
};
use crate::ports::{
    check_caddy_ports, check_mailpit_ports, check_memcached_ports, check_valkey_ports,
    PortCheckOptions, PortConflict,
};
use crate::project::Project;
use crate::registry::ProjectRegistry;
use crate::setup::{check_setup_status, parse_dns_addr, CommandRunner, SetupConfig, SetupPlatform};
use crate::shim::{canonicalize_best_effort, ShimTool};

/// Stable diagnostic check ID for Caddy HTTP, HTTPS, and Admin API ports.
pub const CHECK_ID_PORTS: &str = "ports";

/// Stable diagnostic check ID for wildcard `*.test` OS resolver and embedded DNS responder.
pub const CHECK_ID_WILDCARD_DNS: &str = "wildcard_dns";

/// Stable diagnostic check ID for local Caddy CA trust across OS and Firefox NSS stores.
pub const CHECK_ID_CA_TRUST: &str = "ca_trust";

/// Stable diagnostic check ID for `~/.phlox/bin` `PATH` precedence and CLI shims.
pub const CHECK_ID_PATH_SHIMS: &str = "path_shims";

/// Stable diagnostic check ID for `phloxd`, project path health, and service diagnostic logs.
pub const CHECK_ID_DAEMON_SERVICES: &str = "daemon_services";

/// Default UDP timeout used when probing the embedded `*.test` DNS responder.
pub const DEFAULT_DNS_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum trailing bytes read per service log file when scanning for recent errors.
const LOG_SCAN_MAX_BYTES: usize = 16 * 1024;

/// Maximum trailing lines read per service log file when scanning for recent errors.
const LOG_SCAN_MAX_LINES: usize = 200;

/// Maximum number of recent error excerpts retained per service log.
const MAX_ERRORS_PER_LOG: usize = 3;

/// Maximum total number of recent error excerpts displayed in the daemon/service check details.
const MAX_TOTAL_LOG_ERRORS: usize = 10;

/// Maximum characters preserved for a single log excerpt line.
const MAX_LOG_EXCERPT_CHARS: usize = 160;

/// Maximum time to wait when probing the user's interactive login shell for `PATH`.
#[cfg(unix)]
const SHELL_PATH_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Sentinel prefix framing `PATH` output from an interactive login shell probe.
const SHELL_PATH_START_MARKER: &str = "__PHLOX_PATH_START__";

/// Sentinel suffix framing `PATH` output from an interactive login shell probe.
const SHELL_PATH_END_MARKER: &str = "__PHLOX_PATH_END__";

/// Severity outcome of an individual diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticStatus {
    /// Check passed with no issues detected.
    Pass,
    /// Check detected a non-fatal warning or degraded configuration.
    Warn,
    /// Check detected a broken requirement that prevents normal operation.
    Fail,
}

impl DiagnosticStatus {
    /// Returns a human-readable title-case label (`"Pass"`, `"Warn"`, or `"Fail"`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "Pass",
            Self::Warn => "Warn",
            Self::Fail => "Fail",
        }
    }

    /// Returns a compact uppercase badge label (`"PASS"`, `"WARN"`, or `"FAIL"`).
    pub fn badge(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }

    /// Returns `true` when this status is [`DiagnosticStatus::Pass`].
    pub fn is_pass(self) -> bool {
        matches!(self, Self::Pass)
    }

    /// Returns `true` when this status is [`DiagnosticStatus::Warn`].
    pub fn is_warn(self) -> bool {
        matches!(self, Self::Warn)
    }

    /// Returns `true` when this status is [`DiagnosticStatus::Fail`].
    pub fn is_fail(self) -> bool {
        matches!(self, Self::Fail)
    }
}

/// Structured result of a single Doctor diagnostic check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    /// Stable machine-readable identifier (e.g. `"ports"`, `"wildcard_dns"`).
    pub id: String,
    /// Human-readable check title shown in the UI and reports.
    pub title: String,
    /// Overall severity status for this check.
    pub status: DiagnosticStatus,
    /// Concise single-line summary of the check outcome.
    pub summary: String,
    /// Ordered detail lines for expandable inspection and diagnostic reports.
    pub details: Vec<String>,
    /// Optional actionable fix guidance when `status` is `Warn` or `Fail`.
    pub fix_hint: Option<String>,
}

/// Complete Doctor diagnostic report aggregating all checks and summary counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticReport {
    /// Individual diagnostic checks in display order.
    pub checks: Vec<DiagnosticCheck>,
    /// Number of checks that passed.
    pub pass_count: usize,
    /// Number of checks that reported warnings.
    pub warn_count: usize,
    /// Number of checks that failed.
    pub fail_count: usize,
}

impl DiagnosticReport {
    /// Builds a [`DiagnosticReport`] from an ordered list of [`DiagnosticCheck`] results.
    pub fn from_checks(checks: Vec<DiagnosticCheck>) -> Self {
        let pass_count = checks.iter().filter(|c| c.status.is_pass()).count();
        let warn_count = checks.iter().filter(|c| c.status.is_warn()).count();
        let fail_count = checks.iter().filter(|c| c.status.is_fail()).count();

        Self {
            checks,
            pass_count,
            warn_count,
            fail_count,
        }
    }

    /// Returns the worst severity across all checks (`Fail` > `Warn` > `Pass`).
    pub fn overall_status(&self) -> DiagnosticStatus {
        if self.fail_count > 0 {
            return DiagnosticStatus::Fail;
        }

        if self.warn_count > 0 {
            return DiagnosticStatus::Warn;
        }

        DiagnosticStatus::Pass
    }

    /// Looks up a check by its stable `id`.
    pub fn check_by_id(&self, id: &str) -> Option<&DiagnosticCheck> {
        self.checks.iter().find(|check| check.id == id)
    }

    /// Formats the diagnostic report as Markdown suitable for bug reports and troubleshooting.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Phlox Diagnostic Report");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "- **Overall:** {} ({} pass, {} warn, {} fail)",
            self.overall_status().label(),
            self.pass_count,
            self.warn_count,
            self.fail_count
        );
        let _ = writeln!(
            out,
            "- **Platform:** {} / {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        let _ = writeln!(out);

        for check in &self.checks {
            let _ = writeln!(out, "## [{}] {}", check.status.badge(), check.title);
            let _ = writeln!(out);
            let _ = writeln!(out, "**Summary:** {}", check.summary);

            if !check.details.is_empty() {
                let _ = writeln!(out);
                let _ = writeln!(out, "**Details:**");

                for detail in &check.details {
                    let _ = writeln!(out, "- {detail}");
                }
            }

            if let Some(hint) = &check.fix_hint {
                let _ = writeln!(out);
                let _ = writeln!(out, "**Fix Hint:** {hint}");
            }

            let _ = writeln!(out);
        }

        out
    }

    /// Formats the diagnostic report as plain text for terminals or issue trackers.
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Phlox Diagnostic Report");
        let _ = writeln!(
            out,
            "Overall: {} ({} pass, {} warn, {} fail)",
            self.overall_status().label(),
            self.pass_count,
            self.warn_count,
            self.fail_count
        );
        let _ = writeln!(out);

        for check in &self.checks {
            let _ = writeln!(
                out,
                "[{}] {} - {}",
                check.status.badge(),
                check.title,
                check.summary
            );

            for detail in &check.details {
                let _ = writeln!(out, "  * {detail}");
            }

            if let Some(hint) = &check.fix_hint {
                let _ = writeln!(out, "  Fix: {hint}");
            }

            let _ = writeln!(out);
        }

        out
    }
}

/// Injectable inputs consumed by [`run_doctor`] so diagnostics remain deterministic and isolated.
#[derive(Debug, Clone)]
pub struct DoctorContext {
    /// Effective Phlox data directory (`~/.phlox`).
    pub phlox_dir: PathBuf,
    /// Optional explicit runtimes directory (`~/.phlox/runtimes` or `PHLOX_RUNTIMES_DIR`).
    pub runtimes_dir: Option<PathBuf>,
    /// Filesystem root used for OS resolver and CA trust checks (`/` on host, tempdir in tests).
    pub system_root: PathBuf,
    /// Target OS platform for wildcard DNS setup status checks.
    pub setup_platform: SetupPlatform,
    /// Wildcard DNS and port setup configuration.
    pub setup_config: SetupConfig,
    /// Target OS platform for local CA trust status checks.
    pub ca_platform: CaTrustPlatform,
    /// Local CA trust configuration (cert path, home directory, `certutil` flag).
    pub ca_config: CaTrustConfig,
    /// Configured Caddy HTTP port (default `80`).
    pub http_port: u16,
    /// Configured Caddy HTTPS port (default `443`).
    pub https_port: u16,
    /// Configured Caddy Admin API address (default `"127.0.0.1:2019"`).
    pub caddy_admin_addr: String,
    /// `true` when Phlox's own managed Caddy process is currently running.
    pub caddy_managed_running: bool,
    /// `true` when `phloxd` is currently connected and responding over IPC.
    pub daemon_connected: bool,
    /// Latest [`DaemonStatus`] snapshot returned by `phloxd`, if connected.
    pub daemon_status: Option<DaemonStatus>,
    /// Connection or startup error message when `phloxd` is disconnected.
    pub daemon_error: Option<String>,
    /// Number of projects currently running under `phloxd`.
    pub running_project_count: usize,
    /// Registered Phlox projects checked for filesystem path health.
    pub projects: Vec<Project>,
    /// Effective `PATH` environment variable inspected for `~/.phlox/bin` precedence.
    pub path_env: Option<OsString>,
    /// Whether to execute a live UDP `A` query against the embedded `*.test` DNS responder.
    pub probe_dns_udp: bool,
    /// Read/write timeout used when `probe_dns_udp` is enabled.
    pub dns_probe_timeout: Duration,
}

/// Snapshot of host paths and GUI daemon state used to construct a [`DoctorContext`].
#[derive(Debug, Clone)]
pub struct HostRuntimeSnapshot {
    /// Root Phlox data directory (`~/.phlox`).
    pub phlox_dir: PathBuf,
    /// Current user's home directory.
    pub home_dir: PathBuf,
    /// Whether the GUI is currently connected to `phloxd`.
    pub daemon_connected: bool,
    /// Latest [`DaemonStatus`] snapshot returned by `phloxd`, if connected.
    pub daemon_status: Option<DaemonStatus>,
    /// Connection or startup error message when `phloxd` is disconnected.
    pub daemon_error: Option<String>,
    /// Number of projects currently running under `phloxd`.
    pub running_project_count: usize,
    /// Registered Phlox projects checked for filesystem path health.
    pub projects: Vec<Project>,
    /// Whether NSS `certutil` is available on the host for Firefox CA checks.
    pub certutil_available: bool,
}

impl DoctorContext {
    /// Builds a [`DoctorContext`] from live host paths and current GUI daemon state.
    pub fn from_host_runtime(snapshot: HostRuntimeSnapshot) -> Self {
        let HostRuntimeSnapshot {
            phlox_dir,
            home_dir,
            daemon_connected,
            daemon_status,
            daemon_error,
            running_project_count,
            projects,
            certutil_available,
        } = snapshot;
        let system_root = PathBuf::from("/");
        let setup_platform = SetupPlatform::detect_for_current_os(&system_root);
        let ca_platform = CaTrustPlatform::detect_for_current_os(&system_root);

        let mut setup_config = SetupConfig::default();

        if let Some(listen_addr) = daemon_status
            .as_ref()
            .and_then(|status| status.dns.listen_addr.as_deref())
        {
            if let Some((host, port)) = parse_dns_addr(listen_addr) {
                setup_config.dns_host = host;
                setup_config.dns_port = port;
            }
        }

        let ca_config = CaTrustConfig {
            ca_cert_path: caddy_local_ca_cert_path(&phlox_dir),
            home_dir,
            certutil_available,
        };

        let caddy_managed_running = daemon_connected && running_project_count > 0;

        Self {
            phlox_dir,
            runtimes_dir: std::env::var_os(PHLOX_RUNTIMES_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            system_root,
            setup_platform,
            setup_config,
            ca_platform,
            ca_config,
            http_port: DEFAULT_HTTP_PORT,
            https_port: DEFAULT_HTTPS_PORT,
            caddy_admin_addr: DEFAULT_CADDY_ADMIN_ADDR.to_string(),
            caddy_managed_running,
            daemon_connected,
            daemon_status,
            daemon_error,
            running_project_count,
            projects,
            path_env: resolve_user_shell_path(),
            probe_dns_udp: true,
            dns_probe_timeout: DEFAULT_DNS_PROBE_TIMEOUT,
        }
    }
}

/// Runs all five Phlox diagnostic checks against `ctx` using `runner` for external status probes.
pub fn run_doctor(ctx: &DoctorContext, runner: &dyn CommandRunner) -> DiagnosticReport {
    let checks = vec![
        check_ports(ctx),
        check_wildcard_dns(ctx),
        check_ca_trust(ctx, runner),
        check_path_and_shims(ctx),
        check_daemon_and_services(ctx),
    ];

    DiagnosticReport::from_checks(checks)
}

/// Checks Caddy HTTP (`80`), HTTPS (`443`), and Admin API (`2019`) port availability and conflicts.
pub fn check_ports(ctx: &DoctorContext) -> DiagnosticCheck {
    let mut conflicts: Vec<PortConflict> = ctx
        .daemon_status
        .as_ref()
        .map(|status| status.port_conflicts.clone())
        .unwrap_or_default();

    if !ctx.caddy_managed_running {
        let live_conflicts = check_caddy_ports(
            ctx.http_port,
            ctx.https_port,
            &ctx.caddy_admin_addr,
            PortCheckOptions::ALL,
        );

        for conflict in live_conflicts {
            let already_recorded = conflicts.iter().any(|existing| {
                existing.port == conflict.port && existing.service == conflict.service
            });

            if !already_recorded {
                conflicts.push(conflict);
            }
        }
    }

    let admin_port = parse_admin_port(&ctx.caddy_admin_addr);
    let mut details = vec![
        format!("Configured HTTP port: {}", ctx.http_port),
        format!("Configured HTTPS port: {}", ctx.https_port),
        format!("Configured Caddy Admin API: {}", ctx.caddy_admin_addr),
        format!(
            "Phlox managed Caddy active: {}",
            if ctx.caddy_managed_running {
                "yes"
            } else {
                "no"
            }
        ),
    ];

    let db_path = ctx.phlox_dir.join(DB_FILE_NAME);

    if db_path.is_file() {
        if let Ok(registry) = ProjectRegistry::open(&db_path) {
            if let Ok(mailpit_cfg) =
                registry.get_auxiliary_service_config(AuxiliaryServiceId::Mailpit)
            {
                details.push(format!(
                    "Configured Mailpit ports: SMTP {}, HTTP UI {} (enabled: {})",
                    mailpit_cfg.smtp_port(),
                    mailpit_cfg.http_port(),
                    if mailpit_cfg.enabled { "yes" } else { "no" }
                ));

                if mailpit_cfg.enabled {
                    let managed_mailpit = ctx.daemon_status.as_ref().and_then(|status| {
                        status.auxiliary_services.iter().find(|svc| {
                            svc.service_id == AuxiliaryServiceId::Mailpit
                                && svc.state == AuxiliaryServiceState::Running
                        })
                    });

                    if let Some(running) = managed_mailpit {
                        details.push(format!(
                            "Phlox managed Mailpit active on SMTP {} and HTTP UI {}",
                            running.primary_port,
                            running.secondary_port.unwrap_or(mailpit_cfg.http_port())
                        ));
                    }

                    for conflict in
                        check_mailpit_ports(mailpit_cfg.smtp_port(), mailpit_cfg.http_port())
                    {
                        let owned_by_managed_mailpit = managed_mailpit.is_some_and(|running| {
                            conflict.port == running.primary_port
                                || Some(conflict.port) == running.secondary_port
                        });

                        if owned_by_managed_mailpit {
                            continue;
                        }

                        let already_recorded = conflicts.iter().any(|existing| {
                            existing.port == conflict.port && existing.service == conflict.service
                        });

                        if !already_recorded {
                            conflicts.push(conflict);
                        }
                    }
                }
            }

            if let Ok(valkey_cfg) =
                registry.get_auxiliary_service_config(AuxiliaryServiceId::Valkey)
            {
                details.push(format!(
                    "Configured Valkey port: {} (enabled: {})",
                    valkey_cfg.valkey_port(),
                    if valkey_cfg.enabled { "yes" } else { "no" }
                ));

                if valkey_cfg.enabled {
                    let managed_valkey = ctx.daemon_status.as_ref().and_then(|status| {
                        status.auxiliary_services.iter().find(|svc| {
                            svc.service_id == AuxiliaryServiceId::Valkey
                                && svc.state == AuxiliaryServiceState::Running
                        })
                    });

                    if let Some(running) = managed_valkey {
                        details.push(format!(
                            "Phlox managed Valkey active on 127.0.0.1:{}",
                            running.primary_port
                        ));
                    }

                    for conflict in check_valkey_ports(valkey_cfg.valkey_port()) {
                        let owned_by_managed_valkey = managed_valkey
                            .is_some_and(|running| conflict.port == running.primary_port);

                        if owned_by_managed_valkey {
                            continue;
                        }

                        let already_recorded = conflicts.iter().any(|existing| {
                            existing.port == conflict.port && existing.service == conflict.service
                        });

                        if !already_recorded {
                            conflicts.push(conflict);
                        }
                    }
                }
            }

            if let Ok(memcached_cfg) =
                registry.get_auxiliary_service_config(AuxiliaryServiceId::Memcached)
            {
                details.push(format!(
                    "Configured Memcached port: {} (memory limit: {} MB, enabled: {})",
                    memcached_cfg.memcached_port(),
                    memcached_cfg.memcached_memory_mb(),
                    if memcached_cfg.enabled { "yes" } else { "no" }
                ));

                if memcached_cfg.enabled {
                    let managed_memcached = ctx.daemon_status.as_ref().and_then(|status| {
                        status.auxiliary_services.iter().find(|svc| {
                            svc.service_id == AuxiliaryServiceId::Memcached
                                && svc.state == AuxiliaryServiceState::Running
                        })
                    });

                    if let Some(running) = managed_memcached {
                        details.push(format!(
                            "Phlox managed Memcached active on 127.0.0.1:{}",
                            running.primary_port
                        ));
                    }

                    for conflict in check_memcached_ports(memcached_cfg.memcached_port()) {
                        let owned_by_managed_memcached = managed_memcached
                            .is_some_and(|running| conflict.port == running.primary_port);

                        if owned_by_managed_memcached {
                            continue;
                        }

                        let already_recorded = conflicts.iter().any(|existing| {
                            existing.port == conflict.port && existing.service == conflict.service
                        });

                        if !already_recorded {
                            conflicts.push(conflict);
                        }
                    }
                }
            }
        }
    }

    if !conflicts.is_empty() {
        let occupied_ports: Vec<String> = conflicts
            .iter()
            .map(|conflict| conflict.port.to_string())
            .collect();

        for conflict in &conflicts {
            details.push(conflict.summary());
        }

        let inspect_cmds: Vec<String> = conflicts
            .iter()
            .map(|conflict| format!("lsof -i :{}", conflict.port))
            .collect();

        return DiagnosticCheck {
            id: CHECK_ID_PORTS.to_string(),
            title: format!(
                "Ports ({}, {}, {})",
                ctx.http_port, ctx.https_port, admin_port
            ),
            status: DiagnosticStatus::Fail,
            summary: format!(
                "Port conflict detected on port(s): {}",
                occupied_ports.join(", ")
            ),
            details,
            fix_hint: Some(format!(
                "Stop the conflicting local web server or process occupying these ports. Inspect with: {}",
                inspect_cmds.join(" ; ")
            )),
        };
    }

    let summary = if ctx.caddy_managed_running {
        format!(
            "Ports {}, {}, and {} are actively served by Phlox's managed Caddy proxy.",
            ctx.http_port, ctx.https_port, admin_port
        )
    } else {
        format!(
            "Ports {}, {}, and {} are free and ready for Phlox.",
            ctx.http_port, ctx.https_port, admin_port
        )
    };

    DiagnosticCheck {
        id: CHECK_ID_PORTS.to_string(),
        title: format!(
            "Ports ({}, {}, {})",
            ctx.http_port, ctx.https_port, admin_port
        ),
        status: DiagnosticStatus::Pass,
        summary,
        details,
        fix_hint: None,
    }
}

/// Checks OS wildcard `*.test` resolver setup and embedded `phloxd` UDP DNS responder health.
pub fn check_wildcard_dns(ctx: &DoctorContext) -> DiagnosticCheck {
    let setup = check_setup_status(&ctx.system_root, ctx.setup_platform, &ctx.setup_config);
    let dns_status = ctx.daemon_status.as_ref().map(|status| &status.dns);
    let expected_addr = format!(
        "{}:{}",
        ctx.setup_config.dns_host, ctx.setup_config.dns_port
    );

    let mut details = vec![
        format!("Platform: {}", setup.platform.display_name()),
        format!(
            "OS resolver config path: {}",
            setup.dns_config_path.display()
        ),
        format!(
            "OS resolver configured: {}",
            if setup.wildcard_dns_configured {
                "yes"
            } else {
                "no"
            }
        ),
        format!("Expected DNS responder address: {expected_addr}"),
    ];

    let mut responder_running = false;
    let mut responder_error: Option<String> = None;
    let mut probe_addr: Option<String> = None;

    match dns_status {
        Some(dns) if dns.running => {
            responder_running = true;
            let listen_addr = dns
                .listen_addr
                .clone()
                .unwrap_or_else(|| expected_addr.clone());
            details.push(format!("Embedded DNS responder: running on {listen_addr}"));
            probe_addr = Some(listen_addr);
        }
        Some(dns) => {
            let reason = dns
                .error
                .clone()
                .unwrap_or_else(|| "embedded DNS responder is stopped".to_string());
            details.push(format!("Embedded DNS responder: not running ({reason})"));
            responder_error = Some(reason);
        }
        None => {
            details.push("Embedded DNS responder: unavailable (phloxd not connected)".to_string());
        }
    }

    let mut udp_probe_error: Option<String> = None;

    if ctx.probe_dns_udp {
        if let Some(addr) = &probe_addr {
            match probe_dns_responder(addr, ctx.dns_probe_timeout) {
                Ok(answer) => {
                    details.push(format!("Live UDP DNS probe: OK ({answer})"));
                }
                Err(err) => {
                    details.push(format!("Live UDP DNS probe: failed ({err})"));
                    udp_probe_error = Some(err);
                }
            }
        }
    }

    if !setup.wildcard_dns_configured {
        return DiagnosticCheck {
            id: CHECK_ID_WILDCARD_DNS.to_string(),
            title: "Wildcard *.test DNS".to_string(),
            status: DiagnosticStatus::Fail,
            summary: format!(
                "OS wildcard *.test resolver is not configured ({}).",
                setup.dns_config_path.display()
            ),
            details,
            fix_hint: Some(format!(
                "Open the Projects tab and run One-Time Setup to configure {} for {}.",
                setup.platform.display_name(),
                expected_addr
            )),
        };
    }

    if let Some(err) = responder_error {
        return DiagnosticCheck {
            id: CHECK_ID_WILDCARD_DNS.to_string(),
            title: "Wildcard *.test DNS".to_string(),
            status: DiagnosticStatus::Fail,
            summary: format!("Embedded *.test DNS responder is not running: {err}"),
            details,
            fix_hint: Some(
                "Inspect phloxd.log in the Logs tab and ensure no other process is bound to the Phlox DNS UDP port."
                    .to_string(),
            ),
        };
    }

    if !responder_running {
        return DiagnosticCheck {
            id: CHECK_ID_WILDCARD_DNS.to_string(),
            title: "Wildcard *.test DNS".to_string(),
            status: DiagnosticStatus::Warn,
            summary: "OS *.test resolver is configured, but phloxd is not connected to answer DNS queries."
                .to_string(),
            details,
            fix_hint: Some(
                "Ensure the Phlox sidecar daemon (phloxd) is running so *.test domains resolve to 127.0.0.1."
                    .to_string(),
            ),
        };
    }

    if let Some(err) = udp_probe_error {
        return DiagnosticCheck {
            id: CHECK_ID_WILDCARD_DNS.to_string(),
            title: "Wildcard *.test DNS".to_string(),
            status: DiagnosticStatus::Fail,
            summary: format!("Embedded DNS responder did not answer UDP probe: {err}"),
            details,
            fix_hint: Some(
                "Restart Phlox or check phloxd.log in the Logs tab for DNS responder errors."
                    .to_string(),
            ),
        };
    }

    DiagnosticCheck {
        id: CHECK_ID_WILDCARD_DNS.to_string(),
        title: "Wildcard *.test DNS".to_string(),
        status: DiagnosticStatus::Pass,
        summary: format!(
            "OS *.test resolver configured and embedded DNS responder is healthy on {}.",
            probe_addr.unwrap_or(expected_addr)
        ),
        details,
        fix_hint: None,
    }
}

/// Checks Caddy local root CA existence, OS trust store status, and Firefox NSS trust status.
pub fn check_ca_trust(ctx: &DoctorContext, runner: &dyn CommandRunner) -> DiagnosticCheck {
    let status = check_ca_trust_status(&ctx.system_root, ctx.ca_platform, &ctx.ca_config, runner);

    let firefox_summary = if status.firefox_profiles_found == 0 {
        "no Firefox profiles found".to_string()
    } else if status.firefox_policy_fallback_configured {
        format!(
            "{}/{} profiles trusted via NSS; enterprise policies.json fallback configured",
            status.firefox_profiles_trusted, status.firefox_profiles_found
        )
    } else {
        format!(
            "{}/{} Firefox profiles trusted via NSS (certutil: {})",
            status.firefox_profiles_trusted,
            status.firefox_profiles_found,
            if status.certutil_available {
                "available"
            } else {
                "not installed"
            }
        )
    };

    let details = vec![
        format!("CA certificate path: {}", status.ca_cert_path.display()),
        format!(
            "CA certificate present: {}",
            if status.ca_cert_exists { "yes" } else { "no" }
        ),
        format!(
            "OS trust store ({}): {}",
            status.platform.display_name(),
            if status.os_trusted {
                "trusted"
            } else {
                "not trusted"
            }
        ),
        format!("Firefox NSS trust: {firefox_summary}"),
    ];

    if !status.ca_cert_exists {
        return DiagnosticCheck {
            id: CHECK_ID_CA_TRUST.to_string(),
            title: "Local CA Trust (OS + Firefox NSS)".to_string(),
            status: DiagnosticStatus::Warn,
            summary: "Caddy local root CA certificate has not been generated yet.".to_string(),
            details,
            fix_hint: Some(
                "Start any HTTPS project so Caddy generates its local root CA, then click 'Trust Local CA' in the Projects tab."
                    .to_string(),
            ),
        };
    }

    if !status.os_trusted {
        return DiagnosticCheck {
            id: CHECK_ID_CA_TRUST.to_string(),
            title: "Local CA Trust (OS + Firefox NSS)".to_string(),
            status: DiagnosticStatus::Fail,
            summary: format!(
                "Local CA certificate exists but is not trusted in {}.",
                status.platform.display_name()
            ),
            details,
            fix_hint: Some(
                "Open the Projects tab and click 'Trust Local CA' to install Caddy's root certificate into the OS trust store and Firefox."
                    .to_string(),
            ),
        };
    }

    if !status.is_firefox_ready() {
        return DiagnosticCheck {
            id: CHECK_ID_CA_TRUST.to_string(),
            title: "Local CA Trust (OS + Firefox NSS)".to_string(),
            status: DiagnosticStatus::Warn,
            summary: format!(
                "OS trust store is configured, but {}/{} Firefox profile(s) do not yet trust the local CA.",
                status
                    .firefox_profiles_found
                    .saturating_sub(status.firefox_profiles_trusted),
                status.firefox_profiles_found
            ),
            details,
            fix_hint: Some(
                "Run 'Trust Local CA' in the Projects tab (install NSS `certutil` or allow Firefox enterprise policies.json fallback)."
                    .to_string(),
            ),
        };
    }

    DiagnosticCheck {
        id: CHECK_ID_CA_TRUST.to_string(),
        title: "Local CA Trust (OS + Firefox NSS)".to_string(),
        status: DiagnosticStatus::Pass,
        summary: format!(
            "Local root CA is trusted in {} and ready for Firefox.",
            status.platform.display_name()
        ),
        details,
        fix_hint: None,
    }
}

/// Checks `~/.phlox/bin` presence in `PATH`, precedence ahead of host binaries, and installed shims.
pub fn check_path_and_shims(ctx: &DoctorContext) -> DiagnosticCheck {
    let bin_dir = bin_dir_from_phlox_dir(&ctx.phlox_dir);
    let canonical_bin_dir = canonicalize_best_effort(&bin_dir);
    let path_entries: Vec<PathBuf> = ctx
        .path_env
        .as_deref()
        .map(|raw| std::env::split_paths(raw).collect())
        .unwrap_or_default();

    let bin_dir_index = path_entries
        .iter()
        .position(|entry| paths_match_dir(entry, &bin_dir, &canonical_bin_dir));

    let mut installed_shims = Vec::new();
    let mut missing_shims = Vec::new();

    for tool in ShimTool::ALL {
        let shim_path = bin_dir.join(tool.as_str());

        if is_executable_file(&shim_path) {
            installed_shims.push(tool.as_str());
        } else {
            missing_shims.push(tool.as_str());
        }
    }

    let search_limit = bin_dir_index.unwrap_or(path_entries.len());
    let mut shadowed_tools: Vec<(ShimTool, PathBuf)> = Vec::new();

    for tool in ShimTool::ALL {
        for dir in &path_entries[..search_limit] {
            if paths_match_dir(dir, &bin_dir, &canonical_bin_dir) {
                continue;
            }

            let candidate = dir.join(tool.as_str());

            if is_executable_file(&candidate) {
                shadowed_tools.push((tool, candidate));
                break;
            }
        }
    }

    let mut details = vec![
        format!("Phlox bin directory: {}", bin_dir.display()),
        match bin_dir_index {
            Some(idx) => format!(
                "PATH position: #{} of {} entries",
                idx + 1,
                path_entries.len()
            ),
            None => format!(
                "PATH position: missing ({} PATH entries inspected)",
                path_entries.len()
            ),
        },
        format!(
            "Installed shims ({}/{}): {}",
            installed_shims.len(),
            ShimTool::ALL.len(),
            if installed_shims.is_empty() {
                "none".to_string()
            } else {
                installed_shims.join(", ")
            }
        ),
    ];

    if !missing_shims.is_empty() {
        details.push(format!("Missing shims: {}", missing_shims.join(", ")));
    }

    for (tool, host_path) in &shadowed_tools {
        details.push(format!(
            "Host binary shadows `{}` shim: {}",
            tool.as_str(),
            host_path.display()
        ));
    }

    let shell_fix_hint = format!(
        "Add Phlox shims to the front of PATH in your shell profile (~/.zshrc or ~/.bashrc): `export PATH=\"{}:$PATH\"` (or for fish: `fish_add_path --prepend \"{}\"`), then restart your terminal.",
        bin_dir.display(),
        bin_dir.display()
    );

    if bin_dir_index.is_none() {
        return DiagnosticCheck {
            id: CHECK_ID_PATH_SHIMS.to_string(),
            title: "~/.phlox/bin PATH Precedence & Shims".to_string(),
            status: DiagnosticStatus::Fail,
            summary: format!(
                "{} is not present in PATH; CLI shims will not intercept project commands.",
                bin_dir.display()
            ),
            details,
            fix_hint: Some(shell_fix_hint),
        };
    }

    if !shadowed_tools.is_empty() {
        let shadowed_names: Vec<&str> = shadowed_tools
            .iter()
            .map(|(tool, _)| tool.as_str())
            .collect();

        return DiagnosticCheck {
            id: CHECK_ID_PATH_SHIMS.to_string(),
            title: "~/.phlox/bin PATH Precedence & Shims".to_string(),
            status: DiagnosticStatus::Warn,
            summary: format!(
                "PATH precedence issue: host {} binary appears before {}.",
                shadowed_names.join(", "),
                bin_dir.display()
            ),
            details,
            fix_hint: Some(shell_fix_hint),
        };
    }

    if !missing_shims.is_empty() {
        return DiagnosticCheck {
            id: CHECK_ID_PATH_SHIMS.to_string(),
            title: "~/.phlox/bin PATH Precedence & Shims".to_string(),
            status: DiagnosticStatus::Warn,
            summary: format!(
                "PATH precedence is valid, but {} shim(s) are missing from {}.",
                missing_shims.len(),
                bin_dir.display()
            ),
            details,
            fix_hint: Some(format!(
                "Reinstall CLI shims into {} (missing: {}).",
                bin_dir.display(),
                missing_shims.join(", ")
            )),
        };
    }

    DiagnosticCheck {
        id: CHECK_ID_PATH_SHIMS.to_string(),
        title: "~/.phlox/bin PATH Precedence & Shims".to_string(),
        status: DiagnosticStatus::Pass,
        summary: format!(
            "{} precedes host binaries in PATH and all {} CLI shims are installed.",
            bin_dir.display(),
            ShimTool::ALL.len()
        ),
        details,
        fix_hint: None,
    }
}

/// Checks `phloxd` connectivity, running project count, project directory health, and service logs.
pub fn check_daemon_and_services(ctx: &DoctorContext) -> DiagnosticCheck {
    let mut details = Vec::new();

    if ctx.daemon_connected {
        if let Some(status) = &ctx.daemon_status {
            details.push(format!(
                "phloxd: connected (PID {}, uptime {}s, v{})",
                status.pid, status.uptime_secs, status.version
            ));

            let recovery = &status.startup_recovery;

            if recovery.terminated_orphans > 0
                || recovery.removed_stale_pid_files > 0
                || recovery.removed_stale_sockets > 0
            {
                details.push(format!(
                    "Startup recovery cleaned {} orphan(s), {} stale PID file(s), {} stale socket(s)",
                    recovery.terminated_orphans,
                    recovery.removed_stale_pid_files,
                    recovery.removed_stale_sockets
                ));
            }
        } else {
            details.push("phloxd: connected".to_string());
        }
    } else {
        let err_text = ctx
            .daemon_error
            .as_deref()
            .unwrap_or("no active IPC connection");
        details.push(format!("phloxd: disconnected ({err_text})"));
    }

    details.push(format!(
        "Projects: {} running / {} registered",
        ctx.running_project_count,
        ctx.projects.len()
    ));

    let mut missing_projects = Vec::new();

    for project in &ctx.projects {
        let health = project.check_path_health();

        if !health.is_available() {
            let reason = health
                .detail_message()
                .unwrap_or_else(|| "directory unavailable".to_string());
            missing_projects.push(format!("{} ({}): {reason}", project.name, project.domain));
        }
    }

    for missing in &missing_projects {
        details.push(format!("Missing project path: {missing}"));
    }

    let log_findings = scan_service_logs(&ctx.phlox_dir);

    if log_findings.scanned_logs > 0 {
        details.push(format!(
            "Service logs scanned: {} file(s), {} recent error(s), {} recent warning(s)",
            log_findings.scanned_logs,
            log_findings.errors.len(),
            log_findings.warnings.len()
        ));
    } else {
        details.push("Service logs scanned: no service log files written yet".to_string());
    }

    for excerpt in &log_findings.errors {
        details.push(format!("Log error: {excerpt}"));
    }

    for excerpt in &log_findings.warnings {
        details.push(format!("Log warning: {excerpt}"));
    }

    let effective_runtimes_dir = ctx
        .runtimes_dir
        .clone()
        .unwrap_or_else(|| ctx.phlox_dir.join("runtimes"));
    let php_memcached = inspect_php_memcached_support(&effective_runtimes_dir);
    let memcached_enabled_or_running = is_memcached_enabled_or_running(ctx);
    let mut memcached_ext_missing = false;
    if !php_memcached.is_empty() {
        let with_ext: Vec<&str> = php_memcached
            .iter()
            .filter(|s| s.has_extension)
            .map(|s| s.version.as_str())
            .collect();
        let without_ext: Vec<&str> = php_memcached
            .iter()
            .filter(|s| !s.has_extension)
            .map(|s| s.version.as_str())
            .collect();

        if with_ext.is_empty() {
            memcached_ext_missing = true;
            details.push(format!(
                "PHP ext-memcached: not loaded in any installed PHP runtime ({}). Upstream static-php-cli/bulk omits ext-memcached; install a Phlox +memcached PHP variant or custom PHP build in Runtimes for new Memcached().",
                without_ext.join(", ")
            ));
        } else if without_ext.is_empty() {
            details.push(format!(
                "PHP ext-memcached: loaded in all installed PHP runtimes ({}).",
                with_ext.join(", ")
            ));
        } else {
            details.push(format!(
                "PHP ext-memcached: loaded in [{}], missing in [{}]. Install a Phlox +memcached PHP variant or custom PHP build for versions that require ext-memcached.",
                with_ext.join(", "),
                without_ext.join(", ")
            ));
        }
    }

    if !ctx.daemon_connected {
        let err_suffix = ctx
            .daemon_error
            .as_deref()
            .map(|err| format!(": {err}"))
            .unwrap_or_default();

        return DiagnosticCheck {
            id: CHECK_ID_DAEMON_SERVICES.to_string(),
            title: "Daemon & Service Health / Logs".to_string(),
            status: DiagnosticStatus::Fail,
            summary: format!("phloxd daemon is not connected{err_suffix}"),
            details,
            fix_hint: Some(
                "Restart Phlox to respawn phloxd, or open the Logs tab to inspect phloxd.log."
                    .to_string(),
            ),
        };
    }

    let warn_memcached_ext = memcached_enabled_or_running && memcached_ext_missing;
    if !missing_projects.is_empty() || !log_findings.errors.is_empty() || warn_memcached_ext {
        let mut issues = Vec::new();

        if !missing_projects.is_empty() {
            issues.push(format!(
                "{} project directory issue(s)",
                missing_projects.len()
            ));
        }

        if !log_findings.errors.is_empty() {
            issues.push(format!(
                "{} recent service log error(s)",
                log_findings.errors.len()
            ));
        }

        if warn_memcached_ext {
            issues.push("no installed PHP runtime has ext-memcached loaded".to_string());
        }

        let fix_hint = if warn_memcached_ext && missing_projects.is_empty() && log_findings.errors.is_empty() {
            "Install a Phlox +memcached PHP variant or custom PHP build with ext-memcached in Runtimes, or disable Memcached in Services."
        } else if warn_memcached_ext {
            "Open the Logs tab to inspect recent service errors, verify missing project folders, and install a Phlox +memcached PHP variant or custom PHP build in Runtimes."
        } else {
            "Open the Logs tab to inspect recent service errors, and verify any missing project folders or mounted drives."
        };

        return DiagnosticCheck {
            id: CHECK_ID_DAEMON_SERVICES.to_string(),
            title: "Daemon & Service Health / Logs".to_string(),
            status: DiagnosticStatus::Warn,
            summary: format!(
                "phloxd is connected ({} running), with {}.",
                ctx.running_project_count,
                issues.join(" and ")
            ),
            details,
            fix_hint: Some(fix_hint.to_string()),
        };
    }

    DiagnosticCheck {
        id: CHECK_ID_DAEMON_SERVICES.to_string(),
        title: "Daemon & Service Health / Logs".to_string(),
        status: DiagnosticStatus::Pass,
        summary: format!(
            "phloxd is healthy ({} running project(s)), all project directories exist, and no recent service log errors were found.",
            ctx.running_project_count
        ),
        details,
        fix_hint: None,
    }
}

/// Returns `true` if Memcached is currently running under `phloxd` or enabled in SQLite.
fn is_memcached_enabled_or_running(ctx: &DoctorContext) -> bool {
    if ctx.daemon_status.as_ref().is_some_and(|status| {
        status.auxiliary_services.iter().any(|svc| {
            svc.service_id == AuxiliaryServiceId::Memcached
                && (svc.enabled || svc.state == AuxiliaryServiceState::Running)
        })
    }) {
        return true;
    }

    let db_path = ctx.phlox_dir.join(DB_FILE_NAME);
    if !db_path.is_file() {
        return false;
    }

    ProjectRegistry::open(&db_path)
        .ok()
        .and_then(|registry| {
            registry
                .get_auxiliary_service_config(AuxiliaryServiceId::Memcached)
                .ok()
        })
        .is_some_and(|cfg| cfg.enabled)
}

/// Sends a live RFC 1035 UDP `A` query for `phlox-doctor.test` to `addr` and verifies a valid reply.
///
/// # Errors
///
/// Returns a human-readable error string if binding, sending, receiving, or validating the DNS
/// response fails.
pub fn probe_dns_responder(addr: &str, timeout: Duration) -> Result<String, String> {
    let socket = UdpSocket::bind("127.0.0.1:0")
        .map_err(|err| format!("failed to bind probe UDP socket: {err}"))?;

    socket
        .set_read_timeout(Some(timeout))
        .map_err(|err| format!("failed to configure UDP read timeout: {err}"))?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(|err| format!("failed to configure UDP write timeout: {err}"))?;

    let tx_id: u16 = 0x5048;
    let query = build_test_a_query(tx_id, "phlox-doctor.test");

    socket
        .send_to(&query, addr)
        .map_err(|err| format!("failed to send DNS query to {addr}: {err}"))?;

    let mut buf = [0u8; 512];
    let (len, _) = socket
        .recv_from(&mut buf)
        .map_err(|err| format!("no UDP DNS response from {addr}: {err}"))?;

    if len < 12 {
        return Err(format!("truncated DNS response ({len} bytes) from {addr}"));
    }

    let resp_id = u16::from_be_bytes([buf[0], buf[1]]);

    if resp_id != tx_id {
        return Err(format!(
            "DNS transaction ID mismatch (expected 0x{tx_id:04x}, got 0x{resp_id:04x})"
        ));
    }

    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    let is_response = (flags & 0x8000) != 0;
    let rcode = flags & 0x000F;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]);

    if !is_response || rcode != 0 || ancount == 0 {
        return Err(format!(
            "unexpected DNS reply from {addr} (qr={is_response}, rcode={rcode}, answers={ancount})"
        ));
    }

    Ok(format!("phlox-doctor.test answered ({ancount} record(s))"))
}

/// Aggregated findings from scanning service diagnostic log files under `<phlox_dir>/logs/services`.
#[derive(Debug, Default)]
struct ServiceLogFindings {
    scanned_logs: usize,
    errors: Vec<String>,
    warnings: Vec<String>,
}

/// Scans existing service log files under `phlox_dir` for recent error and warning lines.
fn scan_service_logs(phlox_dir: &Path) -> ServiceLogFindings {
    let sources = list_log_sources(phlox_dir, &[]);
    let mut findings = ServiceLogFindings::default();
    let mut seen_errors = BTreeSet::new();

    for source in sources {
        if source.category != LogCategory::Service || !source.exists {
            continue;
        }

        findings.scanned_logs += 1;

        let Ok(tail) = read_log_tail(&source.path, LOG_SCAN_MAX_BYTES, LOG_SCAN_MAX_LINES) else {
            continue;
        };

        let mut errors_for_log = 0usize;
        let mut warnings_for_log = 0usize;

        for line in tail.content.lines().rev() {
            let trimmed = line.trim();

            if trimmed.is_empty() {
                continue;
            }

            if is_error_log_line(trimmed) {
                if errors_for_log < MAX_ERRORS_PER_LOG
                    && findings.errors.len() < MAX_TOTAL_LOG_ERRORS
                {
                    let formatted = format!(
                        "{}.log: {}",
                        source.id,
                        truncate_excerpt(trimmed, MAX_LOG_EXCERPT_CHARS)
                    );

                    if seen_errors.insert(formatted.clone()) {
                        findings.errors.push(formatted);
                        errors_for_log += 1;
                    }
                }
            } else if is_warning_log_line(trimmed)
                && warnings_for_log < MAX_ERRORS_PER_LOG
                && findings.warnings.len() < MAX_TOTAL_LOG_ERRORS
            {
                findings.warnings.push(format!(
                    "{}.log: {}",
                    source.id,
                    truncate_excerpt(trimmed, MAX_LOG_EXCERPT_CHARS)
                ));
                warnings_for_log += 1;
            }
        }
    }

    findings
}

/// Returns `true` if a service log line appears to describe an error or fatal failure.
fn is_error_log_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();

    lower.contains("error")
        || lower.contains("fatal")
        || lower.contains("panic")
        || lower.contains("emerg")
        || lower.contains("crit")
        || lower.contains("alert")
        || lower.contains("failed")
}

/// Returns `true` if a service log line appears to describe a warning.
fn is_warning_log_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();

    lower.contains("warn")
}

/// Truncates a single log line excerpt cleanly without splitting UTF-8 code points.
fn truncate_excerpt(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();

    if count <= max_chars {
        return text.to_string();
    }

    let prefix: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

/// Extracts the TCP port from `caddy_admin_addr` (falling back to `2019`).
fn parse_admin_port(addr: &str) -> u16 {
    let stripped = addr
        .trim()
        .trim_start_matches("http://")
        .trim_end_matches('/');

    parse_dns_addr(stripped)
        .map(|(_, port)| port)
        .unwrap_or(2019)
}

/// Builds a minimal RFC 1035 UDP `A` query packet for `domain` with transaction ID `tx_id`.
fn build_test_a_query(tx_id: u16, domain: &str) -> Vec<u8> {
    let mut packet = Vec::with_capacity(64);
    packet.extend_from_slice(&tx_id.to_be_bytes());
    packet.extend_from_slice(&0x0100u16.to_be_bytes()); // standard query, RD=1
    packet.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    packet.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    packet.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    packet.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0

    for label in domain.trim_end_matches('.').split('.') {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }

    packet.push(0); // root label
    packet.extend_from_slice(&1u16.to_be_bytes()); // QTYPE=A
    packet.extend_from_slice(&1u16.to_be_bytes()); // QCLASS=IN
    packet
}

/// Returns `true` when `candidate` refers to the same directory as `target` or `canonical_target`.
fn paths_match_dir(candidate: &Path, target: &Path, canonical_target: &Path) -> bool {
    if candidate == target {
        return true;
    }

    canonicalize_best_effort(candidate) == canonical_target
}

/// Returns `true` if `path` exists as a regular file and has execute permissions on Unix.
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };

    if !meta.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves the user's interactive login shell `PATH`, falling back to this process's `PATH`.
///
/// Desktop bundles (such as macOS `.app` launches via LaunchServices) inherit a minimal system
/// `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`) that does not source `~/.zshrc`, `~/.bashrc`, or
/// `config.fish`. Probing the user's login shell ensures Doctor inspects the same `PATH` a user
/// gets in their terminal.
pub fn resolve_user_shell_path() -> Option<OsString> {
    #[cfg(unix)]
    {
        if let Some(shell_path) = probe_interactive_login_shell_path() {
            return Some(shell_path);
        }
    }

    std::env::var_os("PATH")
}

/// Spawns the user's configured Unix shell as an interactive login shell to capture its `PATH`.
#[cfg(unix)]
fn probe_interactive_login_shell_path() -> Option<OsString> {
    let shell = default_user_shell();
    probe_shell_path_with_timeout(&shell, SHELL_PATH_PROBE_TIMEOUT)
}

/// Determines the shell executable to probe for the user's terminal `PATH`.
#[cfg(unix)]
fn default_user_shell() -> PathBuf {
    if let Some(shell) = std::env::var_os("SHELL") {
        if !shell.is_empty() {
            return PathBuf::from(shell);
        }
    }

    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/bin/zsh")
    }

    #[cfg(not(target_os = "macos"))]
    {
        PathBuf::from("/bin/sh")
    }
}

/// Runs `shell` with interactive login flags and extracts the sentinel-framed `PATH` within `timeout`.
#[cfg(unix)]
fn probe_shell_path_with_timeout(shell: &Path, timeout: Duration) -> Option<OsString> {
    let shell_name = shell
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();

    let script = if shell_name == "fish" {
        format!("printf '{SHELL_PATH_START_MARKER}%s{SHELL_PATH_END_MARKER}' (string join : $PATH)")
    } else {
        format!("printf '{SHELL_PATH_START_MARKER}%s{SHELL_PATH_END_MARKER}' \"$PATH\"")
    };

    let mut child = Command::new(shell)
        .args(["-i", "-l", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }

    let mut stdout = String::new();
    child.stdout.take()?.read_to_string(&mut stdout).ok()?;
    extract_marked_path(&stdout)
}

/// Extracts a non-empty `PATH` value framed between [`SHELL_PATH_START_MARKER`] and
/// [`SHELL_PATH_END_MARKER`], ignoring any banner or MOTD text emitted by shell rc files.
fn extract_marked_path(output: &str) -> Option<OsString> {
    let start = output.rfind(SHELL_PATH_START_MARKER)? + SHELL_PATH_START_MARKER.len();
    let tail = &output[start..];
    let end = tail.find(SHELL_PATH_END_MARKER)?;
    let value = tail[..end].trim();

    if value.is_empty() {
        return None;
    }

    Some(OsString::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::thread;

    use crate::ipc::{DnsResponderStatus, StartupRecoverySummary};
    use crate::paths::service_log_path;
    use crate::setup::{apply_setup_plan_to_root, build_setup_plan, SetupError};

    /// Lightweight RAII temporary directory helper avoiding external dev-dependencies.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        /// Creates a unique directory inside `std::env::temp_dir()`.
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(1);
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let path =
                std::env::temp_dir().join(format!("phlox-doctor-test-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }

        /// Returns the filesystem path of this temporary directory.
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Configurable fake [`CommandRunner`] for deterministic CA trust checks in tests.
    struct FakeRunner {
        succeed: bool,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, _args: &[String]) -> Result<(), SetupError> {
            if self.succeed {
                return Ok(());
            }

            Err(SetupError::CommandFailed {
                program: program.to_string(),
                code: Some(1),
                stderr: "untrusted".to_string(),
            })
        }
    }

    /// Writes an executable placeholder file at `path`.
    fn write_executable(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }

        fs::write(path, "#!/bin/sh\nexit 0\n").expect("write executable");
        let mut perms = fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("chmod +x");
    }

    /// Starts a tiny ephemeral UDP responder that replies with a valid RFC 1035 `A` answer.
    fn start_mock_dns_responder() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let socket = UdpSocket::bind("127.0.0.1:0").expect("bind mock DNS UDP socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(25)))
            .expect("set read timeout");
        let addr = socket.local_addr().expect("local addr").to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut buf = [0u8; 512];

            while !worker_stop.load(Ordering::SeqCst) {
                if let Ok((len, peer)) = socket.recv_from(&mut buf) {
                    if len < 12 {
                        continue;
                    }

                    let mut reply = Vec::with_capacity(len + 16);
                    reply.extend_from_slice(&buf[0..2]); // tx id
                    reply.extend_from_slice(&0x8180u16.to_be_bytes()); // response, NOERROR
                    reply.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
                    reply.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
                    reply.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
                    reply.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0
                    reply.extend_from_slice(&buf[12..len]); // question section
                    reply.extend_from_slice(&[0xC0, 0x0C]); // pointer to question name
                    reply.extend_from_slice(&1u16.to_be_bytes()); // TYPE=A
                    reply.extend_from_slice(&1u16.to_be_bytes()); // CLASS=IN
                    reply.extend_from_slice(&60u32.to_be_bytes()); // TTL
                    reply.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
                    reply.extend_from_slice(&[127, 0, 0, 1]); // RDATA
                    let _ = socket.send_to(&reply, peer);
                }
            }
        });

        (addr, stop, handle)
    }

    /// Reserves a currently free local ephemeral TCP port by binding and immediately dropping.
    fn free_ephemeral_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        listener.local_addr().expect("local addr").port()
    }

    /// Builds a healthy [`DoctorContext`] rooted inside `temp` with free ports and mock DNS.
    fn build_healthy_context(temp: &TempDir, dns_addr: &str) -> DoctorContext {
        let phlox_dir = temp.path().join(".phlox");
        let system_root = temp.path().join("sysroot");
        let home_dir = temp.path().join("home");
        let host_bin = temp.path().join("host-bin");
        let project_root = temp.path().join("my-app");

        fs::create_dir_all(&phlox_dir).expect("create phlox dir");
        fs::create_dir_all(&system_root).expect("create sysroot");
        fs::create_dir_all(&home_dir).expect("create home dir");
        fs::create_dir_all(&project_root).expect("create project root");

        // Install all 4 shims in `<temp>/.phlox/bin`.
        let bin_dir = bin_dir_from_phlox_dir(&phlox_dir);

        for tool in ShimTool::ALL {
            write_executable(&bin_dir.join(tool.as_str()));
        }

        // Also place a host `php` in `host_bin`, which appears AFTER `bin_dir` in PATH.
        write_executable(&host_bin.join("php"));

        let path_env = std::env::join_paths([&bin_dir, &host_bin]).expect("join PATH");

        // Configure wildcard DNS under injectable `system_root`.
        let (dns_host, dns_port) = parse_dns_addr(dns_addr).expect("parse mock dns addr");
        let setup_platform = SetupPlatform::MacOs;
        let setup_config = SetupConfig {
            dns_host,
            dns_port,
            ..SetupConfig::default()
        };
        let plan = build_setup_plan(setup_platform, &setup_config);
        apply_setup_plan_to_root(&system_root, &plan, &FakeRunner { succeed: true })
            .expect("apply setup plan to tempdir");

        // Provision a valid Caddy CA cert file.
        let ca_cert_path = caddy_local_ca_cert_path(&phlox_dir);
        fs::create_dir_all(ca_cert_path.parent().unwrap()).expect("create ca dir");
        fs::write(
            &ca_cert_path,
            "-----BEGIN CERTIFICATE-----\nMIIBFAKECERT\n-----END CERTIFICATE-----\n",
        )
        .expect("write mock CA cert");

        let ca_config = CaTrustConfig {
            ca_cert_path,
            home_dir,
            certutil_available: true,
        };

        // Write a clean service log with no errors.
        let phloxd_log = service_log_path(&phlox_dir, "phloxd");
        fs::create_dir_all(phloxd_log.parent().unwrap()).expect("create service logs dir");
        fs::write(&phloxd_log, "2026-12-06 INFO phloxd started cleanly\n")
            .expect("write clean phloxd log");

        let http_port = free_ephemeral_port();
        let https_port = free_ephemeral_port();
        let admin_port = free_ephemeral_port();

        let project = Project {
            id: 1,
            name: "My App".to_string(),
            slug: "my-app".to_string(),
            root_path: project_root,
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            composer_version: None,
            web_server: crate::project::WebServer::Apache,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            domain: "my-app.test".to_string(),
            protocol: "https".to_string(),
            created_at: 1,
            updated_at: 1,
        };

        let daemon_status = DaemonStatus {
            pid: 4242,
            uptime_secs: 120,
            version: "0.1.0".to_string(),
            socket_path: phlox_dir.join("run/phloxd.sock").display().to_string(),
            dns: DnsResponderStatus {
                running: true,
                listen_addr: Some(dns_addr.to_string()),
                error: None,
            },
            port_conflicts: Vec::new(),
            startup_recovery: StartupRecoverySummary::default(),
            memory_bytes: None,
            auxiliary_services: Vec::new(),
        };

        DoctorContext {
            phlox_dir,
            runtimes_dir: None,
            system_root,
            setup_platform,
            setup_config,
            ca_platform: CaTrustPlatform::MacOs,
            ca_config,
            http_port,
            https_port,
            caddy_admin_addr: format!("127.0.0.1:{admin_port}"),
            caddy_managed_running: false,
            daemon_connected: true,
            daemon_status: Some(daemon_status),
            daemon_error: None,
            running_project_count: 1,
            projects: vec![project],
            path_env: Some(path_env),
            probe_dns_udp: true,
            dns_probe_timeout: Duration::from_millis(250),
        }
    }

    #[test]
    fn clean_healthy_setup_returns_all_pass_checks_and_formats_reports() {
        let temp = TempDir::new();
        let (dns_addr, stop_dns, dns_handle) = start_mock_dns_responder();
        let ctx = build_healthy_context(&temp, &dns_addr);

        let report = run_doctor(&ctx, &FakeRunner { succeed: true });

        stop_dns.store(true, Ordering::SeqCst);
        let _ = dns_handle.join();

        assert_eq!(report.checks.len(), 5);
        assert_eq!(report.pass_count, 5, "report: {report:#?}");
        assert_eq!(report.warn_count, 0);
        assert_eq!(report.fail_count, 0);
        assert_eq!(report.overall_status(), DiagnosticStatus::Pass);

        for check in &report.checks {
            assert_eq!(check.status, DiagnosticStatus::Pass, "check: {check:#?}");
            assert!(check.fix_hint.is_none());
        }

        let markdown = report.to_markdown();
        assert!(markdown.contains("# Phlox Diagnostic Report"));
        assert!(markdown.contains("**Overall:** Pass (5 pass, 0 warn, 0 fail)"));
        assert!(markdown.contains("## [PASS] Wildcard *.test DNS"));

        let plain = report.to_plain_text();
        assert!(plain.contains("Overall: Pass (5 pass, 0 warn, 0 fail)"));
        assert!(plain.contains("[PASS] Daemon & Service Health / Logs"));
    }

    #[test]
    fn detects_occupied_port_and_distinguishes_managed_caddy() {
        let temp = TempDir::new();
        let (dns_addr, stop_dns, dns_handle) = start_mock_dns_responder();
        let mut ctx = build_healthy_context(&temp, &dns_addr);

        let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
        ctx.http_port = blocker.local_addr().unwrap().port();
        ctx.caddy_managed_running = false;

        let fail_check = check_ports(&ctx);
        assert_eq!(fail_check.status, DiagnosticStatus::Fail);
        assert!(fail_check.summary.contains(&ctx.http_port.to_string()));
        assert!(fail_check
            .fix_hint
            .as_deref()
            .unwrap()
            .contains(&format!("lsof -i :{}", ctx.http_port)));

        // When Phlox's own managed Caddy is running and daemon reports no external conflicts,
        // the check passes instead of falsely flagging Phlox's own listener.
        ctx.caddy_managed_running = true;
        let managed_check = check_ports(&ctx);
        assert_eq!(managed_check.status, DiagnosticStatus::Pass);
        assert!(managed_check.summary.contains("managed Caddy"));

        drop(blocker);
        stop_dns.store(true, Ordering::SeqCst);
        let _ = dns_handle.join();
    }

    #[test]
    fn detects_missing_path_entry_and_host_precedence_shadowing() {
        let temp = TempDir::new();
        let (dns_addr, stop_dns, dns_handle) = start_mock_dns_responder();
        let mut ctx = build_healthy_context(&temp, &dns_addr);
        let bin_dir = bin_dir_from_phlox_dir(&ctx.phlox_dir);
        let host_bin = temp.path().join("host-bin");

        // Case 1: `~/.phlox/bin` missing from PATH entirely -> Fail.
        ctx.path_env = Some(std::env::join_paths([&host_bin]).expect("join PATH"));
        let missing_check = check_path_and_shims(&ctx);
        assert_eq!(missing_check.status, DiagnosticStatus::Fail);
        assert!(missing_check.summary.contains("not present in PATH"));
        assert!(missing_check
            .fix_hint
            .as_deref()
            .unwrap()
            .contains("export PATH="));

        // Case 2: `~/.phlox/bin` present, but AFTER `host_bin` which contains `php` -> Warn.
        ctx.path_env = Some(std::env::join_paths([&host_bin, &bin_dir]).expect("join PATH"));
        let shadowed_check = check_path_and_shims(&ctx);
        assert_eq!(shadowed_check.status, DiagnosticStatus::Warn);
        assert!(shadowed_check.summary.contains("precedence"));
        assert!(shadowed_check.summary.contains("php"));
        assert!(shadowed_check
            .details
            .iter()
            .any(|line| line.contains("shadows `php`")));

        // Case 3: `~/.phlox/bin` first, but missing `composer` shim -> Warn.
        ctx.path_env = Some(std::env::join_paths([&bin_dir, &host_bin]).expect("join PATH"));
        fs::remove_file(bin_dir.join("composer")).expect("remove composer shim");
        let missing_shim_check = check_path_and_shims(&ctx);
        assert_eq!(missing_shim_check.status, DiagnosticStatus::Warn);
        assert!(missing_shim_check
            .details
            .iter()
            .any(|line| line.contains("Missing shims: composer")));

        stop_dns.store(true, Ordering::SeqCst);
        let _ = dns_handle.join();
    }

    #[test]
    fn detects_broken_dns_missing_ca_trust_disconnected_daemon_and_log_errors() {
        let temp = TempDir::new();
        let (dns_addr, stop_dns, dns_handle) = start_mock_dns_responder();
        let mut ctx = build_healthy_context(&temp, &dns_addr);

        // Break wildcard DNS by pointing at an empty sysroot.
        let empty_root = temp.path().join("empty-sysroot");
        fs::create_dir_all(&empty_root).expect("create empty sysroot");
        ctx.system_root = empty_root;

        let dns_check = check_wildcard_dns(&ctx);
        assert_eq!(dns_check.status, DiagnosticStatus::Fail);
        assert!(dns_check.fix_hint.is_some());

        // Break CA trust: runner reports OS keychain untrusted -> Fail.
        let untrusted_ca = check_ca_trust(&ctx, &FakeRunner { succeed: false });
        assert_eq!(untrusted_ca.status, DiagnosticStatus::Fail);
        assert!(untrusted_ca.summary.contains("not trusted"));

        // Missing CA cert file -> Warn.
        fs::remove_file(&ctx.ca_config.ca_cert_path).expect("remove CA cert");
        let missing_ca = check_ca_trust(&ctx, &FakeRunner { succeed: true });
        assert_eq!(missing_ca.status, DiagnosticStatus::Warn);
        assert!(missing_ca.summary.contains("not been generated"));

        // Connected daemon + missing project dir + service log error -> Warn.
        fs::remove_dir_all(&ctx.projects[0].root_path).expect("remove project dir");
        let caddy_log = service_log_path(&ctx.phlox_dir, "caddy");
        fs::write(&caddy_log, "2026-12-06 ERROR failed to bind port 80\n")
            .expect("write caddy error log");

        let degraded_services = check_daemon_and_services(&ctx);
        assert_eq!(degraded_services.status, DiagnosticStatus::Warn);
        assert!(degraded_services
            .details
            .iter()
            .any(|line| line.contains("Missing project path:")));
        assert!(degraded_services
            .details
            .iter()
            .any(|line| line.contains("caddy.log:")));
        assert!(degraded_services
            .fix_hint
            .as_deref()
            .unwrap()
            .contains("Logs tab"));

        // Disconnected daemon -> Fail.
        ctx.daemon_connected = false;
        ctx.daemon_status = None;
        ctx.daemon_error = Some("connection refused".to_string());
        let disconnected = check_daemon_and_services(&ctx);
        assert_eq!(disconnected.status, DiagnosticStatus::Fail);
        assert!(disconnected.summary.contains("connection refused"));

        stop_dns.store(true, Ordering::SeqCst);
        let _ = dns_handle.join();
    }

    #[test]
    fn extract_marked_path_ignores_rc_banners_and_rejects_empty_values() {
        let noisy = format!(
            "Welcome to zsh!\n{SHELL_PATH_START_MARKER}/Users/dev/.phlox/bin:/usr/bin{SHELL_PATH_END_MARKER}\ngoodbye\n"
        );
        assert_eq!(
            extract_marked_path(&noisy),
            Some(OsString::from("/Users/dev/.phlox/bin:/usr/bin"))
        );

        let empty = format!("{SHELL_PATH_START_MARKER}   {SHELL_PATH_END_MARKER}");
        assert_eq!(extract_marked_path(&empty), None);
        assert_eq!(extract_marked_path("no markers here"), None);
    }

    #[cfg(unix)]
    #[test]
    fn probe_shell_path_with_timeout_captures_custom_shell_path_and_enforces_timeout() {
        let temp = TempDir::new();
        let fake_shell = temp.path().join("fake-shell");
        fs::write(
            &fake_shell,
            format!(
                "#!/bin/sh\necho 'banner noise'\nprintf '{SHELL_PATH_START_MARKER}/custom/.phlox/bin:/usr/bin{SHELL_PATH_END_MARKER}'\n"
            ),
        )
        .expect("write fake shell");
        let mut perms = fs::metadata(&fake_shell).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_shell, perms).expect("chmod fake shell");

        assert_eq!(
            probe_shell_path_with_timeout(&fake_shell, Duration::from_secs(2)),
            Some(OsString::from("/custom/.phlox/bin:/usr/bin"))
        );

        let slow_shell = temp.path().join("slow-shell");
        fs::write(&slow_shell, "#!/bin/sh\nsleep 5\n").expect("write slow shell");
        let mut perms = fs::metadata(&slow_shell).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&slow_shell, perms).expect("chmod slow shell");

        assert_eq!(
            probe_shell_path_with_timeout(&slow_shell, Duration::from_millis(80)),
            None
        );
    }
}
