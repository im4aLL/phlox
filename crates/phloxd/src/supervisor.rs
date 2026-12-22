//! Process supervision for shared `php-fpm` masters, Apache `httpd`, and Caddy.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    build_adminer_url, build_caddy_bootstrap_config_with_storage, build_caddy_config,
    build_phpmyadmin_url, caddy_log_path, check_caddy_ports, check_nginx_port, current_target,
    discover_installed_php_fpm_versions, ensure_php_ini, httpd_log_path, httpd_pid_path,
    nginx_conf_path, nginx_log_path, nginx_pid_path, nginx_run_dir, php_fpm_log_path,
    php_fpm_pid_path, php_fpm_socket_path, phpmyadmin_temp_dir, project_error_log_path,
    project_url, render_httpd_conf, render_nginx_conf, render_php_fpm_conf, rotate_all_logs,
    runtime_install_dir, select_compatible_php_version, sync_php_ini_sendmail,
    write_adminer_wrapper, write_phpmyadmin_config, ApacheHttpdConfig, ApacheVhostConfig,
    AuxiliaryServiceId, AuxiliaryServiceState, AuxiliaryServiceStatus, CaddyConfig,
    CaddyRouteConfig, CoreError, DbEngine, DbInstanceRestartStatus, DbWebUiStatus, DbWebUiTarget,
    DbWebUiTool, DropDatabaseStatus, LogRotationPolicy, NginxConfig, NginxServerConfig,
    PhpFpmConfig, PhpReloadStatus, PhpSelection, PortCheckOptions, PortConflict,
    ProcessMemorySnapshot, Project, ProjectPathHealth, ProjectRegistry, ProjectRunState,
    ProjectRuntimeState, RegistryError, RunningDbInstance, RuntimeCatalog, RuntimeKind, WebServer,
    MAILPIT_DOMAIN, PROTOCOL_HTTP, PROTOCOL_HTTPS,
};
use thiserror::Error;

use crate::caddy_client::{CaddyAdminClient, CaddyApiError};
use crate::config::DaemonConfig;
use crate::mailpit::{discover_installed_mailpit, MailpitSupervisor};
use crate::memcached::{discover_installed_memcached, MemcachedSupervisor};
use crate::mysql::{project_mysql_socket_path, MysqlSupervisor};
use crate::postgres::PostgresSupervisor;
use crate::valkey::{discover_installed_valkey, ValkeySupervisor};
use crate::process::{
    append_daemon_log, open_log_stdio, remove_file_if_exists, stop_all_processes, ManagedProcess,
    DEFAULT_STOP_GRACE_PERIOD,
};
use crate::recovery::{tracked_pid_path, write_tracked_pid_file, TrackedProcessRecord};

/// Maximum time to wait for a newly spawned service (`php-fpm`, `httpd`, `caddy`) to become ready.
const SERVICE_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for a spawned service to open its socket or port.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// TCP connect timeout used during Apache `httpd` readiness probing.
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Short delay after sending `SIGUSR2` to verify `php-fpm` remained alive after reload.
const RELOAD_SETTLE_DELAY: Duration = Duration::from_millis(50);

/// Errors returned by [`ProcessSupervisor`] lifecycle operations.
#[derive(Debug, Error)]
pub enum SupervisorError {
    /// Core filesystem or path operation failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Reading the SQLite project registry failed.
    #[error(transparent)]
    Registry(#[from] RegistryError),

    /// Communicating with Caddy's local Admin API failed.
    #[error(transparent)]
    CaddyApi(#[from] CaddyApiError),

    /// The requested PHP version string was empty or invalid.
    #[error("invalid PHP version: `{0}`")]
    InvalidPhpVersion(String),

    /// Delivering a POSIX signal to a managed process failed.
    #[error("failed to signal {service}: {source}")]
    Signal {
        /// Service label (e.g. `"php-fpm 8.4.23"`).
        service: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// The requested project ID does not exist in SQLite.
    #[error("project with id {0} was not found")]
    ProjectNotFound(i64),

    /// The project's root directory is missing, moved, deleted, or on an unmounted drive.
    #[error("project directory is missing or its drive is unmounted: {0}. Reconnect the drive or edit the project to update its path.")]
    MissingProjectDir(PathBuf),

    /// The project's root directory exists, but its configured public subfolder is missing.
    #[error("configured public subfolder `/{public_subfolder}` is missing for project \"{project_name}\" ({document_root}). Restore the folder or edit the project's document root.")]
    MissingPublicSubfolder {
        /// Display name of the project.
        project_name: String,
        /// Configured relative public subfolder (e.g. `"public"`).
        public_subfolder: String,
        /// Expected full document root path.
        document_root: PathBuf,
    },

    /// A required runtime binary (`php-fpm`, `httpd`, or `caddy`) is not installed yet.
    #[error("required runtime {runtime} is not installed (expected under {expected_dir})")]
    MissingRuntime {
        /// Human-readable runtime label (e.g. `"PHP 8.4.23 (php-fpm)"`).
        runtime: String,
        /// Directory where the runtime binary was expected.
        expected_dir: PathBuf,
    },

    /// Filesystem I/O failed while creating state directories or writing generated configs.
    #[error("failed to write runtime file {path}: {source}")]
    Io {
        /// Path associated with the failed I/O operation.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Spawning a managed child process failed.
    #[error("failed to spawn {service} ({binary}): {source}")]
    Spawn {
        /// Service label (e.g. `"php-fpm 8.4.23"`).
        service: String,
        /// Executable path that failed to spawn.
        binary: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A managed child process exited before passing its readiness check.
    #[error("{service} exited prematurely before becoming ready ({status})")]
    ExitedEarly {
        /// Service label.
        service: String,
        /// Exit status string.
        status: String,
    },

    /// Timed out waiting for a managed child process to accept connections.
    #[error("timed out waiting for {service} to become ready ({detail})")]
    ReadyTimeout {
        /// Service label.
        service: String,
        /// Diagnostic detail explaining what readiness probe was awaited.
        detail: String,
    },

    /// A required Caddy TCP port (`80`, `443`, or Admin API `2019`) is already occupied.
    #[error("{}", .0.summary())]
    PortConflict(PortConflict),

    /// Initializing a database data directory or executing a database client command failed.
    #[error("{service} command failed: {detail}")]
    DatabaseCommandFailed {
        /// Service label (e.g. `"MySQL 8.4.13.1 init"`).
        service: String,
        /// Command exit status and stderr detail.
        detail: String,
    },

    /// A requested database web UI does not support the target project's database engine.
    #[error("{tool} does not support {engine} databases")]
    UnsupportedDbWebUiEngine {
        /// Web UI display name (e.g. `"phpMyAdmin"`).
        tool: String,
        /// Database engine display name (e.g. `"PostgreSQL"`).
        engine: String,
    },
}

/// Active built-in database web UI (`pma.test` or `adminer.test`) mounted in `httpd` and Caddy.
#[derive(Debug, Clone)]
struct ActiveDbWebUi {
    tool: DbWebUiTool,
    php_version: String,
    document_root: PathBuf,
    adminer_script: Option<String>,
}

/// Supervises shared `php-fpm` pools, shared MySQL/MariaDB/PostgreSQL servers, Apache `httpd`, and Caddy.
///
/// Starts with zero running projects and zero spawned child processes (projects never auto-start).
/// Dropping [`ProcessSupervisor`] cleanly stops all child processes and cleans up sockets/PIDs.
pub struct ProcessSupervisor {
    config: DaemonConfig,
    caddy_client: CaddyAdminClient,
    active_projects: BTreeMap<i64, Project>,
    active_db_web_uis: BTreeMap<DbWebUiTool, ActiveDbWebUi>,
    php_fpm_masters: BTreeMap<String, ManagedProcess>,
    mysql: MysqlSupervisor,
    postgres: PostgresSupervisor,
    mailpit: MailpitSupervisor,
    mailpit_https_synced: bool,
    mailpit_caddy_error: Option<String>,
    valkey: ValkeySupervisor,
    memcached: MemcachedSupervisor,
    httpd: Option<ManagedProcess>,
    nginx: Option<ManagedProcess>,
    caddy: Option<ManagedProcess>,
    caddy_listening_http: bool,
    caddy_listening_https: bool,
}

impl ProcessSupervisor {
    /// Creates an idle [`ProcessSupervisor`] bound to `config` with no running child processes.
    pub fn new(config: DaemonConfig) -> Self {
        let caddy_client = CaddyAdminClient::new(&config.caddy_admin_addr);

        Self {
            config,
            caddy_client,
            active_projects: BTreeMap::new(),
            active_db_web_uis: BTreeMap::new(),
            php_fpm_masters: BTreeMap::new(),
            mysql: MysqlSupervisor::new(),
            postgres: PostgresSupervisor::new(),
            mailpit: MailpitSupervisor::new(),
            mailpit_https_synced: false,
            mailpit_caddy_error: None,
            valkey: ValkeySupervisor::new(),
            memcached: MemcachedSupervisor::new(),
            httpd: None,
            nginx: None,
            caddy: None,
            caddy_listening_http: false,
            caddy_listening_https: false,
        }
    }

    /// Probes Caddy's configured HTTP, HTTPS, and Admin API ports for conflicts with external
    /// processes, skipping any port currently bound by this supervisor's own running Caddy.
    pub fn detect_port_conflicts(&mut self) -> Vec<PortConflict> {
        self.reap_exited_children();

        let caddy_alive = self.caddy.is_some();
        let options = PortCheckOptions {
            check_http: !(caddy_alive && self.caddy_listening_http),
            check_https: !(caddy_alive && self.caddy_listening_https),
            check_admin: !caddy_alive,
        };

        check_caddy_ports(
            self.config.http_port,
            self.config.https_port,
            &self.config.caddy_admin_addr,
            options,
        )
    }

    /// Returns the number of currently active (running) projects.
    pub fn active_project_count(&self) -> usize {
        self.active_projects.len()
    }

    /// Returns `true` if the given built-in database web UI (`pma.test` or `adminer.test`) is mounted.
    pub fn is_db_web_ui_active(&self, tool: DbWebUiTool) -> bool {
        self.active_db_web_uis.contains_key(&tool)
    }

    /// Returns snapshots of all currently running managed database instances (MySQL, MariaDB, PostgreSQL).
    pub fn running_db_instances(&self) -> Vec<RunningDbInstance> {
        let mut instances = self.mysql.running_instances();
        instances.extend(self.postgres.running_instances());
        instances
    }

    /// Returns the PID of the running `php-fpm` master for `php_version`, if active.
    pub fn php_fpm_pid(&self, php_version: &str) -> Option<u32> {
        self.php_fpm_masters
            .get(php_version)
            .map(ManagedProcess::id)
    }

    /// Returns the PID of the managed Apache `httpd` process, if active.
    pub fn httpd_pid(&self) -> Option<u32> {
        self.httpd.as_ref().map(ManagedProcess::id)
    }

    /// Returns the PID of the managed Nginx process, if active.
    pub fn nginx_pid(&self) -> Option<u32> {
        self.nginx.as_ref().map(ManagedProcess::id)
    }

    /// Returns the PID of the managed Caddy process, if active.
    pub fn caddy_pid(&self) -> Option<u32> {
        self.caddy.as_ref().map(ManagedProcess::id)
    }

    /// Returns the PID of the running shared database server for `(engine, version)`, if active.
    pub fn db_pid(&self, engine: DbEngine, version: &str) -> Option<u32> {
        match engine {
            DbEngine::Mysql | DbEngine::Mariadb => self.mysql.pid(engine, version),
            DbEngine::Postgresql => self.postgres.pid(version),
        }
    }

    /// Returns the bound loopback TCP port of the running shared database server, if active.
    pub fn db_port(&self, engine: DbEngine, version: &str) -> Option<u16> {
        match engine {
            DbEngine::Mysql | DbEngine::Mariadb => self.mysql.port(engine, version),
            DbEngine::Postgresql => self.postgres.port(version),
        }
    }

    /// Returns the Unix socket directory of the running PostgreSQL `version` server, if active.
    pub fn postgres_socket_dir(&self, version: &str) -> Option<&Path> {
        self.postgres.socket_dir(version)
    }

    /// Returns the deduplicated resident memory (RSS) in bytes of `phloxd` and all supervised
    /// child service trees (Caddy, Apache, PHP-FPM pools, and managed databases).
    pub fn total_stack_memory_bytes(&self, daemon_pid: u32) -> Option<u64> {
        let snapshot = ProcessMemorySnapshot::capture()?;
        let mut root_pids = vec![daemon_pid];

        if let Some(pid) = self.caddy_pid() {
            root_pids.push(pid);
        }
        if let Some(pid) = self.httpd_pid() {
            root_pids.push(pid);
        }
        if let Some(pid) = self.nginx_pid() {
            root_pids.push(pid);
        }
        for process in self.php_fpm_masters.values() {
            root_pids.push(process.id());
        }
        for instance in self.running_db_instances() {
            if let Some(pid) = self.db_pid(instance.engine, &instance.version) {
                root_pids.push(pid);
            }
        }
        if let Some(pid) = self.mailpit.pid() {
            root_pids.push(pid);
        }
        if let Some(pid) = self.valkey.pid() {
            root_pids.push(pid);
        }
        if let Some(pid) = self.memcached.pid() {
            root_pids.push(pid);
        }

        snapshot.combined_tree_rss_bytes(&root_pids)
    }

    /// Lists live runtime states for all currently active projects, including backing RSS memory.
    pub fn list_project_states(&mut self) -> Vec<ProjectRuntimeState> {
        self.reap_exited_children();

        if self.active_projects.is_empty() {
            return Vec::new();
        }

        let snapshot = ProcessMemorySnapshot::capture();
        let mut php_counts: HashMap<&str, usize> = HashMap::new();
        let mut db_counts: HashMap<(DbEngine, &str), usize> = HashMap::new();

        for project in self.active_projects.values() {
            *php_counts.entry(project.php_version.as_str()).or_insert(0) += 1;
            if let (Some(engine), Some(version)) =
                (project.parsed_db_engine(), project.db_version.as_deref())
            {
                *db_counts.entry((engine, version)).or_insert(0) += 1;
            }
        }

        self.active_projects
            .values()
            .map(|project| {
                let mut state = self.project_state(project, ProjectRunState::Running);
                let mut root_pids = Vec::with_capacity(2);
                let mut shared = php_counts
                    .get(project.php_version.as_str())
                    .copied()
                    .unwrap_or(0)
                    > 1;

                if let Some(pid) = self.php_fpm_pid(&project.php_version) {
                    root_pids.push(pid);
                }

                if let (Some(engine), Some(version)) =
                    (project.parsed_db_engine(), project.db_version.as_deref())
                {
                    if db_counts.get(&(engine, version)).copied().unwrap_or(0) > 1 {
                        shared = true;
                    }
                    if let Some(pid) = self.db_pid(engine, version) {
                        root_pids.push(pid);
                    }
                }

                state.memory_bytes = snapshot
                    .as_ref()
                    .and_then(|snap| snap.combined_tree_rss_bytes(&root_pids));
                state.memory_shared = shared;
                state
            })
            .collect()
    }

    /// Starts serving `project_id` through `php-fpm`, Apache `httpd`, and Caddy.
    ///
    /// Starting an already-running project is idempotent and ensures its backing services are live.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if the project does not exist, its directory is missing,
    /// required runtimes are not installed, or any service fails to start.
    pub fn start_project(
        &mut self,
        project_id: i64,
    ) -> Result<ProjectRuntimeState, SupervisorError> {
        let project = self.load_project(project_id)?;

        self.validate_project_dirs(&project)?;
        self.ensure_state_dirs()?;
        let _ = rotate_all_logs(&self.config.phlox_dir, LogRotationPolicy::default());

        let was_active = self.active_projects.contains_key(&project_id);
        let previous = self.active_projects.insert(project_id, project.clone());

        if let Err(err) = self.reconcile_for_start(&project) {
            append_daemon_log(
                &self.config.phlox_dir,
                &format!(
                    "failed to start project {} ({}): {err}",
                    project.slug, project.domain
                ),
            );
            match previous {
                Some(prev) => {
                    self.active_projects.insert(project_id, prev);
                }
                None if !was_active => {
                    self.active_projects.remove(&project_id);
                }
                None => {}
            }

            self.prune_unused_services();
            return Err(err);
        }

        self.touch_project_last_started_best_effort(project_id);
        self.refresh_active_db_web_ui_configs();
        append_daemon_log(
            &self.config.phlox_dir,
            &format!(
                "started project {} ({}) on PHP {}",
                project.slug, project.domain, project.php_version
            ),
        );

        Ok(self.project_state(&project, ProjectRunState::Running))
    }

    /// Stops serving `project_id` and shuts down any backing services no longer needed.
    ///
    /// Stopping a project that is not currently running succeeds idempotently.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if the project does not exist in SQLite or active state,
    /// or if reloading remaining services fails.
    pub fn stop_project(
        &mut self,
        project_id: i64,
    ) -> Result<ProjectRuntimeState, SupervisorError> {
        let removed = self.active_projects.remove(&project_id);
        let project = match removed {
            Some(active) => active,
            None => self.load_project(project_id)?,
        };

        if !self.has_active_sites() {
            self.prune_unused_services();
        } else {
            self.sync_caddy()?;
            self.sync_httpd(true)?;
            self.sync_nginx(true)?;
            self.prune_unused_php_fpm();
            self.mysql.prune_unused(&self.active_projects);
            self.postgres.prune_unused(&self.active_projects);
            self.refresh_active_db_web_ui_configs();
        }

        append_daemon_log(
            &self.config.phlox_dir,
            &format!("stopped project {} ({})", project.slug, project.domain),
        );

        Ok(self.project_state(&project, ProjectRunState::Stopped))
    }

    /// Reloads `project_id` from SQLite and updates its serving configuration cleanly.
    ///
    /// When Caddy is already running, route changes (including edited project domains) are pushed
    /// through Caddy's Admin API `/load` with zero downtime.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if reloading or starting the project fails.
    pub fn restart_project(
        &mut self,
        project_id: i64,
    ) -> Result<ProjectRuntimeState, SupervisorError> {
        let project = self.load_project(project_id)?;

        self.validate_project_dirs(&project)?;
        self.ensure_state_dirs()?;

        let previous = self.active_projects.insert(project_id, project.clone());

        if let Err(err) = self.reconcile_for_start(&project) {
            match previous {
                Some(prev) => {
                    self.active_projects.insert(project_id, prev);
                }
                None => {
                    self.active_projects.remove(&project_id);
                }
            }

            self.prune_unused_services();
            return Err(err);
        }

        self.touch_project_last_started_best_effort(project_id);
        self.prune_unused_php_fpm();
        self.mysql.prune_unused(&self.active_projects);
        self.postgres.prune_unused(&self.active_projects);
        self.refresh_active_db_web_ui_configs();

        Ok(self.project_state(&project, ProjectRunState::Running))
    }

    /// Starts or refreshes a built-in database web UI (`pma.test` or `adminer.test`), regenerates
    /// its configuration with currently running DB instances, mounts it through Caddy -> Apache
    /// `httpd` -> compatible `php-fpm` (7.4-8.4), and returns the exact URL to open.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if the tool runtime or a compatible PHP runtime is not
    /// installed, the target project uses an unsupported database engine, or starting backing
    /// services fails.
    pub fn start_db_web_ui(
        &mut self,
        tool: DbWebUiTool,
        project_id: Option<i64>,
    ) -> Result<DbWebUiStatus, SupervisorError> {
        self.ensure_state_dirs()?;
        self.reap_exited_children();

        let (tool_version, install_dir, adminer_script) = self.resolve_db_web_ui_runtime(tool)?;
        let php_version = self.resolve_compatible_php_version()?;
        let target = match project_id {
            Some(pid) => self.resolve_db_web_ui_target(tool, pid)?,
            None => None,
        };

        let instances = self.running_db_instances();

        match tool {
            DbWebUiTool::PhpMyAdmin => {
                write_phpmyadmin_config(
                    &install_dir,
                    &phpmyadmin_temp_dir(&self.config.phlox_dir),
                    &instances,
                )?;
            }
            DbWebUiTool::Adminer => {
                let script_name = adminer_script.as_deref().unwrap_or("adminer.php");
                write_adminer_wrapper(&install_dir, script_name, &instances)?;
            }
        }

        let entry = ActiveDbWebUi {
            tool,
            php_version: php_version.clone(),
            document_root: install_dir,
            adminer_script,
        };

        let previous = self.active_db_web_uis.insert(tool, entry);

        if let Err(err) = self.reconcile_for_db_web_ui(&php_version) {
            match previous {
                Some(prev) => {
                    self.active_db_web_uis.insert(tool, prev);
                }
                None => {
                    self.active_db_web_uis.remove(&tool);
                }
            }

            self.prune_unused_services();
            return Err(err);
        }

        let url = match tool {
            DbWebUiTool::PhpMyAdmin => {
                build_phpmyadmin_url(self.config.http_port, target.as_ref(), &instances)
            }
            DbWebUiTool::Adminer => build_adminer_url(self.config.http_port, target.as_ref()),
        };

        Ok(DbWebUiStatus {
            tool,
            domain: tool.domain().to_string(),
            php_version,
            tool_version,
            url,
        })
    }

    /// Reloads the running `php-fpm` master for `php_version` so edits to its shared `php.ini`
    /// take effect immediately.
    ///
    /// Ensures the shared `php.ini` file exists on disk. If `php-fpm` for `php_version` is not
    /// currently running, returns a non-error [`PhpReloadStatus`] with `reloaded: false`.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if `php_version` is empty, provisioning `php.ini` fails,
    /// delivering `SIGUSR2` fails, or a fallback restart fails.
    pub fn reload_php(&mut self, php_version: &str) -> Result<PhpReloadStatus, SupervisorError> {
        let version = php_version.trim();

        if version.is_empty() {
            return Err(SupervisorError::InvalidPhpVersion(php_version.to_string()));
        }

        ensure_php_ini(&self.config.phlox_dir, version)?;
        self.reap_exited_children();

        let service_label = format!("php-fpm {version}");
        let is_running = self.php_fpm_masters.contains_key(version);

        if !is_running {
            return Ok(PhpReloadStatus {
                php_version: version.to_string(),
                reloaded: false,
                message: format!(
                    "PHP {version} is not currently running; php.ini changes will take effect on next start."
                ),
            });
        }

        if let Some(process) = self.php_fpm_masters.get_mut(version) {
            process
                .send_sigusr2()
                .map_err(|source| SupervisorError::Signal {
                    service: service_label,
                    source,
                })?;

            thread::sleep(RELOAD_SETTLE_DELAY);

            if process.is_alive() {
                return Ok(PhpReloadStatus {
                    php_version: version.to_string(),
                    reloaded: true,
                    message: format!("Reloaded PHP {version} (php-fpm)."),
                });
            }
        }

        // Fallback: if php-fpm exited on SIGUSR2, restart it cleanly so active sites recover.
        if let Some(stale) = self.php_fpm_masters.remove(version) {
            stale.stop(DEFAULT_STOP_GRACE_PERIOD);
        }

        self.ensure_php_fpm(version)?;

        Ok(PhpReloadStatus {
            php_version: version.to_string(),
            reloaded: true,
            message: format!("Restarted PHP {version} (php-fpm) to apply php.ini changes."),
        })
    }

    /// Explicitly drops the managed database belonging to `project_id` (`DROP DATABASE IF EXISTS`).
    ///
    /// Never deletes project files on disk. If the project uses `None / SQLite`, returns
    /// `dropped: false` without starting any database daemon. If the managed database instance is
    /// stopped but initialized on disk, starts it temporarily to execute `DROP DATABASE IF EXISTS`
    /// and immediately prunes it afterward if no active project needs it.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if the project does not exist, port allocation fails, the
    /// database runtime is missing, or executing `DROP DATABASE IF EXISTS` fails.
    pub fn drop_project_database(
        &mut self,
        project_id: i64,
    ) -> Result<DropDatabaseStatus, SupervisorError> {
        let project = self.load_project(project_id)?;

        let Some(engine) = project.parsed_db_engine() else {
            return Ok(DropDatabaseStatus {
                project_id,
                engine: None,
                version: None,
                db_name: None,
                dropped: false,
                message: format!(
                    "Project \"{}\" does not use a managed database.",
                    project.name
                ),
            });
        };

        let Some(version) = project
            .db_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
        else {
            return Err(SupervisorError::Registry(RegistryError::MissingDbVersion(
                engine.as_str().to_string(),
            )));
        };

        let Some(db_name) = project.effective_db_name() else {
            return Ok(DropDatabaseStatus {
                project_id,
                engine: Some(engine.as_str().to_string()),
                version: Some(version),
                db_name: None,
                dropped: false,
                message: format!(
                    "Project \"{}\" has no managed database name to drop.",
                    project.name
                ),
            });
        };

        self.ensure_state_dirs()?;

        let registry = ProjectRegistry::open(&self.config.db_path)?;
        let port = registry.get_or_allocate_db_port(engine.as_str(), &version)?;

        let drop_result = match engine {
            DbEngine::Mysql | DbEngine::Mariadb => {
                let result =
                    self.mysql
                        .drop_database(&self.config, engine, &version, port, &db_name);
                self.mysql.prune_unused(&self.active_projects);
                result
            }
            DbEngine::Postgresql => {
                let result = self
                    .postgres
                    .drop_database(&self.config, &version, port, &db_name);
                self.postgres.prune_unused(&self.active_projects);
                result
            }
        };

        let dropped = drop_result?;
        let message = if dropped {
            format!(
                "Dropped {} {version} database `{db_name}`.",
                engine.display_name()
            )
        } else {
            format!(
                "{} {version} data directory was not initialized; no database `{db_name}` to drop.",
                engine.display_name()
            )
        };

        Ok(DropDatabaseStatus {
            project_id,
            engine: Some(engine.as_str().to_string()),
            version: Some(version),
            db_name: Some(db_name),
            dropped,
            message,
        })
    }

    /// Restarts a currently running `(engine, version)` database instance on its persisted SQLite
    /// port, or returns `restarted = false` when the instance is not currently active.
    pub fn restart_db_instance(
        &mut self,
        engine: &str,
        version: &str,
    ) -> Result<DbInstanceRestartStatus, SupervisorError> {
        let parsed_engine = phlox_core::normalize_db_engine(Some(engine))?.ok_or_else(|| {
            SupervisorError::Registry(phlox_core::RegistryError::InvalidDbEngine(
                engine.to_string(),
            ))
        })?;
        let trimmed_version = version.trim();
        let registry = ProjectRegistry::open(&self.config.db_path)?;
        let port = registry.get_or_allocate_db_port(parsed_engine.as_str(), trimmed_version)?;

        let restarted = match parsed_engine {
            DbEngine::Mysql | DbEngine::Mariadb => self.mysql.restart_if_running(
                &self.config,
                parsed_engine,
                trimmed_version,
                port,
            )?,
            DbEngine::Postgresql => {
                self.postgres
                    .restart_if_running(&self.config, trimmed_version, port)?
            }
        };

        if restarted {
            self.refresh_active_db_web_ui_configs();
        }

        let message = if restarted {
            format!(
                "Restarted {} {} on port {}.",
                parsed_engine.display_name(),
                trimmed_version,
                port
            )
        } else {
            format!(
                "{} {} is stopped; port {} will be used on next start.",
                parsed_engine.display_name(),
                trimmed_version,
                port
            )
        };

        Ok(DbInstanceRestartStatus {
            engine: parsed_engine.as_str().to_string(),
            version: trimmed_version.to_string(),
            port,
            restarted,
            message,
        })
    }

    /// Starts any global auxiliary services configured for `autostart` in SQLite.
    pub fn autostart_auxiliary_services(&mut self) {
        let Ok(registry) = ProjectRegistry::open(&self.config.db_path) else {
            return;
        };

        for service_id in AuxiliaryServiceId::ALL {
            let Ok(cfg) = registry.get_auxiliary_service_config(service_id) else {
                continue;
            };

            if cfg.autostart {
                if let Err(err) = self.start_auxiliary_service(service_id) {
                    append_daemon_log(
                        &self.config.phlox_dir,
                        &format!("autostart failed for {}: {err}", service_id.display_name()),
                    );
                }
            }
        }
    }

    /// Starts a global auxiliary service (independently of active projects) using persisted config.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if reading config, checking ports, or spawning the service fails.
    pub fn start_auxiliary_service(
        &mut self,
        service: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceStatus, SupervisorError> {
        let registry = ProjectRegistry::open(&self.config.db_path)?;
        let mut cfg = registry.get_auxiliary_service_config(service)?;

        match service {
            AuxiliaryServiceId::Mailpit => {
                self.mailpit.start(&self.config, &cfg)?;
                cfg.enabled = true;
                let _ = registry.upsert_auxiliary_service_config(&cfg);
                self.sync_mailpit_php_ini();
                if let Err(err) = self.sync_caddy() {
                    let msg = format!("Mailpit started, but Caddy HTTPS sync failed: {err}");
                    self.mailpit_https_synced = false;
                    self.mailpit_caddy_error = Some(msg.clone());
                    append_daemon_log(&self.config.phlox_dir, &msg);
                } else {
                    self.mailpit_https_synced = self.mailpit.is_https_exposed();
                    self.mailpit_caddy_error = None;
                }
            }
            AuxiliaryServiceId::Valkey => {
                self.valkey.start(&self.config, &cfg)?;
                cfg.enabled = true;
                let _ = registry.upsert_auxiliary_service_config(&cfg);
            }
            AuxiliaryServiceId::Memcached => {
                self.memcached.start(&self.config, &cfg)?;
                cfg.enabled = true;
                let _ = registry.upsert_auxiliary_service_config(&cfg);
            }
        }

        Ok(self.build_auxiliary_service_status(service))
    }

    /// Stops a running global auxiliary service and clears its managed PHP `sendmail_path` wiring.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if updating persisted config or Caddy routes fails.
    pub fn stop_auxiliary_service(
        &mut self,
        service: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceStatus, SupervisorError> {
        let registry = ProjectRegistry::open(&self.config.db_path)?;
        let mut cfg = registry.get_auxiliary_service_config(service)?;

        match service {
            AuxiliaryServiceId::Mailpit => {
                self.mailpit.stop();
                self.mailpit_https_synced = false;
                self.mailpit_caddy_error = None;
                cfg.enabled = false;
                let _ = registry.upsert_auxiliary_service_config(&cfg);
                self.sync_mailpit_php_ini();
                let _ = self.sync_caddy();
            }
            AuxiliaryServiceId::Valkey => {
                self.valkey.stop();
                cfg.enabled = false;
                let _ = registry.upsert_auxiliary_service_config(&cfg);
            }
            AuxiliaryServiceId::Memcached => {
                self.memcached.stop();
                cfg.enabled = false;
                let _ = registry.upsert_auxiliary_service_config(&cfg);
            }
        }

        Ok(self.build_auxiliary_service_status(service))
    }

    /// Restarts a global auxiliary service using its latest persisted SQLite configuration.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if reading config, checking ports, or spawning the service fails.
    pub fn restart_auxiliary_service(
        &mut self,
        service: AuxiliaryServiceId,
    ) -> Result<AuxiliaryServiceStatus, SupervisorError> {
        match service {
            AuxiliaryServiceId::Mailpit => {
                self.mailpit.stop();
                self.mailpit_https_synced = false;
                self.mailpit_caddy_error = None;
            }
            AuxiliaryServiceId::Valkey => {
                self.valkey.stop();
            }
            AuxiliaryServiceId::Memcached => {
                self.memcached.stop();
            }
        }

        if let Err(err) = self.start_auxiliary_service(service) {
            if let Ok(registry) = ProjectRegistry::open(&self.config.db_path) {
                if let Ok(mut cfg) = registry.get_auxiliary_service_config(service) {
                    cfg.enabled = false;
                    let _ = registry.upsert_auxiliary_service_config(&cfg);
                }
            }
            if service == AuxiliaryServiceId::Mailpit {
                self.sync_mailpit_php_ini();
                let _ = self.sync_caddy();
            }
            return Err(err);
        }

        Ok(self.build_auxiliary_service_status(service))
    }

    /// Lists live runtime status snapshots for all global auxiliary services.
    pub fn list_auxiliary_service_states(&mut self) -> Vec<AuxiliaryServiceStatus> {
        self.reap_exited_children();

        AuxiliaryServiceId::ALL
            .iter()
            .copied()
            .map(|service_id| self.build_auxiliary_service_status(service_id))
            .collect()
    }

    /// Builds a single [`AuxiliaryServiceStatus`] snapshot from persisted config and live state.
    fn build_auxiliary_service_status(
        &mut self,
        service_id: AuxiliaryServiceId,
    ) -> AuxiliaryServiceStatus {
        let cfg = ProjectRegistry::open(&self.config.db_path)
            .ok()
            .and_then(|reg| reg.get_auxiliary_service_config(service_id).ok())
            .unwrap_or_else(|| service_id.default_config());

        match service_id {
            AuxiliaryServiceId::Mailpit => {
                let running = self.mailpit.is_running();
                let installed_version = discover_installed_mailpit(&self.config.runtimes_dir)
                    .map(|(version, _bin)| version);
                let version = self
                    .mailpit
                    .version()
                    .map(str::to_string)
                    .or(installed_version);
                let pid = if running { self.mailpit.pid() } else { None };
                let smtp_port = if running {
                    self.mailpit.smtp_port()
                } else {
                    cfg.smtp_port()
                };
                let http_port = if running {
                    self.mailpit.http_port()
                } else {
                    cfg.http_port()
                };
                let web_ui_url = Some(format!("http://127.0.0.1:{http_port}"));
                let https_url = (running && cfg.expose_https && self.mailpit_https_synced).then(|| {
                    project_url(
                        PROTOCOL_HTTPS,
                        MAILPIT_DOMAIN,
                        self.config.http_port,
                        self.config.https_port,
                    )
                });
                let memory_bytes = pid.and_then(|p| {
                    ProcessMemorySnapshot::capture()
                        .and_then(|snapshot| snapshot.combined_tree_rss_bytes(&[p]))
                });
                let last_error = self
                    .mailpit
                    .last_error()
                    .map(str::to_string)
                    .or_else(|| self.mailpit_caddy_error.clone());

                AuxiliaryServiceStatus {
                    service_id,
                    state: if running {
                        AuxiliaryServiceState::Running
                    } else {
                        AuxiliaryServiceState::Stopped
                    },
                    version,
                    pid,
                    primary_port: smtp_port,
                    secondary_port: Some(http_port),
                    web_ui_url,
                    https_url,
                    expose_https: cfg.expose_https,
                    enabled: cfg.enabled,
                    autostart: cfg.autostart,
                    memory_mb: None,
                    memory_bytes,
                    last_error,
                }
            }
            AuxiliaryServiceId::Valkey => {
                let running = self.valkey.is_running();
                let installed_version = discover_installed_valkey(&self.config.runtimes_dir)
                    .map(|(version, _bin)| version);
                let version = self
                    .valkey
                    .version()
                    .map(str::to_string)
                    .or(installed_version);
                let pid = if running { self.valkey.pid() } else { None };
                let port = if running {
                    self.valkey.port()
                } else {
                    cfg.valkey_port()
                };
                let memory_bytes = pid.and_then(|p| {
                    ProcessMemorySnapshot::capture()
                        .and_then(|snapshot| snapshot.combined_tree_rss_bytes(&[p]))
                });
                let last_error = self.valkey.last_error().map(str::to_string);

                AuxiliaryServiceStatus {
                    service_id,
                    state: if running {
                        AuxiliaryServiceState::Running
                    } else {
                        AuxiliaryServiceState::Stopped
                    },
                    version,
                    pid,
                    primary_port: port,
                    secondary_port: None,
                    web_ui_url: None,
                    https_url: None,
                    expose_https: false,
                    enabled: cfg.enabled,
                    autostart: cfg.autostart,
                    memory_mb: None,
                    memory_bytes,
                    last_error,
                }
            }
            AuxiliaryServiceId::Memcached => {
                let running = self.memcached.is_running();
                let installed_version = discover_installed_memcached(&self.config.runtimes_dir)
                    .map(|(version, _bin)| version);
                let version = self
                    .memcached
                    .version()
                    .map(str::to_string)
                    .or(installed_version);
                let pid = if running { self.memcached.pid() } else { None };
                let port = if running {
                    self.memcached.port()
                } else {
                    cfg.memcached_port()
                };
                let memory_mb = if running {
                    self.memcached.memory_mb()
                } else {
                    cfg.memcached_memory_mb()
                };
                let memory_bytes = pid.and_then(|p| {
                    ProcessMemorySnapshot::capture()
                        .and_then(|snapshot| snapshot.combined_tree_rss_bytes(&[p]))
                });
                let last_error = self.memcached.last_error().map(str::to_string);

                AuxiliaryServiceStatus {
                    service_id,
                    state: if running {
                        AuxiliaryServiceState::Running
                    } else {
                        AuxiliaryServiceState::Stopped
                    },
                    version,
                    pid,
                    primary_port: port,
                    secondary_port: None,
                    web_ui_url: None,
                    https_url: None,
                    expose_https: false,
                    enabled: cfg.enabled,
                    autostart: cfg.autostart,
                    memory_mb: Some(memory_mb),
                    memory_bytes,
                    last_error,
                }
            }
        }
    }

    /// Updates or clears the managed `sendmail_path` directive in every installed PHP version's
    /// `php.ini`, and gracefully reloads any active `php-fpm` masters using those versions.
    fn sync_mailpit_php_ini(&mut self) {
        let sendmail_cmd = self.mailpit.sendmail_command();
        let php_versions = discover_installed_php_fpm_versions(&self.config.runtimes_dir);

        for php_version in php_versions {
            let _ = sync_php_ini_sendmail(
                &self.config.phlox_dir,
                &php_version,
                sendmail_cmd.as_deref(),
            );

            if self.php_fpm_masters.contains_key(&php_version) {
                if let Err(err) = self.reload_php(&php_version) {
                    append_daemon_log(
                        &self.config.phlox_dir,
                        &format!("failed to reload php-fpm {php_version} after Mailpit update: {err}"),
                    );
                }
            }
        }
    }

    /// Cleanly terminates all supervised child processes and removes their sockets and PID files.
    pub fn shutdown_all(&mut self) {
        self.active_projects.clear();
        self.active_db_web_uis.clear();
        self.caddy_listening_http = false;
        self.caddy_listening_https = false;

        let mut processes = Vec::new();

        if let Some(caddy) = self.caddy.take() {
            processes.push(caddy);
        }

        if let Some(httpd) = self.httpd.take() {
            processes.push(httpd);
        }

        if let Some(nginx) = self.nginx.take() {
            processes.push(nginx);
        }

        let masters = std::mem::take(&mut self.php_fpm_masters);
        for (_version, process) in masters {
            processes.push(process);
        }

        processes.extend(self.mysql.take_all_processes());
        processes.extend(self.postgres.take_all_processes());
        if let Some(mailpit) = self.mailpit.take_process() {
            processes.push(mailpit);
        }
        if let Some(valkey) = self.valkey.take_process() {
            processes.push(valkey);
        }
        if let Some(memcached) = self.memcached.take_process() {
            processes.push(memcached);
        }
        self.mailpit_https_synced = false;
        self.mailpit_caddy_error = None;

        stop_all_processes(processes, DEFAULT_STOP_GRACE_PERIOD);
        let _ = fs::remove_dir_all(nginx_run_dir(&self.config.run_dir()));
    }

    /// Reconciles database servers, `php-fpm`, `httpd`, `nginx`, and `caddy` so `project` is actively served.
    ///
    /// Starts or reloads only required backends before updating Caddy routes, then prunes any
    /// unneeded backend afterward so switching between Apache and Nginx stays zero-downtime.
    fn reconcile_for_start(&mut self, project: &Project) -> Result<(), SupervisorError> {
        self.ensure_project_database(project)?;
        self.ensure_php_fpm(&project.php_version)?;
        if self.needs_httpd() {
            self.sync_httpd(false)?;
        }
        if self.needs_nginx() {
            self.sync_nginx(false)?;
        }
        self.sync_caddy()?;
        self.prune_unused_services();

        Ok(())
    }

    /// Ensures any configured MySQL, MariaDB, or PostgreSQL server for `project` is running on its persisted port.
    fn ensure_project_database(&mut self, project: &Project) -> Result<(), SupervisorError> {
        let Some(engine) = project.parsed_db_engine() else {
            return Ok(());
        };

        let Some(version) = project
            .db_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            return Ok(());
        };

        let registry = ProjectRegistry::open(&self.config.db_path)?;
        let port = registry.get_or_allocate_db_port(engine.as_str(), version)?;

        match engine {
            DbEngine::Mysql | DbEngine::Mariadb => {
                self.mysql
                    .ensure_project_database(&self.config, project, engine, version, port)?;
            }
            DbEngine::Postgresql => {
                self.postgres
                    .ensure_project_database(&self.config, project, version, port)?;
            }
        }

        Ok(())
    }

    /// Returns `true` if at least one project or built-in DB web UI is currently active.
    fn has_active_sites(&self) -> bool {
        !self.active_projects.is_empty() || !self.active_db_web_uis.is_empty()
    }

    /// Returns `true` if at least one active project uses Apache `httpd` or a DB web UI is mounted.
    fn needs_httpd(&self) -> bool {
        !self.active_db_web_uis.is_empty()
            || self
                .active_projects
                .values()
                .any(|project| project.web_server == WebServer::Apache)
    }

    /// Returns `true` if at least one active project uses Nginx.
    fn needs_nginx(&self) -> bool {
        self.active_projects
            .values()
            .any(|project| project.web_server == WebServer::Nginx)
    }

    /// Returns `true` if Caddy should remain running for active sites or HTTPS auxiliary services.
    fn needs_caddy(&self) -> bool {
        self.has_active_sites() || self.mailpit.is_https_exposed()
    }

    /// Reconciles `php-fpm`, `httpd`, and `caddy` so an active DB web UI is served.
    fn reconcile_for_db_web_ui(&mut self, php_version: &str) -> Result<(), SupervisorError> {
        self.ensure_php_fpm(php_version)?;
        self.sync_httpd(false)?;
        self.sync_caddy()?;

        Ok(())
    }

    /// Regenerates `config.inc.php` and Adminer `index.php` for any mounted DB web UIs whenever
    /// the set of running Phlox database instances changes.
    fn refresh_active_db_web_ui_configs(&self) {
        if self.active_db_web_uis.is_empty() {
            return;
        }

        let instances = self.running_db_instances();

        for active in self.active_db_web_uis.values() {
            match active.tool {
                DbWebUiTool::PhpMyAdmin => {
                    let _ = write_phpmyadmin_config(
                        &active.document_root,
                        &phpmyadmin_temp_dir(&self.config.phlox_dir),
                        &instances,
                    );
                }
                DbWebUiTool::Adminer => {
                    if let Some(script_name) = &active.adminer_script {
                        let _ =
                            write_adminer_wrapper(&active.document_root, script_name, &instances);
                    }
                }
            }
        }
    }

    /// Stops project-scoped services that are no longer needed without stopping global auxiliary services.
    fn prune_unused_services(&mut self) {
        if !self.needs_httpd() {
            if let Some(httpd) = self.httpd.take() {
                httpd.stop(DEFAULT_STOP_GRACE_PERIOD);
            }
        }

        if !self.needs_nginx() {
            self.stop_nginx();
        }

        self.prune_unused_php_fpm();
        self.mysql.prune_unused(&self.active_projects);
        self.postgres.prune_unused(&self.active_projects);
        let _ = self.sync_caddy();
    }

    /// Ensures one shared `php-fpm` master is running for `php_version`.
    fn ensure_php_fpm(&mut self, php_version: &str) -> Result<(), SupervisorError> {
        let run_dir = self.config.run_dir();
        let socket_path = php_fpm_socket_path(&run_dir, php_version);

        if let Some(existing) = self.php_fpm_masters.get_mut(php_version) {
            if existing.is_alive() && socket_path.exists() {
                return Ok(());
            }

            if let Some(stale) = self.php_fpm_masters.remove(php_version) {
                stale.stop(DEFAULT_STOP_GRACE_PERIOD);
            }
        }

        let binary = self.resolve_php_fpm_binary(php_version)?;
        let ini_path = sync_php_ini_sendmail(
            &self.config.phlox_dir,
            php_version,
            self.mailpit.sendmail_command().as_deref(),
        )?;
        let pid_path = php_fpm_pid_path(&run_dir, php_version);
        let log_path = php_fpm_log_path(&self.config.phlox_dir, php_version);
        let (stdout_stdio, stderr_stdio) = open_log_stdio(&log_path, LogRotationPolicy::default())
            .map_err(|source| SupervisorError::Io {
                path: log_path.clone(),
                source,
            })?;
        let conf_path = self
            .config
            .config_dir()
            .join(format!("php-fpm-{php_version}.conf"));

        remove_file_if_exists(&socket_path);
        remove_file_if_exists(&pid_path);

        let conf = render_php_fpm_conf(&PhpFpmConfig {
            php_version: php_version.to_string(),
            socket_path: socket_path.clone(),
            pid_path: pid_path.clone(),
            error_log_path: log_path,
        });

        write_text_file(&conf_path, &conf)?;

        let service_label = format!("php-fpm {php_version}");
        let tracked_pid = tracked_pid_path(&run_dir, &format!("php-fpm-{php_version}"));
        let child = Command::new(&binary)
            .arg("-F")
            .arg("-y")
            .arg(&conf_path)
            .arg("-c")
            .arg(&ini_path)
            .stdin(Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: service_label.clone(),
                binary: binary.clone(),
                source,
            })?;

        let record = TrackedProcessRecord::new(
            child.id(),
            format!("php-fpm-{php_version}"),
            binary,
            vec![
                conf_path.display().to_string(),
                ini_path.display().to_string(),
            ],
            libc::SIGTERM,
        );
        let _ = write_tracked_pid_file(&tracked_pid, &record);

        let mut process = ManagedProcess::new(
            service_label,
            child,
            vec![socket_path.clone(), pid_path, tracked_pid],
        );

        if let Err(err) = wait_for_unix_socket(&mut process, &socket_path) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            return Err(err);
        }

        self.php_fpm_masters
            .insert(php_version.to_string(), process);

        Ok(())
    }

    /// Stops any running `php-fpm` master whose PHP version has zero active projects or DB web UIs.
    fn prune_unused_php_fpm(&mut self) {
        let mut needed_versions: BTreeSet<String> = self
            .active_projects
            .values()
            .map(|project| project.php_version.clone())
            .collect();

        for web_ui in self.active_db_web_uis.values() {
            needed_versions.insert(web_ui.php_version.clone());
        }

        let unused: Vec<String> = self
            .php_fpm_masters
            .keys()
            .filter(|version| !needed_versions.contains(*version))
            .cloned()
            .collect();

        let mut to_stop = Vec::new();

        for version in unused {
            if let Some(process) = self.php_fpm_masters.remove(&version) {
                to_stop.push(process);
            }
        }

        stop_all_processes(to_stop, DEFAULT_STOP_GRACE_PERIOD);
    }

    /// Regenerates `httpd.conf` for all active Apache sites and starts or cleanly restarts Apache `httpd`.
    fn sync_httpd(&mut self, stop_if_unused: bool) -> Result<(), SupervisorError> {
        if !self.needs_httpd() {
            if stop_if_unused {
                if let Some(httpd) = self.httpd.take() {
                    httpd.stop(DEFAULT_STOP_GRACE_PERIOD);
                }
            }
            return Ok(());
        }

        let (server_root, binary) = self.resolve_httpd_binary()?;
        let run_dir = self.config.run_dir();
        let pid_path = httpd_pid_path(&run_dir);
        let conf_path = self.config.config_dir().join("httpd.conf");

        let mut vhosts: Vec<ApacheVhostConfig> = self
            .active_projects
            .values()
            .filter(|project| project.web_server == WebServer::Apache)
            .map(|project| ApacheVhostConfig {
                slug: project.slug.clone(),
                domain: project.domain.clone(),
                document_root: project.document_root(),
                php_fpm_socket: php_fpm_socket_path(&run_dir, &project.php_version),
                mysql_socket: project_mysql_socket_path(&run_dir, project),
                php_error_log: Some(project_error_log_path(
                    &self.config.phlox_dir,
                    &project.slug,
                )),
            })
            .collect();

        for web_ui in self.active_db_web_uis.values() {
            vhosts.push(ApacheVhostConfig {
                slug: web_ui.tool.slug().to_string(),
                domain: web_ui.tool.domain().to_string(),
                document_root: web_ui.document_root.clone(),
                php_fpm_socket: php_fpm_socket_path(&run_dir, &web_ui.php_version),
                mysql_socket: None,
                php_error_log: None,
            });
        }

        let conf = render_httpd_conf(&ApacheHttpdConfig {
            server_root,
            listen_port: self.config.apache_port,
            pid_path: pid_path.clone(),
            run_dir,
            logs_dir: self.config.service_logs_dir(),
            vhosts,
            modules: None,
        });

        write_text_file(&conf_path, &conf)?;

        if let Some(existing) = self.httpd.take() {
            existing.stop(DEFAULT_STOP_GRACE_PERIOD);
        }

        remove_file_if_exists(&pid_path);

        let log_path = httpd_log_path(&self.config.phlox_dir);
        let (stdout_stdio, stderr_stdio) = open_log_stdio(&log_path, LogRotationPolicy::default())
            .map_err(|source| SupervisorError::Io {
                path: log_path.clone(),
                source,
            })?;

        let tracked_pid = tracked_pid_path(&self.config.run_dir(), "httpd");
        let child = Command::new(&binary)
            .arg("-f")
            .arg(&conf_path)
            .arg("-DFOREGROUND")
            .stdin(Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: "httpd".to_string(),
                binary: binary.clone(),
                source,
            })?;

        let record = TrackedProcessRecord::new(
            child.id(),
            "httpd",
            binary,
            vec![conf_path.display().to_string()],
            libc::SIGTERM,
        );
        let _ = write_tracked_pid_file(&tracked_pid, &record);

        let mut process = ManagedProcess::new("httpd", child, vec![pid_path, tracked_pid]);
        let listen_addr: SocketAddr = ([127, 0, 0, 1], self.config.apache_port).into();

        if let Err(err) = wait_for_tcp_port(&mut process, listen_addr) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            return Err(err);
        }

        self.httpd = Some(process);

        Ok(())
    }

    /// Regenerates `nginx.conf` for active Nginx projects and lazily starts, reloads, or stops Nginx.
    fn sync_nginx(&mut self, stop_if_unused: bool) -> Result<(), SupervisorError> {
        if !self.needs_nginx() {
            if stop_if_unused {
                self.stop_nginx();
            }
            return Ok(());
        }

        let (_install_dir, binary) = self.resolve_nginx_binary()?;
        let run_dir = self.config.run_dir();
        let prefix_dir = nginx_run_dir(&run_dir);
        let pid_path = nginx_pid_path(&run_dir);
        let conf_path = nginx_conf_path(&self.config.phlox_dir);

        self.ensure_nginx_dirs(&prefix_dir)?;

        let servers: Vec<NginxServerConfig> = self
            .active_projects
            .values()
            .filter(|project| project.web_server == WebServer::Nginx)
            .map(|project| NginxServerConfig {
                domain: project.domain.clone(),
                document_root: project.document_root(),
                php_fpm_socket: php_fpm_socket_path(&run_dir, &project.php_version),
                mysql_socket: project_mysql_socket_path(&run_dir, project),
                php_error_log: Some(project_error_log_path(
                    &self.config.phlox_dir,
                    &project.slug,
                )),
            })
            .collect();

        let conf = render_nginx_conf(&NginxConfig {
            listen_port: self.config.nginx_port,
            pid_path: pid_path.clone(),
            run_dir: prefix_dir.clone(),
            logs_dir: self.config.service_logs_dir(),
            servers,
        });

        write_text_file(&conf_path, &conf)?;

        if let Some(existing) = self.nginx.as_mut() {
            if existing.is_alive() && send_sighup(existing.id(), "nginx").is_ok() {
                thread::sleep(RELOAD_SETTLE_DELAY);
                if existing.is_alive() {
                    return Ok(());
                }
            }
        }

        self.stop_nginx();

        if let Some(conflict) = check_nginx_port(self.config.nginx_port) {
            return Err(SupervisorError::PortConflict(conflict));
        }

        self.ensure_nginx_dirs(&prefix_dir)?;
        remove_file_if_exists(&pid_path);

        let log_path = nginx_log_path(&self.config.phlox_dir);
        let (stdout_stdio, stderr_stdio) = open_log_stdio(&log_path, LogRotationPolicy::default())
            .map_err(|source| SupervisorError::Io {
                path: log_path.clone(),
                source,
            })?;

        let tracked_pid = tracked_pid_path(&run_dir, "nginx");
        let child = Command::new(&binary)
            .arg("-p")
            .arg(&prefix_dir)
            .arg("-c")
            .arg(&conf_path)
            .arg("-g")
            .arg("daemon off;")
            .stdin(Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: "nginx".to_string(),
                binary: binary.clone(),
                source,
            })?;

        let record = TrackedProcessRecord::new(
            child.id(),
            "nginx",
            binary,
            vec![
                prefix_dir.display().to_string(),
                conf_path.display().to_string(),
            ],
            libc::SIGQUIT,
        );
        let _ = write_tracked_pid_file(&tracked_pid, &record);

        let mut process = ManagedProcess::new("nginx", child, vec![pid_path, tracked_pid]);
        let listen_addr: SocketAddr = ([127, 0, 0, 1], self.config.nginx_port).into();

        if let Err(err) = wait_for_tcp_port(&mut process, listen_addr) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            return Err(err);
        }

        self.nginx = Some(process);

        Ok(())
    }

    /// Stops Nginx if running and removes its isolated runtime temp/PID directory.
    fn stop_nginx(&mut self) {
        if let Some(nginx) = self.nginx.take() {
            nginx.stop(DEFAULT_STOP_GRACE_PERIOD);
        }

        let prefix_dir = nginx_run_dir(&self.config.run_dir());
        let _ = fs::remove_dir_all(&prefix_dir);
    }

    /// Creates Nginx's isolated prefix and temp subdirectories under `prefix_dir`.
    fn ensure_nginx_dirs(&self, prefix_dir: &Path) -> Result<(), SupervisorError> {
        for dir in [
            prefix_dir.to_path_buf(),
            prefix_dir.join("client_body"),
            prefix_dir.join("proxy"),
            prefix_dir.join("fastcgi"),
            prefix_dir.join("uwsgi"),
            prefix_dir.join("scgi"),
            prefix_dir.join("logs"),
        ] {
            fs::create_dir_all(&dir).map_err(|source| SupervisorError::Io { path: dir, source })?;
        }

        Ok(())
    }

    /// Ensures Caddy is running and pushes zero-downtime route updates via its Admin API `/load`.
    fn sync_caddy(&mut self) -> Result<(), SupervisorError> {
        if !self.needs_caddy() {
            if let Some(caddy) = self.caddy.take() {
                caddy.stop(DEFAULT_STOP_GRACE_PERIOD);
            }
            self.caddy_listening_http = false;
            self.caddy_listening_https = false;
            return Ok(());
        }

        let needs_https =
            self.active_projects.values().any(Project::is_https) || self.mailpit.is_https_exposed();
        let needs_http = self.has_active_sites() || needs_https;

        self.reap_exited_children();

        let caddy_alive = self.caddy.is_some();
        let port_conflicts = check_caddy_ports(
            self.config.http_port,
            self.config.https_port,
            &self.config.caddy_admin_addr,
            PortCheckOptions {
                check_http: needs_http && !(caddy_alive && self.caddy_listening_http),
                check_https: needs_https && !(caddy_alive && self.caddy_listening_https),
                check_admin: !caddy_alive,
            },
        );

        if let Some(conflict) = port_conflicts.into_iter().next() {
            return Err(SupervisorError::PortConflict(conflict));
        }

        self.ensure_caddy_running()?;

        let apache_upstream = self.config.apache_upstream();
        let nginx_upstream = self.config.nginx_upstream();
        let mut routes: Vec<CaddyRouteConfig> = self
            .active_projects
            .values()
            .map(|project| CaddyRouteConfig {
                domain: project.domain.clone(),
                protocol: project.protocol.clone(),
                upstream: match project.web_server {
                    WebServer::Apache => apache_upstream.clone(),
                    WebServer::Nginx => nginx_upstream.clone(),
                },
            })
            .collect();

        for web_ui in self.active_db_web_uis.values() {
            routes.push(CaddyRouteConfig {
                domain: web_ui.tool.domain().to_string(),
                protocol: PROTOCOL_HTTP.to_string(),
                upstream: apache_upstream.clone(),
            });
        }

        if self.mailpit.is_https_exposed() {
            routes.push(CaddyRouteConfig {
                domain: MAILPIT_DOMAIN.to_string(),
                protocol: PROTOCOL_HTTPS.to_string(),
                upstream: format!("127.0.0.1:{}", self.mailpit.http_port()),
            });
        }

        let caddy_json = build_caddy_config(&CaddyConfig {
            admin_addr: self.config.caddy_admin_addr.clone(),
            http_port: self.config.http_port,
            https_port: self.config.https_port,
            routes,
            redirect_http_to_https: true,
            storage_dir: Some(self.config.caddy_data_dir()),
        });

        let rendered_path = self.config.config_dir().join("caddy.json");
        let pretty = serde_json::to_string_pretty(&caddy_json).map_err(CaddyApiError::from)?;
        write_text_file(&rendered_path, &pretty)?;

        self.caddy_client.load_config(&caddy_json)?;
        self.caddy_listening_http = needs_http;
        self.caddy_listening_https = needs_https;

        Ok(())
    }

    /// Starts the managed Caddy process if it is not already running and waits for its Admin API.
    fn ensure_caddy_running(&mut self) -> Result<(), SupervisorError> {
        if let Some(existing) = self.caddy.as_mut() {
            if existing.is_alive() && self.caddy_client.is_ready() {
                return Ok(());
            }

            if let Some(stale) = self.caddy.take() {
                stale.stop(DEFAULT_STOP_GRACE_PERIOD);
            }
            self.caddy_listening_http = false;
            self.caddy_listening_https = false;
        }

        let admin_conflicts = check_caddy_ports(
            self.config.http_port,
            self.config.https_port,
            &self.config.caddy_admin_addr,
            PortCheckOptions {
                check_http: false,
                check_https: false,
                check_admin: true,
            },
        );

        if let Some(conflict) = admin_conflicts.into_iter().next() {
            return Err(SupervisorError::PortConflict(conflict));
        }

        let binary = self.resolve_caddy_binary()?;
        let bootstrap_path = self.config.config_dir().join("caddy-bootstrap.json");
        let bootstrap_json = build_caddy_bootstrap_config_with_storage(
            &self.config.caddy_admin_addr,
            Some(&self.config.caddy_data_dir()),
        );
        let bootstrap_text =
            serde_json::to_string_pretty(&bootstrap_json).map_err(CaddyApiError::from)?;

        write_text_file(&bootstrap_path, &bootstrap_text)?;

        let log_path = caddy_log_path(&self.config.phlox_dir);
        let (stdout_stdio, stderr_stdio) = open_log_stdio(&log_path, LogRotationPolicy::default())
            .map_err(|source| SupervisorError::Io {
                path: log_path.clone(),
                source,
            })?;

        let tracked_pid = tracked_pid_path(&self.config.run_dir(), "caddy");
        let child = Command::new(&binary)
            .arg("run")
            .arg("--config")
            .arg(&bootstrap_path)
            .env("XDG_DATA_HOME", &self.config.phlox_dir)
            .env("XDG_CONFIG_HOME", self.config.config_dir())
            .stdin(Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: "caddy".to_string(),
                binary: binary.clone(),
                source,
            })?;

        let record = TrackedProcessRecord::new(
            child.id(),
            "caddy",
            binary,
            vec![bootstrap_path.display().to_string()],
            libc::SIGTERM,
        );
        let _ = write_tracked_pid_file(&tracked_pid, &record);

        let mut process = ManagedProcess::new("caddy", child, vec![tracked_pid]);

        if let Err(err) = wait_for_caddy_admin(
            &mut process,
            &self.caddy_client,
            &self.config.caddy_admin_addr,
        ) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            return Err(err);
        }

        self.caddy = Some(process);

        Ok(())
    }

    /// Removes any tracked processes that have unexpectedly exited since the last check.
    fn reap_exited_children(&mut self) {
        if let Some(caddy) = self.caddy.as_mut() {
            if !caddy.is_alive() {
                self.caddy = None;
                self.caddy_listening_http = false;
                self.caddy_listening_https = false;
            }
        }

        if let Some(httpd) = self.httpd.as_mut() {
            if !httpd.is_alive() {
                self.httpd = None;
            }
        }

        if let Some(nginx) = self.nginx.as_mut() {
            if !nginx.is_alive() {
                self.nginx = None;
            }
        }

        let dead_php: Vec<String> = self
            .php_fpm_masters
            .iter_mut()
            .filter_map(|(version, process)| (!process.is_alive()).then(|| version.clone()))
            .collect();

        for version in dead_php {
            self.php_fpm_masters.remove(&version);
        }

        self.mysql.reap_exited();
        self.postgres.reap_exited();
        self.mailpit.reap_if_exited();
        self.valkey.reap_if_exited();
        self.memcached.reap_if_exited();
    }

    /// Loads a single project record from the configured SQLite registry.
    fn load_project(&self, project_id: i64) -> Result<Project, SupervisorError> {
        let registry = ProjectRegistry::open(&self.config.db_path)?;

        registry
            .get_project(project_id)?
            .ok_or(SupervisorError::ProjectNotFound(project_id))
    }

    /// Best-effort update of `last_started_at` in SQLite so a DB touch never fails an active site.
    fn touch_project_last_started_best_effort(&self, project_id: i64) {
        if let Ok(registry) = ProjectRegistry::open(&self.config.db_path) {
            let _ = registry.touch_project_last_started(project_id);
        }
    }

    /// Validates that both the project root and effective document root exist as directories.
    fn validate_project_dirs(&self, project: &Project) -> Result<(), SupervisorError> {
        match project.check_path_health() {
            ProjectPathHealth::Available => Ok(()),
            ProjectPathHealth::RootMissing { root_path } => {
                Err(SupervisorError::MissingProjectDir(root_path))
            }
            ProjectPathHealth::PublicSubfolderMissing {
                public_subfolder,
                document_root,
                ..
            } => Err(SupervisorError::MissingPublicSubfolder {
                project_name: project.name.clone(),
                public_subfolder,
                document_root,
            }),
        }
    }

    /// Ensures `<phlox_dir>/run`, `<phlox_dir>/config`, `<phlox_dir>/logs/{projects,services}`,
    /// `<phlox_dir>/caddy`, and `<phlox_dir>/data` exist.
    fn ensure_state_dirs(&self) -> Result<(), SupervisorError> {
        for dir in [
            self.config.run_dir(),
            self.config.config_dir(),
            self.config.logs_dir(),
            self.config.project_logs_dir(),
            self.config.service_logs_dir(),
            self.config.caddy_data_dir(),
            self.config.data_dir(),
        ] {
            fs::create_dir_all(&dir).map_err(|source| SupervisorError::Io { path: dir, source })?;
        }

        Ok(())
    }

    /// Resolves the installed `php-fpm` binary for `php_version`.
    fn resolve_php_fpm_binary(&self, php_version: &str) -> Result<PathBuf, SupervisorError> {
        let install_dir = runtime_install_dir(&self.config.runtimes_dir, "php", php_version);

        if let Some(binary) = phlox_core::find_php_fpm_binary(&install_dir) {
            return Ok(binary);
        }

        Err(SupervisorError::MissingRuntime {
            runtime: format!("PHP {php_version} (php-fpm)"),
            expected_dir: install_dir,
        })
    }

    /// Resolves the installed Apache `httpd` `(server_root, bin_path)` from `runtimes_dir`.
    fn resolve_httpd_binary(&self) -> Result<(PathBuf, PathBuf), SupervisorError> {
        let httpd_root = self.config.runtimes_dir.join("httpd");

        if let Some(found) =
            find_installed_runtime(&self.config.runtimes_dir, RuntimeKind::Httpd, "bin/httpd")
        {
            return Ok(found);
        }

        Err(SupervisorError::MissingRuntime {
            runtime: "Apache httpd".to_string(),
            expected_dir: httpd_root,
        })
    }

    /// Resolves the installed Nginx `(install_dir, bin_path)` from `runtimes_dir`.
    fn resolve_nginx_binary(&self) -> Result<(PathBuf, PathBuf), SupervisorError> {
        let nginx_root = self.config.runtimes_dir.join("nginx");

        if let Some(found) =
            find_installed_runtime(&self.config.runtimes_dir, RuntimeKind::Nginx, "bin/nginx")
        {
            return Ok(found);
        }

        Err(SupervisorError::MissingRuntime {
            runtime: "Nginx".to_string(),
            expected_dir: nginx_root,
        })
    }

    /// Resolves the installed Caddy binary path from `runtimes_dir`.
    fn resolve_caddy_binary(&self) -> Result<PathBuf, SupervisorError> {
        let caddy_root = self.config.runtimes_dir.join("caddy");

        if let Some((_install_dir, binary)) =
            find_installed_runtime(&self.config.runtimes_dir, RuntimeKind::Caddy, "caddy")
        {
            return Ok(binary);
        }

        Err(SupervisorError::MissingRuntime {
            runtime: "Caddy".to_string(),
            expected_dir: caddy_root,
        })
    }

    /// Resolves the highest installed compatible PHP version (7.4-8.4) for built-in DB web UIs.
    fn resolve_compatible_php_version(&self) -> Result<String, SupervisorError> {
        let installed = discover_installed_php_fpm_versions(&self.config.runtimes_dir);
        let catalog_versions = match (RuntimeCatalog::embedded(), current_target()) {
            (Ok(catalog), Ok(target)) => catalog.available_php_versions(target),
            _ => Vec::new(),
        };

        match select_compatible_php_version(&installed, &catalog_versions) {
            PhpSelection::Installed(version) => Ok(version),
            PhpSelection::NeedsDownload(recommended) => Err(SupervisorError::MissingRuntime {
                runtime: format!("compatible PHP 7.4-8.4 (recommended PHP {recommended})"),
                expected_dir: self.config.runtimes_dir.join(RuntimeKind::Php.as_str()),
            }),
            PhpSelection::Unavailable => Err(SupervisorError::MissingRuntime {
                runtime: "compatible PHP 7.4-8.4".to_string(),
                expected_dir: self.config.runtimes_dir.join(RuntimeKind::Php.as_str()),
            }),
        }
    }

    /// Resolves the installed `(version, install_dir, optional_adminer_script)` for `tool`.
    fn resolve_db_web_ui_runtime(
        &self,
        tool: DbWebUiTool,
    ) -> Result<(String, PathBuf, Option<String>), SupervisorError> {
        let kind = tool.runtime_kind();
        let tool_root = self.config.runtimes_dir.join(kind.as_str());

        match tool {
            DbWebUiTool::PhpMyAdmin => {
                if let Some((version, install_dir)) =
                    find_installed_tool_dir(&self.config.runtimes_dir, kind, "index.php")
                {
                    return Ok((version, install_dir, None));
                }
            }
            DbWebUiTool::Adminer => {
                if let Some((version, install_dir, script_name)) =
                    find_installed_adminer(&self.config.runtimes_dir)
                {
                    return Ok((version, install_dir, Some(script_name)));
                }
            }
        }

        Err(SupervisorError::MissingRuntime {
            runtime: tool.display_name().to_string(),
            expected_dir: tool_root,
        })
    }

    /// Resolves an optional [`DbWebUiTarget`] for `project_id` and validates tool compatibility.
    fn resolve_db_web_ui_target(
        &self,
        tool: DbWebUiTool,
        project_id: i64,
    ) -> Result<Option<DbWebUiTarget>, SupervisorError> {
        let project = self.load_project(project_id)?;
        let Some(engine) = project.parsed_db_engine() else {
            return Ok(None);
        };

        if !tool.supports_engine(engine) {
            return Err(SupervisorError::UnsupportedDbWebUiEngine {
                tool: tool.display_name().to_string(),
                engine: engine.display_name().to_string(),
            });
        }

        let Some(version) = project
            .db_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
        else {
            return Ok(None);
        };

        let port = match self.db_port(engine, &version) {
            Some(running_port) => running_port,
            None => {
                let registry = ProjectRegistry::open(&self.config.db_path)?;
                registry.get_or_allocate_db_port(engine.as_str(), &version)?
            }
        };

        Ok(Some(DbWebUiTarget {
            engine,
            version,
            port,
            db_name: project.effective_db_name(),
        }))
    }

    /// Builds a [`ProjectRuntimeState`] snapshot for `project`.
    fn project_state(&self, project: &Project, state: ProjectRunState) -> ProjectRuntimeState {
        let url = project_url(
            &project.protocol,
            &project.domain,
            self.config.http_port,
            self.config.https_port,
        );

        ProjectRuntimeState {
            project_id: project.id,
            state,
            php_version: project.php_version.clone(),
            domain: project.domain.clone(),
            url,
            memory_bytes: None,
            memory_shared: false,
        }
    }
}

impl Drop for ProcessSupervisor {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

/// Searches `runtimes_dir` for the newest installed version of `runtime` containing `rel_binary`.
fn find_installed_runtime(
    runtimes_dir: &Path,
    runtime: RuntimeKind,
    rel_binary: &str,
) -> Option<(PathBuf, PathBuf)> {
    if let (Ok(catalog), Ok(target)) = (RuntimeCatalog::embedded(), current_target()) {
        for version in catalog.available_versions(runtime, target) {
            let install_dir = runtime_install_dir(runtimes_dir, runtime.as_str(), &version);
            let binary = install_dir.join(rel_binary);

            if binary.is_file() {
                return Some((install_dir, binary));
            }
        }
    }

    let runtime_dir = runtimes_dir.join(runtime.as_str());
    let entries = fs::read_dir(&runtime_dir).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();

    versions.sort();
    versions.reverse();

    for install_dir in versions {
        let binary = install_dir.join(rel_binary);

        if binary.is_file() {
            return Some((install_dir, binary));
        }
    }

    None
}

/// Searches `runtimes_dir` for the newest installed version of `runtime` containing `rel_file`,
/// returning `(version, install_dir)`.
fn find_installed_tool_dir(
    runtimes_dir: &Path,
    runtime: RuntimeKind,
    rel_file: &str,
) -> Option<(String, PathBuf)> {
    if let Ok(catalog) = RuntimeCatalog::embedded() {
        for version in catalog.available_versions(runtime, "any") {
            let install_dir = runtime_install_dir(runtimes_dir, runtime.as_str(), &version);

            if install_dir.join(rel_file).is_file() {
                return Some((version, install_dir));
            }
        }
    }

    let runtime_dir = runtimes_dir.join(runtime.as_str());
    let entries = fs::read_dir(&runtime_dir).ok()?;
    let mut dirs: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let version = entry.file_name().to_string_lossy().into_owned();
            if version.starts_with('.') {
                return None;
            }
            Some((version, path))
        })
        .collect();

    dirs.sort_by(|left, right| right.0.cmp(&left.0));

    for (version, install_dir) in dirs {
        if install_dir.join(rel_file).is_file() {
            return Some((version, install_dir));
        }
    }

    None
}

/// Searches `runtimes_dir/adminer/` for the newest installed Adminer version and its PHP script file.
fn find_installed_adminer(runtimes_dir: &Path) -> Option<(String, PathBuf, String)> {
    if let Ok(catalog) = RuntimeCatalog::embedded() {
        for version in catalog.available_adminer_versions() {
            let install_dir =
                runtime_install_dir(runtimes_dir, RuntimeKind::Adminer.as_str(), &version);
            let default_name = format!("adminer-{version}.php");
            let script_name = catalog
                .adminer_script_filename(&version)
                .unwrap_or(&default_name);

            if install_dir.join(script_name).is_file() {
                return Some((version, install_dir, script_name.to_string()));
            }
        }
    }

    let adminer_root = runtimes_dir.join(RuntimeKind::Adminer.as_str());
    let entries = fs::read_dir(&adminer_root).ok()?;
    let mut dirs: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let version = entry.file_name().to_string_lossy().into_owned();
            if version.starts_with('.') {
                return None;
            }
            Some((version, path))
        })
        .collect();

    dirs.sort_by(|left, right| right.0.cmp(&left.0));

    for (version, install_dir) in dirs {
        let Ok(files) = fs::read_dir(&install_dir) else {
            continue;
        };

        for file in files.filter_map(Result::ok) {
            let file_name = file.file_name().to_string_lossy().into_owned();
            if file_name.starts_with("adminer")
                && file_name.ends_with(".php")
                && file.path().is_file()
            {
                return Some((version, install_dir, file_name));
            }
        }
    }

    None
}

/// Writes UTF-8 configuration content to `path`, returning a contextual [`SupervisorError::Io`].
fn write_text_file(path: &Path, contents: &str) -> Result<(), SupervisorError> {
    fs::write(path, contents).map_err(|source| SupervisorError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Sends `SIGHUP` to `pid` to trigger a graceful reload of `service`.
fn send_sighup(pid: u32, service: &str) -> Result<(), SupervisorError> {
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGHUP) };

    if rc == 0 {
        return Ok(());
    }

    Err(SupervisorError::Signal {
        service: service.to_string(),
        source: std::io::Error::last_os_error(),
    })
}

/// Waits until `socket_path` accepts Unix domain socket connections or `process` exits early.
fn wait_for_unix_socket(
    process: &mut ManagedProcess,
    socket_path: &Path,
) -> Result<(), SupervisorError> {
    let deadline = Instant::now() + SERVICE_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = process.try_wait() {
            return Err(SupervisorError::ExitedEarly {
                service: process.label().to_string(),
                status: status.to_string(),
            });
        }

        if socket_path.exists() && UnixStream::connect(socket_path).is_ok() {
            return Ok(());
        }

        thread::sleep(READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: process.label().to_string(),
        detail: format!(
            "socket {} did not become connectable",
            socket_path.display()
        ),
    })
}

/// Waits until `addr` accepts TCP connections or `process` exits early.
fn wait_for_tcp_port(
    process: &mut ManagedProcess,
    addr: SocketAddr,
) -> Result<(), SupervisorError> {
    let deadline = Instant::now() + SERVICE_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = process.try_wait() {
            return Err(SupervisorError::ExitedEarly {
                service: process.label().to_string(),
                status: status.to_string(),
            });
        }

        if TcpStream::connect_timeout(&addr, TCP_PROBE_TIMEOUT).is_ok() {
            return Ok(());
        }

        thread::sleep(READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: process.label().to_string(),
        detail: format!("TCP port {addr} did not accept connections"),
    })
}

/// Waits until Caddy's Admin API responds with HTTP `200 OK` or `process` exits early.
fn wait_for_caddy_admin(
    process: &mut ManagedProcess,
    client: &CaddyAdminClient,
    admin_addr: &str,
) -> Result<(), SupervisorError> {
    let deadline = Instant::now() + SERVICE_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = process.try_wait() {
            return Err(SupervisorError::ExitedEarly {
                service: process.label().to_string(),
                status: status.to_string(),
            });
        }

        if client.is_ready() {
            return Ok(());
        }

        thread::sleep(READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: process.label().to_string(),
        detail: format!("Caddy Admin API on {admin_addr} did not become ready"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_all_removes_nginx_temp_run_dir() {
        let base = std::env::temp_dir().join(format!(
            "phlox-nginx-shutdown-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);

        let config = DaemonConfig {
            socket_path: base.join("run/phloxd.sock"),
            phlox_dir: base.clone(),
            db_path: base.join("phlox.db"),
            runtimes_dir: base.join("runtimes"),
            http_port: 0,
            https_port: 0,
            caddy_admin_addr: "127.0.0.1:0".to_string(),
            apache_port: 0,
            nginx_port: 0,
            dns_addr: "127.0.0.1:0".to_string(),
        };

        let prefix_dir = nginx_run_dir(&config.run_dir());
        fs::create_dir_all(prefix_dir.join("fastcgi")).expect("create nginx temp dir");
        assert!(prefix_dir.is_dir());

        let mut supervisor = ProcessSupervisor::new(config);
        supervisor.shutdown_all();

        assert!(!prefix_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
