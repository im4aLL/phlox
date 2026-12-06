//! Process supervision for shared `php-fpm` masters, Apache `httpd`, and Caddy.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    build_caddy_bootstrap_config_with_storage, build_caddy_config, check_caddy_ports,
    current_target, ensure_php_ini, httpd_pid_path, php_fpm_pid_path, php_fpm_socket_path,
    project_url, render_httpd_conf, render_php_fpm_conf, runtime_install_dir, ApacheHttpdConfig,
    ApacheVhostConfig, CaddyConfig, CaddyRouteConfig, CoreError, DbEngine, DropDatabaseStatus,
    PhpFpmConfig, PhpReloadStatus, PortCheckOptions, PortConflict, Project, ProjectRegistry,
    ProjectRunState, ProjectRuntimeState, RegistryError, RuntimeCatalog, RuntimeKind,
};
use thiserror::Error;

use crate::caddy_client::{CaddyAdminClient, CaddyApiError};
use crate::config::DaemonConfig;
use crate::mysql::{project_mysql_socket_path, MysqlSupervisor};
use crate::postgres::PostgresSupervisor;
use crate::process::{
    remove_file_if_exists, stop_all_processes, ManagedProcess, DEFAULT_STOP_GRACE_PERIOD,
};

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

    /// The project's root directory or configured document root is missing on disk.
    #[error("project directory is missing: {0}")]
    MissingProjectDir(PathBuf),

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
}

/// Supervises shared `php-fpm` pools, shared MySQL/MariaDB/PostgreSQL servers, Apache `httpd`, and Caddy.
///
/// Starts with zero running projects and zero spawned child processes (projects never auto-start).
/// Dropping [`ProcessSupervisor`] cleanly stops all child processes and cleans up sockets/PIDs.
pub struct ProcessSupervisor {
    config: DaemonConfig,
    caddy_client: CaddyAdminClient,
    active_projects: BTreeMap<i64, Project>,
    php_fpm_masters: BTreeMap<String, ManagedProcess>,
    mysql: MysqlSupervisor,
    postgres: PostgresSupervisor,
    httpd: Option<ManagedProcess>,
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
            php_fpm_masters: BTreeMap::new(),
            mysql: MysqlSupervisor::new(),
            postgres: PostgresSupervisor::new(),
            httpd: None,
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

    /// Returns the PID of the running `php-fpm` master for `php_version`, if active.
    pub fn php_fpm_pid(&self, php_version: &str) -> Option<u32> {
        self.php_fpm_masters.get(php_version).map(ManagedProcess::id)
    }

    /// Returns the PID of the managed Apache `httpd` process, if active.
    pub fn httpd_pid(&self) -> Option<u32> {
        self.httpd.as_ref().map(ManagedProcess::id)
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

    /// Lists live runtime states for all currently active projects.
    pub fn list_project_states(&mut self) -> Vec<ProjectRuntimeState> {
        self.reap_exited_children();

        self.active_projects
            .values()
            .map(|project| self.project_state(project, ProjectRunState::Running))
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
    pub fn start_project(&mut self, project_id: i64) -> Result<ProjectRuntimeState, SupervisorError> {
        let project = self.load_project(project_id)?;

        self.validate_project_dirs(&project)?;
        self.ensure_state_dirs()?;

        let was_active = self.active_projects.contains_key(&project_id);
        let previous = self.active_projects.insert(project_id, project.clone());

        if let Err(err) = self.reconcile_for_start(&project) {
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
    pub fn stop_project(&mut self, project_id: i64) -> Result<ProjectRuntimeState, SupervisorError> {
        let removed = self.active_projects.remove(&project_id);
        let project = match removed {
            Some(active) => active,
            None => self.load_project(project_id)?,
        };

        if self.active_projects.is_empty() {
            self.shutdown_all();
        } else {
            self.sync_caddy()?;
            self.sync_httpd()?;
            self.prune_unused_php_fpm();
            self.mysql.prune_unused(&self.active_projects);
            self.postgres.prune_unused(&self.active_projects);
        }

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

        self.prune_unused_php_fpm();
        self.mysql.prune_unused(&self.active_projects);
        self.postgres.prune_unused(&self.active_projects);

        Ok(self.project_state(&project, ProjectRunState::Running))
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
                let result = self
                    .mysql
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

    /// Cleanly terminates all supervised child processes and removes their sockets and PID files.
    pub fn shutdown_all(&mut self) {
        self.active_projects.clear();
        self.caddy_listening_http = false;
        self.caddy_listening_https = false;

        let mut processes = Vec::new();

        if let Some(caddy) = self.caddy.take() {
            processes.push(caddy);
        }

        if let Some(httpd) = self.httpd.take() {
            processes.push(httpd);
        }

        let masters = std::mem::take(&mut self.php_fpm_masters);
        for (_version, process) in masters {
            processes.push(process);
        }

        processes.extend(self.mysql.take_all_processes());
        processes.extend(self.postgres.take_all_processes());

        stop_all_processes(processes, DEFAULT_STOP_GRACE_PERIOD);
    }

    /// Reconciles database servers, `php-fpm`, `httpd`, and `caddy` so `project` is actively served.
    fn reconcile_for_start(&mut self, project: &Project) -> Result<(), SupervisorError> {
        self.ensure_project_database(project)?;
        self.ensure_php_fpm(&project.php_version)?;
        self.sync_httpd()?;
        self.sync_caddy()?;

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

    /// Stops services that are no longer needed after a failed start or empty active set.
    fn prune_unused_services(&mut self) {
        if self.active_projects.is_empty() {
            self.shutdown_all();
            return;
        }

        self.prune_unused_php_fpm();
        self.mysql.prune_unused(&self.active_projects);
        self.postgres.prune_unused(&self.active_projects);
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
        let ini_path = ensure_php_ini(&self.config.phlox_dir, php_version)?;
        let pid_path = php_fpm_pid_path(&run_dir, php_version);
        let log_path = self
            .config
            .logs_dir()
            .join(format!("php-fpm-{php_version}.log"));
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
        let child = Command::new(&binary)
            .arg("-F")
            .arg("-y")
            .arg(&conf_path)
            .arg("-c")
            .arg(&ini_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: service_label.clone(),
                binary: binary.clone(),
                source,
            })?;

        let mut process = ManagedProcess::new(
            service_label,
            child,
            vec![socket_path.clone(), pid_path],
        );

        if let Err(err) = wait_for_unix_socket(&mut process, &socket_path) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            return Err(err);
        }

        self.php_fpm_masters.insert(php_version.to_string(), process);

        Ok(())
    }

    /// Stops any running `php-fpm` master whose PHP version has zero active projects.
    fn prune_unused_php_fpm(&mut self) {
        let needed_versions: BTreeSet<String> = self
            .active_projects
            .values()
            .map(|project| project.php_version.clone())
            .collect();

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

    /// Regenerates `httpd.conf` for all active projects and starts or cleanly restarts Apache `httpd`.
    fn sync_httpd(&mut self) -> Result<(), SupervisorError> {
        if self.active_projects.is_empty() {
            if let Some(httpd) = self.httpd.take() {
                httpd.stop(DEFAULT_STOP_GRACE_PERIOD);
            }
            return Ok(());
        }

        let (server_root, binary) = self.resolve_httpd_binary()?;
        let run_dir = self.config.run_dir();
        let pid_path = httpd_pid_path(&run_dir);
        let conf_path = self.config.config_dir().join("httpd.conf");

        let vhosts = self
            .active_projects
            .values()
            .map(|project| ApacheVhostConfig {
                slug: project.slug.clone(),
                domain: project.domain.clone(),
                document_root: project.document_root(),
                php_fpm_socket: php_fpm_socket_path(&run_dir, &project.php_version),
                mysql_socket: project_mysql_socket_path(&run_dir, project),
            })
            .collect();

        let conf = render_httpd_conf(&ApacheHttpdConfig {
            server_root,
            listen_port: self.config.apache_port,
            pid_path: pid_path.clone(),
            run_dir,
            logs_dir: self.config.logs_dir(),
            vhosts,
            modules: None,
        });

        write_text_file(&conf_path, &conf)?;

        if let Some(existing) = self.httpd.take() {
            existing.stop(DEFAULT_STOP_GRACE_PERIOD);
        }

        remove_file_if_exists(&pid_path);

        let child = Command::new(&binary)
            .arg("-f")
            .arg(&conf_path)
            .arg("-DFOREGROUND")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: "httpd".to_string(),
                binary: binary.clone(),
                source,
            })?;

        let mut process = ManagedProcess::new("httpd", child, vec![pid_path]);
        let listen_addr: SocketAddr = ([127, 0, 0, 1], self.config.apache_port).into();

        if let Err(err) = wait_for_tcp_port(&mut process, listen_addr) {
            process.stop(DEFAULT_STOP_GRACE_PERIOD);
            return Err(err);
        }

        self.httpd = Some(process);

        Ok(())
    }

    /// Ensures Caddy is running and pushes zero-downtime route updates via its Admin API `/load`.
    fn sync_caddy(&mut self) -> Result<(), SupervisorError> {
        if self.active_projects.is_empty() {
            if let Some(caddy) = self.caddy.take() {
                caddy.stop(DEFAULT_STOP_GRACE_PERIOD);
            }
            self.caddy_listening_http = false;
            self.caddy_listening_https = false;
            return Ok(());
        }

        let needs_http = !self.active_projects.is_empty();
        let needs_https = self.active_projects.values().any(Project::is_https);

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

        let routes = self
            .active_projects
            .values()
            .map(|project| CaddyRouteConfig {
                domain: project.domain.clone(),
                protocol: project.protocol.clone(),
            })
            .collect();

        let caddy_json = build_caddy_config(&CaddyConfig {
            admin_addr: self.config.caddy_admin_addr.clone(),
            http_port: self.config.http_port,
            https_port: self.config.https_port,
            apache_upstream: self.config.apache_upstream(),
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

        let child = Command::new(&binary)
            .arg("run")
            .arg("--config")
            .arg(&bootstrap_path)
            .env("XDG_DATA_HOME", &self.config.phlox_dir)
            .env("XDG_CONFIG_HOME", self.config.config_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|source| SupervisorError::Spawn {
                service: "caddy".to_string(),
                binary: binary.clone(),
                source,
            })?;

        let mut process = ManagedProcess::new("caddy", child, Vec::new());

        if let Err(err) = wait_for_caddy_admin(&mut process, &self.caddy_client, &self.config.caddy_admin_addr) {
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
    }

    /// Loads a single project record from the configured SQLite registry.
    fn load_project(&self, project_id: i64) -> Result<Project, SupervisorError> {
        let registry = ProjectRegistry::open(&self.config.db_path)?;

        registry
            .get_project(project_id)?
            .ok_or(SupervisorError::ProjectNotFound(project_id))
    }

    /// Validates that both the project root and effective document root exist as directories.
    fn validate_project_dirs(&self, project: &Project) -> Result<(), SupervisorError> {
        if !project.root_exists() {
            return Err(SupervisorError::MissingProjectDir(project.root_path.clone()));
        }

        let doc_root = project.document_root();

        if !doc_root.is_dir() {
            return Err(SupervisorError::MissingProjectDir(doc_root));
        }

        Ok(())
    }

    /// Ensures `<phlox_dir>/run`, `<phlox_dir>/config`, `<phlox_dir>/logs`, `<phlox_dir>/caddy`,
    /// and `<phlox_dir>/data` exist.
    fn ensure_state_dirs(&self) -> Result<(), SupervisorError> {
        for dir in [
            self.config.run_dir(),
            self.config.config_dir(),
            self.config.logs_dir(),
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
        let binary = install_dir.join("php-fpm");

        if binary.is_file() {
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

        if let Some(found) = find_installed_runtime(&self.config.runtimes_dir, RuntimeKind::Httpd, "bin/httpd") {
            return Ok(found);
        }

        Err(SupervisorError::MissingRuntime {
            runtime: "Apache httpd".to_string(),
            expected_dir: httpd_root,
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

/// Writes UTF-8 configuration content to `path`, returning a contextual [`SupervisorError::Io`].
fn write_text_file(path: &Path, contents: &str) -> Result<(), SupervisorError> {
    fs::write(path, contents).map_err(|source| SupervisorError::Io {
        path: path.to_path_buf(),
        source,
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
        detail: format!("socket {} did not become connectable", socket_path.display()),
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
