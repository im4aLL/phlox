//! Clean Uninstall planner, executor, and manual guide generator for Phlox.
//!
//! Coordinates all six uninstall steps in safe order:
//! 1. Stop running `phloxd` and child services (via IPC shutdown if connected).
//! 2. Remove local wildcard `*.test` DNS configuration (`/etc/resolver/test` on macOS,
//!    `systemd-resolved` or NetworkManager `dnsmasq` config on Linux).
//! 3. Strip Phlox's managed block from `/etc/hosts` without clobbering user entries.
//! 4. Remove Caddy's local CA certificate from OS and Firefox trust stores.
//! 5. Strip Phlox's managed `PATH` block from `zsh`, `bash`, and `fish` config files.
//! 6. Delete `~/.phlox` (runtimes, SQLite registry, logs, configs, shims, databases) while
//!    NEVER deleting any user project directories on disk.
//!
//! All filesystem roots, home directories, socket paths, and external commands are injectable
//! so the entire uninstall flow can be verified hermetically in non-privileged tempdir tests.

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::ca_trust::{
    discover_firefox_profiles, has_valid_ca_cert, is_certutil_available, CaTrustPlatform,
    LinuxCaStore, LINUX_DEBIAN_CA_REL_PATH, LINUX_RHEL_CA_REL_PATH, MACOS_SYSTEM_KEYCHAIN_PATH,
    PHLOX_CA_NICKNAME,
};
use crate::hosts::{
    apply_hosts_plan_to_path, build_hosts_sync_plan, HostsError, HostsSyncPlan, DEFAULT_HOSTS_PATH,
    HOSTS_BEGIN_MARKER, HOSTS_END_MARKER,
};
use crate::ipc::IpcClient;
use crate::paths::caddy_local_ca_cert_path;
use crate::setup::{
    escape_applescript_string, shell_quote, CommandRunner, LinuxDnsBackend, PrivilegedCommand,
    SetupError, SetupPlatform, LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH,
    LINUX_SYSTEMD_RESOLVED_REL_PATH, MACOS_RESOLVER_REL_PATH,
};
use crate::shell_path::{
    has_phlox_path_block, remove_all_shell_path_setups, ShellPathError, PHLOX_PATH_BEGIN_MARKER,
    PHLOX_PATH_END_MARKER,
};

/// Common Name (CN) used by Caddy's local root CA in the macOS System Keychain.
pub const CADDY_LOCAL_AUTHORITY_CN: &str = "Caddy Local Authority";

/// Explicit reassurance message reminding users that project source files are preserved.
pub const PROJECT_FILES_PRESERVED_NOTICE: &str =
    "Your project source files on disk are NEVER deleted by Clean Uninstall.";

/// Injectable configuration inputs for planning a Clean Uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallConfig {
    /// Filesystem root directory (`/` on the host OS, or a temporary directory in tests).
    pub system_root: PathBuf,
    /// User home directory (`$HOME` on the host OS, or a temporary directory in tests).
    pub home_dir: PathBuf,
    /// Phlox data directory (`~/.phlox` on the host OS, or a temporary directory in tests).
    pub phlox_dir: PathBuf,
    /// Optional `phloxd` Unix domain socket path for sending an IPC shutdown request.
    pub socket_path: Option<PathBuf>,
    /// Path to the hosts file (`/etc/hosts` on the host OS, or a temporary file in tests).
    pub hosts_path: PathBuf,
    /// Target OS platform for DNS configuration and privilege elevation.
    pub setup_platform: SetupPlatform,
    /// Target OS platform for local CA trust store removal.
    pub ca_platform: CaTrustPlatform,
    /// Whether the NSS `certutil` CLI binary is available on `PATH`.
    pub certutil_available: bool,
}

impl UninstallConfig {
    /// Constructs an [`UninstallConfig`] targeting the active host OS using explicit `phlox_dir`,
    /// `home_dir`, and optional `socket_path`.
    pub fn from_host_defaults(
        phlox_dir: PathBuf,
        home_dir: PathBuf,
        socket_path: Option<PathBuf>,
    ) -> Self {
        let system_root = PathBuf::from("/");

        Self {
            setup_platform: SetupPlatform::detect_for_current_os(&system_root),
            ca_platform: CaTrustPlatform::detect_for_current_os(&system_root),
            system_root,
            home_dir,
            phlox_dir,
            socket_path,
            hosts_path: PathBuf::from(DEFAULT_HOSTS_PATH),
            certutil_available: is_certutil_available(),
        }
    }
}

/// A single privileged system file scheduled for removal during Clean Uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallFileRemoval {
    /// Path relative to the filesystem root `/` (e.g. `etc/resolver/test`).
    pub relative_path: PathBuf,
    /// Human-readable description of why the file is being removed.
    pub description: String,
}

impl UninstallFileRemoval {
    /// Returns the absolute path rooted at `/` (e.g. `/etc/resolver/test`).
    pub fn absolute_path(&self) -> PathBuf {
        Path::new("/").join(&self.relative_path)
    }

    /// Returns the path rooted under an injectable filesystem `root`.
    pub fn path_under(&self, root: &Path) -> PathBuf {
        root.join(&self.relative_path)
    }
}

/// A single checklist row displayed in the Clean Uninstall UI before confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallChecklistItem {
    /// 1-based execution order step number (`1`..=`6`).
    pub step_number: u8,
    /// Short heading for this cleanup step.
    pub title: String,
    /// Concrete summary of what will be removed or left untouched.
    pub summary: String,
    /// `true` when matching Phlox artifacts were detected for this step.
    pub detected: bool,
    /// `true` when this step requires OS administrator elevation.
    pub requires_elevation: bool,
}

/// Complete, inspectable Clean Uninstall plan splitting privileged OS cleanup from user-level
/// cleanup so it integrates cleanly with platform elevation wrappers (`osascript` / `pkexec`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallPlan {
    /// Target platform for DNS cleanup and privilege elevation.
    pub setup_platform: SetupPlatform,
    /// Target platform for OS and Firefox CA trust store cleanup.
    pub ca_platform: CaTrustPlatform,
    /// Phlox data directory (`~/.phlox`) to delete as the final step.
    pub phlox_dir: PathBuf,
    /// User home directory used for shell `PATH` cleanup and safety checks.
    pub home_dir: PathBuf,
    /// Optional `phloxd` Unix domain socket path for IPC shutdown.
    pub socket_path: Option<PathBuf>,
    /// Target `/etc/hosts` file path.
    pub hosts_path: PathBuf,
    /// Expected path to Caddy's local root CA certificate inside `phlox_dir`.
    pub ca_cert_path: PathBuf,
    /// `true` when `phlox_dir` currently exists on disk.
    pub phlox_dir_exists: bool,
    /// `true` when a valid PEM CA certificate currently exists at `ca_cert_path`.
    pub ca_cert_exists: bool,
    /// Privileged system files to remove (DNS configs, Linux CA certs, Firefox policy fallback).
    pub privileged_file_removals: Vec<UninstallFileRemoval>,
    /// Optional `/etc/hosts` cleanup plan when a Phlox managed block was detected.
    pub hosts_cleanup: Option<HostsSyncPlan>,
    /// Privileged OS commands (DNS reload, macOS `security` CA removal, Linux CA store refresh).
    pub privileged_commands: Vec<PrivilegedCommand>,
    /// User-level Firefox NSS commands (`certutil -D`) executed without root elevation.
    pub firefox_nss_commands: Vec<PrivilegedCommand>,
    /// Discovered Firefox profile directories containing `cert9.db`.
    pub firefox_profiles: Vec<PathBuf>,
    /// Shell rc/config files currently containing a `# BEGIN PHLOX PATH` ... `# END PHLOX PATH` block.
    pub shell_config_files: Vec<PathBuf>,
}

impl UninstallPlan {
    /// Returns `true` if this plan includes any privileged file removals, `/etc/hosts` updates,
    /// or privileged OS commands.
    pub fn has_privileged_steps(&self) -> bool {
        !self.privileged_file_removals.is_empty()
            || self.hosts_cleanup.is_some()
            || !self.privileged_commands.is_empty()
    }

    /// Returns `true` when no Phlox artifacts, services, or config entries were detected to remove.
    pub fn is_empty(&self) -> bool {
        let socket_exists = self.socket_path.as_ref().is_some_and(|path| path.exists());

        !socket_exists
            && !self.has_privileged_steps()
            && self.firefox_nss_commands.is_empty()
            && self.shell_config_files.is_empty()
            && !self.phlox_dir_exists
    }

    /// Returns the 6-item human-readable checklist describing what Clean Uninstall will do.
    pub fn checklist_items(&self) -> Vec<UninstallChecklistItem> {
        let socket_detected = self.socket_path.as_ref().is_some_and(|path| path.exists());
        let dns_removals: Vec<String> = self
            .privileged_file_removals
            .iter()
            .filter(|item| is_dns_relative_path(&item.relative_path))
            .map(|item| item.absolute_path().display().to_string())
            .collect();

        let hosts_summary = match &self.hosts_cleanup {
            Some(plan) if !plan.removed_domains.is_empty() => format!(
                "Strip managed Phlox block ({} domain(s): {}) from {} while preserving all other entries.",
                plan.removed_domains.len(),
                plan.removed_domains.join(", "),
                self.hosts_path.display()
            ),
            Some(_) => format!(
                "Strip empty managed Phlox marker block from {} while preserving all other entries.",
                self.hosts_path.display()
            ),
            None => format!(
                "No Phlox managed block detected in {}.",
                self.hosts_path.display()
            ),
        };

        let ca_detected = self.ca_cert_exists
            || self
                .privileged_file_removals
                .iter()
                .any(|item| !is_dns_relative_path(&item.relative_path))
            || !self.firefox_nss_commands.is_empty();
        let ca_summary = if ca_detected {
            format!(
                "Remove local Caddy CA from {} and {} discovered Firefox profile(s).",
                self.ca_platform.display_name(),
                self.firefox_profiles.len()
            )
        } else {
            format!(
                "No installed Phlox local CA artifacts detected for {}.",
                self.ca_platform.display_name()
            )
        };

        let shell_summary = if self.shell_config_files.is_empty() {
            "No Phlox PATH blocks detected in zsh, bash, or fish config files.".to_string()
        } else {
            let paths: Vec<String> = self
                .shell_config_files
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            format!(
                "Remove `# BEGIN PHLOX PATH` block from {} (preserving all other lines).",
                paths.join(", ")
            )
        };

        let phlox_dir_summary = if self.phlox_dir_exists {
            format!(
                "Delete {} (runtimes, SQLite registry, logs, configs, shims, databases). {}",
                self.phlox_dir.display(),
                PROJECT_FILES_PRESERVED_NOTICE
            )
        } else {
            format!(
                "{} does not currently exist. {}",
                self.phlox_dir.display(),
                PROJECT_FILES_PRESERVED_NOTICE
            )
        };

        vec![
            UninstallChecklistItem {
                step_number: 1,
                title: "Stop running services".to_string(),
                summary: if socket_detected {
                    "Send clean shutdown to phloxd and stop all child services (Caddy, httpd, nginx, php-fpm, databases, Mailpit, Valkey, Memcached and other auxiliary services, DNS)."
                        .to_string()
                } else {
                    "Ensure phloxd and all managed child processes (including Mailpit, Valkey, Memcached and other auxiliary services) are stopped.".to_string()
                },
                detected: socket_detected,
                requires_elevation: false,
            },
            UninstallChecklistItem {
                step_number: 2,
                title: "Remove local wildcard DNS config".to_string(),
                summary: if dns_removals.is_empty() {
                    format!(
                        "No Phlox wildcard *.test DNS config detected for {}.",
                        self.setup_platform.display_name()
                    )
                } else {
                    format!(
                        "Remove {} and reload OS DNS resolver.",
                        dns_removals.join(", ")
                    )
                },
                detected: !dns_removals.is_empty(),
                requires_elevation: !dns_removals.is_empty(),
            },
            UninstallChecklistItem {
                step_number: 3,
                title: "Remove managed /etc/hosts block".to_string(),
                summary: hosts_summary,
                detected: self.hosts_cleanup.is_some(),
                requires_elevation: self.hosts_cleanup.is_some(),
            },
            UninstallChecklistItem {
                step_number: 4,
                title: "Remove local CA certificate from OS & Firefox trust stores".to_string(),
                summary: ca_summary,
                detected: ca_detected,
                requires_elevation: self.ca_cert_exists
                    || self
                        .privileged_file_removals
                        .iter()
                        .any(|item| !is_dns_relative_path(&item.relative_path)),
            },
            UninstallChecklistItem {
                step_number: 5,
                title: "Remove shell PATH entries".to_string(),
                summary: shell_summary,
                detected: !self.shell_config_files.is_empty(),
                requires_elevation: false,
            },
            UninstallChecklistItem {
                step_number: 6,
                title: "Remove ~/.phlox directory".to_string(),
                summary: phlox_dir_summary,
                detected: self.phlox_dir_exists,
                requires_elevation: false,
            },
        ]
    }

    /// Renders only the privileged OS-level steps as a POSIX shell script for elevation wrappers
    /// (`osascript` on macOS, `pkexec sh -c` on Linux).
    pub fn render_privileged_shell_script(&self) -> String {
        let mut script = String::from("set -e\n");

        for removal in &self.privileged_file_removals {
            let target = removal.absolute_path();
            let _ = writeln!(
                script,
                "rm -f {}",
                shell_quote(&target.display().to_string())
            );
        }

        if let Some(hosts_plan) = &self.hosts_cleanup {
            let hosts_script = hosts_plan.render_shell_script();

            for line in hosts_script.lines() {
                if line == "set -e" {
                    continue;
                }
                let _ = writeln!(script, "{line}");
            }
        }

        for cmd in &self.privileged_commands {
            let formatted = format_shell_command(cmd);

            // Keychain removal is best-effort because the CA may have never been installed.
            if cmd.program == "security" {
                let _ = writeln!(script, "{formatted} || true");
            } else {
                let _ = writeln!(script, "{formatted}");
            }
        }

        script
    }

    /// Renders a human-readable, copyable Markdown **Clean Uninstall Guide** with shell commands
    /// for users who prefer to review or run the cleanup steps manually.
    pub fn render_uninstall_guide(&self) -> String {
        let mut guide = String::new();
        let _ = writeln!(guide, "# Phlox Clean Uninstall Guide");
        let _ = writeln!(guide);
        let _ = writeln!(guide, "> **Note:** {PROJECT_FILES_PRESERVED_NOTICE}");
        let _ = writeln!(guide);
        let _ = writeln!(
            guide,
            "Platform: `{}` | CA store: `{}`",
            self.setup_platform.display_name(),
            self.ca_platform.display_name()
        );
        let _ = writeln!(guide);

        // Step 1: Stop running services
        let _ = writeln!(guide, "## 1. Stop running Phlox services");
        let _ = writeln!(
            guide,
            "Quit the Phlox desktop application cleanly so `phloxd` stops Caddy, Apache `httpd`, Nginx, `php-fpm`, databases, Mailpit, Valkey, Memcached, other auxiliary services, and the local DNS responder."
        );
        let _ = writeln!(guide);

        // Step 2: Remove local DNS config
        let _ = writeln!(guide, "## 2. Remove local wildcard `*.test` DNS config");
        let _ = writeln!(guide, "```sh");
        match self.setup_platform {
            SetupPlatform::MacOs => {
                let _ = writeln!(guide, "sudo rm -f /{MACOS_RESOLVER_REL_PATH}");
            }
            SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved) => {
                let _ = writeln!(guide, "sudo rm -f /{LINUX_SYSTEMD_RESOLVED_REL_PATH}");
                let _ = writeln!(guide, "sudo systemctl restart systemd-resolved");
            }
            SetupPlatform::Linux(LinuxDnsBackend::NetworkManagerDnsmasq) => {
                let _ = writeln!(
                    guide,
                    "sudo rm -f /{LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH}"
                );
                let _ = writeln!(guide, "sudo systemctl reload NetworkManager");
            }
        }
        let _ = writeln!(guide, "```");
        let _ = writeln!(guide);

        // Step 3: Remove managed /etc/hosts block
        let _ = writeln!(guide, "## 3. Remove managed `/etc/hosts` block");
        let _ = writeln!(
            guide,
            "Remove only the lines between `{HOSTS_BEGIN_MARKER}` and `{HOSTS_END_MARKER}` in `{}` (leaving all other entries intact):",
            self.hosts_path.display()
        );
        let _ = writeln!(guide, "```sh");
        let hosts_quoted = shell_quote(&self.hosts_path.display().to_string());
        let _ = writeln!(
            guide,
            "sudo awk '/^{HOSTS_BEGIN_MARKER}$/{{skip=1;next}} /^{HOSTS_END_MARKER}$/{{skip=0;next}} !skip' {hosts_quoted} | sudo tee {hosts_quoted}.phlox.tmp >/dev/null && sudo mv {hosts_quoted}.phlox.tmp {hosts_quoted}"
        );
        let _ = writeln!(guide, "```");
        let _ = writeln!(guide);

        // Step 4: Remove local CA certificate from OS & Firefox trust stores
        let _ = writeln!(
            guide,
            "## 4. Remove local CA certificate from OS & Firefox trust stores"
        );
        let _ = writeln!(guide, "```sh");
        match self.ca_platform {
            CaTrustPlatform::MacOs => {
                let cert_quoted = shell_quote(&self.ca_cert_path.display().to_string());
                let _ = writeln!(
                    guide,
                    "# Run before deleting ~/.phlox so the certificate file is still readable:"
                );
                let _ = writeln!(
                    guide,
                    "sudo security remove-trusted-cert -d {cert_quoted} || true"
                );
                let _ = writeln!(
                    guide,
                    "sudo security delete-certificate -c '{}' '{}' || true",
                    CADDY_LOCAL_AUTHORITY_CN, MACOS_SYSTEM_KEYCHAIN_PATH
                );
            }
            CaTrustPlatform::Linux(LinuxCaStore::DebianUbuntu) => {
                let _ = writeln!(guide, "sudo rm -f /{LINUX_DEBIAN_CA_REL_PATH}");
                let _ = writeln!(guide, "sudo update-ca-certificates");
            }
            CaTrustPlatform::Linux(LinuxCaStore::RhelFedora) => {
                let _ = writeln!(guide, "sudo rm -f /{LINUX_RHEL_CA_REL_PATH}");
                let _ = writeln!(guide, "sudo update-ca-trust extract");
            }
        }

        if self.firefox_profiles.is_empty() {
            let _ = writeln!(
                guide,
                "# If you installed the Phlox CA in Firefox via NSS certutil:"
            );
            let _ = writeln!(
                guide,
                "# certutil -D -n '{PHLOX_CA_NICKNAME}' -d sql:<path-to-firefox-profile>"
            );
        } else {
            let _ = writeln!(guide, "# Remove Phlox Local CA from Firefox NSS profiles:");
            for profile in &self.firefox_profiles {
                let _ = writeln!(
                    guide,
                    "certutil -D -n '{}' -d {} || true",
                    PHLOX_CA_NICKNAME,
                    shell_quote(&format!("sql:{}", profile.display()))
                );
            }
        }

        let policy_path = format!("/{}", self.ca_platform.firefox_policies_relative_path());
        let _ = writeln!(
            guide,
            "# If Firefox enterprise policy fallback was used, remove Phlox's policy file:"
        );
        let _ = writeln!(guide, "# sudo rm -f {}", shell_quote(&policy_path));
        let _ = writeln!(guide, "```");
        let _ = writeln!(guide);

        // Step 5: Remove shell PATH entries
        let _ = writeln!(guide, "## 5. Remove shell `PATH` entries");
        let _ = writeln!(
            guide,
            "Remove the `{PHLOX_PATH_BEGIN_MARKER}` ... `{PHLOX_PATH_END_MARKER}` block from your shell config files (`~/.zshrc`, `~/.bashrc`, `~/.bash_profile`, `~/.config/fish/config.fish`):"
        );
        let _ = writeln!(guide, "```sh");
        let _ = writeln!(
            guide,
            "for f in ~/.zshrc ~/.bashrc ~/.bash_profile ~/.config/fish/config.fish; do"
        );
        let _ = writeln!(guide, "  [ -f \"$f\" ] || continue");
        let _ = writeln!(
            guide,
            "  awk '/^{PHLOX_PATH_BEGIN_MARKER}$/{{skip=1;next}} /^{PHLOX_PATH_END_MARKER}$/{{skip=0;next}} !skip' \"$f\" > \"$f.phlox.tmp\" && mv \"$f.phlox.tmp\" \"$f\""
        );
        let _ = writeln!(guide, "done");
        let _ = writeln!(guide, "```");
        let _ = writeln!(guide);

        // Step 6: Remove ~/.phlox directory
        let _ = writeln!(guide, "## 6. Remove Phlox data directory (`~/.phlox`)");
        let _ = writeln!(guide, "```sh");
        let _ = writeln!(
            guide,
            "rm -rf {}",
            shell_quote(&self.phlox_dir.display().to_string())
        );
        let _ = writeln!(guide, "```");

        guide
    }
}

/// Outcome of Step 1 (stopping `phloxd` and child processes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceStopOutcome {
    /// Connected to `phloxd` over IPC and received a clean shutdown acknowledgement.
    Stopped,
    /// No running `phloxd` socket was found or reachable.
    NotRunning,
    /// Attempted IPC shutdown but encountered a non-fatal error (recorded as a warning).
    Warning(String),
}

/// Per-step execution summary included in [`UninstallReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallStepResult {
    /// 1-based step number (`1`..=`6`).
    pub step_number: u8,
    /// Human-readable step title.
    pub title: String,
    /// `true` when the step finished cleanly without fatal error.
    pub completed: bool,
    /// Human-readable summary of what happened during this step.
    pub detail: String,
}

/// Completion summary returned after executing a Clean Uninstall plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallReport {
    /// Outcome of stopping `phloxd` and managed child services.
    pub service_stop: ServiceStopOutcome,
    /// Ordered per-step execution results (`1`..=`6`).
    pub steps: Vec<UninstallStepResult>,
    /// System files removed (DNS configs, Linux CA certs, Firefox policy fallback).
    pub removed_files: Vec<PathBuf>,
    /// Custom TLD domains stripped from `/etc/hosts`.
    pub hosts_domains_removed: Vec<String>,
    /// Shell rc/config files whose Phlox `PATH` block was removed.
    pub updated_shell_files: Vec<PathBuf>,
    /// `true` if `phlox_dir` existed and was deleted.
    pub phlox_dir_removed: bool,
    /// Non-fatal warnings encountered during best-effort cleanup steps.
    pub warnings: Vec<String>,
}

impl UninstallReport {
    /// Formats a clear multi-line completion summary suitable for display in the GUI or CLI.
    pub fn summary_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Clean Uninstall completed.");

        for step in &self.steps {
            let status = if step.completed { "OK" } else { "WARN" };
            let _ = writeln!(
                out,
                "  {}. [{}] {}: {}",
                step.step_number, status, step.title, step.detail
            );
        }

        if !self.warnings.is_empty() {
            let _ = writeln!(out, "\nWarnings:");
            for warning in &self.warnings {
                let _ = writeln!(out, "  - {warning}");
            }
        }

        let _ = writeln!(out, "\n{PROJECT_FILES_PRESERVED_NOTICE}");
        out
    }
}

/// Errors returned while planning or executing a Clean Uninstall.
#[derive(Debug, Error)]
pub enum UninstallError {
    /// Inspecting or updating `/etc/hosts` failed.
    #[error(transparent)]
    Hosts(#[from] HostsError),

    /// Reading or updating shell rc/config files failed.
    #[error(transparent)]
    ShellPath(#[from] ShellPathError),

    /// Executing a system or elevated command failed.
    #[error(transparent)]
    Setup(#[from] SetupError),

    /// Removing a system file failed.
    #[error("failed to remove file {path}: {source}")]
    RemoveFile {
        /// File path that could not be removed.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Deleting the Phlox data directory failed.
    #[error("failed to remove Phlox directory {path}: {source}")]
    RemoveDir {
        /// Directory path that could not be removed.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Refused to delete an unsafe directory path such as `/` or the user's home directory.
    #[error("refusing to delete unsafe phlox_dir path: {0}")]
    UnsafePhloxDir(PathBuf),
}

/// Builds a complete, inspectable [`UninstallPlan`] from `config` without mutating the filesystem.
///
/// # Errors
///
/// Returns [`UninstallError::Hosts`] if the configured `/etc/hosts` file cannot be read or
/// contains a malformed Phlox managed block.
pub fn build_uninstall_plan(config: &UninstallConfig) -> Result<UninstallPlan, UninstallError> {
    let ca_cert_path = caddy_local_ca_cert_path(&config.phlox_dir);
    let phlox_dir_exists = config.phlox_dir.exists();
    let ca_cert_exists = has_valid_ca_cert(&ca_cert_path);

    let mut privileged_file_removals = Vec::new();
    let mut privileged_commands = Vec::new();

    // Step 2: Local DNS configuration removal.
    plan_dns_removals(
        &config.system_root,
        config.setup_platform,
        &mut privileged_file_removals,
        &mut privileged_commands,
    );

    // Step 3: Managed /etc/hosts block removal.
    let hosts_cleanup = plan_hosts_cleanup(&config.hosts_path, config.setup_platform)?;

    // Step 4: OS & Firefox CA trust store removal.
    plan_os_ca_removals(
        &config.system_root,
        config.ca_platform,
        &ca_cert_path,
        ca_cert_exists,
        phlox_dir_exists,
        &mut privileged_file_removals,
        &mut privileged_commands,
    );

    let firefox_profiles = discover_firefox_profiles(&config.home_dir, config.ca_platform);
    let mut firefox_nss_commands = Vec::new();

    if config.certutil_available {
        for profile in &firefox_profiles {
            firefox_nss_commands.push(build_firefox_certutil_delete_command(profile));
        }
    }

    plan_firefox_policy_removal(
        &config.system_root,
        config.ca_platform,
        &ca_cert_path,
        &mut privileged_file_removals,
    );

    // Step 5: Shell PATH config files containing Phlox markers.
    let shell_config_files = detect_shell_files_with_phlox_path(&config.home_dir);

    Ok(UninstallPlan {
        setup_platform: config.setup_platform,
        ca_platform: config.ca_platform,
        phlox_dir: config.phlox_dir.clone(),
        home_dir: config.home_dir.clone(),
        socket_path: config.socket_path.clone(),
        hosts_path: config.hosts_path.clone(),
        ca_cert_path,
        phlox_dir_exists,
        ca_cert_exists,
        privileged_file_removals,
        hosts_cleanup,
        privileged_commands,
        firefox_nss_commands,
        firefox_profiles,
        shell_config_files,
    })
}

/// Builds the platform-native privilege-elevation command for the privileged steps of `plan`.
///
/// Uses `osascript` with `administrator privileges` on macOS and `pkexec sh -c` on Linux.
/// Returns `None` when `plan` has no privileged steps.
pub fn build_elevated_uninstall_command(plan: &UninstallPlan) -> Option<PrivilegedCommand> {
    if !plan.has_privileged_steps() {
        return None;
    }

    let script = plan.render_privileged_shell_script();

    match plan.setup_platform {
        SetupPlatform::MacOs => {
            let escaped = escape_applescript_string(&script);

            Some(PrivilegedCommand {
                program: "osascript".to_string(),
                args: vec![
                    "-e".to_string(),
                    format!("do shell script \"{escaped}\" with administrator privileges"),
                ],
                description:
                    "Remove Phlox DNS config, managed /etc/hosts block, and local CA with administrator privileges"
                        .to_string(),
            })
        }
        SetupPlatform::Linux(_) => Some(PrivilegedCommand {
            program: "pkexec".to_string(),
            args: vec!["sh".to_string(), "-c".to_string(), script],
            description:
                "Remove Phlox DNS config, managed /etc/hosts block, and local CA with PolicyKit elevation"
                    .to_string(),
        }),
    }
}

/// Executes `plan` directly against an injectable filesystem `root` and [`CommandRunner`] without
/// privilege elevation.
///
/// Intended for non-privileged automated integration tests on temporary directories.
///
/// # Errors
///
/// Returns [`UninstallError`] if removing files, updating `/etc/hosts`, updating shell configs,
/// invoking commands, or deleting `phlox_dir` fails.
pub fn apply_uninstall_plan_to_root(
    root: &Path,
    plan: &UninstallPlan,
    runner: &dyn CommandRunner,
) -> Result<UninstallReport, UninstallError> {
    validate_safe_phlox_dir(&plan.phlox_dir, &plan.home_dir)?;

    let mut warnings = Vec::new();
    let mut steps = Vec::with_capacity(6);

    // Step 1: Stop running services.
    let service_stop = stop_daemon_if_running(plan.socket_path.as_deref());
    let step1_detail = describe_service_stop(&service_stop, &mut warnings);
    steps.push(UninstallStepResult {
        step_number: 1,
        title: "Stop running services".to_string(),
        completed: true,
        detail: step1_detail,
    });

    // Step 2: Remove local DNS config files under `root` and run DNS reload commands.
    let mut removed_files = Vec::new();
    let mut dns_removed = Vec::new();

    for removal in &plan.privileged_file_removals {
        if !is_dns_relative_path(&removal.relative_path) {
            continue;
        }

        let target = removal.path_under(root);
        if remove_file_if_exists(&target)? {
            removed_files.push(target.clone());
            dns_removed.push(target.display().to_string());
        }
    }

    for cmd in &plan.privileged_commands {
        if is_dns_reload_command(cmd) {
            runner.run(&cmd.program, &cmd.args)?;
        }
    }

    steps.push(UninstallStepResult {
        step_number: 2,
        title: "Remove local wildcard DNS config".to_string(),
        completed: true,
        detail: if dns_removed.is_empty() {
            "No local DNS config files needed removal.".to_string()
        } else {
            format!("Removed {}.", dns_removed.join(", "))
        },
    });

    // Step 3: Remove managed /etc/hosts block.
    let mut hosts_domains_removed = Vec::new();
    if let Some(hosts_plan) = &plan.hosts_cleanup {
        apply_hosts_plan_to_path(&hosts_plan.hosts_path, hosts_plan)?;
        hosts_domains_removed = hosts_plan.removed_domains.clone();
    }

    steps.push(UninstallStepResult {
        step_number: 3,
        title: "Remove managed /etc/hosts block".to_string(),
        completed: true,
        detail: if plan.hosts_cleanup.is_some() {
            format!(
                "Stripped Phlox managed block ({} domain(s)) from {}.",
                hosts_domains_removed.len(),
                plan.hosts_path.display()
            )
        } else {
            "No Phlox managed block present in hosts file.".to_string()
        },
    });

    // Step 4: Remove local CA cert from OS & Firefox trust stores.
    let mut ca_removed_files = Vec::new();

    for removal in &plan.privileged_file_removals {
        if is_dns_relative_path(&removal.relative_path) {
            continue;
        }

        let target = removal.path_under(root);
        if remove_file_if_exists(&target)? {
            removed_files.push(target.clone());
            ca_removed_files.push(target.display().to_string());
        }
    }

    for cmd in &plan.privileged_commands {
        if !is_dns_reload_command(cmd) {
            runner.run(&cmd.program, &cmd.args)?;
        }
    }

    run_firefox_nss_removals(&plan.firefox_nss_commands, runner, &mut warnings);

    steps.push(UninstallStepResult {
        step_number: 4,
        title: "Remove local CA certificate from OS & Firefox trust stores".to_string(),
        completed: true,
        detail: format!(
            "Processed OS CA removal ({} file(s) removed) and {} Firefox NSS profile(s).",
            ca_removed_files.len(),
            plan.firefox_nss_commands.len()
        ),
    });

    // Step 5: Remove shell PATH entries.
    let updated_shell_files = remove_all_shell_path_setups(&plan.home_dir)?;
    steps.push(UninstallStepResult {
        step_number: 5,
        title: "Remove shell PATH entries".to_string(),
        completed: true,
        detail: if updated_shell_files.is_empty() {
            "No shell config files contained Phlox PATH blocks.".to_string()
        } else {
            format!(
                "Cleaned Phlox PATH block from {} shell config file(s).",
                updated_shell_files.len()
            )
        },
    });

    // Step 6: Remove ~/.phlox directory.
    let phlox_dir_removed = remove_dir_if_exists(&plan.phlox_dir)?;
    steps.push(UninstallStepResult {
        step_number: 6,
        title: "Remove ~/.phlox directory".to_string(),
        completed: true,
        detail: if phlox_dir_removed {
            format!("Deleted {}.", plan.phlox_dir.display())
        } else {
            format!("{} was already absent.", plan.phlox_dir.display())
        },
    });

    Ok(UninstallReport {
        service_stop,
        steps,
        removed_files,
        hosts_domains_removed,
        updated_shell_files,
        phlox_dir_removed,
        warnings,
    })
}

/// Executes `plan` on the real host OS by stopping `phloxd`, invoking the platform elevation
/// wrapper once for all privileged steps (DNS, `/etc/hosts`, OS CA), removing Firefox NSS certs,
/// cleaning shell `PATH` entries, and deleting `~/.phlox`.
///
/// # Errors
///
/// Returns [`UninstallError`] if privilege elevation, shell cleanup, or deleting `phlox_dir` fails.
pub fn execute_uninstall_plan(
    plan: &UninstallPlan,
    runner: &dyn CommandRunner,
) -> Result<UninstallReport, UninstallError> {
    validate_safe_phlox_dir(&plan.phlox_dir, &plan.home_dir)?;

    let mut warnings = Vec::new();
    let mut steps = Vec::with_capacity(6);

    // Step 1: Stop running services.
    let service_stop = stop_daemon_if_running(plan.socket_path.as_deref());
    let step1_detail = describe_service_stop(&service_stop, &mut warnings);
    steps.push(UninstallStepResult {
        step_number: 1,
        title: "Stop running services".to_string(),
        completed: true,
        detail: step1_detail,
    });

    // Steps 2-4 (privileged OS portion) in a single elevated prompt.
    let mut removed_files = Vec::new();
    let mut hosts_domains_removed = Vec::new();

    if let Some(elevated) = build_elevated_uninstall_command(plan) {
        runner.run(&elevated.program, &elevated.args)?;

        for removal in &plan.privileged_file_removals {
            removed_files.push(removal.absolute_path());
        }

        if let Some(hosts_plan) = &plan.hosts_cleanup {
            hosts_domains_removed = hosts_plan.removed_domains.clone();
        }
    }

    let dns_count = plan
        .privileged_file_removals
        .iter()
        .filter(|item| is_dns_relative_path(&item.relative_path))
        .count();

    steps.push(UninstallStepResult {
        step_number: 2,
        title: "Remove local wildcard DNS config".to_string(),
        completed: true,
        detail: if dns_count == 0 {
            "No local DNS config files needed removal.".to_string()
        } else {
            format!("Removed {dns_count} local DNS config file(s).")
        },
    });

    steps.push(UninstallStepResult {
        step_number: 3,
        title: "Remove managed /etc/hosts block".to_string(),
        completed: true,
        detail: if plan.hosts_cleanup.is_some() {
            format!(
                "Stripped Phlox managed block ({} domain(s)) from {}.",
                hosts_domains_removed.len(),
                plan.hosts_path.display()
            )
        } else {
            "No Phlox managed block present in hosts file.".to_string()
        },
    });

    // Step 4 (user-level Firefox NSS portion).
    run_firefox_nss_removals(&plan.firefox_nss_commands, runner, &mut warnings);

    steps.push(UninstallStepResult {
        step_number: 4,
        title: "Remove local CA certificate from OS & Firefox trust stores".to_string(),
        completed: true,
        detail: format!(
            "Processed OS trust store cleanup and {} Firefox NSS profile(s).",
            plan.firefox_nss_commands.len()
        ),
    });

    // Step 5: Remove shell PATH entries.
    let updated_shell_files = remove_all_shell_path_setups(&plan.home_dir)?;
    steps.push(UninstallStepResult {
        step_number: 5,
        title: "Remove shell PATH entries".to_string(),
        completed: true,
        detail: if updated_shell_files.is_empty() {
            "No shell config files contained Phlox PATH blocks.".to_string()
        } else {
            format!(
                "Cleaned Phlox PATH block from {} shell config file(s).",
                updated_shell_files.len()
            )
        },
    });

    // Step 6: Remove ~/.phlox directory.
    let phlox_dir_removed = remove_dir_if_exists(&plan.phlox_dir)?;
    steps.push(UninstallStepResult {
        step_number: 6,
        title: "Remove ~/.phlox directory".to_string(),
        completed: true,
        detail: if phlox_dir_removed {
            format!("Deleted {}.", plan.phlox_dir.display())
        } else {
            format!("{} was already absent.", plan.phlox_dir.display())
        },
    });

    Ok(UninstallReport {
        service_stop,
        steps,
        removed_files,
        hosts_domains_removed,
        updated_shell_files,
        phlox_dir_removed,
        warnings,
    })
}

/// Plans removal of local wildcard `*.test` DNS config files and platform reload commands.
fn plan_dns_removals(
    system_root: &Path,
    platform: SetupPlatform,
    removals: &mut Vec<UninstallFileRemoval>,
    commands: &mut Vec<PrivilegedCommand>,
) {
    match platform {
        SetupPlatform::MacOs => {
            if system_root.join(MACOS_RESOLVER_REL_PATH).exists() {
                removals.push(UninstallFileRemoval {
                    relative_path: PathBuf::from(MACOS_RESOLVER_REL_PATH),
                    description: "Remove macOS wildcard *.test resolver file".to_string(),
                });
            }
        }
        SetupPlatform::Linux(_) => {
            if system_root.join(LINUX_SYSTEMD_RESOLVED_REL_PATH).exists() {
                removals.push(UninstallFileRemoval {
                    relative_path: PathBuf::from(LINUX_SYSTEMD_RESOLVED_REL_PATH),
                    description: "Remove systemd-resolved *.test drop-in config".to_string(),
                });
                commands.push(PrivilegedCommand {
                    program: "systemctl".to_string(),
                    args: vec!["restart".to_string(), "systemd-resolved".to_string()],
                    description: "Restart systemd-resolved after removing Phlox DNS config"
                        .to_string(),
                });
            }

            if system_root
                .join(LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH)
                .exists()
            {
                removals.push(UninstallFileRemoval {
                    relative_path: PathBuf::from(LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH),
                    description: "Remove NetworkManager dnsmasq *.test config".to_string(),
                });
                commands.push(PrivilegedCommand {
                    program: "systemctl".to_string(),
                    args: vec!["reload".to_string(), "NetworkManager".to_string()],
                    description: "Reload NetworkManager after removing Phlox DNS config"
                        .to_string(),
                });
            }
        }
    }
}

/// Plans removal of the `# BEGIN PHLOX MANAGED HOSTS` ... `# END PHLOX MANAGED HOSTS` block
/// from `hosts_path` when present.
fn plan_hosts_cleanup(
    hosts_path: &Path,
    platform: SetupPlatform,
) -> Result<Option<HostsSyncPlan>, UninstallError> {
    let contents = match fs::read_to_string(hosts_path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(UninstallError::Hosts(HostsError::ReadFile {
                path: hosts_path.to_path_buf(),
                source,
            }));
        }
    };

    if !contents.contains(HOSTS_BEGIN_MARKER) {
        return Ok(None);
    }

    let empty_desired: Vec<String> = Vec::new();
    let plan = build_hosts_sync_plan(hosts_path, platform, &empty_desired)?;

    Ok(Some(plan))
}

/// Plans removal of Caddy's local CA certificate from the OS trust store.
fn plan_os_ca_removals(
    system_root: &Path,
    platform: CaTrustPlatform,
    ca_cert_path: &Path,
    ca_cert_exists: bool,
    phlox_dir_exists: bool,
    removals: &mut Vec<UninstallFileRemoval>,
    commands: &mut Vec<PrivilegedCommand>,
) {
    match platform {
        CaTrustPlatform::MacOs => {
            if ca_cert_exists {
                commands.push(PrivilegedCommand {
                    program: "security".to_string(),
                    args: vec![
                        "remove-trusted-cert".to_string(),
                        "-d".to_string(),
                        ca_cert_path.display().to_string(),
                    ],
                    description: "Remove Phlox local CA trust setting from macOS System Keychain"
                        .to_string(),
                });
            }

            if ca_cert_exists || phlox_dir_exists {
                commands.push(PrivilegedCommand {
                    program: "security".to_string(),
                    args: vec![
                        "delete-certificate".to_string(),
                        "-c".to_string(),
                        CADDY_LOCAL_AUTHORITY_CN.to_string(),
                        MACOS_SYSTEM_KEYCHAIN_PATH.to_string(),
                    ],
                    description:
                        "Delete Caddy Local Authority certificate from macOS System Keychain"
                            .to_string(),
                });
            }
        }
        CaTrustPlatform::Linux(_) => {
            if system_root.join(LINUX_DEBIAN_CA_REL_PATH).exists() {
                removals.push(UninstallFileRemoval {
                    relative_path: PathBuf::from(LINUX_DEBIAN_CA_REL_PATH),
                    description: "Remove Phlox local CA from Debian/Ubuntu CA store".to_string(),
                });
                commands.push(LinuxCaStore::DebianUbuntu.update_command());
            }

            if system_root.join(LINUX_RHEL_CA_REL_PATH).exists() {
                removals.push(UninstallFileRemoval {
                    relative_path: PathBuf::from(LINUX_RHEL_CA_REL_PATH),
                    description: "Remove Phlox local CA from RHEL/Fedora CA anchor store"
                        .to_string(),
                });
                commands.push(LinuxCaStore::RhelFedora.update_command());
            }
        }
    }
}

/// Plans removal of Firefox's enterprise `policies.json` fallback if it was created for Phlox.
fn plan_firefox_policy_removal(
    system_root: &Path,
    platform: CaTrustPlatform,
    ca_cert_path: &Path,
    removals: &mut Vec<UninstallFileRemoval>,
) {
    let rel_path = platform.firefox_policies_relative_path();
    let policy_path = system_root.join(rel_path);

    let Ok(contents) = fs::read_to_string(&policy_path) else {
        return;
    };

    let cert_str = ca_cert_path.display().to_string();
    let lower = contents.to_ascii_lowercase();

    if contents.contains(&cert_str) || lower.contains(".phlox") || lower.contains("phlox") {
        removals.push(UninstallFileRemoval {
            relative_path: PathBuf::from(rel_path),
            description: "Remove Phlox Firefox enterprise CA policy file".to_string(),
        });
    }
}

/// Builds the user-level `certutil -D` command to remove `Phlox Local CA` from one Firefox profile.
fn build_firefox_certutil_delete_command(profile_dir: &Path) -> PrivilegedCommand {
    PrivilegedCommand {
        program: "certutil".to_string(),
        args: vec![
            "-D".to_string(),
            "-n".to_string(),
            PHLOX_CA_NICKNAME.to_string(),
            "-d".to_string(),
            format!("sql:{}", profile_dir.display()),
        ],
        description: format!(
            "Remove Phlox Local CA from Firefox profile {}",
            profile_dir.display()
        ),
    }
}

/// Returns all shell rc/config files under `home_dir` that currently contain a Phlox `PATH` block.
fn detect_shell_files_with_phlox_path(home_dir: &Path) -> Vec<PathBuf> {
    let candidates = [
        home_dir.join(".zshrc"),
        home_dir.join(".bashrc"),
        home_dir.join(".bash_profile"),
        home_dir.join(".config").join("fish").join("config.fish"),
    ];

    candidates
        .into_iter()
        .filter(|path| {
            path.is_file()
                && fs::read_to_string(path)
                    .map(|contents| has_phlox_path_block(&contents))
                    .unwrap_or(false)
        })
        .collect()
}

/// Attempts to cleanly stop a running `phloxd` instance over IPC if `socket_path` exists.
fn stop_daemon_if_running(socket_path: Option<&Path>) -> ServiceStopOutcome {
    let Some(path) = socket_path else {
        return ServiceStopOutcome::NotRunning;
    };

    if !path.exists() {
        return ServiceStopOutcome::NotRunning;
    }

    let client = IpcClient::new(path.to_path_buf());

    match client.shutdown() {
        Ok(()) => ServiceStopOutcome::Stopped,
        Err(err) => ServiceStopOutcome::Warning(format!(
            "could not reach phloxd on {} ({err}); continuing uninstall",
            path.display()
        )),
    }
}

/// Converts a [`ServiceStopOutcome`] into a human-readable detail string, recording warnings if any.
fn describe_service_stop(outcome: &ServiceStopOutcome, warnings: &mut Vec<String>) -> String {
    match outcome {
        ServiceStopOutcome::Stopped => {
            "Stopped phloxd and all managed child services cleanly.".to_string()
        }
        ServiceStopOutcome::NotRunning => "phloxd was not running.".to_string(),
        ServiceStopOutcome::Warning(msg) => {
            warnings.push(msg.clone());
            msg.clone()
        }
    }
}

/// Runs user-level Firefox NSS `certutil -D` commands as best-effort cleanup, recording non-fatal
/// failures as warnings so uninstall completes cleanly even if a profile never trusted the CA.
fn run_firefox_nss_removals(
    commands: &[PrivilegedCommand],
    runner: &dyn CommandRunner,
    warnings: &mut Vec<String>,
) {
    for cmd in commands {
        if let Err(err) = runner.run(&cmd.program, &cmd.args) {
            warnings.push(format!("{}: {err}", cmd.description));
        }
    }
}

/// Ensures `phlox_dir` is a safe directory to delete (never empty, `/`, or `home_dir` itself).
fn validate_safe_phlox_dir(phlox_dir: &Path, home_dir: &Path) -> Result<(), UninstallError> {
    if phlox_dir.as_os_str().is_empty() || phlox_dir == Path::new("/") || phlox_dir == home_dir {
        return Err(UninstallError::UnsafePhloxDir(phlox_dir.to_path_buf()));
    }

    Ok(())
}

/// Removes a single file if it exists, returning `Ok(true)` if removed or `Ok(false)` if absent.
fn remove_file_if_exists(path: &Path) -> Result<bool, UninstallError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(UninstallError::RemoveFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Recursively deletes `dir` if it exists, returning `Ok(true)` if removed or `Ok(false)` if absent.
fn remove_dir_if_exists(dir: &Path) -> Result<bool, UninstallError> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(UninstallError::RemoveDir {
            path: dir.to_path_buf(),
            source,
        }),
    }
}

/// Returns `true` when `rel_path` corresponds to a Phlox wildcard `*.test` DNS config file.
fn is_dns_relative_path(rel_path: &Path) -> bool {
    rel_path == Path::new(MACOS_RESOLVER_REL_PATH)
        || rel_path == Path::new(LINUX_SYSTEMD_RESOLVED_REL_PATH)
        || rel_path == Path::new(LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH)
}

/// Returns `true` when `cmd` is a Linux DNS resolver reload/restart command.
fn is_dns_reload_command(cmd: &PrivilegedCommand) -> bool {
    cmd.program == "systemctl"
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
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Mock [`CommandRunner`] recording invoked commands in memory.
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

    /// Creates a unique temporary directory for an isolated unit test.
    fn temp_workspace(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "phlox-uninstall-unit-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp workspace");
        dir
    }

    #[test]
    fn refuses_to_delete_root_or_home_directory() {
        let home = PathBuf::from("/tmp/fake-home");

        assert!(matches!(
            validate_safe_phlox_dir(Path::new("/"), &home),
            Err(UninstallError::UnsafePhloxDir(_))
        ));
        assert!(matches!(
            validate_safe_phlox_dir(&home, &home),
            Err(UninstallError::UnsafePhloxDir(_))
        ));
        assert!(validate_safe_phlox_dir(&home.join(".phlox"), &home).is_ok());
    }

    #[test]
    fn empty_environment_produces_empty_plan_and_no_elevated_command() {
        let ws = temp_workspace("empty");
        let config = UninstallConfig {
            system_root: ws.join("sysroot"),
            home_dir: ws.join("home"),
            phlox_dir: ws.join("home/.phlox"),
            socket_path: None,
            hosts_path: ws.join("sysroot/etc/hosts"),
            setup_platform: SetupPlatform::MacOs,
            ca_platform: CaTrustPlatform::MacOs,
            certutil_available: true,
        };

        let plan = build_uninstall_plan(&config).expect("build empty plan");
        assert!(plan.is_empty());
        assert!(!plan.has_privileged_steps());
        assert!(build_elevated_uninstall_command(&plan).is_none());

        let checklist = plan.checklist_items();
        assert_eq!(checklist.len(), 6);
        assert!(checklist.iter().all(|item| !item.detected));

        let guide = plan.render_uninstall_guide();
        assert!(guide.contains("# Phlox Clean Uninstall Guide"));
        assert!(guide.contains(PROJECT_FILES_PRESERVED_NOTICE));
        assert!(guide.contains("/etc/resolver/test"));
        assert!(guide.contains(CADDY_LOCAL_AUTHORITY_CN));
        assert!(guide.contains(PHLOX_PATH_BEGIN_MARKER));

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn execute_uninstall_plan_invokes_platform_elevation_wrapper_once() {
        let ws = temp_workspace("elevated");
        let sysroot = ws.join("sysroot");
        let home = ws.join("home");
        let phlox_dir = home.join(".phlox");
        fs::create_dir_all(sysroot.join("etc/resolver")).expect("create resolver dir");
        fs::write(
            sysroot.join(MACOS_RESOLVER_REL_PATH),
            "nameserver 127.0.0.1\n",
        )
        .expect("write resolver");
        fs::create_dir_all(&phlox_dir).expect("create phlox_dir");

        let config = UninstallConfig {
            system_root: sysroot.clone(),
            home_dir: home.clone(),
            phlox_dir: phlox_dir.clone(),
            socket_path: None,
            hosts_path: sysroot.join("etc/hosts"),
            setup_platform: SetupPlatform::MacOs,
            ca_platform: CaTrustPlatform::MacOs,
            certutil_available: false,
        };

        let plan = build_uninstall_plan(&config).expect("build plan");
        assert!(plan.has_privileged_steps());

        let runner = RecordingRunner::new();
        let report = execute_uninstall_plan(&plan, &runner).expect("execute plan");

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "osascript");
        assert!(calls[0].1[1].contains("with administrator privileges"));
        assert!(calls[0].1[1].contains("/etc/resolver/test"));
        assert!(report.phlox_dir_removed);
        assert!(!phlox_dir.exists());

        let _ = fs::remove_dir_all(&ws);
    }
}
