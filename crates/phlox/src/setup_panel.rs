//! One-time privileged setup status indicator, local CA trust status, details preview, and
//! action controller for `phlox`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use phlox_core::{
    build_ca_trust_plan, build_setup_plan, caddy_local_ca_cert_path, check_ca_trust_status,
    check_setup_status, execute_ca_trust_plan, execute_privileged_plan, is_certutil_available,
    parse_dns_addr, resolve_phlox_dir, CaTrustConfig, CaTrustError, CaTrustPlan, CaTrustPlatform,
    CaTrustStatus, CommandRunner, DnsResponderStatus, SetupConfig, SetupPlan, SetupPlatform,
    SetupStatus, SystemCommandRunner,
};

/// Manages one-time wildcard `*.test` DNS setup and local CA trust status checks and execution.
pub struct SetupController {
    root: PathBuf,
    platform: SetupPlatform,
    config: SetupConfig,
    status: SetupStatus,
    ca_platform: CaTrustPlatform,
    ca_config: CaTrustConfig,
    ca_status: CaTrustStatus,
    show_details: bool,
    is_running: bool,
    tx: Sender<Result<(), String>>,
    rx: Receiver<Result<(), String>>,
    last_notice: Option<String>,
    last_error: Option<String>,
    ca_is_running: bool,
    ca_tx: Sender<Result<(), String>>,
    ca_rx: Receiver<Result<(), String>>,
    ca_last_notice: Option<String>,
    ca_last_error: Option<String>,
}

impl SetupController {
    /// Initializes [`SetupController`] inspecting the host root `/` for the current OS platform.
    pub fn open_default() -> Self {
        let root = PathBuf::from("/");
        let platform = SetupPlatform::detect_for_current_os(&root);
        let ca_platform = CaTrustPlatform::detect_for_current_os(&root);
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let ca_cert_path = resolve_phlox_dir(None)
            .map(|dir| caddy_local_ca_cert_path(&dir))
            .unwrap_or_else(|_| caddy_local_ca_cert_path(&home_dir.join(".phlox")));
        let ca_config = CaTrustConfig {
            ca_cert_path,
            home_dir,
            certutil_available: is_certutil_available(),
        };

        Self::with_roots(
            root,
            platform,
            SetupConfig::default(),
            ca_platform,
            ca_config,
            &SystemCommandRunner,
        )
    }

    /// Initializes [`SetupController`] rooted at an injectable filesystem `root` and `platform`.
    pub fn with_root(root: PathBuf, platform: SetupPlatform, config: SetupConfig) -> Self {
        let ca_platform = match platform {
            SetupPlatform::MacOs => CaTrustPlatform::MacOs,
            SetupPlatform::Linux(_) => {
                CaTrustPlatform::Linux(phlox_core::LinuxCaStore::detect(&root))
            }
        };
        let ca_config = CaTrustConfig {
            ca_cert_path: caddy_local_ca_cert_path(&root.join(".phlox")),
            home_dir: root.join("home"),
            certutil_available: false,
        };

        Self::with_roots(
            root,
            platform,
            config,
            ca_platform,
            ca_config,
            &SystemCommandRunner,
        )
    }

    /// Initializes [`SetupController`] with explicit injectable DNS and CA trust roots/configs.
    pub fn with_roots(
        root: PathBuf,
        platform: SetupPlatform,
        config: SetupConfig,
        ca_platform: CaTrustPlatform,
        ca_config: CaTrustConfig,
        runner: &dyn CommandRunner,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let (ca_tx, ca_rx) = mpsc::channel();
        let status = check_setup_status(&root, platform, &config);
        let ca_status = check_ca_trust_status(&root, ca_platform, &ca_config, runner);

        Self {
            root,
            platform,
            config,
            status,
            ca_platform,
            ca_config,
            ca_status,
            show_details: false,
            is_running: false,
            tx,
            rx,
            last_notice: None,
            last_error: None,
            ca_is_running: false,
            ca_tx,
            ca_rx,
            ca_last_notice: None,
            ca_last_error: None,
        }
    }

    /// Updates the expected DNS host/port from `phloxd`'s live [`DnsResponderStatus`] and
    /// re-evaluates setup status if the address changed.
    pub fn sync_dns_status(&mut self, dns: &DnsResponderStatus) {
        let Some(listen_addr) = dns.listen_addr.as_deref() else {
            return;
        };

        let Some((host, port)) = parse_dns_addr(listen_addr) else {
            return;
        };

        if self.config.dns_host != host || self.config.dns_port != port {
            self.config.dns_host = host;
            self.config.dns_port = port;
            self.refresh_status();
        }
    }

    /// Re-reads the platform DNS config file and local CA trust status using [`SystemCommandRunner`].
    pub fn refresh_status(&mut self) {
        self.refresh_status_with_runner(&SystemCommandRunner);
    }

    /// Re-reads DNS config and local CA trust status using an injectable [`CommandRunner`].
    pub fn refresh_status_with_runner(&mut self, runner: &dyn CommandRunner) {
        self.status = check_setup_status(&self.root, self.platform, &self.config);
        self.ca_status =
            check_ca_trust_status(&self.root, self.ca_platform, &self.ca_config, runner);
    }

    /// Returns the most recently observed [`SetupStatus`].
    pub fn status(&self) -> &SetupStatus {
        &self.status
    }

    /// Returns the most recently observed [`CaTrustStatus`].
    pub fn ca_status(&self) -> &CaTrustStatus {
        &self.ca_status
    }

    /// Returns `true` while privileged one-time DNS setup is actively executing in the background.
    pub fn is_setup_running(&self) -> bool {
        self.is_running
    }

    /// Returns `true` while local CA trust installation is actively executing in the background.
    pub fn is_ca_trust_running(&self) -> bool {
        self.ca_is_running
    }

    /// Returns the latest one-time setup success notice, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Clears the latest one-time setup success notice.
    pub fn clear_last_notice(&mut self) {
        self.last_notice = None;
    }

    /// Returns the latest one-time setup error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clears the latest one-time setup error message.
    pub fn clear_last_error(&mut self) {
        self.last_error = None;
    }

    /// Returns the latest local CA trust success notice, if any.
    pub fn ca_last_notice(&self) -> Option<&str> {
        self.ca_last_notice.as_deref()
    }

    /// Clears the latest local CA trust success notice.
    pub fn clear_ca_last_notice(&mut self) {
        self.ca_last_notice = None;
    }

    /// Returns the latest local CA trust error message, if any.
    pub fn ca_last_error(&self) -> Option<&str> {
        self.ca_last_error.as_deref()
    }

    /// Clears the latest local CA trust error message.
    pub fn clear_ca_last_error(&mut self) {
        self.ca_last_error = None;
    }

    /// Builds the current [`SetupPlan`] for inspection or execution.
    pub fn current_plan(&self) -> SetupPlan {
        build_setup_plan(self.platform, &self.config)
    }

    /// Builds the current [`CaTrustPlan`] for OS and Firefox local CA trust installation.
    ///
    /// # Errors
    ///
    /// Returns [`CaTrustError`] if Caddy's local root CA certificate has not been generated yet.
    pub fn current_ca_trust_plan(&self) -> Result<CaTrustPlan, CaTrustError> {
        build_ca_trust_plan(self.ca_platform, &self.ca_config)
    }

    /// Drains any completed background setup or CA trust result and returns `true` while busy.
    pub fn poll(&mut self) -> bool {
        while let Ok(outcome) = self.rx.try_recv() {
            self.is_running = false;
            self.refresh_status();

            match outcome {
                Ok(()) => {
                    self.last_error = None;
                    self.last_notice =
                        Some("One-time wildcard *.test DNS setup completed.".to_string());
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_error = Some(format!("One-time setup failed: {err}"));
                }
            }
        }

        while let Ok(outcome) = self.ca_rx.try_recv() {
            self.ca_is_running = false;
            self.refresh_status();

            match outcome {
                Ok(()) => {
                    self.ca_last_error = None;
                    self.ca_last_notice =
                        Some("Local Caddy CA trusted in OS and Firefox trust stores.".to_string());
                }
                Err(err) => {
                    self.ca_last_notice = None;
                    self.ca_last_error = Some(format!("Local CA trust setup failed: {err}"));
                }
            }
        }

        self.is_running || self.ca_is_running
    }

    /// Starts privileged one-time setup on a background thread using [`SystemCommandRunner`].
    pub fn trigger_setup(&mut self) {
        if self.is_running {
            return;
        }

        let plan = self.current_plan();
        let tx = self.tx.clone();
        self.is_running = true;
        self.last_notice = None;
        self.last_error = None;

        thread::spawn(move || {
            let runner = SystemCommandRunner;
            let result = execute_privileged_plan(&plan, &runner).map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Starts local CA trust installation (OS + Firefox NSS) on a background thread.
    pub fn trigger_ca_trust(&mut self) {
        if self.ca_is_running {
            return;
        }

        let plan = match self.current_ca_trust_plan() {
            Ok(plan) => plan,
            Err(err) => {
                self.ca_last_notice = None;
                self.ca_last_error = Some(err.to_string());
                return;
            }
        };

        let tx = self.ca_tx.clone();
        self.ca_is_running = true;
        self.ca_last_notice = None;
        self.ca_last_error = None;

        thread::spawn(move || {
            let runner = SystemCommandRunner;
            let result = execute_ca_trust_plan(&plan, &runner).map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Executes the current setup plan synchronously through an injectable [`CommandRunner`].
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if the runner fails.
    pub fn execute_with_runner(&mut self, runner: &dyn CommandRunner) -> Result<(), String> {
        let plan = self.current_plan();
        execute_privileged_plan(&plan, runner).map_err(|err| err.to_string())
    }

    /// Executes the current local CA trust plan synchronously through an injectable [`CommandRunner`].
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string if the CA cert is missing or the runner fails.
    pub fn execute_ca_trust_with_runner(
        &mut self,
        runner: &dyn CommandRunner,
    ) -> Result<(), String> {
        let plan = self
            .current_ca_trust_plan()
            .map_err(|err| err.to_string())?;
        execute_ca_trust_plan(&plan, runner).map_err(|err| err.to_string())
    }

    /// Returns `true` when the expandable setup & CA details drawer is open.
    pub fn show_details(&self) -> bool {
        self.show_details
    }

    /// Toggles the expandable setup & CA details drawer.
    pub fn toggle_details(&mut self) {
        self.show_details = !self.show_details;
    }

    /// Sets whether the expandable setup & CA details drawer is open.
    pub fn set_show_details(&mut self, show: bool) {
        self.show_details = show;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use phlox_core::{apply_setup_plan_to_root, LinuxDnsBackend, SetupError};

    use super::*;

    /// Mock [`CommandRunner`] capturing commands without invoking OS privilege elevation.
    struct MockRunner {
        commands: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl MockRunner {
        /// Creates an empty [`MockRunner`].
        fn new() -> Self {
            Self {
                commands: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
            self.commands
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn syncs_dns_status_and_tracks_configured_state_in_temp_root() {
        let root =
            std::env::temp_dir().join(format!("phlox-gui-setup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");

        let mut controller =
            SetupController::with_root(root.clone(), SetupPlatform::MacOs, SetupConfig::default());
        assert!(!controller.status().is_dns_ready());

        controller.sync_dns_status(&DnsResponderStatus {
            running: true,
            listen_addr: Some("127.0.0.1:54321".to_string()),
            error: None,
        });
        assert!(!controller.status().is_dns_ready());

        let plan = controller.current_plan();
        let runner = MockRunner::new();
        apply_setup_plan_to_root(&root, &plan, &runner).expect("apply plan to temp root");

        controller.refresh_status();
        assert!(controller.status().is_dns_ready());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn execute_with_runner_invokes_platform_elevation_wrapper_without_touching_host() {
        let root =
            std::env::temp_dir().join(format!("phlox-gui-setup-exec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");

        let mut controller = SetupController::with_root(
            root.clone(),
            SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved),
            SetupConfig::default(),
        );
        let runner = MockRunner::new();

        controller
            .execute_with_runner(&runner)
            .expect("mock runner should succeed");

        let calls = runner.commands.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "pkexec");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tracks_local_ca_trust_status_and_executes_plan_via_mock_runner() {
        let ws =
            std::env::temp_dir().join(format!("phlox-gui-ca-trust-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&ws);
        let root = ws.join("root");
        let home = ws.join("home");
        let cert_path = ws.join("phlox/caddy/pki/authorities/local/root.crt");
        let firefox_profile = home.join(".mozilla/firefox/dev.default");

        fs::create_dir_all(&root).expect("create temp root");
        fs::create_dir_all(cert_path.parent().expect("cert parent")).expect("create pki dir");
        fs::create_dir_all(&firefox_profile).expect("create firefox profile");
        fs::write(firefox_profile.join("cert9.db"), b"nss-db").expect("write cert9.db");
        fs::write(
            &cert_path,
            "-----BEGIN CERTIFICATE-----\nTESTCERT\n-----END CERTIFICATE-----\n",
        )
        .expect("write sample ca cert");

        let ca_platform = CaTrustPlatform::Linux(phlox_core::LinuxCaStore::DebianUbuntu);
        let ca_config = CaTrustConfig {
            ca_cert_path: cert_path,
            home_dir: home,
            certutil_available: true,
        };
        let runner = MockRunner::new();

        let mut controller = SetupController::with_roots(
            root.clone(),
            SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved),
            SetupConfig::default(),
            ca_platform,
            ca_config,
            &runner,
        );

        assert!(controller.ca_status().ca_cert_exists);
        assert!(!controller.ca_status().os_trusted);
        assert_eq!(controller.ca_status().firefox_profiles_found, 1);

        let ca_plan = controller
            .current_ca_trust_plan()
            .expect("build CA trust plan");
        phlox_core::apply_ca_trust_plan_to_root(&root, &ca_plan, &runner)
            .expect("apply CA trust plan to temp root");

        controller.refresh_status_with_runner(&runner);
        assert!(controller.ca_status().os_trusted);
        assert!(controller.ca_status().is_fully_trusted());

        let exec_runner = MockRunner::new();
        controller
            .execute_ca_trust_with_runner(&exec_runner)
            .expect("execute CA trust plan via mock runner");

        let calls = exec_runner.commands.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "pkexec");
        assert_eq!(calls[1].0, "certutil");

        controller.last_notice = Some("DNS ready".to_string());
        controller.last_error = Some("DNS error".to_string());
        controller.ca_last_notice = Some("CA trusted".to_string());
        controller.ca_last_error = Some("CA error".to_string());

        controller.clear_last_notice();
        controller.clear_last_error();
        controller.clear_ca_last_notice();
        controller.clear_ca_last_error();

        assert!(controller.last_notice().is_none());
        assert!(controller.last_error().is_none());
        assert!(controller.ca_last_notice().is_none());
        assert!(controller.ca_last_error().is_none());

        let _ = fs::remove_dir_all(&ws);
    }
}
