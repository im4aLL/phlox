//! Settings panel controller for configuring managed database TCP ports.

use std::collections::BTreeMap;
use std::path::PathBuf;

use phlox_core::{probe_port_conflict, resolve_db_path, DbEngine, ProjectRegistry};

/// One managed `(engine, version)` database instance displayed in Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbPortEntry {
    /// Database engine (`Mysql`, `Mariadb`, or `Postgresql`).
    pub engine: DbEngine,
    /// Installed or configured runtime version string (e.g. `"8.4.13.1"`).
    pub version: String,
    /// Current persisted TCP port in `database_instances`.
    pub port: u16,
    /// Number of registered projects currently configured to use this instance.
    pub project_count: usize,
}

/// State controller for the Phlox Settings page.
pub struct SettingsPanel {
    db_path: Option<PathBuf>,
    entries: Vec<DbPortEntry>,
    dirty: bool,
    inputs_dirty: bool,
    feedback: Option<Result<String, String>>,
}

impl SettingsPanel {
    /// Creates a [`SettingsPanel`] using the default SQLite registry path.
    pub fn open_default() -> Self {
        Self::with_db_path(resolve_db_path(None).ok())
    }

    /// Creates a [`SettingsPanel`] backed by an explicit SQLite `db_path`.
    pub fn with_db_path(db_path: Option<PathBuf>) -> Self {
        Self {
            db_path,
            entries: Vec::new(),
            dirty: true,
            inputs_dirty: false,
            feedback: None,
        }
    }

    /// Marks the settings data as stale so it reloads on the next render.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Reloads database port entries if the panel is currently marked dirty.
    pub fn ensure_fresh(&mut self) {
        if self.dirty {
            self.refresh();
        }
    }

    /// Clears any transient feedback banner.
    pub fn clear_feedback(&mut self) {
        self.feedback = None;
    }

    /// Returns the loaded database port entries ordered by engine and version.
    pub fn entries(&self) -> &[DbPortEntry] {
        &self.entries
    }

    /// Returns `true` if the UI text inputs should be re-synchronized from [`Self::entries`].
    pub fn take_inputs_dirty(&mut self) -> bool {
        let dirty = self.inputs_dirty;
        self.inputs_dirty = false;
        dirty
    }

    /// Returns the most recent success or error feedback message, if any.
    pub fn feedback(&self) -> Option<&Result<String, String>> {
        self.feedback.as_ref()
    }

    /// Sets an explicit feedback message (for example after syncing with `phloxd`).
    pub fn set_feedback(&mut self, feedback: Result<String, String>) {
        self.feedback = Some(feedback);
    }

    /// Reloads all configured and persisted database instances from SQLite.
    pub fn refresh(&mut self) {
        self.entries = load_db_port_entries(self.db_path.as_deref());
        self.dirty = false;
        self.inputs_dirty = true;
    }

    /// Validates and persists a user-entered `raw_port` for `(engine, version)`.
    ///
    /// Returns `Some((engine, version))` when SQLite was updated so the caller can restart any
    /// running `phloxd` database instance and refresh project connection details.
    pub fn apply_custom_port(
        &mut self,
        engine: DbEngine,
        version: &str,
        raw_port: &str,
    ) -> Option<(DbEngine, String)> {
        let trimmed = raw_port.trim();
        let Ok(port) = trimmed.parse::<u16>() else {
            self.feedback = Some(Err(format!(
                "Invalid port `{trimmed}`. Enter a TCP port between 1 and 65535."
            )));
            return None;
        };

        if port == 0 {
            self.feedback = Some(Err(
                "Invalid port `0`. Enter a TCP port between 1 and 65535.".to_string(),
            ));
            return None;
        }

        if let Some(current) = self
            .entries
            .iter()
            .find(|e| e.engine == engine && e.version == version)
        {
            if current.port == port {
                self.feedback = Some(Ok(format!(
                    "{} {} is already using port {}.",
                    engine.display_name(),
                    version,
                    port
                )));
                return None;
            }
        }

        if let Some(conflict) = probe_port_conflict(engine.display_name(), "127.0.0.1", port, true)
        {
            self.feedback = Some(Err(conflict.summary()));
            return None;
        }

        let registry = self.open_registry()?;

        if let Err(err) = registry.set_db_port(engine.as_str(), version, port) {
            self.feedback = Some(Err(err.to_string()));
            return None;
        }

        self.refresh();
        self.feedback = Some(Ok(format!(
            "Saved {} {} port {}.",
            engine.display_name(),
            version,
            port
        )));

        Some((engine, version.to_string()))
    }

    /// Resets `(engine, version)` to its default port (`3306` for MySQL/MariaDB when free, or a
    /// free ephemeral port otherwise).
    ///
    /// Returns `Some((engine, version))` when SQLite was updated (or `None` if unchanged/failed).
    pub fn use_default_port(
        &mut self,
        engine: DbEngine,
        version: &str,
    ) -> Option<(DbEngine, String)> {
        let previous_port = self
            .entries
            .iter()
            .find(|e| e.engine == engine && e.version == version)
            .map(|e| e.port);

        let registry = self.open_registry()?;

        let new_port = match registry.reset_db_port_to_default(engine.as_str(), version) {
            Ok(port) => port,
            Err(err) => {
                self.feedback = Some(Err(err.to_string()));
                return None;
            }
        };

        self.refresh();

        let default_note = if matches!(engine, DbEngine::Mysql | DbEngine::Mariadb) {
            if new_port == engine.default_host_port() {
                format!(
                    "{} {} set to default port {}.",
                    engine.display_name(),
                    version,
                    new_port
                )
            } else {
                format!(
                    "Port {} is currently in use; assigned free port {} to {} {}.",
                    engine.default_host_port(),
                    new_port,
                    engine.display_name(),
                    version
                )
            }
        } else {
            format!(
                "Assigned free port {} to {} {}.",
                new_port,
                engine.display_name(),
                version
            )
        };

        self.feedback = Some(Ok(default_note));

        if previous_port == Some(new_port) {
            None
        } else {
            Some((engine, version.to_string()))
        }
    }

    /// Opens the configured SQLite registry, recording any error into [`Self::feedback`].
    fn open_registry(&mut self) -> Option<ProjectRegistry> {
        let result = match self.db_path.as_deref() {
            Some(path) => ProjectRegistry::open(path),
            None => ProjectRegistry::open_default(),
        };

        match result {
            Ok(registry) => Some(registry),
            Err(err) => {
                self.feedback = Some(Err(format!("Failed to open project registry: {err}")));
                None
            }
        }
    }
}

/// Loads all configured and persisted `(engine, version)` database instances and their ports.
fn load_db_port_entries(db_path: Option<&std::path::Path>) -> Vec<DbPortEntry> {
    let registry = match db_path {
        Some(path) => ProjectRegistry::open(path),
        None => ProjectRegistry::open_default(),
    };
    let Ok(registry) = registry else {
        return Vec::new();
    };

    let mut counts: BTreeMap<(DbEngine, String), usize> = BTreeMap::new();
    let mut ports: BTreeMap<(DbEngine, String), u16> = BTreeMap::new();

    if let Ok(projects) = registry.list_projects() {
        for project in projects {
            let Some(engine) = project.parsed_db_engine() else {
                continue;
            };
            let Some(version) = project
                .db_version
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            else {
                continue;
            };
            let key = (engine, version.to_string());
            *counts.entry(key.clone()).or_insert(0) += 1;
            if let Ok(port) = registry.get_or_allocate_db_port(engine.as_str(), version) {
                ports.insert(key, port);
            }
        }
    }

    if let Ok(instances) = registry.list_db_instances() {
        for instance in instances {
            if let Ok(Some(engine)) = phlox_core::normalize_db_engine(Some(&instance.engine)) {
                ports
                    .entry((engine, instance.version))
                    .or_insert(instance.port);
            }
        }
    }

    ports
        .into_iter()
        .map(|((engine, version), port)| {
            let project_count = counts.get(&(engine, version.clone())).copied().unwrap_or(0);
            DbPortEntry {
                engine,
                version,
                port,
                project_count,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use phlox_core::{DbEngine, NewProject, ProjectRegistry};

    use super::SettingsPanel;

    fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "phlox-settings-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp dir");
        let db_path = root.join("phlox.db");
        (root, db_path)
    }

    #[test]
    fn settings_panel_updates_custom_port_and_resets_to_default() {
        let (root, db_path) = temp_db_path("custom-and-default");
        let project_dir = root.join("app");
        fs::create_dir_all(&project_dir).expect("create project dir");

        let registry = ProjectRegistry::open(&db_path).expect("open registry");
        let mysql_ver = registry.available_mysql_versions()[0].clone();
        registry
            .add_project(NewProject {
                name: Some("My App".to_string()),
                domain: Some("my-app.test".to_string()),
                protocol: None,
                root_path: project_dir,
                public_subfolder: None,
                php_version: registry.available_php_versions()[0].clone(),
                composer_version: None,
                web_server: None,
                db_engine: Some("mysql".to_string()),
                db_version: Some(mysql_ver.clone()),
                db_name: None,
                group_id: None,
            })
            .expect("create project");
        drop(registry);

        let mut panel = SettingsPanel::with_db_path(Some(db_path.clone()));
        panel.ensure_fresh();
        assert_eq!(panel.entries().len(), 1);
        assert_eq!(panel.entries()[0].engine, DbEngine::Mysql);
        assert_eq!(panel.entries()[0].project_count, 1);

        // Pick a free ephemeral port to test custom port assignment.
        let free_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind free port");
        let custom_port = free_listener.local_addr().expect("addr").port();
        drop(free_listener);

        let changed = panel.apply_custom_port(DbEngine::Mysql, &mysql_ver, &custom_port.to_string());
        assert_eq!(changed, Some((DbEngine::Mysql, mysql_ver.clone())));
        assert_eq!(panel.entries()[0].port, custom_port);

        // Reject invalid port.
        assert_eq!(panel.apply_custom_port(DbEngine::Mysql, &mysql_ver, "0"), None);
        assert!(matches!(panel.feedback(), Some(Err(_))));

        // Reject occupied port.
        let occupied = TcpListener::bind(("127.0.0.1", 0)).expect("bind occupied port");
        let occupied_port = occupied.local_addr().expect("addr").port();
        assert_eq!(
            panel.apply_custom_port(DbEngine::Mysql, &mysql_ver, &occupied_port.to_string()),
            None
        );
        assert!(matches!(panel.feedback(), Some(Err(_))));
        drop(occupied);

        // Reset to default (3306 if free, or fallback if host 3306 is busy).
        let _ = panel.use_default_port(DbEngine::Mysql, &mysql_ver);
        assert!(matches!(panel.feedback(), Some(Ok(_))));

        let _ = fs::remove_dir_all(&root);
    }
}
