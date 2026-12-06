//! Local Caddy CA trust planner, Firefox NSS profile discovery, and status verifier.
//!
//! All filesystem roots, user home directories, and external commands are injectable so every
//! trust installation and verification flow is thoroughly tested without touching the host OS
//! Keychain, Linux CA store, or real Firefox profiles.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use thiserror::Error;

use crate::setup::{
    escape_applescript_string, shell_quote, CommandRunner, PrivilegedCommand, SetupError,
    SetupFileSpec,
};

/// Nickname used when registering Phlox's local Caddy CA in Firefox NSS databases.
pub const PHLOX_CA_NICKNAME: &str = "Phlox Local CA";

/// Default macOS System Keychain path targeted by `security add-trusted-cert`.
pub const MACOS_SYSTEM_KEYCHAIN_PATH: &str = "/Library/Keychains/System.keychain";

/// Relative path (from `/`) for the Phlox local CA certificate on Debian/Ubuntu Linux.
pub const LINUX_DEBIAN_CA_REL_PATH: &str = "usr/local/share/ca-certificates/phlox-local-ca.crt";

/// Relative path (from `/`) for the Phlox local CA certificate on RHEL/Fedora Linux.
pub const LINUX_RHEL_CA_REL_PATH: &str = "etc/pki/ca-trust/source/anchors/phlox-local-ca.crt";

/// Relative path (from `/`) for Firefox enterprise policies fallback on macOS.
pub const MACOS_FIREFOX_POLICIES_REL_PATH: &str =
    "Applications/Firefox.app/Contents/Resources/distribution/policies.json";

/// Relative path (from `/`) for Firefox enterprise policies fallback on Linux.
pub const LINUX_FIREFOX_POLICIES_REL_PATH: &str = "etc/firefox/policies/policies.json";

/// PEM header marker required for a valid local root CA certificate file.
const PEM_CERT_BEGIN_MARKER: &str = "-----BEGIN CERTIFICATE-----";

/// Supported Linux system CA trust store layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxCaStore {
    /// Debian/Ubuntu/Arch style (`/usr/local/share/ca-certificates/` + `update-ca-certificates`).
    DebianUbuntu,
    /// RHEL/Fedora/CentOS style (`/etc/pki/ca-trust/source/anchors/` + `update-ca-trust extract`).
    RhelFedora,
}

impl LinuxCaStore {
    /// Detects the active Linux system CA store layout by inspecting directories under `root`.
    pub fn detect(root: &Path) -> Self {
        if root.join("etc/pki/ca-trust/source/anchors").exists() {
            return Self::RhelFedora;
        }

        Self::DebianUbuntu
    }

    /// Returns the filesystem-root-relative path where Phlox installs its local CA certificate.
    pub fn cert_relative_path(self) -> &'static str {
        match self {
            Self::DebianUbuntu => LINUX_DEBIAN_CA_REL_PATH,
            Self::RhelFedora => LINUX_RHEL_CA_REL_PATH,
        }
    }

    /// Returns the privileged command that refreshes the Linux system CA trust bundle.
    pub fn update_command(self) -> PrivilegedCommand {
        match self {
            Self::DebianUbuntu => PrivilegedCommand {
                program: "update-ca-certificates".to_string(),
                args: Vec::new(),
                description: "Refresh Linux system CA certificates (update-ca-certificates)"
                    .to_string(),
            },
            Self::RhelFedora => PrivilegedCommand {
                program: "update-ca-trust".to_string(),
                args: vec!["extract".to_string()],
                description: "Refresh Linux system CA trust bundle (update-ca-trust extract)"
                    .to_string(),
            },
        }
    }

    /// Returns a human-readable label for this Linux CA store backend.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::DebianUbuntu => "Linux (update-ca-certificates)",
            Self::RhelFedora => "Linux (update-ca-trust)",
        }
    }
}

/// Target operating system platform for local CA trust management.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaTrustPlatform {
    /// macOS System Keychain (`/Library/Keychains/System.keychain`).
    MacOs,
    /// Linux system CA store using the detected [`LinuxCaStore`].
    Linux(LinuxCaStore),
}

impl CaTrustPlatform {
    /// Detects the host [`CaTrustPlatform`] using `root` to inspect Linux CA directories.
    pub fn detect_for_current_os(root: &Path) -> Self {
        if cfg!(target_os = "macos") {
            return Self::MacOs;
        }

        Self::Linux(LinuxCaStore::detect(root))
    }

    /// Returns the filesystem-root-relative path for Firefox enterprise `policies.json`.
    pub fn firefox_policies_relative_path(self) -> &'static str {
        match self {
            Self::MacOs => MACOS_FIREFOX_POLICIES_REL_PATH,
            Self::Linux(_) => LINUX_FIREFOX_POLICIES_REL_PATH,
        }
    }

    /// Returns a human-readable platform label suitable for UI display.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::MacOs => "macOS (System Keychain)",
            Self::Linux(store) => store.display_name(),
        }
    }
}

/// Configuration inputs for local CA trust planning and status verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaTrustConfig {
    /// Path to Caddy's local root CA certificate (e.g. `~/.phlox/caddy/pki/authorities/local/root.crt`).
    pub ca_cert_path: PathBuf,
    /// User home directory used to discover Firefox NSS profile directories.
    pub home_dir: PathBuf,
    /// Whether the NSS `certutil` CLI binary is available on `PATH`.
    pub certutil_available: bool,
}

/// Complete, inspectable local CA trust installation plan for OS and Firefox trust stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaTrustPlan {
    /// Target platform for this plan.
    pub platform: CaTrustPlatform,
    /// Path to Caddy's local root CA certificate.
    pub ca_cert_path: PathBuf,
    /// System files to write with elevated privileges (Linux CA cert and/or Firefox `policies.json`).
    pub privileged_files: Vec<SetupFileSpec>,
    /// System commands requiring elevation (macOS `security` or Linux CA bundle refresh).
    pub privileged_commands: Vec<PrivilegedCommand>,
    /// User-level commands executed without root elevation (Firefox NSS `certutil -A`).
    pub user_commands: Vec<PrivilegedCommand>,
    /// Discovered Firefox profile directories containing `cert9.db`.
    pub firefox_profiles: Vec<PathBuf>,
    /// `true` when `certutil` is unavailable and Firefox enterprise `policies.json` is planned.
    pub uses_firefox_policy_fallback: bool,
}

impl CaTrustPlan {
    /// Returns `true` if this plan includes any privileged file writes or commands.
    pub fn has_privileged_steps(&self) -> bool {
        !self.privileged_files.is_empty() || !self.privileged_commands.is_empty()
    }

    /// Renders only the privileged OS-level steps as a POSIX shell script for elevation wrappers.
    pub fn render_privileged_shell_script(&self) -> String {
        let mut script = String::from("set -e\n");

        for file in &self.privileged_files {
            let target = file.absolute_path();

            if let Some(parent) = target.parent() {
                let _ = writeln!(
                    script,
                    "mkdir -p {}",
                    shell_quote(&parent.display().to_string())
                );
            }

            let trailing_newline = if file.contents.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            let _ = writeln!(
                script,
                "cat <<'PHLOX_CA_EOF' > {}\n{}{}PHLOX_CA_EOF",
                shell_quote(&target.display().to_string()),
                file.contents,
                trailing_newline
            );
        }

        for cmd in &self.privileged_commands {
            let _ = writeln!(script, "{}", format_shell_command(cmd));
        }

        script
    }

    /// Renders a combined human-readable preview of both privileged OS steps and user-level
    /// Firefox NSS steps.
    pub fn render_full_script_preview(&self) -> String {
        let mut preview = String::new();

        if self.has_privileged_steps() {
            let _ = writeln!(preview, "# Privileged OS trust store steps:");
            preview.push_str(&self.render_privileged_shell_script());
        }

        if !self.user_commands.is_empty() {
            if !preview.is_empty() {
                preview.push('\n');
            }
            let _ = writeln!(preview, "# User-level Firefox NSS trust steps:");

            for cmd in &self.user_commands {
                let _ = writeln!(preview, "{}", format_shell_command(cmd));
            }
        }

        preview
    }
}

/// Observed local CA trust status across the OS trust store and Firefox NSS profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaTrustStatus {
    /// Platform evaluated for this status check.
    pub platform: CaTrustPlatform,
    /// Path inspected for Caddy's local root CA certificate.
    pub ca_cert_path: PathBuf,
    /// `true` when Caddy's local root CA certificate exists and contains a PEM certificate.
    pub ca_cert_exists: bool,
    /// `true` when the OS trust store trusts Caddy's local root CA certificate.
    pub os_trusted: bool,
    /// Number of Firefox profiles containing `cert9.db` discovered under the user's home directory.
    pub firefox_profiles_found: usize,
    /// Number of discovered Firefox profiles that currently trust `Phlox Local CA`.
    pub firefox_profiles_trusted: usize,
    /// `true` when Firefox's enterprise `policies.json` fallback is configured for this CA.
    pub firefox_policy_fallback_configured: bool,
    /// `true` when the `certutil` CLI tool was detected on `PATH`.
    pub certutil_available: bool,
}

impl CaTrustStatus {
    /// Returns `true` when Firefox trust is satisfied (no profiles, all profiles trusted via NSS,
    /// or enterprise `policies.json` fallback is configured).
    pub fn is_firefox_ready(&self) -> bool {
        self.firefox_profiles_found == 0
            || self.firefox_profiles_trusted >= self.firefox_profiles_found
            || self.firefox_policy_fallback_configured
    }

    /// Returns `true` when the CA cert exists and both OS and Firefox trust stores are ready.
    pub fn is_fully_trusted(&self) -> bool {
        self.ca_cert_exists && self.os_trusted && self.is_firefox_ready()
    }
}

/// Errors returned while building, applying, or executing a [`CaTrustPlan`].
#[derive(Debug, Error)]
pub enum CaTrustError {
    /// Caddy's local root CA certificate has not been generated yet at the expected path.
    #[error("Caddy local root CA certificate not found at {0} (start an HTTPS project first so Caddy generates its local CA)")]
    MissingCaCert(PathBuf),

    /// The file at the CA certificate path is not a valid PEM certificate.
    #[error("invalid CA certificate at {0}: expected PEM certificate data")]
    InvalidCaCert(PathBuf),

    /// Reading the CA certificate file failed.
    #[error("failed to read CA certificate {path}: {source}")]
    ReadCert {
        /// Certificate path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Creating directories, writing files, or executing trust commands failed.
    #[error(transparent)]
    Setup(#[from] SetupError),
}

/// Checks whether `cert_path` exists and contains a PEM-encoded X.509 certificate.
pub fn has_valid_ca_cert(cert_path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(cert_path) else {
        return false;
    };

    contents.contains(PEM_CERT_BEGIN_MARKER)
}

/// Checks whether the NSS `certutil` binary is present in any directory on `PATH`.
pub fn is_certutil_available() -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };

    std::env::split_paths(&path_var).any(|dir| dir.join("certutil").is_file())
}

/// Discovers Firefox profile directories containing `cert9.db` under an injectable `home` directory.
///
/// Checks standard macOS (`~/Library/Application Support/Firefox/Profiles/*`) and Linux
/// (`~/.mozilla/firefox/*`, Snap, and Flatpak) profile locations and returns sorted paths.
pub fn discover_firefox_profiles(home: &Path, platform: CaTrustPlatform) -> Vec<PathBuf> {
    let search_roots = firefox_profile_search_roots(home, platform);
    let mut profiles = Vec::new();

    for parent in search_roots {
        let Ok(entries) = fs::read_dir(&parent) else {
            continue;
        };

        for entry in entries.flatten() {
            let candidate = entry.path();

            if candidate.is_dir() && candidate.join("cert9.db").is_file() {
                profiles.push(candidate);
            }
        }
    }

    profiles.sort();
    profiles.dedup();
    profiles
}

/// Builds a [`CaTrustPlan`] for installing Caddy's local root CA into the OS trust store and
/// Firefox's NSS trust store.
///
/// # Errors
///
/// Returns [`CaTrustError::MissingCaCert`], [`CaTrustError::InvalidCaCert`], or
/// [`CaTrustError::ReadCert`] if `config.ca_cert_path` is missing, unreadable, or not PEM data.
pub fn build_ca_trust_plan(
    platform: CaTrustPlatform,
    config: &CaTrustConfig,
) -> Result<CaTrustPlan, CaTrustError> {
    if !config.ca_cert_path.is_file() {
        return Err(CaTrustError::MissingCaCert(config.ca_cert_path.clone()));
    }

    let cert_contents =
        fs::read_to_string(&config.ca_cert_path).map_err(|source| CaTrustError::ReadCert {
            path: config.ca_cert_path.clone(),
            source,
        })?;

    if !cert_contents.contains(PEM_CERT_BEGIN_MARKER) {
        return Err(CaTrustError::InvalidCaCert(config.ca_cert_path.clone()));
    }

    let mut privileged_files = Vec::new();
    let mut privileged_commands = Vec::new();
    let mut user_commands = Vec::new();

    match platform {
        CaTrustPlatform::MacOs => {
            privileged_commands.push(PrivilegedCommand {
                program: "security".to_string(),
                args: vec![
                    "add-trusted-cert".to_string(),
                    "-d".to_string(),
                    "-r".to_string(),
                    "trustRoot".to_string(),
                    "-k".to_string(),
                    MACOS_SYSTEM_KEYCHAIN_PATH.to_string(),
                    config.ca_cert_path.display().to_string(),
                ],
                description:
                    "Install Phlox local Caddy CA into macOS System Keychain as trusted root"
                        .to_string(),
            });
        }
        CaTrustPlatform::Linux(store) => {
            privileged_files.push(SetupFileSpec {
                relative_path: PathBuf::from(store.cert_relative_path()),
                contents: cert_contents,
                description: format!(
                    "Copy Phlox local Caddy CA certificate into /{}",
                    store.cert_relative_path()
                ),
            });
            privileged_commands.push(store.update_command());
        }
    }

    let firefox_profiles = discover_firefox_profiles(&config.home_dir, platform);
    let mut uses_firefox_policy_fallback = false;

    if !firefox_profiles.is_empty() {
        if config.certutil_available {
            for profile in &firefox_profiles {
                user_commands.push(build_firefox_certutil_add_command(
                    &config.ca_cert_path,
                    profile,
                ));
            }
        } else {
            uses_firefox_policy_fallback = true;
            privileged_files.push(SetupFileSpec {
                relative_path: PathBuf::from(platform.firefox_policies_relative_path()),
                contents: render_firefox_policies_json(&config.ca_cert_path),
                description: "Configure Firefox enterprise policy fallback to trust Phlox local CA"
                    .to_string(),
            });
        }
    }

    Ok(CaTrustPlan {
        platform,
        ca_cert_path: config.ca_cert_path.clone(),
        privileged_files,
        privileged_commands,
        user_commands,
        firefox_profiles,
        uses_firefox_policy_fallback,
    })
}

/// Evaluates [`CaTrustStatus`] against an injectable filesystem `root` and [`CommandRunner`].
pub fn check_ca_trust_status(
    root: &Path,
    platform: CaTrustPlatform,
    config: &CaTrustConfig,
    runner: &dyn CommandRunner,
) -> CaTrustStatus {
    let ca_cert_exists = has_valid_ca_cert(&config.ca_cert_path);
    let firefox_profiles = discover_firefox_profiles(&config.home_dir, platform);
    let firefox_profiles_found = firefox_profiles.len();

    if !ca_cert_exists {
        return CaTrustStatus {
            platform,
            ca_cert_path: config.ca_cert_path.clone(),
            ca_cert_exists: false,
            os_trusted: false,
            firefox_profiles_found,
            firefox_profiles_trusted: 0,
            firefox_policy_fallback_configured: false,
            certutil_available: config.certutil_available,
        };
    }

    let os_trusted = check_os_trust_status(root, platform, &config.ca_cert_path, runner);
    let firefox_policy_fallback_configured =
        is_firefox_policy_configured(root, platform, &config.ca_cert_path);

    let mut firefox_profiles_trusted = 0;

    if config.certutil_available {
        for profile in &firefox_profiles {
            if is_firefox_profile_trusted(profile, runner) {
                firefox_profiles_trusted += 1;
            }
        }
    }

    CaTrustStatus {
        platform,
        ca_cert_path: config.ca_cert_path.clone(),
        ca_cert_exists: true,
        os_trusted,
        firefox_profiles_found,
        firefox_profiles_trusted,
        firefox_policy_fallback_configured,
        certutil_available: config.certutil_available,
    }
}

/// Builds the platform-native privilege-elevation command for the privileged steps of `plan`.
///
/// Returns `None` if `plan` has no privileged file writes or commands.
pub fn build_elevated_ca_trust_command(plan: &CaTrustPlan) -> Option<PrivilegedCommand> {
    if !plan.has_privileged_steps() {
        return None;
    }

    let script = plan.render_privileged_shell_script();

    match plan.platform {
        CaTrustPlatform::MacOs => {
            let escaped = escape_applescript_string(&script);

            Some(PrivilegedCommand {
                program: "osascript".to_string(),
                args: vec![
                    "-e".to_string(),
                    format!("do shell script \"{escaped}\" with administrator privileges"),
                ],
                description:
                    "Install Phlox local Caddy CA into macOS System Keychain with administrator privileges"
                        .to_string(),
            })
        }
        CaTrustPlatform::Linux(_) => Some(PrivilegedCommand {
            program: "pkexec".to_string(),
            args: vec!["sh".to_string(), "-c".to_string(), script],
            description:
                "Install Phlox local Caddy CA into Linux system CA store with PolicyKit elevation"
                    .to_string(),
        }),
    }
}

/// Applies `plan` directly to an injectable filesystem `root` and runs all commands via `runner`.
///
/// Intended for non-privileged automated tests with temporary directories and fake command runners.
///
/// # Errors
///
/// Returns [`CaTrustError`] if creating directories, writing files, or invoking commands fails.
pub fn apply_ca_trust_plan_to_root(
    root: &Path,
    plan: &CaTrustPlan,
    runner: &dyn CommandRunner,
) -> Result<(), CaTrustError> {
    for file in &plan.privileged_files {
        let target = file.path_under(root);

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|source| {
                CaTrustError::Setup(SetupError::CreateDir {
                    path: parent.to_path_buf(),
                    source,
                })
            })?;
        }

        fs::write(&target, &file.contents).map_err(|source| {
            CaTrustError::Setup(SetupError::WriteFile {
                path: target,
                source,
            })
        })?;
    }

    for cmd in &plan.privileged_commands {
        runner.run(&cmd.program, &cmd.args)?;
    }

    for cmd in &plan.user_commands {
        runner.run(&cmd.program, &cmd.args)?;
    }

    Ok(())
}

/// Executes `plan` by invoking the platform elevation wrapper for OS trust steps, then running
/// user-level Firefox NSS `certutil` commands via `runner`.
///
/// # Errors
///
/// Returns [`CaTrustError`] if either privileged OS trust setup or Firefox NSS registration fails.
pub fn execute_ca_trust_plan(
    plan: &CaTrustPlan,
    runner: &dyn CommandRunner,
) -> Result<(), CaTrustError> {
    if let Some(elevated) = build_elevated_ca_trust_command(plan) {
        runner.run(&elevated.program, &elevated.args)?;
    }

    for cmd in &plan.user_commands {
        runner.run(&cmd.program, &cmd.args)?;
    }

    Ok(())
}

/// Renders Firefox's enterprise `policies.json` fallback trusting `ca_cert_path` and OS roots.
pub fn render_firefox_policies_json(ca_cert_path: &Path) -> String {
    let value = json!({
        "policies": {
            "Certificates": {
                "ImportEnterpriseRoots": true,
                "Install": [ca_cert_path.display().to_string()]
            }
        }
    });

    let mut rendered = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
    rendered.push('\n');
    rendered
}

/// Returns platform-specific parent directories that may contain Firefox profile folders.
fn firefox_profile_search_roots(home: &Path, platform: CaTrustPlatform) -> Vec<PathBuf> {
    match platform {
        CaTrustPlatform::MacOs => {
            vec![home.join("Library/Application Support/Firefox/Profiles")]
        }
        CaTrustPlatform::Linux(_) => vec![
            home.join(".mozilla/firefox"),
            home.join("snap/firefox/common/.mozilla/firefox"),
            home.join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
        ],
    }
}

/// Builds the user-level `certutil -A` command to trust `ca_cert_path` in one Firefox NSS profile.
fn build_firefox_certutil_add_command(
    ca_cert_path: &Path,
    profile_dir: &Path,
) -> PrivilegedCommand {
    PrivilegedCommand {
        program: "certutil".to_string(),
        args: vec![
            "-A".to_string(),
            "-n".to_string(),
            PHLOX_CA_NICKNAME.to_string(),
            "-t".to_string(),
            "C,,".to_string(),
            "-i".to_string(),
            ca_cert_path.display().to_string(),
            "-d".to_string(),
            format!("sql:{}", profile_dir.display()),
        ],
        description: format!(
            "Trust Phlox local CA in Firefox profile {}",
            profile_dir.display()
        ),
    }
}

/// Checks OS-level CA trust status for `platform`.
fn check_os_trust_status(
    root: &Path,
    platform: CaTrustPlatform,
    ca_cert_path: &Path,
    runner: &dyn CommandRunner,
) -> bool {
    match platform {
        CaTrustPlatform::MacOs => {
            let args = vec![
                "verify-cert".to_string(),
                "-c".to_string(),
                ca_cert_path.display().to_string(),
            ];

            runner.run("security", &args).is_ok()
        }
        CaTrustPlatform::Linux(store) => {
            let installed_path = root.join(store.cert_relative_path());
            let Ok(source) = fs::read_to_string(ca_cert_path) else {
                return false;
            };
            let Ok(installed) = fs::read_to_string(&installed_path) else {
                return false;
            };

            source.trim() == installed.trim()
        }
    }
}

/// Checks whether a single Firefox NSS profile contains `Phlox Local CA` using `certutil -L`.
fn is_firefox_profile_trusted(profile_dir: &Path, runner: &dyn CommandRunner) -> bool {
    let args = vec![
        "-L".to_string(),
        "-n".to_string(),
        PHLOX_CA_NICKNAME.to_string(),
        "-d".to_string(),
        format!("sql:{}", profile_dir.display()),
    ];

    runner.run("certutil", &args).is_ok()
}

/// Checks whether Firefox's enterprise `policies.json` under `root` references `ca_cert_path`.
fn is_firefox_policy_configured(
    root: &Path,
    platform: CaTrustPlatform,
    ca_cert_path: &Path,
) -> bool {
    let policy_path = root.join(platform.firefox_policies_relative_path());
    let Ok(contents) = fs::read_to_string(&policy_path) else {
        return false;
    };

    let cert_str = ca_cert_path.display().to_string();
    contents.contains(&cert_str) && contents.contains("ImportEnterpriseRoots")
}

/// Formats a [`PrivilegedCommand`] as a shell-escaped single line.
fn format_shell_command(cmd: &PrivilegedCommand) -> String {
    let mut parts = Vec::with_capacity(cmd.args.len() + 1);
    parts.push(shell_quote(&cmd.program));

    for arg in &cmd.args {
        parts.push(shell_quote(arg));
    }

    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Monotonic counter so every test gets an isolated temp workspace.
    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Sample PEM certificate payload used in hermetic unit tests.
    const SAMPLE_PEM_CERT: &str =
        "-----BEGIN CERTIFICATE-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END CERTIFICATE-----\n";

    /// Fake [`CommandRunner`] that records invocations and simulates trust state in memory.
    struct FakeTrustRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
        macos_trusted: RefCell<bool>,
        trusted_firefox_profiles: RefCell<BTreeSet<String>>,
    }

    impl FakeTrustRunner {
        /// Creates a new [`FakeTrustRunner`] with nothing trusted yet.
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                macos_trusted: RefCell::new(false),
                trusted_firefox_profiles: RefCell::new(BTreeSet::new()),
            }
        }
    }

    impl CommandRunner for FakeTrustRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));

            if program == "security" && args.first().map(String::as_str) == Some("add-trusted-cert")
            {
                *self.macos_trusted.borrow_mut() = true;
                return Ok(());
            }

            if program == "security" && args.first().map(String::as_str) == Some("verify-cert") {
                if *self.macos_trusted.borrow() {
                    return Ok(());
                }

                return Err(SetupError::CommandFailed {
                    program: program.to_string(),
                    code: Some(1),
                    stderr: "CSSMERR_TP_NOT_TRUSTED".to_string(),
                });
            }

            if program == "certutil" && args.first().map(String::as_str) == Some("-A") {
                if let Some(db_arg) = args.iter().find(|arg| arg.starts_with("sql:")) {
                    self.trusted_firefox_profiles
                        .borrow_mut()
                        .insert(db_arg.clone());
                }
                return Ok(());
            }

            if program == "certutil" && args.first().map(String::as_str) == Some("-L") {
                if let Some(db_arg) = args.iter().find(|arg| arg.starts_with("sql:")) {
                    if self.trusted_firefox_profiles.borrow().contains(db_arg) {
                        return Ok(());
                    }
                }

                return Err(SetupError::CommandFailed {
                    program: program.to_string(),
                    code: Some(255),
                    stderr: "certutil: Could not find cert: Phlox Local CA".to_string(),
                });
            }

            Ok(())
        }
    }

    /// Creates a unique temporary directory for an isolated CA trust test.
    fn temp_workspace(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-ca-trust-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp workspace");
        dir
    }

    /// Writes a fake Caddy local root CA cert into `<ws>/phlox/caddy/pki/authorities/local/root.crt`.
    fn write_sample_ca(ws: &Path) -> PathBuf {
        let cert_path = ws.join("phlox/caddy/pki/authorities/local/root.crt");
        fs::create_dir_all(cert_path.parent().expect("cert parent")).expect("create pki dir");
        fs::write(&cert_path, SAMPLE_PEM_CERT).expect("write sample cert");
        cert_path
    }

    /// Creates a fake Firefox profile folder containing a `cert9.db` sentinel file.
    fn create_firefox_profile(profile_dir: &Path) {
        fs::create_dir_all(profile_dir).expect("create firefox profile dir");
        fs::write(profile_dir.join("cert9.db"), b"sqlite-placeholder").expect("write cert9.db");
    }

    #[test]
    fn rejects_missing_or_non_pem_ca_certificate() {
        let ws = temp_workspace("missing-cert");
        let missing_path = ws.join("phlox/caddy/pki/authorities/local/root.crt");
        let config = CaTrustConfig {
            ca_cert_path: missing_path.clone(),
            home_dir: ws.join("home"),
            certutil_available: true,
        };

        assert!(matches!(
            build_ca_trust_plan(CaTrustPlatform::MacOs, &config),
            Err(CaTrustError::MissingCaCert(_))
        ));

        let runner = FakeTrustRunner::new();
        let status = check_ca_trust_status(&ws, CaTrustPlatform::MacOs, &config, &runner);
        assert!(!status.ca_cert_exists);
        assert!(!status.is_fully_trusted());

        fs::create_dir_all(missing_path.parent().expect("parent")).expect("create parent");
        fs::write(&missing_path, "not a pem cert").expect("write invalid cert");

        assert!(matches!(
            build_ca_trust_plan(CaTrustPlatform::MacOs, &config),
            Err(CaTrustError::InvalidCaCert(_))
        ));

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn macos_plan_and_status_cover_system_keychain_and_firefox_nss() {
        let ws = temp_workspace("macos-nss");
        let root = ws.join("root");
        let home = ws.join("home");
        fs::create_dir_all(&root).expect("create root");

        let cert_path = write_sample_ca(&ws);
        let profile_a = home.join("Library/Application Support/Firefox/Profiles/abc.default");
        let profile_b = home.join("Library/Application Support/Firefox/Profiles/xyz.dev");
        let non_profile = home.join("Library/Application Support/Firefox/Profiles/empty-dir");
        create_firefox_profile(&profile_a);
        create_firefox_profile(&profile_b);
        fs::create_dir_all(&non_profile).expect("create non-profile dir");

        let config = CaTrustConfig {
            ca_cert_path: cert_path.clone(),
            home_dir: home,
            certutil_available: true,
        };
        let runner = FakeTrustRunner::new();

        let before = check_ca_trust_status(&root, CaTrustPlatform::MacOs, &config, &runner);
        assert!(before.ca_cert_exists);
        assert!(!before.os_trusted);
        assert_eq!(before.firefox_profiles_found, 2);
        assert_eq!(before.firefox_profiles_trusted, 0);
        assert!(!before.is_fully_trusted());

        let plan = build_ca_trust_plan(CaTrustPlatform::MacOs, &config).expect("build macOS plan");
        assert!(plan.privileged_files.is_empty());
        assert_eq!(plan.privileged_commands.len(), 1);
        assert_eq!(plan.privileged_commands[0].program, "security");
        assert_eq!(
            plan.privileged_commands[0].args,
            vec![
                "add-trusted-cert",
                "-d",
                "-r",
                "trustRoot",
                "-k",
                MACOS_SYSTEM_KEYCHAIN_PATH,
                &cert_path.display().to_string(),
            ]
        );
        assert_eq!(plan.user_commands.len(), 2);
        assert_eq!(plan.user_commands[0].program, "certutil");
        assert!(plan.user_commands[0]
            .args
            .contains(&format!("sql:{}", profile_a.display())));
        assert!(plan.user_commands[1]
            .args
            .contains(&format!("sql:{}", profile_b.display())));
        assert!(!plan.uses_firefox_policy_fallback);

        apply_ca_trust_plan_to_root(&root, &plan, &runner).expect("apply macOS plan");

        let after = check_ca_trust_status(&root, CaTrustPlatform::MacOs, &config, &runner);
        assert!(after.os_trusted);
        assert_eq!(after.firefox_profiles_found, 2);
        assert_eq!(after.firefox_profiles_trusted, 2);
        assert!(after.is_fully_trusted());

        let elevated = build_elevated_ca_trust_command(&plan).expect("macos elevated cmd");
        assert_eq!(elevated.program, "osascript");
        assert!(elevated.args[1].contains("add-trusted-cert"));

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn linux_debian_and_rhel_plans_discover_standard_snap_and_flatpak_firefox_profiles() {
        let ws = temp_workspace("linux-stores");
        let debian_root = ws.join("debian-root");
        let rhel_root = ws.join("rhel-root");
        let home = ws.join("home");
        fs::create_dir_all(&debian_root).expect("create debian root");
        fs::create_dir_all(rhel_root.join("etc/pki/ca-trust/source/anchors"))
            .expect("create rhel anchors dir");

        assert_eq!(
            LinuxCaStore::detect(&debian_root),
            LinuxCaStore::DebianUbuntu
        );
        assert_eq!(LinuxCaStore::detect(&rhel_root), LinuxCaStore::RhelFedora);

        let cert_path = write_sample_ca(&ws);
        create_firefox_profile(&home.join(".mozilla/firefox/std.default"));
        create_firefox_profile(&home.join("snap/firefox/common/.mozilla/firefox/snap.default"));
        create_firefox_profile(
            &home.join(".var/app/org.mozilla.firefox/.mozilla/firefox/flatpak.default"),
        );

        let config = CaTrustConfig {
            ca_cert_path: cert_path.clone(),
            home_dir: home,
            certutil_available: true,
        };

        // 1. Debian/Ubuntu
        let debian_platform = CaTrustPlatform::Linux(LinuxCaStore::DebianUbuntu);
        let debian_runner = FakeTrustRunner::new();
        let debian_plan =
            build_ca_trust_plan(debian_platform, &config).expect("build debian CA plan");
        assert_eq!(debian_plan.privileged_files.len(), 1);
        assert_eq!(
            debian_plan.privileged_files[0].relative_path,
            PathBuf::from(LINUX_DEBIAN_CA_REL_PATH)
        );
        assert_eq!(
            debian_plan.privileged_commands[0].program,
            "update-ca-certificates"
        );
        assert_eq!(debian_plan.firefox_profiles.len(), 3);
        assert_eq!(debian_plan.user_commands.len(), 3);

        apply_ca_trust_plan_to_root(&debian_root, &debian_plan, &debian_runner)
            .expect("apply debian CA plan");

        let debian_status =
            check_ca_trust_status(&debian_root, debian_platform, &config, &debian_runner);
        assert!(debian_status.os_trusted);
        assert_eq!(debian_status.firefox_profiles_found, 3);
        assert_eq!(debian_status.firefox_profiles_trusted, 3);
        assert!(debian_status.is_fully_trusted());

        // 2. RHEL/Fedora
        let rhel_platform = CaTrustPlatform::Linux(LinuxCaStore::RhelFedora);
        let rhel_runner = FakeTrustRunner::new();
        let rhel_plan = build_ca_trust_plan(rhel_platform, &config).expect("build rhel CA plan");
        assert_eq!(
            rhel_plan.privileged_files[0].relative_path,
            PathBuf::from(LINUX_RHEL_CA_REL_PATH)
        );
        assert_eq!(rhel_plan.privileged_commands[0].program, "update-ca-trust");
        assert_eq!(rhel_plan.privileged_commands[0].args, vec!["extract"]);

        apply_ca_trust_plan_to_root(&rhel_root, &rhel_plan, &rhel_runner)
            .expect("apply rhel CA plan");

        let rhel_status = check_ca_trust_status(&rhel_root, rhel_platform, &config, &rhel_runner);
        assert!(rhel_status.os_trusted);
        assert!(rhel_status.is_fully_trusted());

        let elevated = build_elevated_ca_trust_command(&rhel_plan).expect("linux elevated cmd");
        assert_eq!(elevated.program, "pkexec");
        assert!(elevated.args[2].contains("update-ca-trust"));

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn falls_back_to_firefox_enterprise_policies_when_certutil_is_absent() {
        let ws = temp_workspace("firefox-policy-fallback");
        let root = ws.join("root");
        let home = ws.join("home");
        fs::create_dir_all(&root).expect("create root");

        let cert_path = write_sample_ca(&ws);
        create_firefox_profile(&home.join(".mozilla/firefox/default-release"));

        let config = CaTrustConfig {
            ca_cert_path: cert_path.clone(),
            home_dir: home,
            certutil_available: false,
        };
        let platform = CaTrustPlatform::Linux(LinuxCaStore::DebianUbuntu);
        let runner = FakeTrustRunner::new();

        let plan = build_ca_trust_plan(platform, &config).expect("build fallback plan");
        assert!(plan.uses_firefox_policy_fallback);
        assert!(plan.user_commands.is_empty());
        assert_eq!(plan.privileged_files.len(), 2);
        assert_eq!(
            plan.privileged_files[1].relative_path,
            PathBuf::from(LINUX_FIREFOX_POLICIES_REL_PATH)
        );
        assert!(plan.privileged_files[1]
            .contents
            .contains("ImportEnterpriseRoots"));
        assert!(plan.privileged_files[1]
            .contents
            .contains(&cert_path.display().to_string()));

        apply_ca_trust_plan_to_root(&root, &plan, &runner).expect("apply fallback plan");

        let status = check_ca_trust_status(&root, platform, &config, &runner);
        assert!(status.os_trusted);
        assert_eq!(status.firefox_profiles_found, 1);
        assert_eq!(status.firefox_profiles_trusted, 0);
        assert!(status.firefox_policy_fallback_configured);
        assert!(status.is_firefox_ready());
        assert!(status.is_fully_trusted());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn execute_ca_trust_plan_runs_elevated_os_command_then_user_certutil_commands() {
        let ws = temp_workspace("exec-plan");
        let home = ws.join("home");
        let cert_path = write_sample_ca(&ws);
        create_firefox_profile(
            &home.join("Library/Application Support/Firefox/Profiles/main.default"),
        );

        let config = CaTrustConfig {
            ca_cert_path: cert_path,
            home_dir: home,
            certutil_available: true,
        };
        let plan = build_ca_trust_plan(CaTrustPlatform::MacOs, &config).expect("build plan");
        let runner = FakeTrustRunner::new();

        execute_ca_trust_plan(&plan, &runner).expect("execute plan");

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "osascript");
        assert_eq!(calls[1].0, "certutil");
        assert_eq!(calls[1].1[0], "-A");

        let _ = fs::remove_dir_all(&ws);
    }
}
