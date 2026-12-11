//! Supervision for shared MySQL (`mysqld`) and MariaDB (`mariadbd`) instances.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    db_data_dir, db_pid_path, db_service_log_path, db_socket_path, normalize_db_name,
    runtime_install_dir, DbEngine, LogRotationPolicy, Project, RunningDbInstance,
};

use crate::config::DaemonConfig;
use crate::process::{
    open_log_stdio, remove_file_if_exists, stop_all_processes, ManagedProcess,
    DEFAULT_STOP_GRACE_PERIOD,
};
use crate::recovery::{tracked_pid_path, write_tracked_pid_file, TrackedProcessRecord};
use crate::supervisor::SupervisorError;

/// Maximum time to wait for a newly spawned `mysqld`/`mariadbd` process to accept connections.
const DB_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Poll interval while waiting for `mysqld`/`mariadbd` to open its Unix socket and TCP port.
const DB_READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// TCP connect timeout used during loopback readiness probing.
const DB_TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Graceful stop timeout for `mysqld`/`mariadbd` so InnoDB can flush cleanly on `SIGTERM`.
const DB_STOP_GRACE_PERIOD: Duration = Duration::from_secs(5);

/// Live state of one supervised shared `(engine, version)` MySQL or MariaDB server process.
struct ManagedMysqlInstance {
    process: ManagedProcess,
    socket_path: PathBuf,
    port: u16,
}

/// Supervises one shared `mysqld` or `mariadbd` process per active `(engine, version)`.
#[derive(Default)]
pub struct MysqlSupervisor {
    instances: BTreeMap<(DbEngine, String), ManagedMysqlInstance>,
}

impl MysqlSupervisor {
    /// Creates an idle [`MysqlSupervisor`] with no running database processes.
    pub fn new() -> Self {
        Self {
            instances: BTreeMap::new(),
        }
    }

    /// Returns the OS process ID of the running `(engine, version)` instance, if active.
    pub fn pid(&self, engine: DbEngine, version: &str) -> Option<u32> {
        self.instances
            .get(&(engine, version.to_string()))
            .map(|instance| instance.process.id())
    }

    /// Returns the bound loopback TCP port of the running `(engine, version)` instance, if active.
    pub fn port(&self, engine: DbEngine, version: &str) -> Option<u16> {
        self.instances
            .get(&(engine, version.to_string()))
            .map(|instance| instance.port)
    }

    /// Returns the Unix socket path of the running `(engine, version)` instance, if active.
    pub fn socket_path(&self, engine: DbEngine, version: &str) -> Option<&Path> {
        self.instances
            .get(&(engine, version.to_string()))
            .map(|instance| instance.socket_path.as_path())
    }

    /// Returns snapshots of all currently running MySQL and MariaDB instances.
    pub fn running_instances(&self) -> Vec<RunningDbInstance> {
        self.instances
            .iter()
            .map(|((engine, version), instance)| RunningDbInstance {
                engine: *engine,
                version: version.clone(),
                host: "127.0.0.1".to_string(),
                port: instance.port,
                socket: Some(instance.socket_path.clone()),
                username: "root".to_string(),
            })
            .collect()
    }

    /// Restarts the running `(engine, version)` instance on `port` if it is currently active.
    ///
    /// Returns `Ok(true)` if an active instance was restarted, or `Ok(false)` if no instance was
    /// running.
    pub fn restart_if_running(
        &mut self,
        config: &DaemonConfig,
        engine: DbEngine,
        version: &str,
        port: u16,
    ) -> Result<bool, SupervisorError> {
        let key = (engine, version.to_string());

        let Some(mut existing) = self.instances.remove(&key) else {
            return Ok(false);
        };

        let was_alive = existing.process.is_alive();
        existing.process.stop(DEFAULT_STOP_GRACE_PERIOD);

        if !was_alive {
            return Ok(false);
        }

        self.ensure_instance_running(config, engine, version, port)?;
        Ok(true)
    }

    /// Ensures the shared MySQL/MariaDB server for `project` is initialized and running on `port`,
    /// auto-creates the project's database over the Unix socket, and returns the socket path.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if the database runtime is missing, first-time initialization
    /// fails, spawning or readiness checks fail, or auto-creating the project database fails.
    pub fn ensure_project_database(
        &mut self,
        config: &DaemonConfig,
        project: &Project,
        engine: DbEngine,
        version: &str,
        port: u16,
    ) -> Result<PathBuf, SupervisorError> {
        let (client_binary, socket_path) =
            self.ensure_instance_running(config, engine, version, port)?;

        if let Some(db_name) = project.effective_db_name() {
            ensure_database_exists(&client_binary, &socket_path, engine, version, &db_name)?;
        }

        Ok(socket_path)
    }

    /// Explicitly drops `db_name` (`DROP DATABASE IF EXISTS`) from the `(engine, version)` server.
    ///
    /// If the instance is not running and its data directory has never been initialized, returns
    /// `Ok(false)` without initializing or starting the database server. If the data directory
    /// exists, starts the server temporarily if needed and executes `DROP DATABASE IF EXISTS`.
    /// Callers should invoke [`Self::prune_unused`] afterward to stop any temporarily started server.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if `db_name` is invalid, the runtime is missing, starting the
    /// server fails, or executing `DROP DATABASE IF EXISTS` fails.
    pub fn drop_database(
        &mut self,
        config: &DaemonConfig,
        engine: DbEngine,
        version: &str,
        port: u16,
        db_name: &str,
    ) -> Result<bool, SupervisorError> {
        let safe_db_name = normalize_db_name(db_name)?;
        let key = (engine, version.to_string());
        let is_running = self
            .instances
            .get_mut(&key)
            .is_some_and(|existing| existing.process.is_alive() && existing.socket_path.exists());

        if !is_running {
            let data_dir = db_data_dir(&config.phlox_dir, engine.as_str(), version);

            if is_datadir_uninitialized(&data_dir)? {
                return Ok(false);
            }
        }

        let (client_binary, socket_path) =
            self.ensure_instance_running(config, engine, version, port)?;

        drop_database_if_exists(&client_binary, &socket_path, engine, version, &safe_db_name)?;

        Ok(true)
    }

    /// Ensures the shared MySQL/MariaDB daemon for `(engine, version)` is initialized and running,
    /// returning `(client_binary, socket_path)`.
    fn ensure_instance_running(
        &mut self,
        config: &DaemonConfig,
        engine: DbEngine,
        version: &str,
        port: u16,
    ) -> Result<(PathBuf, PathBuf), SupervisorError> {
        let install_dir = runtime_install_dir(&config.runtimes_dir, engine.as_str(), version);
        let server_binary = resolve_server_binary(&install_dir, engine, version)?;
        let client_binary = resolve_client_binary(&install_dir, engine, version)?;

        let run_dir = config.run_dir();
        let socket_path = db_socket_path(&run_dir, engine.as_str(), version);
        let key = (engine, version.to_string());

        let already_running = if let Some(existing) = self.instances.get_mut(&key) {
            if existing.process.is_alive() && existing.port == port && socket_path.exists() {
                true
            } else {
                if let Some(stale) = self.instances.remove(&key) {
                    stale.process.stop(DEFAULT_STOP_GRACE_PERIOD);
                }
                false
            }
        } else {
            false
        };

        if !already_running {
            let data_dir = db_data_dir(&config.phlox_dir, engine.as_str(), version);

            fs::create_dir_all(&data_dir).map_err(|source| SupervisorError::Io {
                path: data_dir.clone(),
                source,
            })?;

            if is_datadir_uninitialized(&data_dir)? {
                initialize_datadir(engine, version, &install_dir, &server_binary, &data_dir)?;
            }

            let pid_path = db_pid_path(&run_dir, engine.as_str(), version);
            let log_path = db_service_log_path(&config.phlox_dir, engine.as_str(), version);
            let (stdout_stdio, stderr_stdio) =
                open_log_stdio(&log_path, LogRotationPolicy::default()).map_err(|source| {
                    SupervisorError::Io {
                        path: log_path.clone(),
                        source,
                    }
                })?;

            remove_file_if_exists(&socket_path);
            remove_file_if_exists(&pid_path);

            let service_label = format!("{} {version}", engine.display_name());
            let mut command = Command::new(&server_binary);

            command
                .arg("--no-defaults")
                .arg(format!("--basedir={}", install_dir.display()))
                .arg(format!("--datadir={}", data_dir.display()))
                .arg(format!("--socket={}", socket_path.display()))
                .arg(format!("--pid-file={}", pid_path.display()))
                .arg("--bind-address=127.0.0.1")
                .arg(format!("--port={port}"))
                .arg(format!("--log-error={}", log_path.display()))
                .stdin(Stdio::null())
                .stdout(stdout_stdio)
                .stderr(stderr_stdio);

            if engine == DbEngine::Mysql && mysql_supports_mysqlx_flag(version) {
                // Disable MySQL X plugin so multiple MySQL 8.x instances never collide on host port 33060.
                command.arg("--mysqlx=0");
            }

            let tracked_pid = tracked_pid_path(&run_dir, &format!("{}-{version}", engine.as_str()));
            let child = command.spawn().map_err(|source| SupervisorError::Spawn {
                service: service_label.clone(),
                binary: server_binary.clone(),
                source,
            })?;

            let record = TrackedProcessRecord::new(
                child.id(),
                format!("{}-{version}", engine.as_str()),
                server_binary,
                vec![
                    data_dir.display().to_string(),
                    socket_path.display().to_string(),
                ],
                libc::SIGTERM,
            );
            let _ = write_tracked_pid_file(&tracked_pid, &record);

            let mut process = ManagedProcess::new(
                service_label,
                child,
                vec![socket_path.clone(), pid_path, tracked_pid],
            );

            let tcp_addr: SocketAddr = ([127, 0, 0, 1], port).into();

            if let Err(err) = wait_for_mysql_ready(&mut process, &socket_path, tcp_addr) {
                process.stop(DEFAULT_STOP_GRACE_PERIOD);
                return Err(err);
            }

            self.instances.insert(
                key,
                ManagedMysqlInstance {
                    process,
                    socket_path: socket_path.clone(),
                    port,
                },
            );
        }

        Ok((client_binary, socket_path))
    }

    /// Stops any running MySQL/MariaDB instance that has zero active projects referencing it.
    pub fn prune_unused(&mut self, active_projects: &BTreeMap<i64, Project>) {
        let needed: BTreeSet<(DbEngine, String)> = active_projects
            .values()
            .filter_map(project_mysql_key)
            .collect();

        let unused: Vec<(DbEngine, String)> = self
            .instances
            .keys()
            .filter(|key| !needed.contains(*key))
            .cloned()
            .collect();

        let mut to_stop = Vec::new();

        for key in unused {
            if let Some(instance) = self.instances.remove(&key) {
                to_stop.push(instance.process);
            }
        }

        stop_all_processes(to_stop, DB_STOP_GRACE_PERIOD);
    }

    /// Removes any tracked MySQL/MariaDB processes that have exited unexpectedly.
    pub fn reap_exited(&mut self) {
        let dead: Vec<(DbEngine, String)> = self
            .instances
            .iter_mut()
            .filter_map(|(key, instance)| (!instance.process.is_alive()).then(|| key.clone()))
            .collect();

        for key in dead {
            self.instances.remove(&key);
        }
    }

    /// Drains all running [`ManagedProcess`] handles so `ProcessSupervisor` can stop them cleanly.
    pub fn take_all_processes(&mut self) -> Vec<ManagedProcess> {
        let drained = std::mem::take(&mut self.instances);

        drained
            .into_values()
            .map(|instance| instance.process)
            .collect()
    }
}

/// Extracts `(engine, version)` when `project` is configured with MySQL or MariaDB.
pub fn project_mysql_key(project: &Project) -> Option<(DbEngine, String)> {
    let engine = project.parsed_db_engine()?;

    if !engine.is_mysql_family() {
        return None;
    }

    let version = project
        .db_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())?;

    Some((engine, version.to_string()))
}

/// Computes the expected MySQL/MariaDB Unix socket path for `project`, or `None` if not applicable.
pub fn project_mysql_socket_path(run_dir: &Path, project: &Project) -> Option<PathBuf> {
    let (engine, version) = project_mysql_key(project)?;

    Some(db_socket_path(run_dir, engine.as_str(), &version))
}

/// Resolves the `mysqld` or `mariadbd` server executable inside `install_dir`.
fn resolve_server_binary(
    install_dir: &Path,
    engine: DbEngine,
    version: &str,
) -> Result<PathBuf, SupervisorError> {
    let candidates: &[&str] = match engine {
        DbEngine::Mysql => &["bin/mysqld"],
        DbEngine::Mariadb => &["bin/mariadbd", "bin/mysqld"],
        DbEngine::Postgresql => &[],
    };

    for rel in candidates {
        let path = install_dir.join(rel);

        if path.is_file() {
            return Ok(path);
        }
    }

    Err(SupervisorError::MissingRuntime {
        runtime: format!("{} {version} server", engine.display_name()),
        expected_dir: install_dir.to_path_buf(),
    })
}

/// Resolves the `mysql` or `mariadb` CLI client executable inside `install_dir`.
fn resolve_client_binary(
    install_dir: &Path,
    engine: DbEngine,
    version: &str,
) -> Result<PathBuf, SupervisorError> {
    let candidates: &[&str] = match engine {
        DbEngine::Mysql => &["bin/mysql"],
        DbEngine::Mariadb => &["bin/mariadb", "bin/mysql"],
        DbEngine::Postgresql => &[],
    };

    for rel in candidates {
        let path = install_dir.join(rel);

        if path.is_file() {
            return Ok(path);
        }
    }

    Err(SupervisorError::MissingRuntime {
        runtime: format!("{} {version} client", engine.display_name()),
        expected_dir: install_dir.to_path_buf(),
    })
}

/// Resolves the MariaDB first-time database initializer (`mariadb-install-db` or `mysql_install_db`).
fn resolve_mariadb_installer(install_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        "scripts/mariadb-install-db",
        "bin/mariadb-install-db",
        "scripts/mysql_install_db",
        "bin/mysql_install_db",
    ];

    for rel in candidates {
        let path = install_dir.join(rel);

        if path.is_file() {
            return Some(path);
        }
    }

    None
}

/// Returns `true` when `data_dir` does not yet contain initialized database files.
fn is_datadir_uninitialized(data_dir: &Path) -> Result<bool, SupervisorError> {
    if !data_dir.exists() {
        return Ok(true);
    }

    let mut entries = fs::read_dir(data_dir).map_err(|source| SupervisorError::Io {
        path: data_dir.to_path_buf(),
        source,
    })?;

    Ok(entries.next().is_none())
}

/// Performs first-time empty-password `root` initialization for an empty MySQL or MariaDB datadir.
fn initialize_datadir(
    engine: DbEngine,
    version: &str,
    install_dir: &Path,
    server_binary: &Path,
    data_dir: &Path,
) -> Result<(), SupervisorError> {
    let service_label = format!("{} {version} init", engine.display_name());

    let output = match engine {
        DbEngine::Mysql => Command::new(server_binary)
            .arg("--no-defaults")
            .arg("--initialize-insecure")
            .arg(format!("--basedir={}", install_dir.display()))
            .arg(format!("--datadir={}", data_dir.display()))
            .stdin(Stdio::null())
            .output()
            .map_err(|source| SupervisorError::Spawn {
                service: service_label.clone(),
                binary: server_binary.to_path_buf(),
                source,
            })?,
        DbEngine::Mariadb => {
            let installer = resolve_mariadb_installer(install_dir).ok_or_else(|| {
                SupervisorError::MissingRuntime {
                    runtime: format!("MariaDB {version} (mariadb-install-db)"),
                    expected_dir: install_dir.to_path_buf(),
                }
            })?;

            Command::new(&installer)
                .arg("--no-defaults")
                .arg(format!("--basedir={}", install_dir.display()))
                .arg(format!("--datadir={}", data_dir.display()))
                .arg("--auth-root-authentication-method=normal")
                .stdin(Stdio::null())
                .output()
                .map_err(|source| SupervisorError::Spawn {
                    service: service_label.clone(),
                    binary: installer,
                    source,
                })?
        }
        DbEngine::Postgresql => return Ok(()),
    };

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    Err(SupervisorError::DatabaseCommandFailed {
        service: service_label,
        detail: if stderr.is_empty() {
            format!("exited with {}", output.status)
        } else {
            format!("exited with {}: {stderr}", output.status)
        },
    })
}

/// Runs `CREATE DATABASE IF NOT EXISTS \`<db_name>\`;` over the instance's Unix domain socket.
fn ensure_database_exists(
    client_binary: &Path,
    socket_path: &Path,
    engine: DbEngine,
    version: &str,
    db_name: &str,
) -> Result<(), SupervisorError> {
    let service_label = format!("{} {version} client", engine.display_name());
    let sql = format!("CREATE DATABASE IF NOT EXISTS `{db_name}`;");

    let output = Command::new(client_binary)
        .arg("--no-defaults")
        .arg("--protocol=SOCKET")
        .arg(format!("--socket={}", socket_path.display()))
        .arg("-u")
        .arg("root")
        .arg("-e")
        .arg(&sql)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| SupervisorError::Spawn {
            service: service_label.clone(),
            binary: client_binary.to_path_buf(),
            source,
        })?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    Err(SupervisorError::DatabaseCommandFailed {
        service: service_label,
        detail: if stderr.is_empty() {
            format!("failed to create database `{db_name}` ({})", output.status)
        } else {
            format!(
                "failed to create database `{db_name}` ({}): {stderr}",
                output.status
            )
        },
    })
}

/// Runs `DROP DATABASE IF EXISTS \`<db_name>\`;` over the instance's Unix domain socket.
fn drop_database_if_exists(
    client_binary: &Path,
    socket_path: &Path,
    engine: DbEngine,
    version: &str,
    db_name: &str,
) -> Result<(), SupervisorError> {
    let service_label = format!("{} {version} client", engine.display_name());
    let sql = format!("DROP DATABASE IF EXISTS `{db_name}`;");

    let output = Command::new(client_binary)
        .arg("--no-defaults")
        .arg("--protocol=SOCKET")
        .arg(format!("--socket={}", socket_path.display()))
        .arg("-u")
        .arg("root")
        .arg("-e")
        .arg(&sql)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| SupervisorError::Spawn {
            service: service_label.clone(),
            binary: client_binary.to_path_buf(),
            source,
        })?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    Err(SupervisorError::DatabaseCommandFailed {
        service: service_label,
        detail: if stderr.is_empty() {
            format!("failed to drop database `{db_name}` ({})", output.status)
        } else {
            format!(
                "failed to drop database `{db_name}` ({}): {stderr}",
                output.status
            )
        },
    })
}

/// Waits until both `socket_path` and `tcp_addr` accept connections or `process` exits early.
fn wait_for_mysql_ready(
    process: &mut ManagedProcess,
    socket_path: &Path,
    tcp_addr: SocketAddr,
) -> Result<(), SupervisorError> {
    let deadline = Instant::now() + DB_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = process.try_wait() {
            return Err(SupervisorError::ExitedEarly {
                service: process.label().to_string(),
                status: status.to_string(),
            });
        }

        let socket_ready = socket_path.exists() && UnixStream::connect(socket_path).is_ok();
        let tcp_ready = TcpStream::connect_timeout(&tcp_addr, DB_TCP_PROBE_TIMEOUT).is_ok();

        if socket_ready && tcp_ready {
            return Ok(());
        }

        thread::sleep(DB_READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: process.label().to_string(),
        detail: format!(
            "socket {} and TCP port {} did not both become connectable",
            socket_path.display(),
            tcp_addr
        ),
    })
}

/// Returns `true` when the MySQL version supports the `--mysqlx=0` startup option (MySQL 8.0+).
fn mysql_supports_mysqlx_flag(version: &str) -> bool {
    version
        .trim()
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 8)
}

#[cfg(test)]
mod tests {
    use super::mysql_supports_mysqlx_flag;

    #[test]
    fn mysqlx_flag_enabled_only_for_mysql_8_and_newer() {
        assert!(!mysql_supports_mysqlx_flag("5.7.28"));
        assert!(!mysql_supports_mysqlx_flag("5.7.44"));
        assert!(mysql_supports_mysqlx_flag("8.0.46"));
        assert!(mysql_supports_mysqlx_flag("8.4.13.1"));
        assert!(mysql_supports_mysqlx_flag("9.0.0"));
    }
}
