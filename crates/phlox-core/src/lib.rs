//! Shared core library for Phlox binaries (`phlox`, `phloxd`, `phlox-shim`).

pub mod archive;
pub mod auxiliary;
pub mod ca_trust;
pub mod catalog;
pub mod config;
pub mod db_webui;
pub mod doctor;
pub mod error;
pub mod hosts;
pub mod ipc;
pub mod logs;
pub mod onboarding;
pub mod paths;
pub mod ports;
pub mod process_memory;
pub mod project;
pub mod registry;
pub mod runtime;
pub mod runtime_inventory;
pub mod setup;
pub mod shell_path;
pub mod shim;
pub mod ui_state;
pub mod uninstall;

pub use archive::{extract_archive, ArchiveError};
pub use auxiliary::{
    inspect_php_memcached_support, parse_php_modules_has_memcached,
    php_binary_has_memcached_extension, AuxiliaryServiceConfig, AuxiliaryServiceId,
    AuxiliaryServiceState, AuxiliaryServiceStatus, PhpMemcachedStatus, DEFAULT_MAILPIT_HTTP_PORT,
    DEFAULT_MAILPIT_SMTP_PORT, DEFAULT_MEMCACHED_MEMORY_MB, DEFAULT_MEMCACHED_PORT,
    DEFAULT_VALKEY_PORT, MAILPIT_DOMAIN,
};
pub use ca_trust::{
    apply_ca_trust_plan_to_root, build_ca_trust_plan, build_elevated_ca_trust_command,
    check_ca_trust_status, discover_firefox_profiles, execute_ca_trust_plan, has_valid_ca_cert,
    is_certutil_available, render_firefox_policies_json, CaTrustConfig, CaTrustError, CaTrustPlan,
    CaTrustPlatform, CaTrustStatus, LinuxCaStore, LINUX_DEBIAN_CA_REL_PATH,
    LINUX_FIREFOX_POLICIES_REL_PATH, LINUX_RHEL_CA_REL_PATH, MACOS_FIREFOX_POLICIES_REL_PATH,
    MACOS_SYSTEM_KEYCHAIN_PATH, PHLOX_CA_NICKNAME,
};
pub use catalog::{
    current_target, detect_archive_format_from_url, infer_php_version_from_source,
    is_archive_source, load_custom_php_runtimes, remove_custom_php_runtime,
    save_custom_php_runtimes, upsert_custom_php_runtime, validate_custom_php_runtime,
    ArchiveFormat, CatalogError, CustomPhpRuntime, DownloadArtifact, RuntimeCatalog,
    RuntimeDownloadPlan, RuntimeKind,
};
pub use config::{
    apply_sendmail_path_to_ini, build_caddy_bootstrap_config,
    build_caddy_bootstrap_config_with_storage, build_caddy_config, ensure_php_ini,
    ensure_php_ini_at, project_url, render_default_php_ini, render_httpd_conf, render_nginx_conf,
    render_php_fpm_conf, render_valkey_conf, sync_php_ini_sendmail, ApacheHttpdConfig,
    ApacheVhostConfig, CaddyConfig, CaddyRouteConfig, NginxConfig, NginxServerConfig, PhpFpmConfig,
    ValkeyConfig, DEFAULT_APACHE_PORT, DEFAULT_CADDY_ADMIN_ADDR, DEFAULT_HTTPS_PORT,
    DEFAULT_HTTP_PORT, DEFAULT_NGINX_PORT,
};
pub use db_webui::{
    build_adminer_url, build_phpmyadmin_url, discover_installed_php_fpm_versions,
    find_php_fpm_binary, is_php_version_compatible, render_adminer_wrapper,
    render_phpmyadmin_config, select_compatible_php_from_runtimes, select_compatible_php_version,
    write_adminer_wrapper, write_phpmyadmin_config, DbWebUiTarget, DbWebUiTool, PhpSelection,
    RunningDbInstance, ADMINER_DOMAIN, MAX_COMPATIBLE_PHP, MIN_COMPATIBLE_PHP, PMA_DOMAIN,
};
pub use doctor::{
    check_ca_trust, check_daemon_and_services, check_path_and_shims, check_ports,
    check_wildcard_dns, probe_dns_responder, run_doctor, DiagnosticCheck, DiagnosticReport,
    DiagnosticStatus, DoctorContext, CHECK_ID_CA_TRUST, CHECK_ID_DAEMON_SERVICES,
    CHECK_ID_PATH_SHIMS, CHECK_ID_PORTS, CHECK_ID_WILDCARD_DNS, DEFAULT_DNS_PROBE_TIMEOUT,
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
    DaemonStatus, DbInstanceRestartStatus, DbWebUiStatus, DnsResponderStatus, DropDatabaseStatus,
    IpcClient, IpcRequest, IpcResponse, PhpReloadStatus, ProjectRunState, ProjectRuntimeState,
    StartupRecoverySummary,
    DEFAULT_IPC_TIMEOUT, LIFECYCLE_IPC_TIMEOUT,
};
pub use logs::{
    append_log_line, clear_log, list_log_sources, open_log_file_append, read_log_tail,
    rotate_all_logs, rotate_log_if_needed, rotate_logs_in_dir, rotated_backup_path, LogCategory,
    LogError, LogRotationPolicy, LogSource, LogTail, RotationOutcome, DEFAULT_LOG_MAX_BACKUPS,
    DEFAULT_LOG_MAX_BYTES, DEFAULT_LOG_TAIL_MAX_BYTES, DEFAULT_LOG_TAIL_MAX_LINES,
};
pub use onboarding::{
    load_onboarding_state, mark_onboarding_completed, mark_onboarding_skipped,
    reset_onboarding_state, save_onboarding_state, OnboardingError, OnboardingState,
    OnboardingStatus,
};
pub use paths::{
    adminer_entrypoint_path, bin_dir_from_phlox_dir, caddy_data_dir_from_phlox_dir,
    caddy_local_ca_cert_path, caddy_log_path, composer_phar_path,
    composer_phar_path_from_phlox_dir, composer_version_phar_path, config_dir_from_phlox_dir,
    data_dir_from_phlox_dir, db_data_dir, db_pid_path, db_service_log_path, db_socket_path,
    default_bin_dir, default_db_path, default_phlox_dir, default_runtimes_dir, default_socket_path,
    ensure_parent_dir, httpd_log_path, httpd_pid_path, logs_dir_from_phlox_dir, mailpit_log_path,
    nginx_conf_path, nginx_log_path, nginx_pid_path, nginx_run_dir,
    onboarding_state_path, phloxd_log_path, php_fpm_log_path, php_fpm_pid_path,
    php_fpm_socket_path, php_ini_path, php_ini_path_from_phlox_dir, phpmyadmin_config_path,
    phpmyadmin_temp_dir, postgres_data_dir, postgres_socket_dir, postgres_socket_file,
    project_error_log_path, project_logs_dir, resolve_db_path, resolve_phlox_dir,
    resolve_runtimes_dir, resolve_socket_path, resolve_ui_state_path, run_dir_from_phlox_dir,
    runtime_install_dir, service_log_path, service_logs_dir, tmp_dir_from_phlox_dir,
    ui_state_path_from_phlox_dir, memcached_log_path, memcached_pid_path, valkey_conf_path,
    valkey_data_dir, valkey_log_path, valkey_pid_path, BIN_DIR_NAME, CADDY_DIR_NAME,
    CADDY_LOCAL_CA_REL_PATH,
    COMPOSER_DIR_NAME, COMPOSER_PHAR_FILE_NAME, DATA_DIR_NAME, ONBOARDING_FILE_NAME,
    PHLOX_DATA_DIR_ENV, PHLOX_DB_ENV, PHLOX_HOME_ENV, PHLOX_RUNTIMES_ENV, PHLOX_SOCKET_ENV,
    PHP_INI_FILE_NAME, PROJECT_LOGS_DIR_NAME, SERVICE_LOGS_DIR_NAME, TMP_DIR_NAME,
    UI_STATE_FILE_NAME,
};
pub use ports::{
    check_caddy_ports, check_mailpit_ports, check_memcached_ports, check_nginx_port,
    check_valkey_ports, probe_port_conflict, PortCheckOptions, PortConflict,
};
pub use process_memory::{current_process_rss_bytes, ProcessMemorySnapshot};
pub use project::{
    default_domain_for_slug, default_project_name, derive_db_name, detect_public_subfolder,
    is_reserved_domain, is_test_tld, normalize_db_engine, normalize_db_name, normalize_domain,
    normalize_protocol, normalize_public_subfolder, normalize_web_server, requires_hosts_fallback,
    slugify, DatabaseInstance, DbEngine, NewProject, Project, ProjectGroup, ProjectPathHealth,
    RegistryError, UpdateProject, WebServer, DEFAULT_PROTOCOL, PROTOCOL_HTTP, PROTOCOL_HTTPS,
    RESERVED_DOMAINS,
};
pub use registry::ProjectRegistry;
pub use runtime::{
    directory_size_bytes, projects_referencing_runtime, ChecksumPolicy, DownloadPhase,
    DownloadProgress, InstalledRuntime, RuntimeError, RuntimeManager, RuntimeProjectRef,
    RuntimeVersionInfo, UninstallOutcome,
};
pub use setup::{
    apply_setup_plan_to_root, build_elevated_command, build_setup_plan, check_setup_status,
    execute_privileged_plan, is_wildcard_dns_configured, parse_dns_addr,
    render_macos_resolver_config, render_network_manager_dnsmasq_config,
    render_systemd_resolved_config, shell_quote, CommandRunner, LinuxDnsBackend, PrivilegedCommand, SetupConfig,
    SetupError, SetupFileSpec, SetupPlan, SetupPlatform, SetupStatus, SystemCommandRunner,
    DEFAULT_DNS_ADDR, DEFAULT_DNS_HOST, DEFAULT_DNS_PORT, LINUX_NETWORK_MANAGER_DNSMASQ_REL_PATH,
    LINUX_SYSTEMD_RESOLVED_REL_PATH, MACOS_RESOLVER_REL_PATH,
};
pub use shell_path::{
    apply_shell_path_setup, detect_current_shell, detect_shell_with_os, has_phlox_path_block,
    inspect_all_shells, inspect_shell_path_status, manual_shell_path_snippet,
    remove_all_shell_path_setups, remove_phlox_path_block, remove_shell_path_setup,
    render_shell_path_block, upsert_phlox_path_block, ShellKind, ShellPathApplyResult,
    ShellPathError, ShellPathStatus, FISH_PATH_ADD_LINE, PHLOX_PATH_BEGIN_MARKER,
    PHLOX_PATH_END_MARKER, POSIX_PATH_EXPORT_LINE,
};
pub use shim::{
    are_shims_installed, canonicalize_best_effort, find_host_binary, install_shims,
    install_shims_for_phlox_dir, load_projects_readonly, lookup_db_port_readonly,
    match_project_for_dir, resolve_project_for_dir, resolve_shim_execution, ShimContext, ShimError,
    ShimExecutionPlan, ShimTool, PHLOX_SHIM_TOOL_ENV, PHLOX_SHIM_TOOL_FLAG_PREFIX,
};
pub use ui_state::{
    load_projects_ui_state, save_projects_ui_state, ProjectListFilter, ProjectSortMode,
    ProjectsUiState,
};
pub use uninstall::{
    apply_uninstall_plan_to_root, build_elevated_uninstall_command, build_uninstall_plan,
    execute_uninstall_plan, ServiceStopOutcome, UninstallChecklistItem, UninstallConfig,
    UninstallError, UninstallFileRemoval, UninstallPlan, UninstallReport, UninstallStepResult,
    CADDY_LOCAL_AUTHORITY_CN, PROJECT_FILES_PRESERVED_NOTICE,
};
