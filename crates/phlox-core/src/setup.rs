//! One-time privileged setup planner, status verifier, and injectable command runner for
//! wildcard `*.test` DNS and port `80`/`443` binding on macOS and Linux.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::config::{DEFAULT_HTTPS_PORT, DEFAULT_HTTP_PORT};

/// Default loopback host bound by the embedded `phloxd` DNS responder.
pub const DEFAULT_DNS_HOST: &str = "127.0.0.1";

/// Default UDP port bound by the embedded `phloxd` DNS responder.
pub const DEFAULT_DNS_PORT: u16 = 53535;

/// Default `host:port` address bound by the embedded `phloxd` DNS responder.
pub const DEFAULT_DNS_ADDR: &str = "127.0.0.1:53535";

/// Relative path (from filesystem root `/`) for the macOS `/etc/resolver/test` file.
pub const MACOS_RESOLVER_REL_PATH: &str = "etc/resolver/test";

/// Relative path (from filesystem root `/`) for the `systemd-resolved` drop-in config.
pub const LINUX_SYSTEMD_RESOLVED_REL_PATH: &str = "etc/systemd/resolved.conf.d/phlox.conf";

/// Relative path (from filesystem root `/`) for the NetworkManager `dnsmasq` config.
pub const LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH: &str = "etc/NetworkManager/dnsmasq.d/phlox.conf";

/// Supported Linux DNS resolver integration backends for `*.test` forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxDnsBackend {
    /// `systemd-resolved` drop-in under `/etc/systemd/resolved.conf.d/phlox.conf`.
    SystemdResolved,
    /// NetworkManager `dnsmasq` plugin config under `/etc/NetworkManager/dnsmasq.d/phlox.conf`.
    NetworkManagerDnsmasq,
}

/// Target operating system platform for one-time privileged setup planning and verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupPlatform {
    /// macOS `/etc/resolver/test` configuration.
    MacOs,
    /// Linux resolver configuration using the selected [`LinuxDnsBackend`].
    Linux(LinuxDnsBackend),
}

impl SetupPlatform {
    /// Detects the active host [`SetupPlatform`] using `root` to inspect Linux resolver layouts.
    pub fn detect_for_current_os(root: &Path) -> Self {
        if cfg!(target_os = "macos") {
            return Self::MacOs;
        }

        Self::Linux(Self::detect_linux_backend(root))
    }

    /// Detects the preferred [`LinuxDnsBackend`] by inspecting resolver directories under `root`.
    ///
    /// Prefers `systemd-resolved` when `/etc/systemd/resolved.conf` or `/etc/systemd/resolved.conf.d`
    /// exists, otherwise selects NetworkManager `dnsmasq` if `/etc/NetworkManager/dnsmasq.d` exists,
    /// falling back to `systemd-resolved`.
    pub fn detect_linux_backend(root: &Path) -> LinuxDnsBackend {
        let systemd_conf = root.join("etc/systemd/resolved.conf");
        let systemd_dropin_dir = root.join("etc/systemd/resolved.conf.d");

        if systemd_conf.exists() || systemd_dropin_dir.exists() {
            return LinuxDnsBackend::SystemdResolved;
        }

        let nm_dnsmasq_dir = root.join("etc/NetworkManager/dnsmasq.d");

        if nm_dnsmasq_dir.exists() {
            return LinuxDnsBackend::NetworkManagerDnsmasq;
        }

        LinuxDnsBackend::SystemdResolved
    }

    /// Returns the filesystem-root-relative path of the wildcard DNS configuration file.
    pub fn dns_config_relative_path(&self) -> &'static str {
        match self {
            Self::MacOs => MACOS_RESOLVER_REL_PATH,
            Self::Linux(LinuxDnsBackend::SystemdResolved) => LINUX_SYSTEMD_RESOLVED_REL_PATH,
            Self::Linux(LinuxDnsBackend::NetworkManagerDnsmasq) => {
                LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH
            }
        }
    }

    /// Returns a human-readable platform label suitable for UI status messages.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::MacOs => "macOS (/etc/resolver/test)",
            Self::Linux(LinuxDnsBackend::SystemdResolved) => "Linux (systemd-resolved)",
            Self::Linux(LinuxDnsBackend::NetworkManagerDnsmasq) => {
                "Linux (NetworkManager dnsmasq)"
            }
        }
    }
}

/// Parameters controlling generated one-time privileged setup configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupConfig {
    /// Loopback IP address where `phloxd`'s embedded DNS responder listens.
    pub dns_host: String,
    /// Loopback UDP port where `phloxd`'s embedded DNS responder listens.
    pub dns_port: u16,
    /// Optional path to the managed Caddy binary (used on Linux for `setcap`).
    pub caddy_binary: Option<PathBuf>,
    /// Target HTTP port (default `80`).
    pub http_port: u16,
    /// Target HTTPS port (default `443`).
    pub https_port: u16,
}

impl Default for SetupConfig {
    fn default() -> Self {
        Self {
            dns_host: DEFAULT_DNS_HOST.to_string(),
            dns_port: DEFAULT_DNS_PORT,
            caddy_binary: None,
            http_port: DEFAULT_HTTP_PORT,
            https_port: DEFAULT_HTTPS_PORT,
        }
    }
}

/// A single system configuration file to write during one-time privileged setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFileSpec {
    /// Path relative to the filesystem root `/` (e.g. `etc/resolver/test`).
    pub relative_path: PathBuf,
    /// Exact UTF-8 contents to write.
    pub contents: String,
    /// Human-readable description of the file's purpose.
    pub description: String,
}

impl SetupFileSpec {
    /// Returns the absolute target path rooted at `/` (e.g. `/etc/resolver/test`).
    pub fn absolute_path(&self) -> PathBuf {
        Path::new("/").join(&self.relative_path)
    }

    /// Returns the target path rooted under an injectable `root` directory.
    pub fn path_under(&self, root: &Path) -> PathBuf {
        root.join(&self.relative_path)
    }
}

/// A single privileged shell command to run as part of one-time setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegedCommand {
    /// Executable name or path (e.g. `"systemctl"`, `"setcap"`, `"osascript"`).
    pub program: String,
    /// Ordered command arguments.
    pub args: Vec<String>,
    /// Human-readable description of what the command does.
    pub description: String,
}

/// Complete, inspectable one-time privileged setup plan for a [`SetupPlatform`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupPlan {
    /// Target platform this plan was generated for.
    pub platform: SetupPlatform,
    /// Configuration files to create or update.
    pub files: Vec<SetupFileSpec>,
    /// Post-write system commands to reload DNS or grant port binding capabilities.
    pub commands: Vec<PrivilegedCommand>,
    /// Platform-specific explanation of how ports `80`/`443` binding is handled.
    pub port_binding_note: String,
}

impl SetupPlan {
    /// Renders the plan as a POSIX shell script suitable for privileged execution or user preview.
    pub fn render_shell_script(&self) -> String {
        let mut script = String::from("set -e\n");

        for file in &self.files {
            let target = file.absolute_path();

            if let Some(parent) = target.parent() {
                let _ = writeln!(script, "mkdir -p {}", shell_quote(&parent.display().to_string()));
            }

            let _ = writeln!(
                script,
                "cat <<'PHLOX_EOF' > {}\n{}PHLOX_EOF",
                shell_quote(&target.display().to_string()),
                file.contents
            );
        }

        for cmd in &self.commands {
            let mut parts = Vec::with_capacity(cmd.args.len() + 1);
            parts.push(shell_quote(&cmd.program));

            for arg in &cmd.args {
                parts.push(shell_quote(arg));
            }

            let _ = writeln!(script, "{}", parts.join(" "));
        }

        script
    }
}

/// Observed status of one-time wildcard DNS and port binding setup on the host (or test root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupStatus {
    /// Platform evaluated for this status check.
    pub platform: SetupPlatform,
    /// `true` when the platform's wildcard `*.test` resolver config matches the expected address.
    pub wildcard_dns_configured: bool,
    /// Full path checked for wildcard `*.test` DNS configuration.
    pub dns_config_path: PathBuf,
    /// Platform-specific guidance or status note for ports `80`/`443` binding.
    pub port_binding_note: String,
    /// `true` on Linux when `setcap` is required on the Caddy binary for ports `80`/`443`.
    pub requires_caddy_setcap: bool,
}

impl SetupStatus {
    /// Returns `true` when wildcard `*.test` DNS is already configured.
    pub fn is_dns_ready(&self) -> bool {
        self.wildcard_dns_configured
    }
}

/// Errors returned while applying or executing a [`SetupPlan`].
#[derive(Debug, Error)]
pub enum SetupError {
    /// Creating a target directory failed.
    #[error("failed to create setup directory {path}: {source}")]
    CreateDir {
        /// Directory path that could not be created.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Writing a setup configuration file failed.
    #[error("failed to write setup file {path}: {source}")]
    WriteFile {
        /// File path that could not be written.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Spawning a system command failed.
    #[error("failed to execute `{program}`: {source}")]
    CommandSpawn {
        /// Executable name that failed to spawn.
        program: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A system command exited with a non-zero status code.
    #[error("command `{program}` failed (exit code {code:?}): {stderr}")]
    CommandFailed {
        /// Executable name that failed.
        program: String,
        /// Process exit code, if available.
        code: Option<i32>,
        /// Captured standard error text.
        stderr: String,
    },
}

/// Abstraction over external OS command execution so privileged setup flows remain unit-testable.
pub trait CommandRunner {
    /// Executes `program` with `args` and returns `Ok(())` on zero exit status.
    ///
    /// # Errors
    ///
    /// Returns [`SetupError::CommandSpawn`] or [`SetupError::CommandFailed`] if execution fails.
    fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError>;
}

/// Real OS [`CommandRunner`] backed by [`std::process::Command`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|source| SetupError::CommandSpawn {
                program: program.to_string(),
                source,
            })?;

        if output.status.success() {
            return Ok(());
        }

        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

        Err(SetupError::CommandFailed {
            program: program.to_string(),
            code: output.status.code(),
            stderr,
        })
    }
}

/// Parses a `host:port` DNS listen address string into `(host, port)`.
pub fn parse_dns_addr(addr: &str) -> Option<(String, u16)> {
    let trimmed = addr.trim();
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;

    if host.is_empty() || port == 0 {
        return None;
    }

    Some((host.to_string(), port))
}

/// Renders the macOS `/etc/resolver/test` configuration pointing `*.test` to `dns_host:dns_port`.
pub fn render_macos_resolver_config(dns_host: &str, dns_port: u16) -> String {
    format!(
        "# Managed by Phlox - wildcard *.test local DNS\nnameserver {dns_host}\nport {dns_port}\n"
    )
}

/// Renders the Linux `systemd-resolved` drop-in file (`/etc/systemd/resolved.conf.d/phlox.conf`).
pub fn render_systemd_resolved_config(dns_host: &str, dns_port: u16) -> String {
    format!(
        "# Managed by Phlox - wildcard *.test local DNS\n[Resolve]\nDNS={dns_host}:{dns_port}\nDomains=~test\n"
    )
}

/// Renders the Linux NetworkManager `dnsmasq` config (`/etc/NetworkManager/dnsmasq.d/phlox.conf`).
pub fn render_network_manager_dnsmasq_config(dns_host: &str, dns_port: u16) -> String {
    format!(
        "# Managed by Phlox - wildcard *.test local DNS\nserver=/test/{dns_host}#{dns_port}\n"
    )
}

/// Builds the complete [`SetupPlan`] for `platform` and `config`.
pub fn build_setup_plan(platform: SetupPlatform, config: &SetupConfig) -> SetupPlan {
    match platform {
        SetupPlatform::MacOs => build_macos_setup_plan(config),
        SetupPlatform::Linux(backend) => build_linux_setup_plan(backend, config),
    }
}

/// Builds the macOS one-time setup plan (`/etc/resolver/test` and port `80`/`443` guidance).
fn build_macos_setup_plan(config: &SetupConfig) -> SetupPlan {
    let resolver_file = SetupFileSpec {
        relative_path: PathBuf::from(MACOS_RESOLVER_REL_PATH),
        contents: render_macos_resolver_config(&config.dns_host, config.dns_port),
        description: "Configure macOS mDNSResponder to route *.test queries to Phlox DNS"
            .to_string(),
    };

    let port_binding_note = format!(
        "macOS allows unprivileged loopback binding on ports {}/{} by default on modern releases; if another service occupies those ports or macOS restricts low ports, stop the conflicting service or use a privileged launchd/pf forwarder.",
        config.http_port, config.https_port
    );

    SetupPlan {
        platform: SetupPlatform::MacOs,
        files: vec![resolver_file],
        commands: Vec::new(),
        port_binding_note,
    }
}

/// Builds the Linux one-time setup plan (`systemd-resolved` or NetworkManager + Caddy `setcap`).
fn build_linux_setup_plan(backend: LinuxDnsBackend, config: &SetupConfig) -> SetupPlan {
    let (file, reload_cmd) = match backend {
        LinuxDnsBackend::SystemdResolved => (
            SetupFileSpec {
                relative_path: PathBuf::from(LINUX_SYSTEMD_RESOLVED_REL_PATH),
                contents: render_systemd_resolved_config(&config.dns_host, config.dns_port),
                description: "Configure systemd-resolved to route ~test queries to Phlox DNS"
                    .to_string(),
            },
            PrivilegedCommand {
                program: "systemctl".to_string(),
                args: vec!["restart".to_string(), "systemd-resolved".to_string()],
                description: "Restart systemd-resolved to apply *.test DNS drop-in".to_string(),
            },
        ),
        LinuxDnsBackend::NetworkManagerDnsmasq => (
            SetupFileSpec {
                relative_path: PathBuf::from(LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH),
                contents: render_network_manager_dnsmasq_config(&config.dns_host, config.dns_port),
                description:
                    "Configure NetworkManager dnsmasq to route /test/ queries to Phlox DNS"
                        .to_string(),
            },
            PrivilegedCommand {
                program: "systemctl".to_string(),
                args: vec!["reload".to_string(), "NetworkManager".to_string()],
                description: "Reload NetworkManager to apply *.test dnsmasq config".to_string(),
            },
        ),
    };

    let mut commands = vec![reload_cmd];

    let port_binding_note = if let Some(caddy_path) = &config.caddy_binary {
        commands.push(PrivilegedCommand {
            program: "setcap".to_string(),
            args: vec![
                "cap_net_bind_service=+ep".to_string(),
                caddy_path.display().to_string(),
            ],
            description: format!(
                "Grant cap_net_bind_service to Caddy ({}) for ports {}/{}",
                caddy_path.display(),
                config.http_port,
                config.https_port
            ),
        });

        format!(
            "Linux grants cap_net_bind_service=+ep to {} via setcap so Caddy can bind ports {}/{} without running as root.",
            caddy_path.display(),
            config.http_port,
            config.https_port
        )
    } else {
        format!(
            "Install the Caddy runtime first, then run setcap 'cap_net_bind_service=+ep' on the Caddy binary to allow binding ports {}/{}.",
            config.http_port, config.https_port
        )
    };

    SetupPlan {
        platform: SetupPlatform::Linux(backend),
        files: vec![file],
        commands,
        port_binding_note,
    }
}

/// Checks whether wildcard `*.test` DNS is configured under `root` for `platform` and `dns_host:dns_port`.
pub fn is_wildcard_dns_configured(
    root: &Path,
    platform: SetupPlatform,
    dns_host: &str,
    dns_port: u16,
) -> bool {
    let config_path = root.join(platform.dns_config_relative_path());

    let Ok(contents) = fs::read_to_string(&config_path) else {
        return false;
    };

    match platform {
        SetupPlatform::MacOs => has_macos_resolver_entries(&contents, dns_host, dns_port),
        SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved) => {
            has_systemd_resolved_entries(&contents, dns_host, dns_port)
        }
        SetupPlatform::Linux(LinuxDnsBackend::NetworkManagerDnsmasq) => {
            has_network_manager_entries(&contents, dns_host, dns_port)
        }
    }
}

/// Evaluates the full [`SetupStatus`] under an injectable filesystem `root`.
pub fn check_setup_status(
    root: &Path,
    platform: SetupPlatform,
    config: &SetupConfig,
) -> SetupStatus {
    let plan = build_setup_plan(platform, config);
    let wildcard_dns_configured =
        is_wildcard_dns_configured(root, platform, &config.dns_host, config.dns_port);
    let dns_config_path = root.join(platform.dns_config_relative_path());
    let requires_caddy_setcap = matches!(platform, SetupPlatform::Linux(_));

    SetupStatus {
        platform,
        wildcard_dns_configured,
        dns_config_path,
        port_binding_note: plan.port_binding_note,
        requires_caddy_setcap,
    }
}

/// Builds the platform-native privilege-elevation command that executes `plan`.
///
/// Uses `osascript` with `administrator privileges` on macOS and `pkexec sh -c` on Linux.
pub fn build_elevated_command(plan: &SetupPlan) -> PrivilegedCommand {
    let script = plan.render_shell_script();

    match plan.platform {
        SetupPlatform::MacOs => {
            let escaped = escape_applescript_string(&script);

            PrivilegedCommand {
                program: "osascript".to_string(),
                args: vec![
                    "-e".to_string(),
                    format!("do shell script \"{escaped}\" with administrator privileges"),
                ],
                description: "Apply Phlox one-time macOS DNS setup with administrator privileges"
                    .to_string(),
            }
        }
        SetupPlatform::Linux(_) => PrivilegedCommand {
            program: "pkexec".to_string(),
            args: vec!["sh".to_string(), "-c".to_string(), script],
            description:
                "Apply Phlox one-time Linux DNS and setcap setup with PolicyKit elevation"
                    .to_string(),
        },
    }
}

/// Applies `plan` directly to an injectable filesystem `root` and runs its commands via `runner`.
///
/// Primarily used for non-privileged testing with a temporary directory root or when already running
/// with sufficient filesystem permissions.
///
/// # Errors
///
/// Returns [`SetupError`] if creating directories, writing files, or executing commands fails.
pub fn apply_setup_plan_to_root(
    root: &Path,
    plan: &SetupPlan,
    runner: &dyn CommandRunner,
) -> Result<(), SetupError> {
    for file in &plan.files {
        let target = file.path_under(root);

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|source| SetupError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        fs::write(&target, &file.contents).map_err(|source| SetupError::WriteFile {
            path: target,
            source,
        })?;
    }

    for cmd in &plan.commands {
        runner.run(&cmd.program, &cmd.args)?;
    }

    Ok(())
}

/// Executes `plan` using the platform's privilege-elevation wrapper via `runner`.
///
/// # Errors
///
/// Returns [`SetupError`] if the elevated command cannot be spawned or exits non-zero.
pub fn execute_privileged_plan(
    plan: &SetupPlan,
    runner: &dyn CommandRunner,
) -> Result<(), SetupError> {
    let elevated = build_elevated_command(plan);

    runner.run(&elevated.program, &elevated.args)
}

/// Verifies macOS `/etc/resolver/test` contains matching `nameserver` and `port` directives.
fn has_macos_resolver_entries(contents: &str, dns_host: &str, dns_port: u16) -> bool {
    let mut found_nameserver = false;
    let mut found_port = false;
    let expected_port = dns_port.to_string();

    for raw_line in contents.lines() {
        let line = raw_line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut tokens = line.split_whitespace();
        let Some(key) = tokens.next() else {
            continue;
        };
        let Some(value) = tokens.next() else {
            continue;
        };

        if key == "nameserver" && value == dns_host {
            found_nameserver = true;
        } else if key == "port" && value == expected_port {
            found_port = true;
        }
    }

    found_nameserver && found_port
}

/// Verifies `systemd-resolved` drop-in contains `[Resolve]`, matching `DNS=`, and `Domains=~test`.
fn has_systemd_resolved_entries(contents: &str, dns_host: &str, dns_port: u16) -> bool {
    let expected_dns = format!("{dns_host}:{dns_port}");
    let mut in_resolve_section = false;
    let mut found_dns = false;
    let mut found_domain = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();

        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            in_resolve_section = line == "[Resolve]";
            continue;
        }

        if !in_resolve_section {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        if key == "DNS" && value.split_whitespace().any(|entry| entry == expected_dns) {
            found_dns = true;
        } else if key == "Domains" && value.split_whitespace().any(|entry| entry == "~test") {
            found_domain = true;
        }
    }

    found_dns && found_domain
}

/// Verifies NetworkManager `dnsmasq` config contains `server=/test/<host>#<port>`.
fn has_network_manager_entries(contents: &str, dns_host: &str, dns_port: u16) -> bool {
    let expected = format!("server=/test/{dns_host}#{dns_port}");

    contents.lines().any(|raw_line| {
        let line = raw_line.trim();
        !line.starts_with('#') && line == expected
    })
}

/// Single-quotes `value` safely for POSIX shell scripts.
pub(crate) fn shell_quote(value: &str) -> String {
    let escaped = value.replace('\'', "'\\''");

    format!("'{escaped}'")
}

/// Escapes backslashes, double quotes, and newlines for AppleScript string literals.
pub(crate) fn escape_applescript_string(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// In-memory [`CommandRunner`] recording invoked commands without touching the host OS.
    struct RecordingRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl RecordingRunner {
        /// Creates an empty [`RecordingRunner`].
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    /// Creates a unique temporary directory for isolated filesystem tests.
    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "phlox-setup-test-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test root");
        dir
    }

    #[test]
    fn parses_valid_and_invalid_dns_addresses() {
        assert_eq!(
            parse_dns_addr("127.0.0.1:53535"),
            Some(("127.0.0.1".to_string(), 53535))
        );
        assert_eq!(parse_dns_addr("127.0.0.1:0"), None);
        assert_eq!(parse_dns_addr("not-an-addr"), None);
        assert_eq!(parse_dns_addr(":53535"), None);
    }

    #[test]
    fn macos_plan_generates_resolver_file_and_verifies_status() {
        let root = temp_root("macos");
        let config = SetupConfig {
            dns_host: "127.0.0.1".to_string(),
            dns_port: 53535,
            ..SetupConfig::default()
        };

        assert!(!is_wildcard_dns_configured(
            &root,
            SetupPlatform::MacOs,
            "127.0.0.1",
            53535
        ));

        let plan = build_setup_plan(SetupPlatform::MacOs, &config);
        assert_eq!(plan.files.len(), 1);
        assert_eq!(
            plan.files[0].relative_path,
            PathBuf::from(MACOS_RESOLVER_REL_PATH)
        );
        assert!(plan.files[0].contents.contains("nameserver 127.0.0.1"));
        assert!(plan.files[0].contents.contains("port 53535"));
        assert!(plan.commands.is_empty());

        let runner = RecordingRunner::new();
        apply_setup_plan_to_root(&root, &plan, &runner).expect("apply macos plan to tempdir");

        assert!(is_wildcard_dns_configured(
            &root,
            SetupPlatform::MacOs,
            "127.0.0.1",
            53535
        ));
        assert!(!is_wildcard_dns_configured(
            &root,
            SetupPlatform::MacOs,
            "127.0.0.1",
            53536
        ));

        let status = check_setup_status(&root, SetupPlatform::MacOs, &config);
        assert!(status.wildcard_dns_configured);
        assert!(!status.requires_caddy_setcap);
        assert_eq!(status.dns_config_path, root.join(MACOS_RESOLVER_REL_PATH));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn linux_systemd_resolved_plan_writes_dropin_and_records_systemctl_and_setcap() {
        let root = temp_root("linux-systemd");
        let caddy_bin = PathBuf::from("/home/dev/.phlox/runtimes/caddy/2.9.1/caddy");
        let config = SetupConfig {
            dns_host: "127.0.0.1".to_string(),
            dns_port: 53535,
            caddy_binary: Some(caddy_bin.clone()),
            ..SetupConfig::default()
        };
        let platform = SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved);

        let plan = build_setup_plan(platform, &config);
        assert_eq!(plan.files.len(), 1);
        assert_eq!(
            plan.files[0].relative_path,
            PathBuf::from(LINUX_SYSTEMD_RESOLVED_REL_PATH)
        );
        assert!(plan.files[0].contents.contains("[Resolve]"));
        assert!(plan.files[0].contents.contains("DNS=127.0.0.1:53535"));
        assert!(plan.files[0].contents.contains("Domains=~test"));

        let runner = RecordingRunner::new();
        apply_setup_plan_to_root(&root, &plan, &runner).expect("apply linux plan to tempdir");

        assert!(is_wildcard_dns_configured(
            &root,
            platform,
            "127.0.0.1",
            53535
        ));

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "systemctl");
        assert_eq!(calls[0].1, vec!["restart", "systemd-resolved"]);
        assert_eq!(calls[1].0, "setcap");
        assert_eq!(
            calls[1].1,
            vec![
                "cap_net_bind_service=+ep",
                caddy_bin.to_string_lossy().as_ref()
            ]
        );

        let status = check_setup_status(&root, platform, &config);
        assert!(status.wildcard_dns_configured);
        assert!(status.requires_caddy_setcap);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn linux_network_manager_plan_writes_dnsmasq_config_and_reloads_nm() {
        let root = temp_root("linux-nm");
        let config = SetupConfig {
            dns_host: "127.0.0.1".to_string(),
            dns_port: 53535,
            caddy_binary: None,
            ..SetupConfig::default()
        };
        let platform = SetupPlatform::Linux(LinuxDnsBackend::NetworkManagerDnsmasq);

        let plan = build_setup_plan(platform, &config);
        let runner = RecordingRunner::new();
        apply_setup_plan_to_root(&root, &plan, &runner).expect("apply nm plan");

        assert!(is_wildcard_dns_configured(
            &root,
            platform,
            "127.0.0.1",
            53535
        ));

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "systemctl");
        assert_eq!(calls[0].1, vec!["reload", "NetworkManager"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_linux_dns_backend_from_injectable_root() {
        let root = temp_root("detect-backend");

        assert_eq!(
            SetupPlatform::detect_linux_backend(&root),
            LinuxDnsBackend::SystemdResolved
        );

        fs::create_dir_all(root.join("etc/NetworkManager/dnsmasq.d")).expect("create nm dir");
        assert_eq!(
            SetupPlatform::detect_linux_backend(&root),
            LinuxDnsBackend::NetworkManagerDnsmasq
        );

        fs::create_dir_all(root.join("etc/systemd/resolved.conf.d")).expect("create systemd dir");
        assert_eq!(
            SetupPlatform::detect_linux_backend(&root),
            LinuxDnsBackend::SystemdResolved
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn executes_elevated_plan_using_platform_wrappers() {
        let config = SetupConfig::default();

        let mac_plan = build_setup_plan(SetupPlatform::MacOs, &config);
        let mac_runner = RecordingRunner::new();
        execute_privileged_plan(&mac_plan, &mac_runner).expect("execute macos plan");
        let mac_calls = mac_runner.calls.borrow();
        assert_eq!(mac_calls.len(), 1);
        assert_eq!(mac_calls[0].0, "osascript");
        assert!(mac_calls[0].1[1].contains("with administrator privileges"));
        assert!(mac_calls[0].1[1].contains("/etc/resolver/test"));

        let linux_plan = build_setup_plan(
            SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved),
            &config,
        );
        let linux_runner = RecordingRunner::new();
        execute_privileged_plan(&linux_plan, &linux_runner).expect("execute linux plan");
        let linux_calls = linux_runner.calls.borrow();
        assert_eq!(linux_calls.len(), 1);
        assert_eq!(linux_calls[0].0, "pkexec");
        assert_eq!(linux_calls[0].1[0], "sh");
        assert_eq!(linux_calls[0].1[1], "-c");
        assert!(linux_calls[0].1[2].contains("/etc/systemd/resolved.conf.d/phlox.conf"));
    }
}
