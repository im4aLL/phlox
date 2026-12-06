//! Integration tests for shell `PATH` configuration, CLI shim precedence, and onboarding state
//! persistence using isolated temporary home and `.phlox` directories.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use phlox_core::{
    apply_shell_path_setup, are_shims_installed, bin_dir_from_phlox_dir, detect_shell_with_os,
    has_phlox_path_block, inspect_all_shells, inspect_shell_path_status,
    install_shims_for_phlox_dir, load_onboarding_state, manual_shell_path_snippet,
    mark_onboarding_completed, mark_onboarding_skipped, onboarding_state_path,
    remove_all_shell_path_setups, remove_shell_path_setup, reset_onboarding_state, ShellKind,
    FISH_PATH_ADD_LINE, PHLOX_PATH_BEGIN_MARKER, PHLOX_PATH_END_MARKER, POSIX_PATH_EXPORT_LINE,
};

/// Lightweight RAII temporary workspace so every integration test cleans up automatically.
struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    /// Creates a unique isolated directory under `std::env::temp_dir()`.
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "phlox-onboarding-it-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp workspace");
        Self { path }
    }

    /// Returns the workspace root path.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Writes an executable shell script stub at `path`.
fn write_executable(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }

    fs::write(path, body).expect("write executable");
    let mut perms = fs::metadata(path).expect("stat executable").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x");
}

#[test]
fn shell_path_setup_is_idempotent_across_zsh_bash_and_fish_and_cleanly_removable() {
    let ws = TempWorkspace::new("shells");
    let home = ws.path().join("home");
    fs::create_dir_all(&home).expect("create home");

    // Seed existing user rc files with personal settings that must never be clobbered.
    let zshrc = home.join(".zshrc");
    let bash_profile = home.join(".bash_profile");
    let bashrc = home.join(".bashrc");

    fs::write(&zshrc, "# User zshrc\nexport FOO=bar\n").expect("write .zshrc");
    fs::write(&bash_profile, "# macOS bash_profile\nexport BAZ=1\n").expect("write .bash_profile");
    fs::write(&bashrc, "# Linux bashrc\nalias gs='git status'\n").expect("write .bashrc");

    // Verify shell detection from $SHELL.
    assert_eq!(detect_shell_with_os(Some("/bin/zsh"), true), ShellKind::Zsh);
    assert_eq!(
        detect_shell_with_os(Some("/bin/bash"), false),
        ShellKind::Bash
    );
    assert_eq!(
        detect_shell_with_os(Some("/opt/homebrew/bin/fish"), true),
        ShellKind::Fish
    );

    // Apply macOS zsh + bash_profile + fish twice to confirm idempotency.
    for shell in ShellKind::ALL {
        let first = apply_shell_path_setup(&home, shell, true).expect("first macOS apply");
        assert!(!first.already_configured);
        let second = apply_shell_path_setup(&home, shell, true).expect("second macOS apply");
        assert!(second.already_configured);
    }

    // Also apply Linux bash (.bashrc) twice.
    let linux_first = apply_shell_path_setup(&home, ShellKind::Bash, false).expect("linux bash");
    assert!(!linux_first.already_configured);
    let linux_second = apply_shell_path_setup(&home, ShellKind::Bash, false).expect("linux bash 2");
    assert!(linux_second.already_configured);

    // Confirm no duplicates and existing lines are intact.
    let zsh_text = fs::read_to_string(&zshrc).expect("read .zshrc");
    assert!(zsh_text.contains("export FOO=bar"));
    assert!(zsh_text.contains(POSIX_PATH_EXPORT_LINE));
    assert_eq!(zsh_text.matches(PHLOX_PATH_BEGIN_MARKER).count(), 1);
    assert_eq!(zsh_text.matches(PHLOX_PATH_END_MARKER).count(), 1);

    let fish_path = home.join(".config/fish/config.fish");
    let fish_text = fs::read_to_string(&fish_path).expect("read config.fish");
    assert!(fish_text.contains(FISH_PATH_ADD_LINE));
    assert_eq!(fish_text.matches(PHLOX_PATH_BEGIN_MARKER).count(), 1);

    // Confirm manual snippets contain the marked block for each shell.
    for shell in ShellKind::ALL {
        let snippet = manual_shell_path_snippet(shell);
        assert!(has_phlox_path_block(&snippet));
        assert!(snippet.contains(shell.path_command_line()));
    }

    // Confirm inspection reports all configured.
    let statuses = inspect_all_shells(&home, true);
    assert!(statuses.iter().all(|s| s.configured && s.file_exists));
    assert!(inspect_shell_path_status(&home, ShellKind::Bash, false).configured);

    // Remove single shell (zsh) first.
    assert!(remove_shell_path_setup(&home, ShellKind::Zsh, true).expect("remove zsh"));
    assert!(!remove_shell_path_setup(&home, ShellKind::Zsh, true).expect("remove zsh again"));
    assert_eq!(
        fs::read_to_string(&zshrc).expect("read cleaned .zshrc"),
        "# User zshrc\nexport FOO=bar\n"
    );

    // Remove all remaining shells cleanly (bash_profile, bashrc, fish).
    let removed_files = remove_all_shell_path_setups(&home).expect("remove all remaining");
    assert_eq!(removed_files.len(), 3);
    assert_eq!(
        fs::read_to_string(&bash_profile).expect("read cleaned .bash_profile"),
        "# macOS bash_profile\nexport BAZ=1\n"
    );
    assert_eq!(
        fs::read_to_string(&bashrc).expect("read cleaned .bashrc"),
        "# Linux bashrc\nalias gs='git status'\n"
    );
    assert_eq!(
        fs::read_to_string(&fish_path).expect("read cleaned config.fish"),
        ""
    );
}

#[test]
fn sourcing_configured_rc_file_resolves_which_php_to_phlox_bin_over_host_bin() {
    let ws = TempWorkspace::new("which-php");
    let home = ws.path().join("home");
    let phlox_dir = home.join(".phlox");
    let fake_host_bin = ws.path().join("host-bin");
    let fake_shim_bin = ws.path().join("phlox-shim");

    fs::create_dir_all(&home).expect("create home");
    write_executable(&fake_host_bin.join("php"), "#!/bin/sh\necho host-php\n");
    write_executable(&fake_shim_bin, "#!/bin/sh\necho phlox-shim\n");

    // Install shims into <home>/.phlox/bin and configure .bashrc.
    assert!(!are_shims_installed(&phlox_dir));
    install_shims_for_phlox_dir(&fake_shim_bin, &phlox_dir).expect("install shims");
    assert!(are_shims_installed(&phlox_dir));

    apply_shell_path_setup(&home, ShellKind::Bash, false).expect("configure .bashrc");

    // Launch a clean `/bin/sh` with HOME=<temp_home> and PATH=<fake_host_bin>:/usr/bin:/bin,
    // source `$HOME/.bashrc`, and verify `command -v php` points to `<home>/.phlox/bin/php`.
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg(". \"$HOME/.bashrc\" && command -v php")
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", fake_host_bin.display()))
        .output()
        .expect("run sh");

    assert!(
        output.status.success(),
        "sh failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let expected = bin_dir_from_phlox_dir(&phlox_dir).join("php");
    assert_eq!(PathBuf::from(resolved), expected);
}

#[test]
fn onboarding_state_triggers_on_fresh_phlox_dir_and_suppresses_after_finish_or_skip() {
    let ws = TempWorkspace::new("state");
    let phlox_dir = ws.path().join(".phlox");

    // Fresh ~/.phlox has no onboarding.json -> should auto-open.
    assert!(!onboarding_state_path(&phlox_dir).exists());
    let fresh = load_onboarding_state(&phlox_dir).expect("load fresh");
    assert!(fresh.should_auto_open());

    // Completing persists state and suppresses auto-open on restart.
    mark_onboarding_completed(
        &phlox_dir,
        vec!["zsh".to_string(), "fish".to_string()],
        true,
    )
    .expect("complete onboarding");
    assert!(onboarding_state_path(&phlox_dir).is_file());

    let after_restart = load_onboarding_state(&phlox_dir).expect("reload after complete");
    assert!(!after_restart.should_auto_open());
    assert!(after_restart.is_dismissed());
    assert_eq!(
        after_restart.configured_shells,
        vec!["zsh".to_string(), "fish".to_string()]
    );
    assert!(after_restart.shims_installed);

    // Skipping also suppresses auto-open on restart.
    reset_onboarding_state(&phlox_dir).expect("reset");
    assert!(load_onboarding_state(&phlox_dir)
        .expect("reload after reset")
        .should_auto_open());

    mark_onboarding_skipped(&phlox_dir).expect("skip onboarding");
    let after_skip = load_onboarding_state(&phlox_dir).expect("reload after skip");
    assert!(!after_skip.should_auto_open());
    assert!(after_skip.is_dismissed());
}
