//! Hermetic non-privileged integration tests for Clean Uninstall (`PHX-022`).
//!
//! All tests run inside isolated temporary directories with injectable filesystem roots,
//! home directories, and mock command runners so the host OS is never modified.

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use phlox_core::{
    apply_shell_path_setup, apply_uninstall_plan_to_root, build_elevated_uninstall_command,
    build_uninstall_plan, caddy_local_ca_cert_path, has_phlox_path_block,
    render_firefox_policies_json, render_hosts_with_managed_domains, render_macos_resolver_config,
    render_network_manager_dnsmasq_config, render_systemd_resolved_config, CaTrustPlatform,
    CommandRunner, IpcRequest, IpcResponse, LinuxCaStore, LinuxDnsBackend, ServiceStopOutcome,
    SetupError, SetupPlatform, ShellKind, UninstallConfig, CADDY_LOCAL_AUTHORITY_CN,
    HOSTS_BEGIN_MARKER, HOSTS_END_MARKER, LINUX_DEBIAN_CA_REL_PATH,
    LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH, LINUX_RHEL_CA_REL_PATH,
    LINUX_SYSTEMD_RESOLVED_REL_PATH, MACOS_FIREFOX_POLICIES_REL_PATH, MACOS_RESOLVER_REL_PATH,
    PHLOX_CA_NICKNAME, PROJECT_FILES_PRESERVED_NOTICE,
};

/// Sample PEM certificate payload for hermetic CA cleanup tests.
const SAMPLE_PEM_CERT: &str =
    "-----BEGIN CERTIFICATE-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END CERTIFICATE-----\n";

/// In-memory [`CommandRunner`] recording every command invoked during Clean Uninstall.
struct MockCommandRunner {
    calls: RefCell<Vec<(String, Vec<String>)>>,
}

impl MockCommandRunner {
    /// Creates an empty [`MockCommandRunner`].
    fn new() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
        }
    }

    /// Returns a cloned snapshot of all recorded `(program, args)` calls.
    fn recorded(&self) -> Vec<(String, Vec<String>)> {
        self.calls.borrow().clone()
    }
}

impl CommandRunner for MockCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<(), SetupError> {
        self.calls
            .borrow_mut()
            .push((program.to_string(), args.to_vec()));
        Ok(())
    }
}

/// RAII temporary workspace cleaned up automatically when dropped.
struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    /// Creates a unique isolated workspace directory with a short path suitable for Unix sockets.
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let path = PathBuf::from(format!("/tmp/phx-cu-{label}-{}-{id}", std::process::id()));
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

/// Populates a realistic fake `~/.phlox` tree with runtimes, SQLite DB, shims, logs, configs,
/// database data, and Caddy's local root CA certificate.
fn seed_fake_phlox_dir(phlox_dir: &Path) -> PathBuf {
    let files = [
        "phlox.db",
        "onboarding.json",
        "bin/php",
        "bin/composer",
        "bin/mysql",
        "bin/psql",
        "runtimes/php/8.4.23/bin/php",
        "runtimes/caddy/2.9.1/caddy",
        "config/php/8.4.23/php.ini",
        "logs/services/phloxd.log",
        "logs/projects/my-app.log",
        "data/mysql-8.4/ibdata1",
        "run/httpd.pid",
    ];

    for rel in files {
        let full = phlox_dir.join(rel);
        fs::create_dir_all(full.parent().expect("parent")).expect("create parent");
        fs::write(&full, format!("fake content for {rel}\n")).expect("write fake file");
    }

    let ca_cert_path = caddy_local_ca_cert_path(phlox_dir);
    fs::create_dir_all(ca_cert_path.parent().expect("ca parent")).expect("create ca dir");
    fs::write(&ca_cert_path, SAMPLE_PEM_CERT).expect("write fake ca cert");
    ca_cert_path
}

#[test]
fn macos_clean_uninstall_removes_all_phlox_artifacts_and_preserves_user_files() {
    let ws = TempWorkspace::new("macos-full");
    let sysroot = ws.path().join("sysroot");
    let home = ws.path().join("home");
    let phlox_dir = home.join(".phlox");
    let user_project_dir = ws.path().join("projects/my-laravel-app");
    let user_project_file = user_project_dir.join("index.php");

    fs::create_dir_all(&sysroot).expect("sysroot");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&user_project_dir).expect("user project dir");
    fs::write(&user_project_file, "<?php echo 'hello user';\n").expect("write user project");

    // 1. Seed fake ~/.phlox + Caddy CA cert.
    let ca_cert_path = seed_fake_phlox_dir(&phlox_dir);

    // 2. Seed fake macOS /etc/resolver/test.
    let resolver_path = sysroot.join(MACOS_RESOLVER_REL_PATH);
    fs::create_dir_all(resolver_path.parent().unwrap()).expect("resolver dir");
    fs::write(
        &resolver_path,
        render_macos_resolver_config("127.0.0.1", 53535),
    )
    .expect("write resolver");

    // 3. Seed fake /etc/hosts with user entries + Phlox managed block.
    let hosts_path = sysroot.join("etc/hosts");
    fs::create_dir_all(hosts_path.parent().unwrap()).expect("hosts dir");
    let base_hosts = "127.0.0.1 localhost\n::1 localhost\n10.0.0.5 intranet.corp\n";
    let seeded_hosts = render_hosts_with_managed_domains(
        base_hosts,
        &["myapp.local".to_string(), "shop.dev".to_string()],
        &hosts_path,
    )
    .expect("render managed hosts");
    fs::write(&hosts_path, &seeded_hosts).expect("write hosts");

    // 4. Seed fake macOS Firefox NSS profile + enterprise policies.json.
    let ff_profile = home.join("Library/Application Support/Firefox/Profiles/abcd1234.default");
    fs::create_dir_all(&ff_profile).expect("firefox profile dir");
    fs::write(ff_profile.join("cert9.db"), b"fake-nss-db").expect("write cert9.db");

    let ff_policy_path = sysroot.join(MACOS_FIREFOX_POLICIES_REL_PATH);
    fs::create_dir_all(ff_policy_path.parent().unwrap()).expect("ff policy dir");
    fs::write(&ff_policy_path, render_firefox_policies_json(&ca_cert_path))
        .expect("write ff policy");

    // 5. Seed fake shell configs (zsh, bash .bash_profile + .bashrc, fish) with user content + Phlox PATH.
    let zshrc = home.join(".zshrc");
    let bash_profile = home.join(".bash_profile");
    let bashrc = home.join(".bashrc");
    let fish_config = home.join(".config/fish/config.fish");
    fs::write(&zshrc, "export EDITOR=vim\nalias ll='ls -la'\n").expect("seed zshrc");
    fs::write(&bash_profile, "export LANG=en_US.UTF-8\n").expect("seed bash_profile");
    fs::write(&bashrc, "alias gs='git status'\n").expect("seed bashrc");
    fs::create_dir_all(fish_config.parent().unwrap()).expect("fish dir");
    fs::write(&fish_config, "set -gx FOO bar\n").expect("seed fish");

    apply_shell_path_setup(&home, ShellKind::Zsh, true).expect("apply zsh");
    apply_shell_path_setup(&home, ShellKind::Bash, true).expect("apply bash_profile");
    apply_shell_path_setup(&home, ShellKind::Bash, false).expect("apply bashrc");
    apply_shell_path_setup(&home, ShellKind::Fish, true).expect("apply fish");

    // Build plan and verify checklist + guide.
    let config = UninstallConfig {
        system_root: sysroot.clone(),
        home_dir: home.clone(),
        phlox_dir: phlox_dir.clone(),
        socket_path: None,
        hosts_path: hosts_path.clone(),
        setup_platform: SetupPlatform::MacOs,
        ca_platform: CaTrustPlatform::MacOs,
        certutil_available: true,
    };

    let plan = build_uninstall_plan(&config).expect("build macos uninstall plan");
    assert!(!plan.is_empty());
    assert!(plan.has_privileged_steps());
    assert_eq!(plan.firefox_profiles.len(), 1);
    assert_eq!(plan.firefox_nss_commands.len(), 1);
    assert_eq!(plan.shell_config_files.len(), 4);

    let guide = plan.render_uninstall_guide();
    assert!(guide.contains(PROJECT_FILES_PRESERVED_NOTICE));
    assert!(guide.contains("/etc/resolver/test"));
    assert!(guide.contains("security remove-trusted-cert"));
    assert!(guide.contains(CADDY_LOCAL_AUTHORITY_CN));
    assert!(guide.contains(PHLOX_CA_NICKNAME));

    let elevated = build_elevated_uninstall_command(&plan).expect("elevated macos command");
    assert_eq!(elevated.program, "osascript");

    // Execute plan non-privileged against tempdir root with mock runner.
    let runner = MockCommandRunner::new();
    let report =
        apply_uninstall_plan_to_root(&sysroot, &plan, &runner).expect("apply uninstall plan");

    // Verify ~/.phlox is completely gone.
    assert!(report.phlox_dir_removed);
    assert!(!phlox_dir.exists());

    // Verify user project source files are completely untouched.
    assert!(user_project_file.is_file());
    assert_eq!(
        fs::read_to_string(&user_project_file).expect("read user project"),
        "<?php echo 'hello user';\n"
    );

    // Verify DNS resolver & Firefox policy files were removed.
    assert!(!resolver_path.exists());
    assert!(!ff_policy_path.exists());

    // Verify /etc/hosts stripped Phlox block while preserving user entries verbatim.
    let cleaned_hosts = fs::read_to_string(&hosts_path).expect("read cleaned hosts");
    assert!(!cleaned_hosts.contains(HOSTS_BEGIN_MARKER));
    assert!(!cleaned_hosts.contains(HOSTS_END_MARKER));
    assert!(!cleaned_hosts.contains("myapp.local"));
    assert!(!cleaned_hosts.contains("shop.dev"));
    assert_eq!(cleaned_hosts, base_hosts);
    assert_eq!(
        report.hosts_domains_removed,
        vec!["myapp.local", "shop.dev"]
    );

    // Verify OS CA & Firefox NSS removal commands were invoked.
    let calls = runner.recorded();
    assert!(calls.iter().any(|(prog, args)| {
        prog == "security"
            && args.first().map(String::as_str) == Some("remove-trusted-cert")
            && args
                .iter()
                .any(|arg| arg == &ca_cert_path.display().to_string())
    }));
    assert!(calls.iter().any(|(prog, args)| {
        prog == "security"
            && args.first().map(String::as_str) == Some("delete-certificate")
            && args.iter().any(|arg| arg == CADDY_LOCAL_AUTHORITY_CN)
    }));
    assert!(calls.iter().any(|(prog, args)| {
        prog == "certutil"
            && args.first().map(String::as_str) == Some("-D")
            && args.iter().any(|arg| arg == PHLOX_CA_NICKNAME)
            && args
                .iter()
                .any(|arg| arg == &format!("sql:{}", ff_profile.display()))
    }));

    // Verify all shell configs stripped Phlox PATH block and preserved user content.
    assert_eq!(report.updated_shell_files.len(), 4);
    let zsh_after = fs::read_to_string(&zshrc).expect("read zshrc");
    assert!(!has_phlox_path_block(&zsh_after));
    assert_eq!(zsh_after, "export EDITOR=vim\nalias ll='ls -la'\n");

    let bash_profile_after = fs::read_to_string(&bash_profile).expect("read bash_profile");
    assert!(!has_phlox_path_block(&bash_profile_after));
    assert_eq!(bash_profile_after, "export LANG=en_US.UTF-8\n");

    let bashrc_after = fs::read_to_string(&bashrc).expect("read bashrc");
    assert!(!has_phlox_path_block(&bashrc_after));
    assert_eq!(bashrc_after, "alias gs='git status'\n");

    let fish_after = fs::read_to_string(&fish_config).expect("read fish config");
    assert!(!has_phlox_path_block(&fish_after));
    assert_eq!(fish_after, "set -gx FOO bar\n");

    // Verify completion summary.
    assert_eq!(report.steps.len(), 6);
    assert!(report.steps.iter().all(|step| step.completed));
    let summary = report.summary_text();
    assert!(summary.contains("Clean Uninstall completed."));
    assert!(summary.contains(PROJECT_FILES_PRESERVED_NOTICE));
}

#[test]
fn linux_clean_uninstall_removes_dns_ca_stores_and_uses_pkexec() {
    let ws = TempWorkspace::new("linux-full");
    let sysroot = ws.path().join("sysroot");
    let home = ws.path().join("home");
    let phlox_dir = home.join(".phlox");
    fs::create_dir_all(&sysroot).expect("sysroot");
    fs::create_dir_all(&home).expect("home");

    seed_fake_phlox_dir(&phlox_dir);

    // Seed both systemd-resolved and NetworkManager dnsmasq configs.
    let systemd_dns = sysroot.join(LINUX_SYSTEMD_RESOLVED_REL_PATH);
    fs::create_dir_all(systemd_dns.parent().unwrap()).expect("systemd dir");
    fs::write(
        &systemd_dns,
        render_systemd_resolved_config("127.0.0.1", 53535),
    )
    .expect("write systemd dns");

    let nm_dns = sysroot.join(LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH);
    fs::create_dir_all(nm_dns.parent().unwrap()).expect("nm dir");
    fs::write(
        &nm_dns,
        render_network_manager_dnsmasq_config("127.0.0.1", 53535),
    )
    .expect("write nm dns");

    // Seed both Debian and RHEL CA cert files.
    let debian_ca = sysroot.join(LINUX_DEBIAN_CA_REL_PATH);
    fs::create_dir_all(debian_ca.parent().unwrap()).expect("debian ca dir");
    fs::write(&debian_ca, SAMPLE_PEM_CERT).expect("write debian ca");

    let rhel_ca = sysroot.join(LINUX_RHEL_CA_REL_PATH);
    fs::create_dir_all(rhel_ca.parent().unwrap()).expect("rhel ca dir");
    fs::write(&rhel_ca, SAMPLE_PEM_CERT).expect("write rhel ca");

    // Seed Linux Firefox NSS profile.
    let ff_profile = home.join(".mozilla/firefox/xyz9876.default-release");
    fs::create_dir_all(&ff_profile).expect("ff dir");
    fs::write(ff_profile.join("cert9.db"), b"fake-nss").expect("write cert9.db");

    let config = UninstallConfig {
        system_root: sysroot.clone(),
        home_dir: home.clone(),
        phlox_dir: phlox_dir.clone(),
        socket_path: None,
        hosts_path: sysroot.join("etc/hosts"),
        setup_platform: SetupPlatform::Linux(LinuxDnsBackend::SystemdResolved),
        ca_platform: CaTrustPlatform::Linux(LinuxCaStore::DebianUbuntu),
        certutil_available: true,
    };

    let plan = build_uninstall_plan(&config).expect("build linux plan");
    let elevated = build_elevated_uninstall_command(&plan).expect("pkexec command");
    assert_eq!(elevated.program, "pkexec");
    assert_eq!(elevated.args[0], "sh");
    assert_eq!(elevated.args[1], "-c");
    assert!(elevated.args[2].contains(LINUX_SYSTEMD_RESOLVED_REL_PATH));
    assert!(elevated.args[2].contains(LINUX_DEBIAN_CA_REL_PATH));
    assert!(elevated.args[2].contains("update-ca-certificates"));

    let guide = plan.render_uninstall_guide();
    assert!(guide.contains("systemctl restart systemd-resolved"));
    assert!(guide.contains("update-ca-certificates"));
    assert!(guide.contains("certutil -D"));

    let runner = MockCommandRunner::new();
    let report = apply_uninstall_plan_to_root(&sysroot, &plan, &runner).expect("apply linux plan");

    assert!(!systemd_dns.exists());
    assert!(!nm_dns.exists());
    assert!(!debian_ca.exists());
    assert!(!rhel_ca.exists());
    assert!(!phlox_dir.exists());
    assert!(report.phlox_dir_removed);

    let calls = runner.recorded();
    assert!(calls
        .iter()
        .any(|(p, a)| p == "systemctl" && a == &["restart", "systemd-resolved"]));
    assert!(calls
        .iter()
        .any(|(p, a)| p == "systemctl" && a == &["reload", "NetworkManager"]));
    assert!(calls.iter().any(|(p, _)| p == "update-ca-certificates"));
    assert!(calls
        .iter()
        .any(|(p, a)| p == "update-ca-trust" && a == &["extract"]));
    assert!(calls
        .iter()
        .any(|(p, a)| { p == "certutil" && a.first().map(String::as_str) == Some("-D") }));
}

#[test]
fn clean_uninstall_sends_ipc_shutdown_to_running_daemon_before_deleting_phlox_dir() {
    let ws = TempWorkspace::new("ipc-shutdown");
    let sysroot = ws.path().join("sysroot");
    let home = ws.path().join("home");
    let phlox_dir = home.join(".phlox");
    let run_dir = phlox_dir.join("run");
    fs::create_dir_all(&sysroot).expect("sysroot");
    fs::create_dir_all(&run_dir).expect("run dir");

    let socket_path = run_dir.join("phloxd.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind mock daemon socket");

    let server_handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept ipc client");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read ipc request");

        let req: IpcRequest = serde_json::from_str(line.trim()).expect("parse ipc request");
        assert_eq!(req, IpcRequest::Shutdown);

        let mut writer = stream;
        let ack = serde_json::to_string(&IpcResponse::ShuttingDown).expect("serialize ack");
        writeln!(writer, "{ack}").expect("write ack");
        writer.flush().expect("flush ack");
    });

    let config = UninstallConfig {
        system_root: sysroot.clone(),
        home_dir: home.clone(),
        phlox_dir: phlox_dir.clone(),
        socket_path: Some(socket_path),
        hosts_path: sysroot.join("etc/hosts"),
        setup_platform: SetupPlatform::MacOs,
        ca_platform: CaTrustPlatform::MacOs,
        certutil_available: false,
    };

    let plan = build_uninstall_plan(&config).expect("build plan");
    let runner = MockCommandRunner::new();
    let report = apply_uninstall_plan_to_root(&sysroot, &plan, &runner).expect("apply plan");

    server_handle.join().expect("mock daemon thread completed");
    assert_eq!(report.service_stop, ServiceStopOutcome::Stopped);
    assert!(report.phlox_dir_removed);
    assert!(!phlox_dir.exists());
}
