//! Database connection details resolution and formatting for managed Phlox databases.

use std::path::{Path, PathBuf};

use phlox_core::{db_socket_path, postgres_socket_dir, run_dir_from_phlox_dir, DbEngine, Project};

/// Resolved local connection parameters displayed in the UI for a managed database project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbConnectionDetails {
    /// Managed database engine (`MySQL`, `MariaDB`, or `PostgreSQL`).
    pub engine: DbEngine,
    /// Configured database version string from the catalog (e.g. `"8.4.13.1"`).
    pub version: String,
    /// Effective project database name (e.g. `"my_app"`).
    pub db_name: String,
    /// Loopback TCP hostname (`"127.0.0.1"`).
    pub tcp_host: &'static str,
    /// Localhost hostname hint (`"localhost"` for MySQL/MariaDB socket routing; `"127.0.0.1"` for PostgreSQL).
    pub socket_host: &'static str,
    /// Persisted loopback TCP port allocated for this `(engine, version)` instance.
    pub port: u16,
    /// Isolated Unix domain socket path (socket file for MySQL/MariaDB; socket directory for PostgreSQL).
    pub socket_path: PathBuf,
    /// Default local development username (`"root"` for MySQL/MariaDB; `"postgres"` for PostgreSQL).
    pub username: &'static str,
    /// Human-readable default password/auth description (`"(empty)"` or `"trust auth (empty)"`).
    pub password_label: &'static str,
}

impl DbConnectionDetails {
    /// Formats the TCP endpoint as `127.0.0.1:<port>`.
    pub fn host_port(&self) -> String {
        format!("{}:{}", self.tcp_host, self.port)
    }

    /// Formats the Unix socket path as a display string.
    pub fn socket_display(&self) -> String {
        self.socket_path.display().to_string()
    }

    /// Formats the host display label (highlighting both `127.0.0.1` and `localhost` for MySQL/MariaDB).
    pub fn host_display(&self) -> &'static str {
        match self.engine {
            DbEngine::Mysql | DbEngine::Mariadb => "127.0.0.1 / localhost",
            DbEngine::Postgresql => "127.0.0.1",
        }
    }

    /// Formats a `.env`-compatible snippet for 1-click clipboard copy in PHP frameworks (e.g. Laravel).
    pub fn env_snippet(&self) -> String {
        match self.engine {
            DbEngine::Mysql | DbEngine::Mariadb => format!(
                "DB_CONNECTION=mysql\nDB_HOST={}\nDB_PORT={}\nDB_DATABASE={}\nDB_USERNAME={}\nDB_PASSWORD=\nDB_SOCKET={}",
                self.tcp_host,
                self.port,
                self.db_name,
                self.username,
                self.socket_display(),
            ),
            DbEngine::Postgresql => format!(
                "DB_CONNECTION=pgsql\nDB_HOST={}\nDB_PORT={}\nDB_DATABASE={}\nDB_USERNAME={}\nDB_PASSWORD=",
                self.tcp_host, self.port, self.db_name, self.username,
            ),
        }
    }

    /// Formats a compact one-line summary of the credentials for UI display.
    pub fn credentials_display(&self) -> String {
        format!(
            "User: {} | Password: {}",
            self.username, self.password_label
        )
    }
}

/// Resolves [`DbConnectionDetails`] for a managed database `project` given its persisted `port`
/// and Phlox data directory (`~/.phlox`).
///
/// Returns `None` for `None / SQLite` projects or projects without a database version.
pub fn resolve_db_connection_details(
    project: &Project,
    port: u16,
    phlox_dir: &Path,
) -> Option<DbConnectionDetails> {
    let engine = project.parsed_db_engine()?;
    let version = project
        .db_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())?
        .to_string();
    let db_name = project.effective_db_name()?;
    let run_dir = run_dir_from_phlox_dir(phlox_dir);

    let (socket_host, socket_path, username, password_label) = match engine {
        DbEngine::Mysql | DbEngine::Mariadb => (
            "localhost",
            db_socket_path(&run_dir, engine.as_str(), &version),
            "root",
            "(empty)",
        ),
        DbEngine::Postgresql => (
            "127.0.0.1",
            postgres_socket_dir(&run_dir, &version),
            "postgres",
            "trust auth (empty)",
        ),
    };

    Some(DbConnectionDetails {
        engine,
        version,
        db_name,
        tcp_host: "127.0.0.1",
        socket_host,
        port,
        socket_path,
        username,
        password_label,
    })
}

/// Formats a human-readable database engine and version label for UI badges and dialogs.
///
/// Returns `"None / SQLite"` when `engine` is `None`.
pub fn format_db_selection_label(engine: Option<DbEngine>, version: Option<&str>) -> String {
    let Some(engine) = engine else {
        return "None / SQLite".to_string();
    };

    match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(ver) => format!("{} {ver}", engine.display_name()),
        None => engine.display_name().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Helper to build a sample [`Project`] with the specified database configuration.
    fn sample_project(
        db_engine: Option<&str>,
        db_version: Option<&str>,
        db_name: Option<&str>,
    ) -> Project {
        Project {
            id: 1,
            name: "My App".to_string(),
            slug: "my-app".to_string(),
            domain: "my-app.test".to_string(),
            protocol: "http".to_string(),
            root_path: PathBuf::from("/tmp/my-app"),
            public_subfolder: Some("public".to_string()),
            php_version: "8.4.23".to_string(),
            composer_version: None,
            web_server: phlox_core::WebServer::Apache,
            db_engine: db_engine.map(str::to_string),
            db_version: db_version.map(str::to_string),
            db_name: db_name.map(str::to_string),
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn sqlite_project_returns_no_managed_connection_details() {
        let project = sample_project(None, None, None);
        let details = resolve_db_connection_details(&project, 3307, Path::new("/tmp/.phlox"));

        assert!(details.is_none());
        assert_eq!(format_db_selection_label(None, None), "None / SQLite");
    }

    #[test]
    fn formats_mysql_and_mariadb_connection_details_and_env_snippet() {
        let mysql_project = sample_project(Some("mysql"), Some("8.4.13.1"), Some("my_app"));
        let details =
            resolve_db_connection_details(&mysql_project, 41234, Path::new("/home/u/.phlox"))
                .expect("mysql details");

        assert_eq!(details.engine, DbEngine::Mysql);
        assert_eq!(details.host_display(), "127.0.0.1 / localhost");
        assert_eq!(details.host_port(), "127.0.0.1:41234");
        assert_eq!(
            details.socket_display(),
            "/home/u/.phlox/run/mysql-8.4.13.1.sock"
        );
        assert_eq!(details.db_name, "my_app");
        assert_eq!(details.username, "root");
        assert_eq!(details.password_label, "(empty)");
        assert!(details.env_snippet().contains("DB_CONNECTION=mysql"));
        assert!(details.env_snippet().contains("DB_PORT=41234"));
        assert!(details
            .env_snippet()
            .contains("DB_SOCKET=/home/u/.phlox/run/mysql-8.4.13.1.sock"));

        let mariadb_project = sample_project(Some("mariadb"), Some("11.8.10"), None);
        let maria_details =
            resolve_db_connection_details(&mariadb_project, 41235, Path::new("/home/u/.phlox"))
                .expect("mariadb details");
        assert_eq!(maria_details.engine, DbEngine::Mariadb);
        assert_eq!(maria_details.db_name, "my_app");
        assert_eq!(
            maria_details.socket_display(),
            "/home/u/.phlox/run/mariadb-11.8.10.sock"
        );
    }

    #[test]
    fn formats_postgres_connection_details_and_env_snippet() {
        let pg_project = sample_project(Some("postgresql"), Some("18.7.0"), Some("pg_shop"));
        let details =
            resolve_db_connection_details(&pg_project, 54321, Path::new("/home/u/.phlox"))
                .expect("postgres details");

        assert_eq!(details.engine, DbEngine::Postgresql);
        assert_eq!(details.host_display(), "127.0.0.1");
        assert_eq!(details.host_port(), "127.0.0.1:54321");
        assert_eq!(
            details.socket_display(),
            "/home/u/.phlox/run/postgres-18.7.0"
        );
        assert_eq!(details.db_name, "pg_shop");
        assert_eq!(details.username, "postgres");
        assert_eq!(details.password_label, "trust auth (empty)");
        assert!(details.env_snippet().contains("DB_CONNECTION=pgsql"));
        assert!(details.env_snippet().contains("DB_USERNAME=postgres"));
        assert!(details.env_snippet().contains("DB_PORT=54321"));
        assert_eq!(
            format_db_selection_label(Some(DbEngine::Postgresql), Some("18.7.0")),
            "PostgreSQL 18.7.0"
        );
    }
}
