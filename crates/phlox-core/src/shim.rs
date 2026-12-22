//! Standalone CLI shim project resolution, command planning, host fallback, and installation.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};
use thiserror::Error;

use crate::auxiliary::DEFAULT_VALKEY_PORT;
use crate::error::CoreError;
use crate::paths::{
    bin_dir_from_phlox_dir, composer_version_phar_path, db_socket_path,
    php_ini_path_from_phlox_dir, postgres_socket_dir, resolve_phlox_dir, run_dir_from_phlox_dir,
    runtime_install_dir, valkey_conf_path, valkey_pid_path, DB_FILE_NAME, PHLOX_DB_ENV,
    PHLOX_RUNTIMES_ENV, RUNTIMES_DIR_NAME,
};
use crate::project::{DbEngine, Project};

/// Environment variable override selecting which shim tool to dispatch (primarily for testing).
pub const PHLOX_SHIM_TOOL_ENV: &str = "PHLOX_SHIM_TOOL";

/// Leading CLI flag prefix selecting which shim tool to dispatch (primarily for testing).
pub const PHLOX_SHIM_TOOL_FLAG_PREFIX: &str = "--phlox-shim-tool=";

/// Short busy timeout used by read-only shim connections so they never stall CLI commands.
const SHIM_SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// Default MySQL/MariaDB username injected by the `mysql` shim unless overridden.
const DEFAULT_MYSQL_USER: &str = "root";

/// Default PostgreSQL username injected by the `psql` shim unless overridden.
const DEFAULT_POSTGRES_USER: &str = "postgres";

/// Default PostgreSQL TCP host used when a Unix socket directory is not yet provisioned.
const DEFAULT_LOOPBACK_HOST: &str = "127.0.0.1";

/// Supported CLI tools dispatched by the multi-call `phlox-shim` binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShimTool {
    /// Project-scoped PHP CLI binary (`php`).
    Php,
    /// Managed Composer PHAR executed through the project's PHP runtime (`composer`).
    Composer,
    /// Project-scoped MySQL/MariaDB client (`mysql`).
    Mysql,
    /// Project-scoped PostgreSQL client (`psql`).
    Psql,
    /// Global Valkey CLI (`valkey-cli`) targeting the active Phlox Valkey port when running.
    ValkeyCli,
    /// Redis CLI compatibility shim (`redis-cli`) targeting active Phlox Valkey when running.
    RedisCli,
}

impl ShimTool {
    /// All CLI shim tools installed into `~/.phlox/bin`.
    pub const ALL: [Self; 6] = [
        Self::Php,
        Self::Composer,
        Self::Mysql,
        Self::Psql,
        Self::ValkeyCli,
        Self::RedisCli,
    ];

    /// Returns the canonical command basename for this shim tool.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Php => "php",
            Self::Composer => "composer",
            Self::Mysql => "mysql",
            Self::Psql => "psql",
            Self::ValkeyCli => "valkey-cli",
            Self::RedisCli => "redis-cli",
        }
    }

    /// Parses a tool basename (`"php"`, `"composer"`, `"mysql"`, `"psql"`, `"valkey-cli"`, `"redis-cli"`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "php" => Some(Self::Php),
            "composer" => Some(Self::Composer),
            "mysql" => Some(Self::Mysql),
            "psql" => Some(Self::Psql),
            "valkey-cli" => Some(Self::ValkeyCli),
            "redis-cli" => Some(Self::RedisCli),
            _ => None,
        }
    }

    /// Resolves a [`ShimTool`] from the executable basename of `argv[0]`.
    pub fn from_argv0(argv0: &OsStr) -> Option<Self> {
        let file_name = Path::new(argv0).file_name()?.to_str()?;

        Self::from_name(file_name)
    }
}

impl std::fmt::Display for ShimTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolved command invocation produced by the shim planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimExecutionPlan {
    /// Target executable path to run.
    pub program: PathBuf,
    /// Full argument vector to pass to `program` (excluding `argv[0]`).
    pub args: Vec<OsString>,
    /// Additional environment variables to set before executing `program`.
    pub env: Vec<(OsString, OsString)>,
}

/// Injectable execution environment used to resolve CLI shim invocations without global state.
#[derive(Debug, Clone)]
pub struct ShimContext {
    /// Effective Phlox data directory (`~/.phlox`, or `PHLOX_DATA_DIR` / `PHLOX_HOME`).
    pub phlox_dir: PathBuf,
    /// SQLite project registry database path (`~/.phlox/phlox.db`, or `PHLOX_DB_PATH`).
    pub db_path: PathBuf,
    /// Extracted runtimes root directory (`~/.phlox/runtimes`, or `PHLOX_RUNTIMES_DIR`).
    pub runtimes_dir: PathBuf,
    /// Current working directory used to match registered project roots.
    pub cwd: PathBuf,
    /// Effective `PATH` environment variable for host fallback lookups.
    pub path_env: Option<OsString>,
    /// Path to the currently running `phlox-shim` binary for anti-recursion filtering.
    pub current_exe: Option<PathBuf>,
    /// Relevant inherited environment variables (such as `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE`).
    pub existing_env: BTreeMap<String, OsString>,
}

impl ShimContext {
    /// Builds a [`ShimContext`] from the current process environment and working directory.
    ///
    /// # Errors
    ///
    /// Returns [`ShimError`] if the Phlox home directory or current working directory cannot
    /// be determined.
    pub fn from_env() -> Result<Self, ShimError> {
        let phlox_dir = resolve_phlox_dir(None)?;
        let db_path = std::env::var_os(PHLOX_DB_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| phlox_dir.join(DB_FILE_NAME));
        let runtimes_dir = std::env::var_os(PHLOX_RUNTIMES_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| phlox_dir.join(RUNTIMES_DIR_NAME));
        let cwd = std::env::current_dir().map_err(ShimError::CurrentDir)?;
        let path_env = std::env::var_os("PATH");
        let current_exe = std::env::current_exe().ok();

        let mut existing_env = BTreeMap::new();

        for key in ["PGHOST", "PGPORT", "PGUSER", "PGDATABASE"] {
            if let Some(value) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                existing_env.insert(key.to_string(), value);
            }
        }

        Ok(Self {
            phlox_dir,
            db_path,
            runtimes_dir,
            cwd,
            path_env,
            current_exe,
            existing_env,
        })
    }
}

/// Errors returned during CLI shim resolution, host fallback, or installation.
#[derive(Debug, Error)]
pub enum ShimError {
    /// Resolving default Phlox paths failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Reading the current working directory failed.
    #[error("failed to determine current working directory: {0}")]
    CurrentDir(#[source] io::Error),

    /// Querying the SQLite project registry in read-only mode failed.
    #[error("failed to read Phlox project registry at {path}: {source}")]
    RegistryRead {
        /// Database file path that failed to open or query.
        path: PathBuf,
        /// Underlying SQLite error.
        #[source]
        source: rusqlite::Error,
    },

    /// A matched project references a Phlox runtime binary that is not installed on disk.
    #[error(
        "Phlox runtime `{runtime}` for project `{project}` is not installed (expected under {expected_dir})"
    )]
    MissingRuntime {
        /// Matched project display name.
        project: String,
        /// Human-readable runtime description (e.g. `"PHP 8.4.23"`).
        runtime: String,
        /// Expected runtime installation directory.
        expected_dir: PathBuf,
    },

    /// Host fallback could not find an executable binary on `PATH` outside `~/.phlox/bin`.
    #[error("phlox-shim: `{tool}` not found on host PATH (outside ~/.phlox/bin)")]
    HostBinaryNotFound {
        /// Tool basename that was searched on `PATH`.
        tool: String,
    },

    /// The supplied shim binary path for installation does not exist or is not a file.
    #[error("phlox-shim binary not found at {0}")]
    MissingShimBinary(PathBuf),

    /// Filesystem I/O failed while installing or removing shim symlinks.
    #[error("shim filesystem error at {path}: {source}")]
    Io {
        /// Path associated with the failed filesystem operation.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Reads all registered projects from `db_path` in lightweight read-only mode.
///
/// Works even when `phlox` and `phloxd` are stopped. If `db_path` does not exist yet or
/// has not been initialized with a `projects` table, returns `Ok(Vec::new())` without
/// creating or modifying any files on disk.
///
/// # Errors
///
/// Returns [`ShimError::RegistryRead`] if `db_path` exists but cannot be opened or queried.
pub fn load_projects_readonly(db_path: &Path) -> Result<Vec<Project>, ShimError> {
    if !db_path.is_file() {
        return Ok(Vec::new());
    }

    let conn = open_readonly_connection(db_path)?;
    let query_result = query_projects_from_connection(&conn);

    match query_result {
        Ok(projects) => Ok(projects),
        Err(err) if is_missing_table_error(&err) => Ok(Vec::new()),
        Err(source) => Err(ShimError::RegistryRead {
            path: db_path.to_path_buf(),
            source,
        }),
    }
}

/// Looks up the persisted loopback TCP port for `(engine, version)` in read-only mode.
///
/// Returns `Ok(None)` when the database file does not exist, the `database_instances`
/// table is absent, or no port has been allocated yet for `(engine, version)`.
///
/// # Errors
///
/// Returns [`ShimError::RegistryRead`] if `db_path` exists and an unexpected SQLite error occurs.
pub fn lookup_db_port_readonly(
    db_path: &Path,
    engine: DbEngine,
    version: &str,
) -> Result<Option<u16>, ShimError> {
    if !db_path.is_file() {
        return Ok(None);
    }

    let conn = open_readonly_connection(db_path)?;
    let result = conn
        .query_row(
            "SELECT port FROM database_instances WHERE engine = ?1 AND version = ?2",
            params![engine.as_str(), version.trim()],
            |row| row.get::<_, u16>(0),
        )
        .optional();

    match result {
        Ok(port) => Ok(port),
        Err(err) if is_missing_table_error(&err) => Ok(None),
        Err(source) => Err(ShimError::RegistryRead {
            path: db_path.to_path_buf(),
            source,
        }),
    }
}

/// Canonicalizes `path` via `fs::canonicalize`, falling back gracefully to lexical normalization
/// when the path does not exist or resides on an unmounted/disconnected drive.
pub fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }

    normalize_path_lexically(path)
}

/// Selects the registered project whose canonical root is the longest component-wise prefix of `cwd`.
///
/// Matches both the project root itself and any nested subdirectory (such as `public/` or
/// `app/Http/`), resolving symlinks on both `cwd` and registered project roots.
pub fn match_project_for_dir<'a>(cwd: &Path, projects: &'a [Project]) -> Option<&'a Project> {
    let canonical_cwd = canonicalize_best_effort(cwd);
    let mut best_match: Option<(usize, usize, i64, &'a Project)> = None;

    for project in projects {
        let canonical_root = canonicalize_best_effort(&project.root_path);

        if !canonical_cwd.starts_with(&canonical_root) {
            continue;
        }

        let component_depth = canonical_root.components().count();
        let raw_len = canonical_root.as_os_str().len();
        let is_better = match best_match {
            None => true,
            Some((best_depth, best_len, best_id, _)) => {
                (component_depth, raw_len, std::cmp::Reverse(project.id))
                    > (best_depth, best_len, std::cmp::Reverse(best_id))
            }
        };

        if is_better {
            best_match = Some((component_depth, raw_len, project.id, project));
        }
    }

    best_match.map(|(_, _, _, project)| project)
}

/// Loads registered projects in read-only mode from `db_path` and returns the longest-prefix
/// project matching `cwd`, if any.
///
/// # Errors
///
/// Returns [`ShimError::RegistryRead`] if the registry database exists but cannot be read.
pub fn resolve_project_for_dir(db_path: &Path, cwd: &Path) -> Result<Option<Project>, ShimError> {
    let projects = load_projects_readonly(db_path)?;

    Ok(match_project_for_dir(cwd, &projects).cloned())
}

/// Resolves the executable, arguments, and environment variables for a CLI shim invocation.
///
/// # Errors
///
/// Returns [`ShimError`] if reading the project registry fails, a matched project's required
/// runtime binary is missing, or host fallback cannot locate the requested binary on `PATH`.
pub fn resolve_shim_execution(
    tool: ShimTool,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    if matches!(tool, ShimTool::ValkeyCli | ShimTool::RedisCli) {
        return plan_valkey_cli(tool, user_args, ctx);
    }

    let matched_project = resolve_project_for_dir(&ctx.db_path, &ctx.cwd)?;

    let Some(project) = matched_project else {
        return resolve_host_plan(tool, user_args, ctx);
    };

    match tool {
        ShimTool::Php => plan_php(&project, user_args, ctx),
        ShimTool::Composer => plan_composer(&project, user_args, ctx),
        ShimTool::Mysql => plan_mysql(&project, user_args, ctx),
        ShimTool::Psql => plan_psql(&project, user_args, ctx),
        ShimTool::ValkeyCli | ShimTool::RedisCli => unreachable!(),
    }
}

/// Searches `path_env` for an executable named `tool_name` while skipping `excluded_dirs`
/// and `excluded_executables` (both raw and canonicalized) to prevent infinite shim recursion.
pub fn find_host_binary(
    tool_name: &str,
    path_env: Option<&OsStr>,
    excluded_dirs: &[PathBuf],
    excluded_executables: &[PathBuf],
) -> Option<PathBuf> {
    let raw_path = path_env?;
    let normalized_excluded_dirs: Vec<PathBuf> = excluded_dirs
        .iter()
        .flat_map(|dir| {
            let mut entries = vec![normalize_path_lexically(dir)];

            if let Ok(canonical) = fs::canonicalize(dir) {
                entries.push(canonical);
            }

            entries
        })
        .collect();
    let normalized_excluded_exes: Vec<PathBuf> = excluded_executables
        .iter()
        .flat_map(|exe| {
            let mut entries = vec![normalize_path_lexically(exe)];

            if let Ok(canonical) = fs::canonicalize(exe) {
                entries.push(canonical);
            }

            entries
        })
        .collect();

    for dir in std::env::split_paths(raw_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }

        if is_dir_excluded(&dir, &normalized_excluded_dirs) {
            continue;
        }

        let candidate = dir.join(tool_name);

        if !is_executable_file(&candidate) {
            continue;
        }

        if is_executable_excluded(
            &candidate,
            &normalized_excluded_dirs,
            &normalized_excluded_exes,
        ) {
            continue;
        }

        return Some(candidate);
    }

    None
}

/// Installs `php`, `composer`, `mysql`, and `psql` symlinks in `bin_dir` pointing to `shim_binary`.
///
/// Creates `bin_dir` if it does not exist and atomically replaces any existing entries for the
/// four managed shim names so repeated installations are idempotent.
///
/// # Errors
///
/// Returns [`ShimError::MissingShimBinary`] if `shim_binary` does not exist or is not a file,
/// or [`ShimError::Io`] if directory creation or symlink installation fails.
pub fn install_shims(shim_binary: &Path, bin_dir: &Path) -> Result<Vec<PathBuf>, ShimError> {
    if !shim_binary.is_file() {
        return Err(ShimError::MissingShimBinary(shim_binary.to_path_buf()));
    }

    let canonical_shim = fs::canonicalize(shim_binary).map_err(|source| ShimError::Io {
        path: shim_binary.to_path_buf(),
        source,
    })?;

    fs::create_dir_all(bin_dir).map_err(|source| ShimError::Io {
        path: bin_dir.to_path_buf(),
        source,
    })?;

    let mut installed = Vec::with_capacity(ShimTool::ALL.len());

    for tool in ShimTool::ALL {
        let link_path = bin_dir.join(tool.as_str());

        if fs::symlink_metadata(&link_path).is_ok() {
            fs::remove_file(&link_path).map_err(|source| ShimError::Io {
                path: link_path.clone(),
                source,
            })?;
        }

        create_shim_link(&canonical_shim, &link_path)?;
        installed.push(link_path);
    }

    Ok(installed)
}

/// Installs `php`, `composer`, `mysql`, and `psql` symlinks into `<phlox_dir>/bin`.
///
/// # Errors
///
/// Returns [`ShimError`] if `shim_binary` is missing or symlink creation fails.
pub fn install_shims_for_phlox_dir(
    shim_binary: &Path,
    phlox_dir: &Path,
) -> Result<Vec<PathBuf>, ShimError> {
    install_shims(shim_binary, &bin_dir_from_phlox_dir(phlox_dir))
}

/// Returns `true` if all four CLI shims (`php`, `composer`, `mysql`, `psql`) exist under
/// `<phlox_dir>/bin`.
pub fn are_shims_installed(phlox_dir: &Path) -> bool {
    let bin_dir = bin_dir_from_phlox_dir(phlox_dir);

    ShimTool::ALL
        .iter()
        .all(|tool| bin_dir.join(tool.as_str()).is_file())
}

/// Builds the execution plan for `php` inside a matched Phlox project.
fn plan_php(
    project: &Project,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    let php_bin = find_php_binary(&ctx.runtimes_dir, &project.php_version, &project.name)?;
    let mut args = build_php_prefix_args(project, user_args, ctx);

    args.extend(user_args.iter().cloned());

    Ok(ShimExecutionPlan {
        program: php_bin,
        args,
        env: Vec::new(),
    })
}

/// Builds the execution plan for `composer` inside a matched Phlox project.
fn plan_composer(
    project: &Project,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    let Some(composer_version) = project
        .composer_version
        .as_deref()
        .map(str::trim)
        .filter(|version| !version.is_empty())
    else {
        return resolve_host_plan(ShimTool::Composer, user_args, ctx);
    };

    let phar_path = composer_version_phar_path(&ctx.runtimes_dir, composer_version);

    if !phar_path.is_file() {
        return Err(ShimError::MissingRuntime {
            project: project.name.clone(),
            runtime: format!("Composer {composer_version}"),
            expected_dir: runtime_install_dir(&ctx.runtimes_dir, "composer", composer_version),
        });
    }

    let php_bin = find_php_binary(&ctx.runtimes_dir, &project.php_version, &project.name)?;
    let mut args = build_php_prefix_args(project, &[], ctx);

    args.push(phar_path.into_os_string());
    args.extend(user_args.iter().cloned());

    Ok(ShimExecutionPlan {
        program: php_bin,
        args,
        env: Vec::new(),
    })
}

/// Builds the execution plan for `mysql` inside a matched Phlox project, falling back to host
/// `mysql` when the project does not use MySQL or MariaDB.
fn plan_mysql(
    project: &Project,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    let Some((engine, version)) = project_mysql_family_config(project) else {
        return resolve_host_plan(ShimTool::Mysql, user_args, ctx);
    };

    let client_bin = find_mysql_client_binary(&ctx.runtimes_dir, engine, &version, &project.name)?;
    let mut args = Vec::new();

    if !user_overrides_mysql_connection(user_args) {
        let run_dir = run_dir_from_phlox_dir(&ctx.phlox_dir);
        let socket_path = db_socket_path(&run_dir, engine.as_str(), &version);

        if socket_path.exists() {
            args.push(OsString::from(format!(
                "--socket={}",
                socket_path.display()
            )));
        } else if let Some(port) = lookup_db_port_readonly(&ctx.db_path, engine, &version)? {
            args.push(OsString::from(format!("--host={DEFAULT_LOOPBACK_HOST}")));
            args.push(OsString::from(format!("--port={port}")));
        } else {
            args.push(OsString::from(format!(
                "--socket={}",
                socket_path.display()
            )));
        }
    }

    if !user_overrides_mysql_user(user_args) {
        args.push(OsString::from("-u"));
        args.push(OsString::from(DEFAULT_MYSQL_USER));
    }

    args.extend(user_args.iter().cloned());

    Ok(ShimExecutionPlan {
        program: client_bin,
        args,
        env: Vec::new(),
    })
}

/// Builds the execution plan for `psql` inside a matched Phlox project, falling back to host
/// `psql` when the project does not use PostgreSQL.
fn plan_psql(
    project: &Project,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    let Some(version) = project_postgres_version(project) else {
        return resolve_host_plan(ShimTool::Psql, user_args, ctx);
    };

    let psql_bin = find_psql_binary(&ctx.runtimes_dir, &version, &project.name)?;
    let run_dir = run_dir_from_phlox_dir(&ctx.phlox_dir);
    let socket_dir = postgres_socket_dir(&run_dir, &version);
    let mut env = Vec::new();

    if !ctx.existing_env.contains_key("PGHOST") {
        let host_value = if socket_dir.is_dir() {
            socket_dir.into_os_string()
        } else {
            OsString::from(DEFAULT_LOOPBACK_HOST)
        };

        env.push((OsString::from("PGHOST"), host_value));
    }

    if !ctx.existing_env.contains_key("PGPORT") {
        if let Some(port) = lookup_db_port_readonly(&ctx.db_path, DbEngine::Postgresql, &version)? {
            env.push((OsString::from("PGPORT"), OsString::from(port.to_string())));
        }
    }

    if !ctx.existing_env.contains_key("PGUSER") {
        env.push((
            OsString::from("PGUSER"),
            OsString::from(DEFAULT_POSTGRES_USER),
        ));
    }

    if !ctx.existing_env.contains_key("PGDATABASE") {
        if let Some(db_name) = project.effective_db_name() {
            env.push((OsString::from("PGDATABASE"), OsString::from(db_name)));
        }
    }

    Ok(ShimExecutionPlan {
        program: psql_bin,
        args: user_args.to_vec(),
        env,
    })
}

/// Plans a `valkey-cli` or `redis-cli` invocation targeting Phlox Valkey when running, or host fallback otherwise.
fn plan_valkey_cli(
    tool: ShimTool,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    if is_phlox_valkey_running(&ctx.phlox_dir) {
        if let Some(program) = discover_installed_valkey_cli(&ctx.runtimes_dir) {
            let port = read_active_valkey_port(&ctx.phlox_dir);
            let mut args = Vec::with_capacity(user_args.len() + 4);

            if !user_overrides_valkey_endpoint(user_args) {
                args.push(OsString::from("-h"));
                args.push(OsString::from(DEFAULT_LOOPBACK_HOST));
                args.push(OsString::from("-p"));
                args.push(OsString::from(port.to_string()));
            }

            args.extend(user_args.iter().cloned());

            return Ok(ShimExecutionPlan {
                program,
                args,
                env: Vec::new(),
            });
        }
    }

    resolve_host_plan(tool, user_args, ctx)
}

/// Returns `true` when Phlox's managed Valkey PID file points to a currently live process.
fn is_phlox_valkey_running(phlox_dir: &Path) -> bool {
    let pid_path = valkey_pid_path(&run_dir_from_phlox_dir(phlox_dir));
    let Ok(raw) = fs::read_to_string(pid_path) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return false;
    };
    if pid == 0 {
        return false;
    }

    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Reads the active Valkey port from `valkey.conf`, falling back to [`DEFAULT_VALKEY_PORT`].
fn read_active_valkey_port(phlox_dir: &Path) -> u16 {
    let conf_path = valkey_conf_path(phlox_dir);
    if let Ok(content) = fs::read_to_string(conf_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(raw_port) = trimmed.strip_prefix("port ") {
                if let Ok(port) = raw_port.trim().parse::<u16>() {
                    if port > 0 {
                        return port;
                    }
                }
            }
        }
    }

    DEFAULT_VALKEY_PORT
}

/// Locates the newest installed `valkey-cli` binary under `runtimes_dir`.
fn discover_installed_valkey_cli(runtimes_dir: &Path) -> Option<PathBuf> {
    let root = runtimes_dir.join("valkey");
    let entries = fs::read_dir(&root).ok()?;

    let mut versions: Vec<(Vec<u32>, String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let name = entry.file_name().to_str()?.to_string();
            if name.starts_with('.') {
                return None;
            }
            let install_dir = runtime_install_dir(runtimes_dir, "valkey", &name);
            for rel in ["bin/valkey-cli", "valkey-cli"] {
                let candidate = install_dir.join(rel);
                if candidate.is_file() {
                    let key = name
                        .trim_start_matches('v')
                        .split('.')
                        .map(|seg| seg.parse::<u32>().unwrap_or(0))
                        .collect();
                    return Some((key, name, candidate));
                }
            }
            None
        })
        .collect();

    versions.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    versions.into_iter().next().map(|(_, _, path)| path)
}

/// Returns `true` if leading `valkey-cli`/`redis-cli` option tokens specify a host, port, URI, or Unix socket.
fn user_overrides_valkey_endpoint(user_args: &[OsString]) -> bool {
    let mut i = 0;

    while i < user_args.len() {
        let Some(text) = user_args[i].to_str() else {
            // Non-UTF-8 token starts the positional command arguments.
            return false;
        };

        if text == "--" || !text.starts_with('-') || text == "-" {
            return false;
        }

        if matches!(
            text,
            "-h" | "--host" | "-p" | "--port" | "-u" | "-s" | "--socket"
        ) || text.starts_with("--host=")
            || text.starts_with("--port=")
            || text.starts_with("--socket=")
        {
            return true;
        }

        if !text.starts_with("--")
            && (text.starts_with("-h")
                || text.starts_with("-p")
                || text.starts_with("-u")
                || text.starts_with("-s"))
        {
            return true;
        }

        // Skip the value token for known leading valkey-cli/redis-cli options that take a separate argument.
        if valkey_option_takes_value(text) {
            i += 2;
        } else {
            i += 1;
        }
    }

    false
}

/// Returns `true` if a leading `valkey-cli`/`redis-cli` option consumes the next argv token as its value.
fn valkey_option_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "-n" | "--db"
            | "-a"
            | "--pass"
            | "--user"
            | "-r"
            | "--repeat"
            | "-i"
            | "--interval"
            | "-d"
            | "--delimiter"
            | "-D"
            | "--rdb"
            | "--pattern"
            | "--count"
            | "--eval"
            | "--pipe-timeout"
            | "--cacert"
            | "--cacertdir"
            | "--cert"
            | "--key"
            | "--sni"
            | "--tls-ciphers"
            | "--tls-ciphersuites"
    )
}

/// Resolves a transparent host fallback execution plan on `PATH`, skipping `~/.phlox/bin`
/// and the shim binary's own location.
fn resolve_host_plan(
    tool: ShimTool,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Result<ShimExecutionPlan, ShimError> {
    let mut excluded_dirs = vec![bin_dir_from_phlox_dir(&ctx.phlox_dir)];
    let mut excluded_executables = Vec::new();

    if let Some(exe) = &ctx.current_exe {
        excluded_executables.push(exe.clone());

        if let Some(parent) = exe.parent() {
            excluded_dirs.push(parent.to_path_buf());
        }
    }

    let program = find_host_binary(
        tool.as_str(),
        ctx.path_env.as_deref(),
        &excluded_dirs,
        &excluded_executables,
    )
    .ok_or_else(|| ShimError::HostBinaryNotFound {
        tool: tool.as_str().to_string(),
    })?;

    Ok(ShimExecutionPlan {
        program,
        args: user_args.to_vec(),
        env: Vec::new(),
    })
}

/// Builds `-c <php.ini>` and MySQL/MariaDB socket `-d` arguments for project-scoped PHP commands.
fn build_php_prefix_args(
    project: &Project,
    user_args: &[OsString],
    ctx: &ShimContext,
) -> Vec<OsString> {
    let mut args = Vec::new();

    if !user_overrides_php_ini(user_args) {
        let ini_path = php_ini_path_from_phlox_dir(&ctx.phlox_dir, &project.php_version);

        if ini_path.is_file() {
            args.push(OsString::from("-c"));
            args.push(ini_path.into_os_string());
        }
    }

    if let Some((engine, version)) = project_mysql_family_config(project) {
        let run_dir = run_dir_from_phlox_dir(&ctx.phlox_dir);
        let socket_path = db_socket_path(&run_dir, engine.as_str(), &version);

        args.push(OsString::from("-d"));
        args.push(OsString::from(format!(
            "mysqli.default_socket={}",
            socket_path.display()
        )));
        args.push(OsString::from("-d"));
        args.push(OsString::from(format!(
            "pdo_mysql.default_socket={}",
            socket_path.display()
        )));
    }

    args
}

/// Locates the project's installed `php` CLI binary under `<runtimes_dir>/php/<version>`.
fn find_php_binary(
    runtimes_dir: &Path,
    php_version: &str,
    project_name: &str,
) -> Result<PathBuf, ShimError> {
    let install_dir = runtime_install_dir(runtimes_dir, "php", php_version);

    for rel in ["bin/php", "php"] {
        let candidate = install_dir.join(rel);

        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    Err(ShimError::MissingRuntime {
        project: project_name.to_string(),
        runtime: format!("PHP {php_version}"),
        expected_dir: install_dir,
    })
}

/// Locates the bundled `mysql` or `mariadb` client binary for a MySQL-family database runtime.
fn find_mysql_client_binary(
    runtimes_dir: &Path,
    engine: DbEngine,
    version: &str,
    project_name: &str,
) -> Result<PathBuf, ShimError> {
    let install_dir = runtime_install_dir(runtimes_dir, engine.as_str(), version);
    let candidates: &[&str] = match engine {
        DbEngine::Mysql => &["bin/mysql", "mysql"],
        DbEngine::Mariadb => &["bin/mariadb", "bin/mysql", "mariadb", "mysql"],
        DbEngine::Postgresql => &[],
    };

    for rel in candidates {
        let candidate = install_dir.join(rel);

        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    Err(ShimError::MissingRuntime {
        project: project_name.to_string(),
        runtime: format!("{} {version} client", engine.display_name()),
        expected_dir: install_dir,
    })
}

/// Locates the bundled `psql` client binary for a PostgreSQL runtime.
fn find_psql_binary(
    runtimes_dir: &Path,
    version: &str,
    project_name: &str,
) -> Result<PathBuf, ShimError> {
    let install_dir = runtime_install_dir(runtimes_dir, "postgres", version);

    for rel in ["bin/psql", "psql"] {
        let candidate = install_dir.join(rel);

        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    Err(ShimError::MissingRuntime {
        project: project_name.to_string(),
        runtime: format!("PostgreSQL {version} psql"),
        expected_dir: install_dir,
    })
}

/// Extracts `(engine, version)` when `project` is configured with MySQL or MariaDB.
fn project_mysql_family_config(project: &Project) -> Option<(DbEngine, String)> {
    let engine = project.parsed_db_engine()?;

    if !engine.is_mysql_family() {
        return None;
    }

    let version = project
        .db_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;

    Some((engine, version.to_string()))
}

/// Extracts the PostgreSQL version string when `project` is configured with PostgreSQL.
fn project_postgres_version(project: &Project) -> Option<String> {
    let engine = project.parsed_db_engine()?;

    if !engine.is_postgres() {
        return None;
    }

    let version = project
        .db_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;

    Some(version.to_string())
}

/// Returns `true` if `user_args` explicitly specifies `-c` or `-n` for PHP INI selection.
fn user_overrides_php_ini(user_args: &[OsString]) -> bool {
    for arg in user_args {
        let Some(text) = arg.to_str() else {
            continue;
        };

        if text == "--" {
            break;
        }

        if text == "-c" || text == "-n" || text.starts_with("-c") {
            return true;
        }
    }

    false
}

/// Returns `true` if `user_args` explicitly overrides MySQL socket, host, port, or protocol flags.
fn user_overrides_mysql_connection(user_args: &[OsString]) -> bool {
    for arg in user_args {
        let Some(text) = arg.to_str() else {
            continue;
        };

        if text == "--" {
            break;
        }

        if text == "-S"
            || text.starts_with("-S")
            || text == "--socket"
            || text.starts_with("--socket=")
            || text == "-h"
            || text.starts_with("-h")
            || text == "--host"
            || text.starts_with("--host=")
            || text == "-P"
            || text.starts_with("-P")
            || text == "--port"
            || text.starts_with("--port=")
            || text == "--protocol"
            || text.starts_with("--protocol=")
        {
            return true;
        }
    }

    false
}

/// Returns `true` if `user_args` explicitly passes `-u` / `--user` to `mysql`.
fn user_overrides_mysql_user(user_args: &[OsString]) -> bool {
    for arg in user_args {
        let Some(text) = arg.to_str() else {
            continue;
        };

        if text == "--" {
            break;
        }

        if text == "-u" || text.starts_with("-u") || text == "--user" || text.starts_with("--user=")
        {
            return true;
        }
    }

    false
}

/// Opens `db_path` in read-only mode without creating or modifying the SQLite database.
fn open_readonly_connection(db_path: &Path) -> Result<Connection, ShimError> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|source| ShimError::RegistryRead {
        path: db_path.to_path_buf(),
        source,
    })?;

    let _ = conn.busy_timeout(SHIM_SQLITE_BUSY_TIMEOUT);

    Ok(conn)
}

/// Queries all project rows from an open read-only SQLite connection.
fn query_projects_from_connection(conn: &Connection) -> rusqlite::Result<Vec<Project>> {
    let has_composer_col = table_has_column(conn, "projects", "composer_version")?;
    let sql = if has_composer_col {
        "SELECT id, name, slug, domain, protocol, root_path, public_subfolder,
                php_version, composer_version, db_engine, db_version, db_name, created_at, updated_at
         FROM projects
         ORDER BY id ASC"
    } else {
        "SELECT id, name, slug, domain, protocol, root_path, public_subfolder,
                php_version, NULL AS composer_version, db_engine, db_version, db_name, created_at, updated_at
         FROM projects
         ORDER BY id ASC"
    };
    let mut stmt = conn.prepare(sql)?;

    let rows = stmt.query_map([], map_project_row)?;
    let mut projects = Vec::new();

    for row in rows {
        projects.push(row?);
    }

    Ok(projects)
}

/// Returns `true` when `table_name` contains `column_name`.
fn table_has_column(
    conn: &Connection,
    table_name: &str,
    column_name: &str,
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table_name})"))?;
    let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;

    for col in columns {
        if col? == column_name {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Maps a SQLite result row from `projects` into a [`Project`] domain struct.
fn map_project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    let root_path_raw: String = row.get(5)?;

    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        slug: row.get(2)?,
        domain: row.get(3)?,
        protocol: row.get(4)?,
        web_server: crate::project::WebServer::Apache,
        root_path: PathBuf::from(root_path_raw),
        public_subfolder: row.get(6)?,
        php_version: row.get(7)?,
        composer_version: row.get(8)?,
        db_engine: row.get(9)?,
        db_version: row.get(10)?,
        db_name: row.get(11)?,
        group_id: None,
        sort_order: 0,
        is_pinned: false,
        last_started_at: None,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

/// Returns `true` if `err` indicates a missing SQLite table (such as an uninitialized database).
fn is_missing_table_error(err: &rusqlite::Error) -> bool {
    err.to_string().contains("no such table")
}

/// Performs lexical path normalization (removing `.` and collapsing `..`) without disk I/O.
fn normalize_path_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();

    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    normalized
}

/// Returns `true` if `dir` (raw or canonicalized) matches any directory in `excluded_dirs`.
fn is_dir_excluded(dir: &Path, excluded_dirs: &[PathBuf]) -> bool {
    let lexical = normalize_path_lexically(dir);

    if excluded_dirs.iter().any(|excluded| excluded == &lexical) {
        return true;
    }

    if let Ok(canonical) = fs::canonicalize(dir) {
        if excluded_dirs.iter().any(|excluded| excluded == &canonical) {
            return true;
        }
    }

    false
}

/// Returns `true` if `candidate` (raw or canonicalized) points to an excluded shim executable
/// or resides inside an excluded shim directory.
fn is_executable_excluded(
    candidate: &Path,
    excluded_dirs: &[PathBuf],
    excluded_executables: &[PathBuf],
) -> bool {
    let lexical = normalize_path_lexically(candidate);

    if excluded_executables
        .iter()
        .any(|excluded| excluded == &lexical)
    {
        return true;
    }

    if let Ok(canonical) = fs::canonicalize(candidate) {
        if excluded_executables
            .iter()
            .any(|excluded| excluded == &canonical)
        {
            return true;
        }

        if let Some(parent) = canonical.parent() {
            if excluded_dirs.iter().any(|excluded| excluded == parent) {
                return true;
            }
        }
    }

    false
}

/// Returns `true` if `path` exists as a regular file with executable permission bits set on Unix.
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };

    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        metadata.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

/// Creates a symlink from `link_path` to `target` on Unix platforms.
fn create_shim_link(target: &Path, link_path: &Path) -> Result<(), ShimError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).map_err(|source| ShimError::Io {
            path: link_path.to_path_buf(),
            source,
        })
    }

    #[cfg(not(unix))]
    {
        fs::copy(target, link_path).map_err(|source| ShimError::Io {
            path: link_path.to_path_buf(),
            source,
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temporary directory under `std::env::temp_dir()` for isolated unit tests.
    fn temp_test_dir(prefix: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-shim-unit-{prefix}-{}-{id}",
            std::process::id()
        ));

        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    /// Creates a dummy executable file at `path` for host fallback and runtime unit tests.
    fn write_executable(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }

        fs::write(path, contents).expect("write executable");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mut perms = fs::metadata(path).expect("metadata").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).expect("chmod 755");
        }
    }

    /// Builds a minimal [`Project`] fixture for pure matching and planning unit tests.
    fn sample_project(
        id: i64,
        name: &str,
        root_path: PathBuf,
        php_version: &str,
        db_engine: Option<&str>,
        db_version: Option<&str>,
    ) -> Project {
        Project {
            id,
            name: name.to_string(),
            slug: name.to_ascii_lowercase().replace(' ', "-"),
            domain: format!("{}.test", name.to_ascii_lowercase().replace(' ', "-")),
            protocol: "http".to_string(),
            web_server: crate::project::WebServer::Apache,
            root_path,
            public_subfolder: Some("public".to_string()),
            php_version: php_version.to_string(),
            composer_version: None,
            db_engine: db_engine.map(str::to_string),
            db_version: db_version.map(str::to_string),
            db_name: db_engine.map(|_| format!("db_{id}")),
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn parses_shim_tools_from_names_and_argv0() {
        assert_eq!(ShimTool::from_name("php"), Some(ShimTool::Php));
        assert_eq!(ShimTool::from_name("composer"), Some(ShimTool::Composer));
        assert_eq!(ShimTool::from_name("mysql"), Some(ShimTool::Mysql));
        assert_eq!(ShimTool::from_name("psql"), Some(ShimTool::Psql));
        assert_eq!(ShimTool::from_name("phlox-shim"), None);

        assert_eq!(
            ShimTool::from_argv0(OsStr::new("/Users/test/.phlox/bin/php")),
            Some(ShimTool::Php)
        );
        assert_eq!(
            ShimTool::from_argv0(OsStr::new("composer")),
            Some(ShimTool::Composer)
        );
        assert_eq!(ShimTool::from_argv0(OsStr::new("/usr/bin/python3")), None);
    }

    #[test]
    fn matches_longest_prefix_across_nested_projects_symlinks_and_disconnected_roots() {
        let base = temp_test_dir("longest-prefix");
        let outer = base.join("workspace");
        let inner = outer.join("nested-app");
        let inner_deep = inner.join("app").join("Http");
        let sibling = base.join("workspace-two");
        let symlink_to_inner = base.join("inner-link");
        let disconnected = base.join("unmounted-drive").join("missing-project");

        fs::create_dir_all(&inner_deep).expect("create nested dirs");
        fs::create_dir_all(&sibling).expect("create sibling dir");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&inner, &symlink_to_inner).expect("create symlink");

        let projects = vec![
            sample_project(1, "Outer", outer.clone(), "8.3.32", None, None),
            sample_project(2, "Inner", inner.clone(), "8.4.23", None, None),
            sample_project(3, "Disconnected", disconnected, "8.2.30", None, None),
        ];

        assert_eq!(
            match_project_for_dir(&outer, &projects).map(|p| p.id),
            Some(1)
        );
        assert_eq!(
            match_project_for_dir(&inner_deep, &projects).map(|p| p.id),
            Some(2)
        );
        assert_eq!(
            match_project_for_dir(&sibling, &projects).map(|p| p.id),
            None
        );

        #[cfg(unix)]
        assert_eq!(
            match_project_for_dir(&symlink_to_inner.join("app"), &projects).map(|p| p.id),
            Some(2)
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn host_fallback_skips_phlox_bin_and_shim_executable_symlinks() {
        let base = temp_test_dir("host-fallback");
        let phlox_bin = base.join("phlox-home").join("bin");
        let shim_dir = base.join("target");
        let shim_exe = shim_dir.join("phlox-shim");
        let alias_dir = base.join("alias-bin");
        let host_bin = base.join("host-bin");

        write_executable(&shim_exe, "#!/bin/sh\necho shim\n");
        write_executable(&host_bin.join("php"), "#!/bin/sh\necho host-php\n");
        install_shims(&shim_exe, &phlox_bin).expect("install shims");

        fs::create_dir_all(&alias_dir).expect("create alias dir");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&shim_exe, alias_dir.join("php")).expect("symlink alias");

        let joined_path =
            std::env::join_paths([&phlox_bin, &alias_dir, &host_bin]).expect("join PATH");
        let found = find_host_binary(
            "php",
            Some(joined_path.as_os_str()),
            &[phlox_bin.clone(), shim_dir.clone()],
            std::slice::from_ref(&shim_exe),
        );

        assert_eq!(found, Some(host_bin.join("php")));

        let only_phlox_path =
            std::env::join_paths([&phlox_bin, &alias_dir]).expect("join phlox-only PATH");
        let not_found = find_host_binary(
            "php",
            Some(only_phlox_path.as_os_str()),
            &[phlox_bin, shim_dir],
            &[shim_exe],
        );

        assert_eq!(not_found, None);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_shims_creates_all_four_symlinks_idempotently() {
        let base = temp_test_dir("installer");
        let shim_exe = base.join("phlox-shim");
        let bin_dir = base.join("phlox-home").join("bin");

        write_executable(&shim_exe, "#!/bin/sh\nexit 0\n");

        let first = install_shims(&shim_exe, &bin_dir).expect("first install");
        let second = install_shims(&shim_exe, &bin_dir).expect("second idempotent install");

        assert_eq!(first.len(), ShimTool::ALL.len());
        assert_eq!(first, second);

        for tool in ShimTool::ALL {
            let link = bin_dir.join(tool.as_str());
            assert!(
                fs::symlink_metadata(&link).is_ok(),
                "missing {}",
                link.display()
            );
            assert_eq!(
                fs::canonicalize(&link).expect("canonical link"),
                fs::canonicalize(&shim_exe).expect("canonical shim")
            );
        }

        let _ = fs::remove_dir_all(&base);
    }
}
