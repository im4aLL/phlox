//! Login shell detection and idempotent `~/.phlox/bin` `PATH` configuration for `zsh`, `bash`,
//! and `fish`.
//!
//! All home directories, OS platform flags, and `$SHELL` values are injectable so every inspection,
//! 1-click apply, and clean removal flow can be verified hermetically without touching the user's
//! real shell configuration files.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Opening marker line for the Phlox-managed `PATH` block inside shell rc/config files.
pub const PHLOX_PATH_BEGIN_MARKER: &str = "# BEGIN PHLOX PATH";

/// Closing marker line for the Phlox-managed `PATH` block inside shell rc/config files.
pub const PHLOX_PATH_END_MARKER: &str = "# END PHLOX PATH";

/// POSIX shell command (`zsh` and `bash`) that prepends `~/.phlox/bin` to `PATH`.
pub const POSIX_PATH_EXPORT_LINE: &str = "export PATH=\"$HOME/.phlox/bin:$PATH\"";

/// Fish shell command that prepends `~/.phlox/bin` to `PATH`.
pub const FISH_PATH_ADD_LINE: &str = "fish_add_path -p \"$HOME/.phlox/bin\"";

/// Supported login shells for 1-click and guided `~/.phlox/bin` `PATH` setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellKind {
    /// Z shell (`~/.zshrc`).
    Zsh,
    /// Bourne-Again shell (`~/.bash_profile` on macOS, `~/.bashrc` on Linux).
    Bash,
    /// Friendly Interactive shell (`~/.config/fish/config.fish`).
    Fish,
}

impl ShellKind {
    /// All supported shells in display order.
    pub const ALL: [Self; 3] = [Self::Zsh, Self::Bash, Self::Fish];

    /// Returns the canonical lowercase shell identifier (`"zsh"`, `"bash"`, or `"fish"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
        }
    }

    /// Returns a human-readable shell label for UI controls.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
        }
    }

    /// Parses a shell name or full executable path (such as `"/bin/zsh"`, `"/opt/homebrew/bin/fish"`,
    /// or `"bash"`).
    pub fn from_shell_path(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            return None;
        }

        let basename = Path::new(trimmed)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(trimmed);

        match basename.to_ascii_lowercase().as_str() {
            "zsh" => Some(Self::Zsh),
            "bash" => Some(Self::Bash),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    /// Resolves the target shell rc/config file path under `home_dir`.
    ///
    /// On macOS (`is_macos = true`), `bash` targets `~/.bash_profile` because macOS terminals
    /// launch login shells; on Linux (`is_macos = false`), `bash` targets `~/.bashrc`.
    pub fn config_file_path(self, home_dir: &Path, is_macos: bool) -> PathBuf {
        match self {
            Self::Zsh => home_dir.join(".zshrc"),
            Self::Bash => {
                if is_macos {
                    home_dir.join(".bash_profile")
                } else {
                    home_dir.join(".bashrc")
                }
            }
            Self::Fish => home_dir.join(".config").join("fish").join("config.fish"),
        }
    }

    /// Resolves the target shell rc/config file path under `home_dir` for the current host OS.
    pub fn default_config_file_path(self, home_dir: &Path) -> PathBuf {
        self.config_file_path(home_dir, cfg!(target_os = "macos"))
    }

    /// Returns the single shell command line that prepends `~/.phlox/bin` to `PATH`.
    pub fn path_command_line(self) -> &'static str {
        match self {
            Self::Zsh | Self::Bash => POSIX_PATH_EXPORT_LINE,
            Self::Fish => FISH_PATH_ADD_LINE,
        }
    }
}

impl std::fmt::Display for ShellKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Inspection snapshot of a single shell's `~/.phlox/bin` `PATH` configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPathStatus {
    /// Target shell inspected.
    pub shell: ShellKind,
    /// Resolved rc/config file path (e.g. `~/.zshrc`, `~/.bashrc`, `~/.config/fish/config.fish`).
    pub config_path: PathBuf,
    /// `true` when `config_path` currently exists on disk.
    pub file_exists: bool,
    /// `true` when `config_path` contains a Phlox-managed `PATH` block.
    pub configured: bool,
    /// Exact copyable snippet for manual guided setup.
    pub manual_snippet: String,
}

/// Outcome returned by [`apply_shell_path_setup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPathApplyResult {
    /// Shell that was configured.
    pub shell: ShellKind,
    /// Path of the rc/config file that was created or updated.
    pub config_path: PathBuf,
    /// `true` if the Phlox `PATH` block was already up-to-date and no changes were needed.
    pub already_configured: bool,
}

/// Errors returned while reading or updating shell configuration files.
#[derive(Debug, Error)]
pub enum ShellPathError {
    /// Creating a missing parent directory (such as `~/.config/fish`) failed.
    #[error("failed to create shell config directory {path}: {source}")]
    CreateDir {
        /// Directory path that could not be created.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Reading an existing shell rc/config file failed.
    #[error("failed to read shell config file {path}: {source}")]
    ReadFile {
        /// File path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Writing the updated shell rc/config file failed.
    #[error("failed to write shell config file {path}: {source}")]
    WriteFile {
        /// File path that could not be written.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Detects the user's login [`ShellKind`] from the current process `$SHELL` environment variable.
pub fn detect_current_shell() -> ShellKind {
    let raw = std::env::var("SHELL").ok();

    detect_shell_with_os(raw.as_deref(), cfg!(target_os = "macos"))
}

/// Detects the login [`ShellKind`] from an injectable `$SHELL` value and OS flag.
///
/// Falls back to [`ShellKind::Zsh`] on macOS and [`ShellKind::Bash`] on Linux/other systems when
/// `$SHELL` is missing or points to an unrecognized shell.
pub fn detect_shell_with_os(shell_env: Option<&str>, is_macos: bool) -> ShellKind {
    if let Some(parsed) = shell_env.and_then(ShellKind::from_shell_path) {
        return parsed;
    }

    if is_macos {
        ShellKind::Zsh
    } else {
        ShellKind::Bash
    }
}

/// Renders the exact marked Phlox `PATH` block for `shell` (without a trailing newline).
pub fn render_shell_path_block(shell: ShellKind) -> String {
    format!(
        "{PHLOX_PATH_BEGIN_MARKER}\n{}\n{PHLOX_PATH_END_MARKER}",
        shell.path_command_line()
    )
}

/// Returns the exact copyable manual setup snippet for `shell`.
///
/// Uses the same `# BEGIN PHLOX PATH` ... `# END PHLOX PATH` markers as 1-click setup so manual
/// installations are detected consistently and can be removed cleanly during uninstall.
pub fn manual_shell_path_snippet(shell: ShellKind) -> String {
    render_shell_path_block(shell)
}

/// Returns `true` when `contents` contains a valid `# BEGIN PHLOX PATH` ... `# END PHLOX PATH` block.
pub fn has_phlox_path_block(contents: &str) -> bool {
    let mut in_block = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();

        if !in_block && line == PHLOX_PATH_BEGIN_MARKER {
            in_block = true;
            continue;
        }

        if in_block && line == PHLOX_PATH_END_MARKER {
            return true;
        }
    }

    false
}

/// Inserts or updates the Phlox `PATH` marked block inside `existing` for `shell`.
///
/// Preserves all surrounding user configuration and guarantees idempotency across repeated runs
/// (never producing duplicate Phlox blocks).
pub fn upsert_phlox_path_block(existing: &str, shell: ShellKind) -> String {
    let block = render_shell_path_block(shell);

    if has_phlox_path_block(existing) {
        return replace_phlox_path_blocks(existing, &block);
    }

    let trimmed_end = existing.trim_end_matches(['\r', '\n']);

    if trimmed_end.is_empty() {
        return format!("{block}\n");
    }

    format!("{trimmed_end}\n\n{block}\n")
}

/// Removes all Phlox `PATH` marked blocks from `existing`, returning `(updated_contents, removed)`.
///
/// Preserves all surrounding user configuration and cleans up the separator blank line inserted
/// above the block so repeated install -> remove cycles leave the file clean.
pub fn remove_phlox_path_block(existing: &str) -> (String, bool) {
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut in_block = false;
    let mut removed = false;

    for raw_line in existing.lines() {
        let trimmed = raw_line.trim();

        if !in_block && trimmed == PHLOX_PATH_BEGIN_MARKER {
            in_block = true;
            removed = true;

            // Remove the single blank separator line inserted immediately before the block.
            if kept_lines.last().is_some_and(|line| line.trim().is_empty()) {
                kept_lines.pop();
            }

            continue;
        }

        if in_block {
            if trimmed == PHLOX_PATH_END_MARKER {
                in_block = false;
            }
            continue;
        }

        kept_lines.push(raw_line);
    }

    if !removed {
        return (existing.to_string(), false);
    }

    if kept_lines.is_empty() {
        return (String::new(), true);
    }

    let mut rendered = kept_lines.join("\n");
    rendered.push('\n');

    (rendered, true)
}

/// Inspects whether `shell` has the Phlox `PATH` block configured under `home_dir`.
pub fn inspect_shell_path_status(
    home_dir: &Path,
    shell: ShellKind,
    is_macos: bool,
) -> ShellPathStatus {
    let config_path = shell.config_file_path(home_dir, is_macos);
    let file_exists = config_path.is_file();
    let configured = if file_exists {
        fs::read_to_string(&config_path)
            .map(|contents| has_phlox_path_block(&contents))
            .unwrap_or(false)
    } else {
        false
    };

    ShellPathStatus {
        shell,
        config_path,
        file_exists,
        configured,
        manual_snippet: manual_shell_path_snippet(shell),
    }
}

/// Inspects `PATH` configuration status across all supported shells (`zsh`, `bash`, `fish`).
pub fn inspect_all_shells(home_dir: &Path, is_macos: bool) -> Vec<ShellPathStatus> {
    ShellKind::ALL
        .iter()
        .map(|&shell| inspect_shell_path_status(home_dir, shell, is_macos))
        .collect()
}

/// Applies 1-click Phlox `PATH` configuration idempotently to `shell`'s rc/config file under
/// `home_dir`.
///
/// Creates missing parent directories (such as `~/.config/fish`) without clobbering existing user
/// configuration.
///
/// # Errors
///
/// Returns [`ShellPathError`] if creating directories, reading, or writing the shell config fails.
pub fn apply_shell_path_setup(
    home_dir: &Path,
    shell: ShellKind,
    is_macos: bool,
) -> Result<ShellPathApplyResult, ShellPathError> {
    let config_path = shell.config_file_path(home_dir, is_macos);

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|source| ShellPathError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let existing = if config_path.is_file() {
        fs::read_to_string(&config_path).map_err(|source| ShellPathError::ReadFile {
            path: config_path.clone(),
            source,
        })?
    } else {
        String::new()
    };

    let updated = upsert_phlox_path_block(&existing, shell);

    if updated == existing && config_path.is_file() {
        return Ok(ShellPathApplyResult {
            shell,
            config_path,
            already_configured: true,
        });
    }

    fs::write(&config_path, updated).map_err(|source| ShellPathError::WriteFile {
        path: config_path.clone(),
        source,
    })?;

    Ok(ShellPathApplyResult {
        shell,
        config_path,
        already_configured: false,
    })
}

/// Removes the Phlox `PATH` marked block from `shell`'s rc/config file under `home_dir`.
///
/// Returns `Ok(true)` if a Phlox `PATH` block was found and removed, or `Ok(false)` if the file
/// did not exist or had no Phlox block.
///
/// # Errors
///
/// Returns [`ShellPathError`] if reading or writing the shell config file fails.
pub fn remove_shell_path_setup(
    home_dir: &Path,
    shell: ShellKind,
    is_macos: bool,
) -> Result<bool, ShellPathError> {
    let config_path = shell.config_file_path(home_dir, is_macos);

    if !config_path.is_file() {
        return Ok(false);
    }

    let existing = fs::read_to_string(&config_path).map_err(|source| ShellPathError::ReadFile {
        path: config_path.clone(),
        source,
    })?;

    let (updated, removed) = remove_phlox_path_block(&existing);

    if !removed {
        return Ok(false);
    }

    fs::write(&config_path, updated).map_err(|source| ShellPathError::WriteFile {
        path: config_path,
        source,
    })?;

    Ok(true)
}

/// Removes Phlox `PATH` marked blocks from all known shell config files under `home_dir`
/// (including both `~/.bashrc` and `~/.bash_profile`), returning the paths of modified files.
///
/// # Errors
///
/// Returns [`ShellPathError`] if reading or writing any shell config file fails.
pub fn remove_all_shell_path_setups(home_dir: &Path) -> Result<Vec<PathBuf>, ShellPathError> {
    let candidate_paths = [
        home_dir.join(".zshrc"),
        home_dir.join(".bashrc"),
        home_dir.join(".bash_profile"),
        home_dir.join(".config").join("fish").join("config.fish"),
    ];
    let mut modified = Vec::new();

    for path in candidate_paths {
        if !path.is_file() {
            continue;
        }

        let existing = fs::read_to_string(&path).map_err(|source| ShellPathError::ReadFile {
            path: path.clone(),
            source,
        })?;

        let (updated, removed) = remove_phlox_path_block(&existing);

        if removed {
            fs::write(&path, updated).map_err(|source| ShellPathError::WriteFile {
                path: path.clone(),
                source,
            })?;
            modified.push(path);
        }
    }

    Ok(modified)
}

/// Replaces the first Phlox `PATH` block in `existing` with `block` and strips any duplicates.
fn replace_phlox_path_blocks(existing: &str, block: &str) -> String {
    let mut out_lines: Vec<&str> = Vec::new();
    let mut in_block = false;
    let mut replaced_first = false;

    for raw_line in existing.lines() {
        let trimmed = raw_line.trim();

        if !in_block && trimmed == PHLOX_PATH_BEGIN_MARKER {
            in_block = true;

            if !replaced_first {
                for block_line in block.lines() {
                    out_lines.push(block_line);
                }
                replaced_first = true;
            }

            continue;
        }

        if in_block {
            if trimmed == PHLOX_PATH_END_MARKER {
                in_block = false;
            }
            continue;
        }

        out_lines.push(raw_line);
    }

    let mut rendered = out_lines.join("\n");
    rendered.push('\n');
    rendered
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Creates an isolated temporary home directory for non-privileged shell PATH tests.
    fn temp_home(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "phlox-shell-path-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp home");
        dir
    }

    #[test]
    fn detects_shells_from_env_and_platform_defaults() {
        assert_eq!(
            detect_shell_with_os(Some("/bin/zsh"), false),
            ShellKind::Zsh
        );
        assert_eq!(
            detect_shell_with_os(Some("/usr/local/bin/bash"), true),
            ShellKind::Bash
        );
        assert_eq!(
            detect_shell_with_os(Some("/opt/homebrew/bin/fish"), true),
            ShellKind::Fish
        );
        assert_eq!(detect_shell_with_os(Some("FISH"), false), ShellKind::Fish);
        assert_eq!(detect_shell_with_os(None, true), ShellKind::Zsh);
        assert_eq!(detect_shell_with_os(None, false), ShellKind::Bash);
        assert_eq!(
            detect_shell_with_os(Some("/bin/tcsh"), true),
            ShellKind::Zsh
        );
        assert_eq!(
            detect_shell_with_os(Some("/bin/tcsh"), false),
            ShellKind::Bash
        );
    }

    #[test]
    fn resolves_platform_specific_shell_config_paths() {
        let home = Path::new("/tmp/fake-home");

        assert_eq!(
            ShellKind::Zsh.config_file_path(home, true),
            PathBuf::from("/tmp/fake-home/.zshrc")
        );
        assert_eq!(
            ShellKind::Bash.config_file_path(home, true),
            PathBuf::from("/tmp/fake-home/.bash_profile")
        );
        assert_eq!(
            ShellKind::Bash.config_file_path(home, false),
            PathBuf::from("/tmp/fake-home/.bashrc")
        );
        assert_eq!(
            ShellKind::Fish.config_file_path(home, false),
            PathBuf::from("/tmp/fake-home/.config/fish/config.fish")
        );
    }

    #[test]
    fn upsert_and_remove_are_idempotent_and_preserve_user_content() {
        let initial = "# My custom shell config\nexport EDITOR=vim\n";

        let once = upsert_phlox_path_block(initial, ShellKind::Zsh);
        assert!(has_phlox_path_block(&once));
        assert!(once.contains("export EDITOR=vim"));
        assert!(once.contains(POSIX_PATH_EXPORT_LINE));
        assert_eq!(once.matches(PHLOX_PATH_BEGIN_MARKER).count(), 1);

        let twice = upsert_phlox_path_block(&once, ShellKind::Zsh);
        assert_eq!(once, twice);

        let (removed_text, was_removed) = remove_phlox_path_block(&twice);
        assert!(was_removed);
        assert!(!has_phlox_path_block(&removed_text));
        assert_eq!(removed_text, initial);

        let (removed_again, was_removed_again) = remove_phlox_path_block(&removed_text);
        assert!(!was_removed_again);
        assert_eq!(removed_again, initial);
    }

    #[test]
    fn applies_inspects_and_removes_across_zsh_bash_and_fish_in_temp_home() {
        let home = temp_home("all-shells");
        let zshrc = home.join(".zshrc");
        fs::write(&zshrc, "alias ll='ls -la'\n").expect("seed .zshrc");

        // Initial inspection: none configured.
        let before = inspect_all_shells(&home, false);
        assert_eq!(before.len(), 3);
        assert!(before.iter().all(|status| !status.configured));

        // Apply to zsh, bash (Linux -> .bashrc), and fish (creates ~/.config/fish).
        for shell in ShellKind::ALL {
            let first = apply_shell_path_setup(&home, shell, false).expect("first apply");
            assert!(!first.already_configured);
            assert!(first.config_path.is_file());

            let second = apply_shell_path_setup(&home, shell, false).expect("second apply");
            assert!(second.already_configured);
        }

        // Verify zsh preserved existing user alias and added export line once.
        let zsh_contents = fs::read_to_string(&zshrc).expect("read .zshrc");
        assert!(zsh_contents.contains("alias ll='ls -la'"));
        assert_eq!(zsh_contents.matches(PHLOX_PATH_BEGIN_MARKER).count(), 1);
        assert!(zsh_contents.contains(POSIX_PATH_EXPORT_LINE));

        // Verify fish created nested directory and uses fish_add_path.
        let fish_path = home.join(".config/fish/config.fish");
        let fish_contents = fs::read_to_string(&fish_path).expect("read config.fish");
        assert!(fish_contents.contains(FISH_PATH_ADD_LINE));
        assert_eq!(fish_contents.matches(PHLOX_PATH_BEGIN_MARKER).count(), 1);

        // Inspection reports all configured.
        let after = inspect_all_shells(&home, false);
        assert!(after.iter().all(|status| status.configured));

        // Remove all cleanly (used by PHX-022).
        let modified = remove_all_shell_path_setups(&home).expect("remove all");
        assert_eq!(modified.len(), 3);
        assert_eq!(
            fs::read_to_string(&zshrc).expect("read cleaned .zshrc"),
            "alias ll='ls -la'\n"
        );
        assert_eq!(
            fs::read_to_string(&fish_path).expect("read cleaned config.fish"),
            ""
        );

        let _ = fs::remove_dir_all(&home);
    }
}
