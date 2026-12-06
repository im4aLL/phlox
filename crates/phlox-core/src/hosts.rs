//! Managed `/etc/hosts` fallback planner and marker-block renderer for non-`.test` domains.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::project::{requires_hosts_fallback, Project};
use crate::setup::{
    escape_applescript_string, shell_quote, CommandRunner, PrivilegedCommand, SetupError,
    SetupPlatform,
};

/// Default absolute path to the OS hosts file on macOS and Linux.
pub const DEFAULT_HOSTS_PATH: &str = "/etc/hosts";

/// Opening delimiter line for the Phlox-managed block inside `/etc/hosts`.
pub const HOSTS_BEGIN_MARKER: &str = "# BEGIN PHLOX MANAGED HOSTS";

/// Closing delimiter line for the Phlox-managed block inside `/etc/hosts`.
pub const HOSTS_END_MARKER: &str = "# END PHLOX MANAGED HOSTS";

/// Loopback IPv4 address written for Phlox-managed custom TLD entries.
pub const DEFAULT_HOSTS_IP: &str = "127.0.0.1";

/// Errors returned while inspecting, planning, or applying `/etc/hosts` fallback updates.
#[derive(Debug, Error)]
pub enum HostsError {
    /// Reading the target hosts file failed.
    #[error("failed to read hosts file {path}: {source}")]
    ReadFile {
        /// Hosts file path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Creating parent directories for the target hosts file failed.
    #[error("failed to create directory {path}: {source}")]
    CreateDir {
        /// Directory path that could not be created.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Writing the updated hosts file failed.
    #[error("failed to write hosts file {path}: {source}")]
    WriteFile {
        /// Hosts file path that could not be written.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The hosts file contains an unclosed Phlox begin marker without a matching end marker.
    #[error(
        "hosts file {path} contains `{HOSTS_BEGIN_MARKER}` without matching `{HOSTS_END_MARKER}`"
    )]
    MalformedManagedBlock {
        /// Path of the hosts file with a broken marker block.
        path: PathBuf,
    },

    /// Executing the privileged elevation command failed.
    #[error(transparent)]
    PrivilegedExecution(#[from] SetupError),
}

/// Observed synchronization state between Phlox non-`.test` domains and the managed hosts block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostsSyncStatus {
    /// Path of the hosts file inspected (usually `/etc/hosts` or a test file).
    pub hosts_path: PathBuf,
    /// Sorted unique non-`.test` domains currently registered in Phlox.
    pub desired_domains: Vec<String>,
    /// Sorted unique domains currently present inside Phlox's managed block.
    pub current_domains: Vec<String>,
    /// Domains required by Phlox projects that are missing from `/etc/hosts`.
    pub missing_domains: Vec<String>,
    /// Domains still present in Phlox's managed block that are no longer needed.
    pub stale_domains: Vec<String>,
    /// `true` when `/etc/hosts` differs from the desired non-`.test` domain set.
    pub needs_sync: bool,
}

impl HostsSyncStatus {
    /// Returns `true` when `domain` is currently present inside Phlox's managed hosts block.
    pub fn is_domain_synced(&self, domain: &str) -> bool {
        let normalized = domain.trim().to_ascii_lowercase();

        self.current_domains
            .iter()
            .any(|entry| entry == &normalized)
    }
}

/// Explicit, inspectable plan for updating Phlox's managed block inside `/etc/hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostsSyncPlan {
    /// Target operating system platform used to choose the privilege-elevation wrapper.
    pub platform: SetupPlatform,
    /// Target hosts file path (usually `/etc/hosts` or an injectable test path).
    pub hosts_path: PathBuf,
    /// Complete updated hosts file contents with all non-Phlox entries preserved verbatim.
    pub updated_contents: String,
    /// Domains that will be added to the managed block.
    pub added_domains: Vec<String>,
    /// Domains that will be removed from the managed block.
    pub removed_domains: Vec<String>,
}

impl HostsSyncPlan {
    /// Returns `true` when applying this plan makes no domain additions or removals.
    pub fn is_noop(&self) -> bool {
        self.added_domains.is_empty() && self.removed_domains.is_empty()
    }

    /// Renders a POSIX shell script that updates `hosts_path` atomically via a temporary file.
    pub fn render_shell_script(&self) -> String {
        let target = self.hosts_path.display().to_string();
        let quoted_target = shell_quote(&target);
        let temp_target = format!("{target}.phlox.tmp");
        let quoted_temp = shell_quote(&temp_target);

        let mut script = String::from("set -e\n");

        if let Some(parent) = self.hosts_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = writeln!(
                    script,
                    "mkdir -p {}",
                    shell_quote(&parent.display().to_string())
                );
            }
        }

        let _ = writeln!(
            script,
            "cat <<'PHLOX_HOSTS_EOF' > {quoted_temp}\n{}PHLOX_HOSTS_EOF",
            self.updated_contents
        );
        let _ = writeln!(script, "mv {quoted_temp} {quoted_target}");

        script
    }
}

/// Extracts sorted, deduplicated non-`.test` project domains that require `/etc/hosts` fallback.
pub fn desired_hosts_domains(projects: &[Project]) -> Vec<String> {
    desired_hosts_domains_from_iter(projects.iter().map(|project| project.domain.as_str()))
}

/// Extracts sorted, deduplicated non-`.test` domains from an arbitrary iterator of domain strings.
pub fn desired_hosts_domains_from_iter<'a, I>(domains: I) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut set = BTreeSet::new();

    for raw in domains {
        let normalized = raw.trim().to_ascii_lowercase();

        if !normalized.is_empty() && requires_hosts_fallback(&normalized) {
            set.insert(normalized);
        }
    }

    set.into_iter().collect()
}

/// Extracts all hostnames currently listed inside the Phlox managed block of `contents`.
///
/// # Errors
///
/// Returns [`HostsError::MalformedManagedBlock`] if [`HOSTS_BEGIN_MARKER`] appears without a
/// matching [`HOSTS_END_MARKER`].
pub fn extract_managed_domains(
    contents: &str,
    path: &Path,
) -> Result<BTreeSet<String>, HostsError> {
    let mut domains = BTreeSet::new();
    let mut in_block = false;

    for raw_line in contents.lines() {
        let trimmed = raw_line.trim();

        if trimmed == HOSTS_BEGIN_MARKER {
            in_block = true;
            continue;
        }

        if trimmed == HOSTS_END_MARKER {
            in_block = false;
            continue;
        }

        if !in_block || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let without_comment = trimmed.split('#').next().unwrap_or(trimmed).trim();
        let mut tokens = without_comment.split_whitespace();

        // First token is the IP address; remaining tokens on the line are hostnames.
        if tokens.next().is_none() {
            continue;
        }

        for host in tokens {
            let normalized = host.trim().to_ascii_lowercase();

            if !normalized.is_empty() {
                domains.insert(normalized);
            }
        }
    }

    if in_block {
        return Err(HostsError::MalformedManagedBlock {
            path: path.to_path_buf(),
        });
    }

    Ok(domains)
}

/// Renders updated `/etc/hosts` contents with the Phlox managed block added, updated, or removed.
///
/// All host entries outside `# BEGIN PHLOX MANAGED HOSTS` ... `# END PHLOX MANAGED HOSTS` are
/// preserved untouched. When `domains` contains no non-`.test` entries, the managed block is
/// cleanly removed.
///
/// # Errors
///
/// Returns [`HostsError::MalformedManagedBlock`] if `existing_contents` has an unclosed begin
/// marker.
pub fn render_hosts_with_managed_domains(
    existing_contents: &str,
    domains: &[String],
    path: &Path,
) -> Result<String, HostsError> {
    let filtered_domains = desired_hosts_domains_from_iter(domains.iter().map(String::as_str));

    let mut before_block: Vec<&str> = Vec::new();
    let mut after_block: Vec<&str> = Vec::new();
    let mut found_block = false;
    let mut in_block = false;

    for line in existing_contents.lines() {
        let trimmed = line.trim();

        if !found_block && trimmed == HOSTS_BEGIN_MARKER {
            found_block = true;
            in_block = true;
            continue;
        }

        if in_block {
            if trimmed == HOSTS_END_MARKER {
                in_block = false;
            }
            continue;
        }

        if found_block {
            after_block.push(line);
        } else {
            before_block.push(line);
        }
    }

    if in_block {
        return Err(HostsError::MalformedManagedBlock {
            path: path.to_path_buf(),
        });
    }

    let managed_block = render_managed_block(&filtered_domains);
    let mut output_lines: Vec<String> = before_block.into_iter().map(str::to_string).collect();

    if let Some(block_lines) = managed_block {
        if !output_lines.is_empty()
            && !output_lines
                .last()
                .is_some_and(|line| line.trim().is_empty())
        {
            output_lines.push(String::new());
        }

        output_lines.extend(block_lines);

        if !after_block.is_empty()
            && !after_block
                .first()
                .is_some_and(|line| line.trim().is_empty())
        {
            output_lines.push(String::new());
        }
    } else if found_block {
        // Avoid leaving duplicate blank separator lines behind when removing the managed block.
        while output_lines
            .last()
            .is_some_and(|line| line.trim().is_empty())
        {
            output_lines.pop();
        }

        while after_block
            .first()
            .is_some_and(|line| line.trim().is_empty())
        {
            after_block.remove(0);
        }

        if !output_lines.is_empty() && !after_block.is_empty() {
            output_lines.push(String::new());
        }
    }

    output_lines.extend(after_block.into_iter().map(str::to_string));

    if output_lines.is_empty() {
        return Ok(String::new());
    }

    let mut rendered = output_lines.join("\n");
    rendered.push('\n');

    Ok(rendered)
}

/// Inspects `hosts_path` and computes the [`HostsSyncStatus`] against `desired_domains`.
///
/// Missing files are treated as empty so tests and fresh environments work cleanly.
///
/// # Errors
///
/// Returns [`HostsError`] if reading `hosts_path` fails or its managed block is malformed.
pub fn inspect_hosts_status(
    hosts_path: &Path,
    desired_domains: &[String],
) -> Result<HostsSyncStatus, HostsError> {
    let contents = read_hosts_file_or_empty(hosts_path)?;
    let current_set = extract_managed_domains(&contents, hosts_path)?;
    let desired_list = desired_hosts_domains_from_iter(desired_domains.iter().map(String::as_str));
    let desired_set: BTreeSet<String> = desired_list.iter().cloned().collect();

    let missing_domains: Vec<String> = desired_set.difference(&current_set).cloned().collect();
    let stale_domains: Vec<String> = current_set.difference(&desired_set).cloned().collect();
    let needs_sync = !missing_domains.is_empty() || !stale_domains.is_empty();

    Ok(HostsSyncStatus {
        hosts_path: hosts_path.to_path_buf(),
        desired_domains: desired_list,
        current_domains: current_set.into_iter().collect(),
        missing_domains,
        stale_domains,
        needs_sync,
    })
}

/// Builds an explicit [`HostsSyncPlan`] describing the exact `/etc/hosts` update required.
///
/// # Errors
///
/// Returns [`HostsError`] if reading `hosts_path` fails or its managed block is malformed.
pub fn build_hosts_sync_plan(
    hosts_path: &Path,
    platform: SetupPlatform,
    desired_domains: &[String],
) -> Result<HostsSyncPlan, HostsError> {
    let existing = read_hosts_file_or_empty(hosts_path)?;
    let status = inspect_hosts_status(hosts_path, desired_domains)?;
    let updated_contents =
        render_hosts_with_managed_domains(&existing, &status.desired_domains, hosts_path)?;

    Ok(HostsSyncPlan {
        platform,
        hosts_path: hosts_path.to_path_buf(),
        updated_contents,
        added_domains: status.missing_domains,
        removed_domains: status.stale_domains,
    })
}

/// Builds the platform-native privilege-elevation command that executes `plan`.
///
/// Uses `osascript` with `administrator privileges` on macOS and `pkexec sh -c` on Linux.
pub fn build_elevated_hosts_command(plan: &HostsSyncPlan) -> PrivilegedCommand {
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
                description: format!(
                    "Update Phlox managed block in {} with administrator privileges",
                    plan.hosts_path.display()
                ),
            }
        }
        SetupPlatform::Linux(_) => PrivilegedCommand {
            program: "pkexec".to_string(),
            args: vec!["sh".to_string(), "-c".to_string(), script],
            description: format!(
                "Update Phlox managed block in {} with PolicyKit elevation",
                plan.hosts_path.display()
            ),
        },
    }
}

/// Applies `plan` directly to `hosts_path` without privilege elevation.
///
/// Intended for non-privileged automated tests against temporary files.
///
/// # Errors
///
/// Returns [`HostsError`] if creating parent directories or writing the file fails.
pub fn apply_hosts_plan_to_path(hosts_path: &Path, plan: &HostsSyncPlan) -> Result<(), HostsError> {
    if let Some(parent) = hosts_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| HostsError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }

    fs::write(hosts_path, &plan.updated_contents).map_err(|source| HostsError::WriteFile {
        path: hosts_path.to_path_buf(),
        source,
    })
}

/// Executes `plan` using the platform's privilege-elevation wrapper via an injectable `runner`.
///
/// # Errors
///
/// Returns [`HostsError::PrivilegedExecution`] if spawning or running the elevated command fails.
pub fn execute_privileged_hosts_plan(
    plan: &HostsSyncPlan,
    runner: &dyn CommandRunner,
) -> Result<(), HostsError> {
    let elevated = build_elevated_hosts_command(plan);

    runner
        .run(&elevated.program, &elevated.args)
        .map_err(HostsError::PrivilegedExecution)
}

/// Renders the lines of the managed block, or `None` when `domains` is empty.
fn render_managed_block(domains: &[String]) -> Option<Vec<String>> {
    if domains.is_empty() {
        return None;
    }

    let mut lines = Vec::with_capacity(domains.len() + 2);
    lines.push(HOSTS_BEGIN_MARKER.to_string());

    for domain in domains {
        lines.push(format!("{DEFAULT_HOSTS_IP} {domain}"));
    }

    lines.push(HOSTS_END_MARKER.to_string());

    Some(lines)
}

/// Reads `hosts_path` as UTF-8, returning an empty string when the file does not yet exist.
fn read_hosts_file_or_empty(hosts_path: &Path) -> Result<String, HostsError> {
    match fs::read_to_string(hosts_path) {
        Ok(contents) => Ok(contents),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(source) => Err(HostsError::ReadFile {
            path: hosts_path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use crate::setup::LinuxDnsBackend;

    use super::*;

    /// Mock [`CommandRunner`] recording invoked elevated commands without touching the host OS.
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

    /// Creates a unique temporary hosts file path for isolated unit tests.
    fn temp_hosts_path(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("phlox-hosts-test-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("hosts")
    }

    #[test]
    fn adds_updates_and_removes_managed_block_without_clobbering_host_entries() {
        let hosts_path = temp_hosts_path("lifecycle");
        let original =
            "127.0.0.1 localhost\n::1 localhost\n# User custom entry\n10.0.0.5 intranet.corp\n";
        fs::write(&hosts_path, original).expect("write initial hosts");

        // 1. Add two non-.test domains (.test domains must be ignored).
        let desired = vec![
            "api.myapp.test".to_string(),
            "myapp.local".to_string(),
            "shop.dev".to_string(),
        ];
        let status = inspect_hosts_status(&hosts_path, &desired).expect("inspect initial");
        assert!(status.needs_sync);
        assert_eq!(status.desired_domains, vec!["myapp.local", "shop.dev"]);
        assert_eq!(status.missing_domains, vec!["myapp.local", "shop.dev"]);
        assert!(status.stale_domains.is_empty());

        let plan = build_hosts_sync_plan(&hosts_path, SetupPlatform::MacOs, &desired)
            .expect("build add plan");
        assert!(!plan.is_noop());
        apply_hosts_plan_to_path(&hosts_path, &plan).expect("apply add plan");

        let after_add = fs::read_to_string(&hosts_path).expect("read after add");
        assert!(after_add.contains("127.0.0.1 localhost"));
        assert!(after_add.contains("10.0.0.5 intranet.corp"));
        assert!(after_add.contains(HOSTS_BEGIN_MARKER));
        assert!(after_add.contains("127.0.0.1 myapp.local"));
        assert!(after_add.contains("127.0.0.1 shop.dev"));
        assert!(!after_add.contains("api.myapp.test"));
        assert!(after_add.contains(HOSTS_END_MARKER));

        let synced = inspect_hosts_status(&hosts_path, &desired).expect("inspect synced");
        assert!(!synced.needs_sync);
        assert!(synced.is_domain_synced("myapp.local"));

        // 2. Update: rename shop.dev -> portal.internal.
        let updated_desired = vec!["myapp.local".to_string(), "portal.internal".to_string()];
        let update_status =
            inspect_hosts_status(&hosts_path, &updated_desired).expect("inspect update");
        assert!(update_status.needs_sync);
        assert_eq!(update_status.missing_domains, vec!["portal.internal"]);
        assert_eq!(update_status.stale_domains, vec!["shop.dev"]);

        let update_plan =
            build_hosts_sync_plan(&hosts_path, SetupPlatform::MacOs, &updated_desired)
                .expect("build update plan");
        apply_hosts_plan_to_path(&hosts_path, &update_plan).expect("apply update plan");

        let after_update = fs::read_to_string(&hosts_path).expect("read after update");
        assert!(after_update.contains("127.0.0.1 myapp.local"));
        assert!(after_update.contains("127.0.0.1 portal.internal"));
        assert!(!after_update.contains("shop.dev"));
        assert!(after_update.contains("10.0.0.5 intranet.corp"));

        // 3. Remove all non-.test domains -> managed block cleanly disappears.
        let empty_desired: Vec<String> = Vec::new();
        let remove_plan = build_hosts_sync_plan(&hosts_path, SetupPlatform::MacOs, &empty_desired)
            .expect("build remove plan");
        assert_eq!(
            remove_plan.removed_domains,
            vec!["myapp.local", "portal.internal"]
        );
        apply_hosts_plan_to_path(&hosts_path, &remove_plan).expect("apply remove plan");

        let after_remove = fs::read_to_string(&hosts_path).expect("read after remove");
        assert!(!after_remove.contains(HOSTS_BEGIN_MARKER));
        assert!(!after_remove.contains(HOSTS_END_MARKER));
        assert_eq!(after_remove, original);

        let _ = fs::remove_dir_all(hosts_path.parent().unwrap());
    }

    #[test]
    fn builds_platform_elevation_commands_and_executes_via_runner() {
        let hosts_path = temp_hosts_path("elevation");
        fs::write(&hosts_path, "127.0.0.1 localhost\n").expect("write hosts");

        let desired = vec!["myapp.local".to_string()];
        let mac_plan = build_hosts_sync_plan(&hosts_path, SetupPlatform::MacOs, &desired)
            .expect("build mac plan");
        let mac_runner = RecordingRunner::new();
        execute_privileged_hosts_plan(&mac_plan, &mac_runner).expect("execute mac plan");

        let mac_calls = mac_runner.calls.borrow();
        assert_eq!(mac_calls.len(), 1);
        assert_eq!(mac_calls[0].0, "osascript");
        assert!(mac_calls[0].1[1].contains("with administrator privileges"));
        assert!(mac_calls[0].1[1].contains("myapp.local"));

        let linux_plan = build_hosts_sync_plan(
            &hosts_path,
            SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved),
            &desired,
        )
        .expect("build linux plan");
        let linux_runner = RecordingRunner::new();
        execute_privileged_hosts_plan(&linux_plan, &linux_runner).expect("execute linux plan");

        let linux_calls = linux_runner.calls.borrow();
        assert_eq!(linux_calls.len(), 1);
        assert_eq!(linux_calls[0].0, "pkexec");
        assert_eq!(linux_calls[0].1[0], "sh");
        assert_eq!(linux_calls[0].1[1], "-c");
        assert!(linux_calls[0].1[2].contains("myapp.local"));

        let _ = fs::remove_dir_all(hosts_path.parent().unwrap());
    }

    #[test]
    fn rejects_unclosed_managed_block_without_corrupting_file() {
        let broken = format!("127.0.0.1 localhost\n{HOSTS_BEGIN_MARKER}\n127.0.0.1 old.local\n");
        let result = render_hosts_with_managed_domains(
            &broken,
            &["new.local".to_string()],
            Path::new("/etc/hosts"),
        );

        assert!(matches!(
            result,
            Err(HostsError::MalformedManagedBlock { .. })
        ));
    }
}
