//! Runtime Manager view for inspecting, installing, and uninstalling managed Phlox runtimes.

use phlox_core::{
    AuxiliaryServiceId, CustomPhpRuntime, Project, RuntimeKind, RuntimeProjectRef,
    RuntimeVersionInfo,
};

use crate::runtime_downloads::{format_bytes, RuntimeDownloadController};

/// Visual grouping of managed runtime kinds inside the Runtime Manager view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSection {
    /// PHP CLI + PHP-FPM runtimes.
    Php,
    /// Managed database engines (MySQL, MariaDB, PostgreSQL).
    Databases,
    /// Managed Composer PHAR executed via each project's PHP runtime.
    Composer,
    /// Core web server runtimes (Caddy, Apache `httpd`) and built-in DB web UIs.
    CoreAndTools,
}

impl RuntimeSection {
    /// All Runtime Manager sections in display order.
    pub const ALL: [Self; 4] = [
        Self::Php,
        Self::Databases,
        Self::Composer,
        Self::CoreAndTools,
    ];

    /// Returns the heading title rendered for this section.
    pub fn title(self) -> &'static str {
        match self {
            Self::Php => "PHP",
            Self::Databases => "Databases",
            Self::Composer => "Composer",
            Self::CoreAndTools => "Core Web Runtimes & Tools",
        }
    }

    /// Returns the runtime kinds belonging to this section.
    pub fn kinds(self) -> &'static [RuntimeKind] {
        match self {
            Self::Php => &[RuntimeKind::Php],
            Self::Databases => &[
                RuntimeKind::Mysql,
                RuntimeKind::Mariadb,
                RuntimeKind::Postgres,
            ],
            Self::Composer => &[RuntimeKind::Composer],
            Self::CoreAndTools => &[
                RuntimeKind::Caddy,
                RuntimeKind::Httpd,
                RuntimeKind::Nginx,
                RuntimeKind::PhpMyAdmin,
                RuntimeKind::Adminer,
                RuntimeKind::Mailpit,
                RuntimeKind::Valkey,
                RuntimeKind::Memcached,
            ],
        }
    }
}

/// Fingerprint of project runtime references used to detect when cached inventory must refresh.
type ProjectRuntimeFingerprint = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// State and renderer controller for the dedicated Runtime Manager tab.
pub struct RuntimesPanel {
    active_section: RuntimeSection,
    entries: Vec<RuntimeVersionInfo>,
    dirty: bool,
    catalog_changed: bool,
    last_projects_fingerprint: Vec<ProjectRuntimeFingerprint>,
    last_notice: Option<String>,
    last_error: Option<String>,
}

/// Active project and auxiliary service state checked before uninstalling a runtime.
#[derive(Debug, Default)]
pub struct UninstallGuardContext {
    /// Whether any project is currently running under `phloxd`.
    pub has_running_projects: bool,
    /// Global auxiliary services currently running under `phloxd`.
    pub running_services: Vec<AuxiliaryServiceId>,
    /// Whether Mailpit is currently exposing HTTPS via Caddy.
    pub mailpit_https_active: bool,
}

impl RuntimesPanel {
    /// Creates a new [`RuntimesPanel`] scheduled to inspect runtimes on first render.
    pub fn new() -> Self {
        Self {
            active_section: RuntimeSection::Php,
            entries: Vec::new(),
            dirty: true,
            catalog_changed: false,
            last_projects_fingerprint: Vec::new(),
            last_notice: None,
            last_error: None,
        }
    }

    /// Returns the currently selected runtime category tab.
    pub fn active_section(&self) -> RuntimeSection {
        self.active_section
    }

    /// Selects a runtime category tab by [`RuntimeSection`].
    pub fn set_active_section(&mut self, section: RuntimeSection) {
        self.active_section = section;
    }

    /// Returns `true` once if custom PHP URLs were added or removed since the previous check.
    pub fn take_catalog_changed_flag(&mut self) -> bool {
        std::mem::take(&mut self.catalog_changed)
    }

    /// Marks the cached runtime inventory as stale so disk usage and install status are re-scanned.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Re-scans installed runtimes, recursive disk usage, and project references immediately.
    pub fn refresh(&mut self, downloads: &RuntimeDownloadController, projects: &[Project]) {
        self.last_projects_fingerprint = build_projects_fingerprint(projects);
        self.dirty = false;

        let (Some(manager), Some(target)) = (downloads.manager(), downloads.target()) else {
            self.entries.clear();
            return;
        };

        self.entries = manager.inspect_all_runtimes(target, projects);
    }

    /// Returns the cached runtime version inspection entries.
    pub fn entries(&self) -> &[RuntimeVersionInfo] {
        &self.entries
    }

    /// Returns the number of currently installed runtime versions across all categories.
    pub fn installed_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.installed).count()
    }

    /// Returns the combined recursive disk usage in bytes of all installed runtime versions.
    pub fn total_disk_usage_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|entry| entry.installed)
            .fold(0u64, |acc, entry| {
                acc.saturating_add(entry.disk_usage_bytes)
            })
    }

    /// Returns the latest success notice produced by a Runtime Manager action, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Clears the active Runtime Manager success notice banner.
    pub fn clear_last_notice(&mut self) {
        self.last_notice = None;
    }

    /// Returns the latest error message produced by a Runtime Manager action, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clears the active Runtime Manager error banner.
    pub fn clear_last_error(&mut self) {
        self.last_error = None;
    }

    /// Returns a human-readable reason why `entry` cannot currently be uninstalled, or `None`
    /// when it is safe to uninstall.
    pub fn uninstall_block_reason(
        entry: &RuntimeVersionInfo,
        is_downloading: bool,
        has_running_projects: bool,
    ) -> Option<String> {
        Self::uninstall_block_reason_with_context(
            entry,
            is_downloading,
            &UninstallGuardContext {
                has_running_projects,
                ..UninstallGuardContext::default()
            },
        )
    }

    /// Returns a human-readable reason why `entry` cannot currently be uninstalled, accounting
    /// for running projects and global auxiliary services in `ctx`.
    pub fn uninstall_block_reason_with_context(
        entry: &RuntimeVersionInfo,
        is_downloading: bool,
        ctx: &UninstallGuardContext,
    ) -> Option<String> {
        if !entry.installed {
            return Some("Not installed".to_string());
        }

        if is_downloading {
            return Some("Download in progress".to_string());
        }

        if !entry.referencing_projects.is_empty() {
            return Some(format!(
                "In use by {}",
                format_project_ref_list(&entry.referencing_projects)
            ));
        }

        if let Some(service_id) = match entry.runtime {
            RuntimeKind::Mailpit => Some(AuxiliaryServiceId::Mailpit),
            RuntimeKind::Valkey => Some(AuxiliaryServiceId::Valkey),
            RuntimeKind::Memcached => Some(AuxiliaryServiceId::Memcached),
            _ => None,
        } {
            if ctx.running_services.contains(&service_id) {
                return Some(format!(
                    "Stop {} in Services before uninstalling",
                    service_id.display_name()
                ));
            }
        }

        if entry.runtime == RuntimeKind::Caddy
            && (ctx.has_running_projects || ctx.mailpit_https_active)
        {
            return Some(
                "Stop running projects and Mailpit HTTPS before uninstalling".to_string(),
            );
        }

        if matches!(entry.runtime, RuntimeKind::Httpd | RuntimeKind::Nginx)
            && ctx.has_running_projects
        {
            return Some("Stop running projects before uninstalling".to_string());
        }

        None
    }

    /// Safely uninstalls `(runtime, version)` if unused, updating feedback banners and refreshing
    /// the cached inventory.
    ///
    /// Returns `true` when the runtime directory was deleted from disk.
    pub fn uninstall(
        &mut self,
        runtime: RuntimeKind,
        version: &str,
        downloads: &mut RuntimeDownloadController,
        projects: &[Project],
        has_running_projects: bool,
    ) -> bool {
        if downloads.is_downloading(runtime, version) {
            self.last_error = Some(format!(
                "Cannot uninstall {} {version} while a download is in progress.",
                runtime.display_name()
            ));
            self.last_notice = None;
            return false;
        }

        if matches!(
            runtime,
            RuntimeKind::Caddy | RuntimeKind::Httpd | RuntimeKind::Nginx
        ) && has_running_projects
        {
            self.last_error = Some(format!(
                "Cannot uninstall {} {version}: stop running projects first.",
                runtime.display_name()
            ));
            self.last_notice = None;
            return false;
        }

        let outcome = {
            let Some(manager) = downloads.manager() else {
                self.last_error = Some("Runtime manager is unavailable.".to_string());
                self.last_notice = None;
                return false;
            };

            manager.uninstall_runtime(runtime, version, projects)
        };

        match outcome {
            Ok(outcome) => {
                downloads.clear_job(runtime, version);
                self.last_notice = Some(format!(
                    "Uninstalled {} {} (reclaimed {}).",
                    runtime.display_name(),
                    version,
                    format_bytes(outcome.reclaimed_bytes)
                ));
                self.last_error = None;
                self.refresh(downloads, projects);
                true
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                self.last_notice = None;
                false
            }
        }
    }

    /// Refreshes the cached inventory if marked dirty or if project runtime assignments changed.
    pub fn ensure_fresh(&mut self, downloads: &RuntimeDownloadController, projects: &[Project]) {
        let current_fingerprint = build_projects_fingerprint(projects);

        if self.dirty || current_fingerprint != self.last_projects_fingerprint {
            self.refresh(downloads, projects);
        }
    }

    /// Registers a user-supplied custom PHP runtime URL and optionally starts downloading it.
    ///
    /// Returns `true` when the custom PHP entry was saved successfully.
    pub fn submit_custom_php(
        &mut self,
        entry: CustomPhpRuntime,
        install_now: bool,
        downloads: &mut RuntimeDownloadController,
        projects: &[Project],
    ) -> bool {
        match downloads.add_custom_php_runtime(entry) {
            Ok(version) => {
                self.catalog_changed = true;
                self.last_error = None;
                self.last_notice = Some(format!(
                    "Added custom PHP {version}.{}",
                    if install_now {
                        " Starting download..."
                    } else {
                        ""
                    }
                ));
                self.refresh(downloads, projects);

                if install_now {
                    downloads.start_install(RuntimeKind::Php, version);
                }

                true
            }
            Err(err) => {
                self.last_error = Some(err);
                self.last_notice = None;
                false
            }
        }
    }

    /// Removes a user-defined custom PHP runtime URL by `version` and refreshes the catalog.
    pub fn remove_custom_php(
        &mut self,
        version: &str,
        downloads: &mut RuntimeDownloadController,
        projects: &[Project],
    ) {
        match downloads.remove_custom_php_runtime(version) {
            Ok(()) => {
                self.catalog_changed = true;
                self.last_error = None;
                self.last_notice = Some(format!("Removed custom PHP {version} URL."));
                self.refresh(downloads, projects);
            }
            Err(err) => {
                self.last_error = Some(err);
                self.last_notice = None;
            }
        }
    }

    /// Clears feedback banners and starts installing `(runtime, version)`.
    pub fn start_install(
        &mut self,
        runtime: RuntimeKind,
        version: String,
        downloads: &mut RuntimeDownloadController,
    ) {
        self.last_error = None;
        self.last_notice = None;
        downloads.start_install(runtime, version);
    }
}

impl Default for RuntimesPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// Formats a comma-separated list of project names from [`RuntimeProjectRef`] entries.
pub fn format_project_ref_list(refs: &[RuntimeProjectRef]) -> String {
    refs.iter()
        .map(|project_ref| project_ref.project_name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Builds a lightweight fingerprint of project runtime assignments for cache invalidation.
fn build_projects_fingerprint(projects: &[Project]) -> Vec<ProjectRuntimeFingerprint> {
    projects
        .iter()
        .map(|project| {
            (
                project.id,
                project.php_version.clone(),
                project.composer_version.clone(),
                project.db_engine.clone(),
                project.db_version.clone(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{composer_phar_path, DbEngine, RuntimeCatalog, RuntimeManager};

    use super::*;

    static PANEL_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temporary runtimes root for Runtime Manager UI tests.
    fn temp_runtimes_root(label: &str) -> PathBuf {
        let id = PANEL_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-runtimes-panel-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Builds a sample registered [`Project`] referencing the given PHP and optional DB versions.
    fn sample_project(
        id: i64,
        name: &str,
        php_version: &str,
        db_engine: Option<DbEngine>,
        db_version: Option<&str>,
    ) -> Project {
        Project {
            id,
            name: name.to_string(),
            slug: name.to_ascii_lowercase().replace(' ', "-"),
            domain: format!("{}.test", name.to_ascii_lowercase().replace(' ', "-")),
            protocol: "http".to_string(),
            root_path: PathBuf::from(format!("/tmp/{name}")),
            public_subfolder: Some("public".to_string()),
            php_version: php_version.to_string(),
            composer_version: None,
            web_server: phlox_core::WebServer::Apache,
            db_engine: db_engine.map(|engine| engine.as_str().to_string()),
            db_version: db_version.map(str::to_string),
            db_name: db_engine.map(|_| format!("db_{id}")),
            group_id: None,
            sort_order: 0,
            is_pinned: false,
            last_started_at: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn refresh_reports_installed_disk_usage_and_project_usage_and_guards_uninstall() {
        let root = temp_runtimes_root("state");
        let php_84 = root.join("php/8.4.23");
        let php_82 = root.join("php/8.2.32");
        let caddy_dir = root.join("caddy/2.11.9");
        let composer_dir = root.join("composer/2.11.3");

        fs::create_dir_all(&php_84).expect("create php 8.4");
        fs::write(php_84.join("php"), vec![0u8; 2048]).expect("write php 8.4 cli");
        fs::write(php_84.join("php-fpm"), vec![0u8; 1024]).expect("write php 8.4 fpm");

        fs::create_dir_all(&php_82).expect("create php 8.2");
        fs::write(php_82.join("php"), vec![0u8; 4096]).expect("write php 8.2 cli");
        fs::write(php_82.join("php-fpm"), vec![0u8; 4096]).expect("write php 8.2 fpm");

        fs::create_dir_all(&caddy_dir).expect("create caddy");
        fs::write(caddy_dir.join("caddy"), vec![0u8; 512]).expect("write caddy");

        fs::create_dir_all(&composer_dir).expect("create composer");
        fs::write(composer_dir.join("composer.phar"), vec![0u8; 1536]).expect("write composer");
        #[cfg(unix)]
        std::os::unix::fs::symlink("2.11.3/composer.phar", composer_phar_path(&root))
            .expect("link composer");
        #[cfg(not(unix))]
        fs::copy(
            composer_dir.join("composer.phar"),
            composer_phar_path(&root),
        )
        .expect("copy composer");

        let catalog = RuntimeCatalog::embedded().expect("embedded catalog");
        let manager = RuntimeManager::new(root.clone(), catalog);
        let mut downloads =
            RuntimeDownloadController::from_manager(manager, "macos-aarch64".to_string());
        let projects = vec![sample_project(1, "Storefront", "8.4.23", None, None)];

        let mut panel = RuntimesPanel::new();
        panel.refresh(&downloads, &projects);

        assert_eq!(panel.installed_count(), 4);
        assert_eq!(panel.total_disk_usage_bytes(), 3072 + 8192 + 512 + 1536);

        let php84_entry = panel
            .entries()
            .iter()
            .find(|e| e.runtime == RuntimeKind::Php && e.version == "8.4.23")
            .expect("php 8.4 entry");
        assert!(
            RuntimesPanel::uninstall_block_reason(php84_entry, false, false)
                .as_deref()
                .is_some_and(|reason| reason.contains("Storefront"))
        );

        let caddy_entry = panel
            .entries()
            .iter()
            .find(|e| e.runtime == RuntimeKind::Caddy && e.version == "2.11.9")
            .expect("caddy entry");
        assert!(RuntimesPanel::uninstall_block_reason(caddy_entry, false, true).is_some());
        assert!(RuntimesPanel::uninstall_block_reason(caddy_entry, false, false).is_none());

        // Attempting to uninstall in-use PHP 8.4.23 fails cleanly and preserves files.
        assert!(!panel.uninstall(RuntimeKind::Php, "8.4.23", &mut downloads, &projects, false));
        assert!(panel.last_error().is_some());
        assert!(php_84.is_dir());

        // Attempting to uninstall Caddy while projects are running is blocked cleanly.
        assert!(!panel.uninstall(
            RuntimeKind::Caddy,
            "2.11.9",
            &mut downloads,
            &projects,
            true
        ));
        assert!(panel
            .last_error()
            .is_some_and(|err| err.contains("stop running projects")));
        assert!(caddy_dir.is_dir());

        // Uninstalling unused PHP 8.2.32 succeeds, deletes dir, and updates totals.
        assert!(panel.uninstall(RuntimeKind::Php, "8.2.32", &mut downloads, &projects, false));
        assert!(!php_82.exists());
        assert!(panel
            .last_notice()
            .is_some_and(|msg| msg.contains("Uninstalled PHP 8.2.32") && msg.contains("8.0 KB")));
        assert_eq!(panel.installed_count(), 3);
        assert_eq!(panel.total_disk_usage_bytes(), 3072 + 512 + 1536);

        // Uninstalling unused Composer 2.11.3 succeeds and removes composer.phar link.
        assert!(panel.uninstall(
            RuntimeKind::Composer,
            "2.11.3",
            &mut downloads,
            &projects,
            false
        ));
        assert!(!composer_dir.exists());
        assert!(fs::symlink_metadata(composer_phar_path(&root)).is_err());
        assert_eq!(panel.installed_count(), 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstall_guard_blocks_running_valkey_and_mailpit_https() {
        let valkey_entry = RuntimeVersionInfo {
            runtime: RuntimeKind::Valkey,
            version: "8.1.1".to_string(),
            installed: true,
            install_dir: PathBuf::from("/tmp/valkey"),
            disk_usage_bytes: 1024,
            referencing_projects: Vec::new(),
            available_in_catalog: true,
        };
        let caddy_entry = RuntimeVersionInfo {
            runtime: RuntimeKind::Caddy,
            version: "2.11.9".to_string(),
            installed: true,
            install_dir: PathBuf::from("/tmp/caddy"),
            disk_usage_bytes: 1024,
            referencing_projects: Vec::new(),
            available_in_catalog: true,
        };

        let valkey_running = UninstallGuardContext {
            has_running_projects: false,
            running_services: vec![AuxiliaryServiceId::Valkey],
            mailpit_https_active: false,
        };
        assert_eq!(
            RuntimesPanel::uninstall_block_reason_with_context(
                &valkey_entry,
                false,
                &valkey_running
            )
            .as_deref(),
            Some("Stop Valkey in Services before uninstalling")
        );
        assert!(
            RuntimesPanel::uninstall_block_reason_with_context(&caddy_entry, false, &valkey_running)
                .is_none()
        );

        let valkey_stopped = UninstallGuardContext::default();
        assert!(RuntimesPanel::uninstall_block_reason_with_context(
            &valkey_entry,
            false,
            &valkey_stopped
        )
        .is_none());

        let memcached_entry = RuntimeVersionInfo {
            runtime: RuntimeKind::Memcached,
            version: "1.6.38".to_string(),
            installed: true,
            install_dir: PathBuf::from("/tmp/memcached"),
            disk_usage_bytes: 1024,
            referencing_projects: Vec::new(),
            available_in_catalog: true,
        };
        let memcached_running = UninstallGuardContext {
            has_running_projects: false,
            running_services: vec![AuxiliaryServiceId::Memcached],
            mailpit_https_active: false,
        };
        assert_eq!(
            RuntimesPanel::uninstall_block_reason_with_context(
                &memcached_entry,
                false,
                &memcached_running
            )
            .as_deref(),
            Some("Stop Memcached in Services before uninstalling")
        );
    }
}
