//! Clean Uninstall confirmation modal and manual guide viewer for Phlox (`egui`).
//!
//! Displays a 6-step checklist of detected Phlox artifacts, reassures the user that project
//! source files on disk are never deleted, provides a copyable Markdown Clean Uninstall Guide,
//! enforces an explicit confirmation checkbox before executing automated cleanup, and renders
//! a clear completion summary.

use std::path::{Path, PathBuf};

use phlox_core::{
    apply_uninstall_plan_to_root, build_uninstall_plan, execute_uninstall_plan, resolve_phlox_dir,
    resolve_socket_path, CommandRunner, SystemCommandRunner, UninstallChecklistItem,
    UninstallConfig, UninstallPlan, UninstallReport,
};

/// High-level action emitted by [`UninstallModal::show`] for [`crate::app::PhloxApp`] to handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UninstallModalAction {
    /// User confirmed and clicked "Run Clean Uninstall"; the app should stop `phloxd` cleanly
    /// and then invoke [`UninstallModal::execute_confirmed_on_host`].
    ExecuteRequested,
    /// User clicked "Quit Phlox" after Clean Uninstall completed.
    QuitRequested,
}

/// State and `egui` modal controller for Clean Uninstall.
pub struct UninstallModal {
    config: UninstallConfig,
    is_open: bool,
    confirmed: bool,
    show_guide: bool,
    plan: Option<UninstallPlan>,
    plan_error: Option<String>,
    report: Option<UninstallReport>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl UninstallModal {
    /// Initializes [`UninstallModal`] targeting the resolved host Phlox directory (`~/.phlox`).
    pub fn open_default() -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let phlox_dir = resolve_phlox_dir(None).unwrap_or_else(|_| home_dir.join(".phlox"));
        let socket_path = resolve_socket_path(None).ok();
        let config = UninstallConfig::from_host_defaults(phlox_dir, home_dir, socket_path);

        Self::with_config(config)
    }

    /// Initializes [`UninstallModal`] with an explicit injectable [`UninstallConfig`].
    pub fn with_config(config: UninstallConfig) -> Self {
        Self {
            config,
            is_open: false,
            confirmed: false,
            show_guide: false,
            plan: None,
            plan_error: None,
            report: None,
            last_notice: None,
            last_error: None,
        }
    }

    /// Opens the Clean Uninstall modal, resets the confirmation checkbox, and refreshes the plan.
    pub fn open(&mut self) {
        self.is_open = true;
        self.confirmed = false;
        self.report = None;
        self.last_notice = None;
        self.last_error = None;
        self.refresh_plan();
    }

    /// Closes the Clean Uninstall modal and resets transient confirmation state.
    pub fn close(&mut self) {
        self.is_open = false;
        self.confirmed = false;
    }

    /// Returns `true` while the Clean Uninstall modal is visible.
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// Returns `true` when the user has checked the explicit confirmation checkbox.
    pub fn is_confirmed(&self) -> bool {
        self.confirmed
    }

    /// Sets the explicit confirmation checkbox state (primarily used in UI state tests).
    pub fn set_confirmed(&mut self, confirmed: bool) {
        self.confirmed = confirmed;
    }

    /// Returns `true` only when the confirmation checkbox is checked, a valid plan exists,
    /// and uninstall has not already completed in this modal session.
    pub fn can_execute(&self) -> bool {
        self.confirmed && self.plan.is_some() && self.report.is_none()
    }

    /// Returns the most recently built [`UninstallPlan`], if available.
    pub fn plan(&self) -> Option<&UninstallPlan> {
        self.plan.as_ref()
    }

    /// Returns the checklist items for the current plan, or an empty vector if planning failed.
    pub fn checklist_items(&self) -> Vec<UninstallChecklistItem> {
        self.plan
            .as_ref()
            .map(UninstallPlan::checklist_items)
            .unwrap_or_default()
    }

    /// Returns the copyable Markdown **Clean Uninstall Guide** for the current plan, if available.
    pub fn manual_guide(&self) -> Option<String> {
        self.plan
            .as_ref()
            .map(UninstallPlan::render_uninstall_guide)
    }

    /// Returns the completion [`UninstallReport`] after Clean Uninstall has finished.
    pub fn report(&self) -> Option<&UninstallReport> {
        self.report.as_ref()
    }

    /// Returns the latest error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Rebuilds the [`UninstallPlan`] from the current [`UninstallConfig`].
    pub fn refresh_plan(&mut self) {
        match build_uninstall_plan(&self.config) {
            Ok(plan) => {
                self.plan = Some(plan);
                self.plan_error = None;
            }
            Err(err) => {
                self.plan = None;
                self.plan_error = Some(err.to_string());
            }
        }
    }

    /// Executes the planned Clean Uninstall on the real host OS using [`SystemCommandRunner`].
    ///
    /// Refuses to execute unless [`Self::can_execute`] is `true`.
    pub fn execute_confirmed_on_host(&mut self) -> bool {
        self.execute_confirmed_with_runner(&SystemCommandRunner)
    }

    /// Executes the planned Clean Uninstall using an injectable [`CommandRunner`].
    ///
    /// Refuses to execute unless [`Self::can_execute`] is `true`.
    pub fn execute_confirmed_with_runner(&mut self, runner: &dyn CommandRunner) -> bool {
        if !self.confirmed {
            self.last_error = Some(
                "Please check the confirmation box before running Clean Uninstall.".to_string(),
            );
            return false;
        }

        let Some(plan) = self.plan.clone() else {
            self.last_error = Some("No uninstall plan is available to execute.".to_string());
            return false;
        };

        match execute_uninstall_plan(&plan, runner) {
            Ok(report) => {
                self.report = Some(report);
                self.confirmed = false;
                self.last_error = None;
                self.last_notice = Some("Clean Uninstall finished successfully.".to_string());
                true
            }
            Err(err) => {
                self.last_error = Some(format!("Clean Uninstall failed: {err}"));
                false
            }
        }
    }

    /// Executes the planned Clean Uninstall non-privileged against an injectable filesystem `root`
    /// and [`CommandRunner`] (intended for automated UI tests).
    ///
    /// Refuses to execute unless [`Self::can_execute`] is `true`.
    pub fn execute_confirmed_to_root(&mut self, root: &Path, runner: &dyn CommandRunner) -> bool {
        if !self.confirmed {
            self.last_error = Some(
                "Please check the confirmation box before running Clean Uninstall.".to_string(),
            );
            return false;
        }

        let Some(plan) = self.plan.clone() else {
            self.last_error = Some("No uninstall plan is available to execute.".to_string());
            return false;
        };

        match apply_uninstall_plan_to_root(root, &plan, runner) {
            Ok(report) => {
                self.report = Some(report);
                self.confirmed = false;
                self.last_error = None;
                self.last_notice = Some("Clean Uninstall finished successfully.".to_string());
                true
            }
            Err(err) => {
                self.last_error = Some(format!("Clean Uninstall failed: {err}"));
                false
            }
        }
    }

    /// Returns `true` when the manual uninstall guide section is expanded.
    pub fn show_guide(&self) -> bool {
        self.show_guide
    }

    /// Toggles visibility of the manual uninstall guide preview.
    pub fn toggle_guide(&mut self) {
        self.show_guide = !self.show_guide;
    }

    /// Returns any error encountered while building the uninstall plan.
    pub fn plan_error(&self) -> Option<&str> {
        self.plan_error.as_deref()
    }

    /// Returns the latest informational notice banner text, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Records a user-visible informational notice banner.
    pub fn set_notice(&mut self, notice: impl Into<String>) {
        self.last_notice = Some(notice.into());
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{
        apply_shell_path_setup, caddy_local_ca_cert_path, render_macos_resolver_config,
        CaTrustPlatform, SetupError, SetupPlatform, ShellKind, CADDY_LOCAL_AUTHORITY_CN,
        MACOS_RESOLVER_REL_PATH, PROJECT_FILES_PRESERVED_NOTICE,
    };

    use super::*;

    /// Fake [`CommandRunner`] recording commands for modal state tests.
    struct MockRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl MockRunner {
        /// Creates an empty [`MockRunner`].
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    /// Creates a unique isolated temp directory for modal unit tests.
    fn temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "phlox-uninstall-modal-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn confirmation_gate_blocks_execution_until_checked_and_produces_completion_summary() {
        let ws = temp_dir("gate");
        let sysroot = ws.join("sysroot");
        let home = ws.join("home");
        let phlox_dir = home.join(".phlox");
        fs::create_dir_all(&sysroot).expect("sysroot");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(&phlox_dir).expect("phlox_dir");

        let resolver = sysroot.join(MACOS_RESOLVER_REL_PATH);
        fs::create_dir_all(resolver.parent().unwrap()).expect("resolver dir");
        fs::write(&resolver, render_macos_resolver_config("127.0.0.1", 53535))
            .expect("write resolver");

        let ca_cert = caddy_local_ca_cert_path(&phlox_dir);
        fs::create_dir_all(ca_cert.parent().unwrap()).expect("ca dir");
        fs::write(
            &ca_cert,
            "-----BEGIN CERTIFICATE-----\nFAKE\n-----END CERTIFICATE-----\n",
        )
        .expect("write ca");

        apply_shell_path_setup(&home, ShellKind::Zsh, true).expect("apply zsh path");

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

        let mut modal = UninstallModal::with_config(config);
        assert!(!modal.is_open());
        assert!(!modal.can_execute());

        modal.open();
        assert!(modal.is_open());
        assert!(!modal.is_confirmed());
        assert!(!modal.can_execute());
        assert_eq!(modal.checklist_items().len(), 6);

        // Unconfirmed execution must be refused and leave files intact.
        let runner = MockRunner::new();
        assert!(!modal.execute_confirmed_to_root(&sysroot, &runner));
        assert!(modal.last_error().is_some());
        assert!(phlox_dir.exists());
        assert!(resolver.exists());
        assert!(runner.calls.borrow().is_empty());

        // Checking confirmation unlocks execution.
        modal.set_confirmed(true);
        assert!(modal.can_execute());

        assert!(modal.execute_confirmed_to_root(&sysroot, &runner));
        assert!(modal.last_error().is_none());
        assert!(!modal.can_execute()); // Disabled again once completed.
        assert!(!phlox_dir.exists());
        assert!(!resolver.exists());

        let report = modal.report().expect("completion report recorded");
        assert!(report.phlox_dir_removed);
        assert_eq!(report.steps.len(), 6);
        assert!(report
            .summary_text()
            .contains(PROJECT_FILES_PRESERVED_NOTICE));

        // Re-opening resets confirmation and report.
        modal.open();
        assert!(!modal.is_confirmed());
        assert!(modal.report().is_none());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn manual_guide_contains_all_six_steps_and_project_preservation_notice() {
        let ws = temp_dir("guide");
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

        let mut modal = UninstallModal::with_config(config);
        modal.open();

        let guide = modal.manual_guide().expect("manual guide rendered");
        assert!(guide.contains("# Phlox Clean Uninstall Guide"));
        assert!(guide.contains(PROJECT_FILES_PRESERVED_NOTICE));
        assert!(guide.contains("## 1. Stop running Phlox services"));
        assert!(guide.contains("## 2. Remove local wildcard `*.test` DNS config"));
        assert!(guide.contains("## 3. Remove managed `/etc/hosts` block"));
        assert!(guide.contains("## 4. Remove local CA certificate from OS & Firefox trust stores"));
        assert!(guide.contains("## 5. Remove shell `PATH` entries"));
        assert!(guide.contains("## 6. Remove Phlox data directory (`~/.phlox`)"));
        assert!(guide.contains(CADDY_LOCAL_AUTHORITY_CN));

        let _ = fs::remove_dir_all(&ws);
    }
}
