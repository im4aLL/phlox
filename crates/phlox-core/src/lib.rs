//! Shared core library for Phlox binaries (`phlox`, `phloxd`, `phlox-shim`).

pub mod archive;
pub mod catalog;
pub mod config;
pub mod error;
pub mod hosts;
pub mod ipc;
pub mod paths;
pub mod ports;
pub mod project;
pub mod registry;
pub mod runtime;
pub mod setup;

pub use archive::{extract_archive, ArchiveError};
pub use catalog::{
    current_target, ArchiveFormat, CatalogError, DownloadArtifact, RuntimeCatalog,
    RuntimeDownloadPlan, RuntimeKind,
};
pub use config::{
    build_caddy_bootstrap_config, build_caddy_config, ensure_php_ini, ensure_php_ini_at,
    project_url, render_default_php_ini, render_httpd_conf, render_php_fpm_conf, ApacheHttpdConfig,
    ApacheVhostConfig, CaddyConfig, CaddyRouteConfig, PhpFpmConfig, DEFAULT_APACHE_PORT,
    DEFAULT_CADDY_ADMIN_ADDR, DEFAULT_HTTPS_PORT, DEFAULT_HTTP_PORT,
};
pub use error::{CoreError, IpcError};
pub use hosts::{
    apply_hosts_plan_to_path, build_elevated_hosts_command, build_hosts_sync_plan,
    desired_hosts_domains, desired_hosts_domains_from_iter, execute_privileged_hosts_plan,
    extract_managed_domains, inspect_hosts_status, render_hosts_with_managed_domains, HostsError,
    HostsSyncPlan, HostsSyncStatus, DEFAULT_HOSTS_IP, DEFAULT_HOSTS_PATH, HOSTS_BEGIN_MARKER,
    HOSTS_END_MARKER,
};
pub use ipc::{
    DaemonStatus, DnsResponderStatus, IpcClient, IpcRequest, IpcResponse, PhpReloadStatus,
    ProjectRunState, ProjectRuntimeState, DEFAULT_IPC_TIMEOUT, LIFECYCLE_IPC_TIMEOUT,
};
pub use ports::{check_caddy_ports, probe_port_conflict, PortCheckOptions, PortConflict};
pub use paths::{
    config_dir_from_phlox_dir, default_db_path, default_phlox_dir, default_runtimes_dir,
    default_socket_path, ensure_parent_dir, httpd_pid_path, logs_dir_from_phlox_dir,
    php_fpm_pid_path, php_fpm_socket_path, php_ini_path, php_ini_path_from_phlox_dir,
    resolve_db_path, resolve_phlox_dir, resolve_runtimes_dir, resolve_socket_path,
    run_dir_from_phlox_dir, runtime_install_dir, PHLOX_DATA_DIR_ENV, PHLOX_DB_ENV,
    PHLOX_RUNTIMES_ENV, PHLOX_SOCKET_ENV, PHP_INI_FILE_NAME,
};
pub use project::{
    default_domain_for_slug, default_project_name, detect_public_subfolder, is_reserved_domain,
    is_test_tld, normalize_domain, normalize_public_subfolder, requires_hosts_fallback, slugify,
    NewProject, Project, RegistryError, UpdateProject, RESERVED_DOMAINS,
};
pub use registry::ProjectRegistry;
pub use runtime::{
    ChecksumPolicy, DownloadPhase, DownloadProgress, InstalledRuntime, RuntimeError,
    RuntimeManager,
};
pub use setup::{
    apply_setup_plan_to_root, build_elevated_command, build_setup_plan, check_setup_status,
    execute_privileged_plan, is_wildcard_dns_configured, parse_dns_addr,
    render_macos_resolver_config, render_network_manager_dnsmasq_config,
    render_systemd_resolved_config, CommandRunner, LinuxDnsBackend, PrivilegedCommand,
    SetupConfig, SetupError, SetupFileSpec, SetupPlan, SetupPlatform, SetupStatus,
    SystemCommandRunner, DEFAULT_DNS_ADDR, DEFAULT_DNS_HOST, DEFAULT_DNS_PORT,
    LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH, LINUX_SYSTEMD_RESOLVED_REL_PATH,
    MACOS_RESOLVER_REL_PATH,
};
