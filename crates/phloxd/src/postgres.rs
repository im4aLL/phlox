//! Supervision for shared PostgreSQL (`postgres`) instances.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{
    db_service_log_path, normalize_db_name, postgres_data_dir, postgres_socket_dir,
    postgres_socket_file, runtime_install_dir, DbEngine, LogRotationPolicy, Project,
    RunningDbInstance, RuntimeKind,
};

use crate::config::DaemonConfig;
use crate::process::{
    open_log_stdio, remove_file_if_exists, stop_all_processes, ManagedProcess,
    DEFAULT_STOP_GRACE_PERIOD,
};
use crate::recovery::{tracked_pid_path, write_tracked_pid_file, TrackedProcessRecord};
use crate::supervisor::SupervisorError;

/// Maximum time to wait for a newly spawned `postgres` process to accept connections.
const PG_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Poll interval while waiting for `postgres` to open its Unix socket and TCP port.
const PG_READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// TCP connect timeout used during loopback readiness probing.
const PG_TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(100);

/// Graceful stop timeout for `postgres` fast shutdown (`SIGINT`) to flush checkpoints cleanly.
const PG_STOP_GRACE_PERIOD: Duration = Duration::from_secs(5);

/// Default superuser role created by `initdb` with local trust authentication.
const PG_SUPERUSER: &str = "postgres";

/// Default maintenance database queried when checking or creating project databases.
const PG_MAINTENANCE_DB: &str = "postgres";

/// Live state of one supervised shared PostgreSQL version server process.
struct ManagedPostgresInstance {
    process: ManagedProcess,
    socket_dir: PathBuf,
    port: u16,
}

/// Supervises one shared `postgres` server process per active PostgreSQL version.
#[derive(Default)]
pub struct PostgresSupervisor {
    instances: BTreeMap<String, ManagedPostgresInstance>,
}

impl PostgresSupervisor {
    /// Creates an idle [`PostgresSupervisor`] with no running PostgreSQL processes.
    pub fn new() -> Self {
        Self {
            instances: BTreeMap::new(),
        }
    }

    /// Returns the OS process ID of the running PostgreSQL `version` instance, if active.
    pub fn pid(&self, version: &str) -> Option<u32> {
        self.instances
            .get(version)
            .map(|instance| instance.process.id())
    }

    /// Returns the bound loopback TCP port of the running PostgreSQL `version` instance, if active.
    pub fn port(&self, version: &str) -> Option<u16> {
        self.instances.get(version).map(|instance| instance.port)
    }

    /// Returns the Unix socket directory of the running PostgreSQL `version` instance, if active.
    pub fn socket_dir(&self, version: &str) -> Option<&Path> {
        self.instances
            .get(version)
            .map(|instance| instance.socket_dir.as_path())
    }

    /// Returns snapshots of all currently running PostgreSQL instances.
    pub fn running_instances(&self) -> Vec<RunningDbInstance> {
        self.instances
            .iter()
            .map(|(version, instance)| RunningDbInstance {
                engine: DbEngine::Postgresql,
                version: version.clone(),
                host: "127.0.0.1".to_string(),
                port: instance.port,
                socket: Some(instance.socket_dir.clone()),
                username: PG_SUPERUSER.to_string(),
            })
            .collect()
    }

    /// Restarts the running PostgreSQL `version` instance on `port` if it is currently active.
    ///
    /// Returns `Ok(true)` if an active instance was restarted, or `Ok(false)` if no instance was
    /// running.
    pub fn restart_if_running(
        &mut self,
        config: &DaemonConfig,
        version: &str,
        port: u16,
    ) -> Result<bool, SupervisorError> {
        let key = version.to_string();

        let Some(mut existing) = self.instances.remove(&key) else {
            return Ok(false);
        };

        let was_alive = existing.process.is_alive();
        existing.process.stop(DEFAULT_STOP_GRACE_PERIOD);

        if !was_alive {
            return Ok(false);
        }

        self.ensure_instance_running(config, version, port)?;
        Ok(true)
    }

    /// Ensures the shared `postgres` server for `version` is initialized and running on `port`,
    /// auto-creates the project's database via `psql`, and returns the Unix socket directory.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if the PostgreSQL runtime is missing, `initdb` fails,
    /// spawning or readiness checks fail, or auto-creating the project database fails.
    pub fn ensure_project_database(
        &mut self,
        config: &DaemonConfig,
        project: &Project,
        version: &str,
        port: u16,
    ) -> Result<PathBuf, SupervisorError> {
        let (psql_binary, socket_dir) = self.ensure_instance_running(config, version, port)?;

        if let Some(db_name) = project.effective_db_name() {
            ensure_database_exists(&psql_binary, &socket_dir, port, version, &db_name)?;
        }

        Ok(socket_dir)
    }

    /// Explicitly drops `db_name` (`DROP DATABASE IF EXISTS`) from the PostgreSQL `version` server.
    ///
    /// If the instance is not running and its `PGDATA` directory has never been initialized,
    /// returns `Ok(false)` without running `initdb` or starting `postgres`. Otherwise starts the
    /// server temporarily if needed and executes `DROP DATABASE IF EXISTS`. Callers should invoke
    /// [`Self::prune_unused`] afterward to stop any temporarily started server.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] if `db_name` is invalid, the runtime is missing, starting
    /// `postgres` fails, or `psql` fails to drop the database.
    pub fn drop_database(
        &mut self,
        config: &DaemonConfig,
        version: &str,
        port: u16,
        db_name: &str,
    ) -> Result<bool, SupervisorError> {
        let safe_db_name = normalize_db_name(db_name)?;
        let run_dir = config.run_dir();
        let socket_file = postgres_socket_file(&run_dir, version, port);
        let is_running = self
            .instances
            .get_mut(version)
            .is_some_and(|existing| existing.process.is_alive() && socket_file.exists());

        if !is_running {
            let data_dir = postgres_data_dir(&config.phlox_dir, version);

            if is_datadir_uninitialized(&data_dir)? {
                return Ok(false);
            }
        }

        let (psql_binary, socket_dir) = self.ensure_instance_running(config, version, port)?;

        drop_database_if_exists(&psql_binary, &socket_dir, port, version, &safe_db_name)?;

        Ok(true)
    }

    /// Ensures the shared `postgres` daemon for `version` is initialized and running, returning
    /// `(psql_binary, socket_dir)`.
    fn ensure_instance_running(
        &mut self,
        config: &DaemonConfig,
        version: &str,
        port: u16,
    ) -> Result<(PathBuf, PathBuf), SupervisorError> {
        let install_dir = runtime_install_dir(
            &config.runtimes_dir,
            RuntimeKind::Postgres.as_str(),
            version,
        );
        let server_binary =
            resolve_postgres_binary(&install_dir, version, "bin/postgres", "server")?;
        let initdb_binary = resolve_postgres_binary(&install_dir, version, "bin/initdb", "initdb")?;
        let psql_binary = resolve_postgres_binary(&install_dir, version, "bin/psql", "client")?;

        let run_dir = config.run_dir();
        let socket_dir = postgres_socket_dir(&run_dir, version);
        let socket_file = postgres_socket_file(&run_dir, version, port);
        let key = version.to_string();

        let already_running = if let Some(existing) = self.instances.get_mut(&key) {
            if existing.process.is_alive() && existing.port == port && socket_file.exists() {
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
            let data_dir = postgres_data_dir(&config.phlox_dir, version);

            fs::create_dir_all(&data_dir).map_err(|source| SupervisorError::Io {
                path: data_dir.clone(),
                source,
            })?;

            fs::create_dir_all(&socket_dir).map_err(|source| SupervisorError::Io {
                path: socket_dir.clone(),
                source,
            })?;

            if is_datadir_uninitialized(&data_dir)? {
                initialize_pgdata(&initdb_binary, version, &data_dir)?;
            }

            let socket_lock_file = PathBuf::from(format!("{}.lock", socket_file.display()));
            let pid_file = data_dir.join("postmaster.pid");
            let log_path = db_service_log_path(&config.phlox_dir, "postgres", version);
            let (stdout_stdio, stderr_stdio) =
                open_log_stdio(&log_path, LogRotationPolicy::default()).map_err(|source| {
                    SupervisorError::Io {
                        path: log_path.clone(),
                        source,
                    }
                })?;

            remove_file_if_exists(&socket_file);
            remove_file_if_exists(&socket_lock_file);

            let service_label = format!("PostgreSQL {version}");
            let tracked_pid = tracked_pid_path(&run_dir, &format!("postgres-{version}"));
            let child = Command::new(&server_binary)
                .arg("-D")
                .arg(&data_dir)
                .arg("-h")
                .arg("127.0.0.1")
                .arg("-p")
                .arg(port.to_string())
                .arg("-k")
                .arg(&socket_dir)
                .stdin(Stdio::null())
                .stdout(stdout_stdio)
                .stderr(stderr_stdio)
                .spawn()
                .map_err(|source| SupervisorError::Spawn {
                    service: service_label.clone(),
                    binary: server_binary.clone(),
                    source,
                })?;

            let record = TrackedProcessRecord::new(
                child.id(),
                format!("postgres-{version}"),
                server_binary,
                vec![
                    data_dir.display().to_string(),
                    socket_dir.display().to_string(),
                ],
                libc::SIGINT,
            );
            let _ = write_tracked_pid_file(&tracked_pid, &record);

            // Use SIGINT (PostgreSQL Fast Shutdown) so clean checkpoints flush immediately without
            // hanging on idle client connections.
            let mut process = ManagedProcess::new(
                service_label,
                child,
                vec![socket_file.clone(), socket_lock_file, pid_file, tracked_pid],
            )
            .with_stop_signal(libc::SIGINT);

            let tcp_addr: SocketAddr = ([127, 0, 0, 1], port).into();

            if let Err(err) = wait_for_postgres_ready(&mut process, &socket_file, tcp_addr) {
                process.stop(DEFAULT_STOP_GRACE_PERIOD);
                return Err(err);
            }

            self.instances.insert(
                key,
                ManagedPostgresInstance {
                    process,
                    socket_dir: socket_dir.clone(),
                    port,
                },
            );
        }

        Ok((psql_binary, socket_dir))
    }

    /// Stops any running PostgreSQL instance that has zero active projects referencing it.
    pub fn prune_unused(&mut self, active_projects: &BTreeMap<i64, Project>) {
        let needed: BTreeSet<String> = active_projects
            .values()
            .filter_map(project_postgres_version)
            .collect();

        let unused: Vec<String> = self
            .instances
            .keys()
            .filter(|version| !needed.contains(*version))
            .cloned()
            .collect();

        let mut to_stop = Vec::new();

        for version in unused {
            if let Some(instance) = self.instances.remove(&version) {
                to_stop.push(instance.process);
            }
        }

        stop_all_processes(to_stop, PG_STOP_GRACE_PERIOD);
    }

    /// Removes any tracked PostgreSQL processes that have exited unexpectedly.
    pub fn reap_exited(&mut self) {
        let dead: Vec<String> = self
            .instances
            .iter_mut()
            .filter_map(|(version, instance)| {
                (!instance.process.is_alive()).then(|| version.clone())
            })
            .collect();

        for version in dead {
            self.instances.remove(&version);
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

/// Extracts the PostgreSQL version string when `project` is configured with PostgreSQL.
pub fn project_postgres_version(project: &Project) -> Option<String> {
    let engine = project.parsed_db_engine()?;

    if !engine.is_postgres() {
        return None;
    }

    let version = project
        .db_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())?;

    Some(version.to_string())
}

/// Resolves a required PostgreSQL executable (`bin/postgres`, `bin/initdb`, `bin/psql`) inside `install_dir`.
fn resolve_postgres_binary(
    install_dir: &Path,
    version: &str,
    rel_path: &str,
    role: &str,
) -> Result<PathBuf, SupervisorError> {
    let path = install_dir.join(rel_path);

    if path.is_file() {
        return Ok(path);
    }

    Err(SupervisorError::MissingRuntime {
        runtime: format!("PostgreSQL {version} {role}"),
        expected_dir: install_dir.to_path_buf(),
    })
}

/// Returns `true` when `data_dir` does not yet contain initialized PostgreSQL cluster files.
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

/// Performs first-time cluster initialization via `initdb` with `postgres` superuser and local trust auth.
fn initialize_pgdata(
    initdb_binary: &Path,
    version: &str,
    data_dir: &Path,
) -> Result<(), SupervisorError> {
    let service_label = format!("PostgreSQL {version} initdb");

    let output = Command::new(initdb_binary)
        .arg("-D")
        .arg(data_dir)
        .arg("-U")
        .arg(PG_SUPERUSER)
        .arg("--auth=trust")
        .arg("--no-sync")
        .stdin(Stdio::null())
        .output()
        .map_err(|source| SupervisorError::Spawn {
            service: service_label.clone(),
            binary: initdb_binary.to_path_buf(),
            source,
        })?;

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

/// Idempotently creates `"<db_name>"` via `psql` over the instance's Unix socket directory.
///
/// Queries `pg_database` first because PostgreSQL does not support `CREATE DATABASE IF NOT EXISTS`.
fn ensure_database_exists(
    psql_binary: &Path,
    socket_dir: &Path,
    port: u16,
    version: &str,
    db_name: &str,
) -> Result<(), SupervisorError> {
    let service_label = format!("PostgreSQL {version} psql");
    let check_sql = format!("SELECT 1 FROM pg_database WHERE datname = '{db_name}';");

    let check_output = Command::new(psql_binary)
        .arg("-X")
        .arg("-w")
        .arg("-h")
        .arg(socket_dir)
        .arg("-p")
        .arg(port.to_string())
        .arg("-U")
        .arg(PG_SUPERUSER)
        .arg("-d")
        .arg(PG_MAINTENANCE_DB)
        .arg("-tAc")
        .arg(&check_sql)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| SupervisorError::Spawn {
            service: service_label.clone(),
            binary: psql_binary.to_path_buf(),
            source,
        })?;

    if !check_output.status.success() {
        let stderr = String::from_utf8_lossy(&check_output.stderr)
            .trim()
            .to_string();

        return Err(SupervisorError::DatabaseCommandFailed {
            service: service_label,
            detail: if stderr.is_empty() {
                format!(
                    "failed to query pg_database for `{db_name}` ({})",
                    check_output.status
                )
            } else {
                format!(
                    "failed to query pg_database for `{db_name}` ({}): {stderr}",
                    check_output.status
                )
            },
        });
    }

    if String::from_utf8_lossy(&check_output.stdout).trim() == "1" {
        return Ok(());
    }

    let create_sql = format!("CREATE DATABASE \"{db_name}\";");

    let create_output = Command::new(psql_binary)
        .arg("-X")
        .arg("-w")
        .arg("-h")
        .arg(socket_dir)
        .arg("-p")
        .arg(port.to_string())
        .arg("-U")
        .arg(PG_SUPERUSER)
        .arg("-d")
        .arg(PG_MAINTENANCE_DB)
        .arg("-v")
        .arg("ON_ERROR_STOP=1")
        .arg("-c")
        .arg(&create_sql)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| SupervisorError::Spawn {
            service: service_label.clone(),
            binary: psql_binary.to_path_buf(),
            source,
        })?;

    if create_output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&create_output.stderr)
        .trim()
        .to_string();

    Err(SupervisorError::DatabaseCommandFailed {
        service: service_label,
        detail: if stderr.is_empty() {
            format!(
                "failed to create database `{db_name}` ({})",
                create_output.status
            )
        } else {
            format!(
                "failed to create database `{db_name}` ({}): {stderr}",
                create_output.status
            )
        },
    })
}

/// Runs `DROP DATABASE IF EXISTS "<db_name>";` via `psql` over the instance's Unix socket directory.
fn drop_database_if_exists(
    psql_binary: &Path,
    socket_dir: &Path,
    port: u16,
    version: &str,
    db_name: &str,
) -> Result<(), SupervisorError> {
    let service_label = format!("PostgreSQL {version} psql");
    let drop_sql = format!("DROP DATABASE IF EXISTS \"{db_name}\";");

    let output = Command::new(psql_binary)
        .arg("-X")
        .arg("-w")
        .arg("-h")
        .arg(socket_dir)
        .arg("-p")
        .arg(port.to_string())
        .arg("-U")
        .arg(PG_SUPERUSER)
        .arg("-d")
        .arg(PG_MAINTENANCE_DB)
        .arg("-v")
        .arg("ON_ERROR_STOP=1")
        .arg("-c")
        .arg(&drop_sql)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| SupervisorError::Spawn {
            service: service_label.clone(),
            binary: psql_binary.to_path_buf(),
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

/// Waits until both the PostgreSQL Unix socket file and TCP port accept connections or `process` exits.
fn wait_for_postgres_ready(
    process: &mut ManagedProcess,
    socket_file: &Path,
    tcp_addr: SocketAddr,
) -> Result<(), SupervisorError> {
    let deadline = Instant::now() + PG_READY_TIMEOUT;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = process.try_wait() {
            return Err(SupervisorError::ExitedEarly {
                service: process.label().to_string(),
                status: status.to_string(),
            });
        }

        let socket_ready = socket_file.exists() && UnixStream::connect(socket_file).is_ok();
        let tcp_ready = TcpStream::connect_timeout(&tcp_addr, PG_TCP_PROBE_TIMEOUT).is_ok();

        if socket_ready && tcp_ready {
            return Ok(());
        }

        thread::sleep(PG_READY_POLL_INTERVAL);
    }

    Err(SupervisorError::ReadyTimeout {
        service: process.label().to_string(),
        detail: format!(
            "socket {} and TCP port {} did not both become connectable",
            socket_file.display(),
            tcp_addr
        ),
    })
}
