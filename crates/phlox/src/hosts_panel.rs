//! Non-`.test` `/etc/hosts` fallback status indicator, preview, and privileged sync controller.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use phlox_core::{
    build_hosts_sync_plan, desired_hosts_domains, execute_privileged_hosts_plan,
    inspect_hosts_status, CommandRunner, HostsSyncPlan, HostsSyncStatus, Project, SetupPlatform,
    SystemCommandRunner, DEFAULT_HOSTS_PATH,
};

/// Manages `/etc/hosts` fallback status checks and explicit elevated syncs for non-`.test` TLDs.
pub struct HostsController {
    hosts_path: PathBuf,
    platform: SetupPlatform,
    status: Option<HostsSyncStatus>,
    inspect_error: Option<String>,
    show_details: bool,
    is_syncing: bool,
    tx: Sender<Result<(), String>>,
    rx: Receiver<Result<(), String>>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

impl HostsController {
    /// Initializes [`HostsController`] targeting the host OS `/etc/hosts` file.
    pub fn open_default(projects: &[Project]) -> Self {
        let root = PathBuf::from("/");
        let platform = SetupPlatform::detect_for_current_os(&root);

        Self::with_hosts_path(PathBuf::from(DEFAULT_HOSTS_PATH), platform, projects)
    }

    /// Initializes [`HostsController`] targeting an injectable `hosts_path` and `platform`.
    pub fn with_hosts_path(
        hosts_path: PathBuf,
        platform: SetupPlatform,
        projects: &[Project],
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut controller = Self {
            hosts_path,
            platform,
            status: None,
            inspect_error: None,
            show_details: false,
            is_syncing: false,
            tx,
            rx,
            last_notice: None,
            last_error: None,
        };

        controller.refresh(projects);
        controller
    }

    /// Re-inspects `hosts_path` against the current registered `projects`.
    pub fn refresh(&mut self, projects: &[Project]) {
        let desired = desired_hosts_domains(projects);

        match inspect_hosts_status(&self.hosts_path, &desired) {
            Ok(status) => {
                self.status = Some(status);
                self.inspect_error = None;
            }
            Err(err) => {
                self.status = None;
                self.inspect_error = Some(err.to_string());
            }
        }
    }

    /// Returns the most recently observed [`HostsSyncStatus`], if available.
    pub fn status(&self) -> Option<&HostsSyncStatus> {
        self.status.as_ref()
    }

    /// Returns `true` when `domain` is currently present in the managed `/etc/hosts` block.
    pub fn is_domain_synced(&self, domain: &str) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.is_domain_synced(domain))
    }

    /// Builds the current [`HostsSyncPlan`] for `projects`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if inspecting the hosts file fails.
    pub fn current_plan(&self, projects: &[Project]) -> Result<HostsSyncPlan, String> {
        let desired = desired_hosts_domains(projects);

        build_hosts_sync_plan(&self.hosts_path, self.platform, &desired)
            .map_err(|err| err.to_string())
    }

    /// Drains any completed background `/etc/hosts` sync result and returns `true` while syncing.
    pub fn poll(&mut self, projects: &[Project]) -> bool {
        let mut finished = false;

        while let Ok(outcome) = self.rx.try_recv() {
            self.is_syncing = false;
            finished = true;

            match outcome {
                Ok(()) => {
                    self.last_error = None;
                    self.last_notice = Some(
                        "Updated Phlox managed entries in /etc/hosts successfully.".to_string(),
                    );
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_error = Some(format!("Failed to sync /etc/hosts: {err}"));
                }
            }
        }

        if finished {
            self.refresh(projects);
        }

        self.is_syncing
    }

    /// Launches the explicit privileged `/etc/hosts` sync on a background thread.
    pub fn trigger_sync(&mut self, projects: &[Project]) {
        if self.is_syncing {
            return;
        }

        let plan = match self.current_plan(projects) {
            Ok(plan) => plan,
            Err(err) => {
                self.last_notice = None;
                self.last_error = Some(format!("Unable to build /etc/hosts sync plan: {err}"));
                return;
            }
        };

        let tx = self.tx.clone();
        self.is_syncing = true;
        self.last_notice = None;
        self.last_error = None;

        thread::spawn(move || {
            let runner = SystemCommandRunner;
            let result =
                execute_privileged_hosts_plan(&plan, &runner).map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Executes the current `/etc/hosts` sync plan synchronously through an injectable runner.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if planning or running fails.
    pub fn execute_with_runner(
        &mut self,
        projects: &[Project],
        runner: &dyn CommandRunner,
    ) -> Result<(), String> {
        let plan = self.current_plan(projects)?;

        execute_privileged_hosts_plan(&plan, runner).map_err(|err| err.to_string())
    }

    /// Returns `true` when the `/etc/hosts` status banner should be displayed.
    pub fn should_show(&self) -> bool {
        self.inspect_error.is_some()
            || self.last_error.is_some()
            || self.last_notice.is_some()
            || self
                .status
                .as_ref()
                .is_some_and(|status| status.needs_sync || !status.desired_domains.is_empty())
    }

    /// Returns the configured hosts file path.
    pub fn hosts_path(&self) -> &std::path::Path {
        &self.hosts_path
    }

    /// Returns the latest hosts file inspection error, if any.
    pub fn inspect_error(&self) -> Option<&str> {
        self.inspect_error.as_deref()
    }

    /// Returns the latest sync notice message, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Clears the latest sync notice message.
    pub fn clear_last_notice(&mut self) {
        self.last_notice = None;
    }

    /// Returns the latest sync error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clears the latest sync error message.
    pub fn clear_last_error(&mut self) {
        self.last_error = None;
    }

    /// Returns `true` while an elevated `/etc/hosts` sync is in progress.
    pub fn is_syncing(&self) -> bool {
        self.is_syncing
    }

    /// Returns `true` when the expandable `/etc/hosts` script details preview is open.
    pub fn show_details(&self) -> bool {
        self.show_details
    }

    /// Toggles the expandable `/etc/hosts` script details preview.
    pub fn toggle_details(&mut self) {
        self.show_details = !self.show_details;
    }
}

/// Formats a compact summary of missing and stale domains for the `/etc/hosts` status banner.
pub fn format_sync_delta(status: &HostsSyncStatus) -> String {
    let mut parts = Vec::new();

    if !status.missing_domains.is_empty() {
        parts.push(format!("add: {}", status.missing_domains.join(", ")));
    }

    if !status.stale_domains.is_empty() {
        parts.push(format!("remove: {}", status.stale_domains.join(", ")));
    }

    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;

    use phlox_core::{apply_hosts_plan_to_path, SetupError};

    use super::*;

    /// Mock [`CommandRunner`] recording elevated `/etc/hosts` commands without touching the host OS.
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

    /// Creates a minimal [`Project`] fixture with the requested `domain`.
    fn project_with_domain(id: i64, domain: &str) -> Project {
        Project {
            id,
            name: format!("Site {id}"),
            slug: format!("site-{id}"),
            domain: domain.to_string(),
            protocol: "http".to_string(),
            root_path: PathBuf::from(format!("/tmp/site-{id}")),
            public_subfolder: None,
            php_version: "8.4.23".to_string(),
            composer_version: None,
            web_server: phlox_core::WebServer::Apache,
            db_engine: None,
            db_version: None,
            db_name: None,
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn detects_unsynced_custom_tlds_and_executes_elevated_plan_via_runner() {
        let dir = std::env::temp_dir().join(format!("phlox-gui-hosts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let hosts_path = dir.join("hosts");
        fs::write(&hosts_path, "127.0.0.1 localhost\n").expect("write temp hosts");

        let projects = vec![
            project_with_domain(1, "api.app.test"),
            project_with_domain(2, "shop.local"),
        ];

        let mut controller =
            HostsController::with_hosts_path(hosts_path.clone(), SetupPlatform::MacOs, &projects);

        let status = controller.status().expect("status available");
        assert!(status.needs_sync);
        assert_eq!(status.missing_domains, vec!["shop.local"]);
        assert!(!controller.is_domain_synced("shop.local"));

        let runner = MockRunner::new();
        controller
            .execute_with_runner(&projects, &runner)
            .expect("mock runner should succeed");

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "osascript");

        // Apply plan directly to tempdir file to verify post-sync status refresh.
        let plan = controller.current_plan(&projects).expect("build plan");
        apply_hosts_plan_to_path(&hosts_path, &plan).expect("apply plan to temp hosts");
        controller.refresh(&projects);

        let synced = controller.status().expect("synced status");
        assert!(!synced.needs_sync);
        assert!(controller.is_domain_synced("shop.local"));

        controller.last_notice = Some("Hosts synced".to_string());
        controller.last_error = Some("Hosts error".to_string());
        controller.clear_last_notice();
        controller.clear_last_error();
        assert!(controller.last_notice().is_none());
        assert!(controller.last_error().is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
