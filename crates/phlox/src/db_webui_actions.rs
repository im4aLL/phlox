//! Asynchronous orchestration for launching built-in phpMyAdmin (`pma.test`) and Adminer (`adminer.test`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use phlox_core::{DbEngine, DbWebUiStatus, DbWebUiTool, IpcClient, PhpSelection, RuntimeKind};

use crate::runtime_downloads::RuntimeDownloadController;

/// Returns the built-in database web UI tools offered for `engine`.
///
/// MySQL and MariaDB projects expose both phpMyAdmin (`pma.test`) and Adminer (`adminer.test`);
/// PostgreSQL projects expose Adminer (`adminer.test`).
pub fn available_db_web_ui_tools(engine: DbEngine) -> &'static [DbWebUiTool] {
    match engine {
        DbEngine::Mysql | DbEngine::Mariadb => &[DbWebUiTool::PhpMyAdmin, DbWebUiTool::Adminer],
        DbEngine::Postgresql => &[DbWebUiTool::Adminer],
    }
}

/// Launch request waiting on one or more on-demand runtime downloads before calling `phloxd`.
struct PendingDownloadLaunch {
    tool: DbWebUiTool,
    project_id: Option<i64>,
    required_runtimes: Vec<(RuntimeKind, String)>,
    client: IpcClient,
}

/// Result delivered back to the UI thread when an off-thread `StartDbWebUi` IPC call finishes.
struct DbWebUiLaunchOutcome {
    tool: DbWebUiTool,
    result: Result<DbWebUiStatus, String>,
}

/// Coordinates on-demand tool/PHP downloads and `StartDbWebUi` IPC calls for `pma.test` and `adminer.test`.
pub struct DbWebUiController {
    pending_downloads: BTreeMap<DbWebUiTool, PendingDownloadLaunch>,
    in_flight_ipc: BTreeSet<DbWebUiTool>,
    ready_urls: Vec<String>,
    tx: Sender<DbWebUiLaunchOutcome>,
    rx: Receiver<DbWebUiLaunchOutcome>,
    last_error: Option<String>,
    last_notice: Option<String>,
}

impl DbWebUiController {
    /// Creates an idle [`DbWebUiController`] with no pending launches.
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();

        Self {
            pending_downloads: BTreeMap::new(),
            in_flight_ipc: BTreeSet::new(),
            ready_urls: Vec::new(),
            tx,
            rx,
            last_error: None,
            last_notice: None,
        }
    }

    /// Returns `true` if `tool` is currently downloading prerequisites or starting via `phloxd`.
    pub fn is_busy(&self, tool: DbWebUiTool) -> bool {
        self.pending_downloads.contains_key(&tool) || self.in_flight_ipc.contains(&tool)
    }

    /// Returns the latest error message from launching a DB web UI, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clears the latest DB web UI error message.
    pub fn clear_last_error(&mut self) {
        self.last_error = None;
    }

    /// Returns the latest status notice from launching a DB web UI, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Clears the latest DB web UI status notice.
    pub fn clear_last_notice(&mut self) {
        self.last_notice = None;
    }

    /// Returns and clears any browser URLs ready to be opened after `StartDbWebUi` succeeded.
    pub fn drain_ready_urls(&mut self) -> Vec<String> {
        std::mem::take(&mut self.ready_urls)
    }

    /// Launches `tool` for optional `project_id`, automatically downloading any missing tool,
    /// compatible PHP (7.4-8.4), Caddy, or Apache `httpd` runtime first with progress feedback.
    pub fn launch(
        &mut self,
        tool: DbWebUiTool,
        project_id: Option<i64>,
        client: IpcClient,
        downloads: &mut RuntimeDownloadController,
    ) {
        if self.is_busy(tool) {
            return;
        }

        self.last_error = None;

        let mut required_missing: Vec<(RuntimeKind, String)> = Vec::new();
        let tool_kind = tool.runtime_kind();

        match downloads.latest_available_version(tool_kind) {
            Some(version) => {
                if !downloads.is_installed(tool_kind, &version) {
                    required_missing.push((tool_kind, version));
                }
            }
            None => {
                self.last_error = Some(format!(
                    "{} is not available in the runtime catalog.",
                    tool.display_name()
                ));
                return;
            }
        }

        match downloads.select_compatible_php_for_db_webui() {
            PhpSelection::Installed(_) => {}
            PhpSelection::NeedsDownload(version) => {
                required_missing.push((RuntimeKind::Php, version));
            }
            PhpSelection::Unavailable => {
                self.last_error = Some(
                    "No compatible PHP version (7.4-8.4) is available in the catalog for this target."
                        .to_string(),
                );
                return;
            }
        }

        for core_kind in [RuntimeKind::Caddy, RuntimeKind::Httpd] {
            if let Some(version) = downloads.latest_available_version(core_kind) {
                if !downloads.is_installed(core_kind, &version) {
                    required_missing.push((core_kind, version));
                }
            }
        }

        if required_missing.is_empty() {
            self.dispatch_ipc(tool, project_id, client);
            return;
        }

        let summary_labels: Vec<String> = required_missing
            .iter()
            .map(|(kind, ver)| format!("{} {ver}", kind.display_name()))
            .collect();

        for (kind, version) in &required_missing {
            downloads.ensure_installed(*kind, version);
        }

        self.last_notice = Some(format!(
            "Downloading {} before opening {} ({})...",
            summary_labels.join(", "),
            tool.display_name(),
            tool.domain()
        ));

        self.pending_downloads.insert(
            tool,
            PendingDownloadLaunch {
                tool,
                project_id,
                required_runtimes: required_missing,
                client,
            },
        );
    }

    /// Advances pending on-demand downloads and drains completed `StartDbWebUi` IPC responses.
    ///
    /// Returns `true` if any launch is still in progress so the UI continues repainting promptly.
    pub fn poll(&mut self, downloads: &RuntimeDownloadController) -> bool {
        let mut ready_to_dispatch: Vec<PendingDownloadLaunch> = Vec::new();
        let mut failed_tools: Vec<(DbWebUiTool, String)> = Vec::new();

        for (&tool, pending) in &self.pending_downloads {
            let mut all_installed = true;

            for (kind, version) in &pending.required_runtimes {
                if downloads.is_installed(*kind, version) {
                    continue;
                }

                all_installed = false;

                if let Some(err) = downloads.failed_download_error(*kind, version) {
                    failed_tools.push((
                        tool,
                        format!(
                            "Failed to download {} {version} for {}: {err}",
                            kind.display_name(),
                            tool.display_name()
                        ),
                    ));
                    break;
                }
            }

            if all_installed {
                ready_to_dispatch.push(PendingDownloadLaunch {
                    tool: pending.tool,
                    project_id: pending.project_id,
                    required_runtimes: Vec::new(),
                    client: pending.client.clone(),
                });
            }
        }

        for (tool, err) in failed_tools {
            self.pending_downloads.remove(&tool);
            self.last_notice = None;
            self.last_error = Some(err);
        }

        for pending in ready_to_dispatch {
            self.pending_downloads.remove(&pending.tool);
            self.dispatch_ipc(pending.tool, pending.project_id, pending.client);
        }

        while let Ok(outcome) = self.rx.try_recv() {
            self.in_flight_ipc.remove(&outcome.tool);

            match outcome.result {
                Ok(status) => {
                    self.last_error = None;
                    self.last_notice = Some(format!(
                        "Opened {} ({}) on PHP {}.",
                        status.tool.display_name(),
                        status.url,
                        status.php_version
                    ));
                    self.ready_urls.push(status.url);
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_error = Some(format!(
                        "Failed to open {} ({}): {err}",
                        outcome.tool.display_name(),
                        outcome.tool.domain()
                    ));
                }
            }
        }

        !self.pending_downloads.is_empty() || !self.in_flight_ipc.is_empty()
    }

    /// Spawns a background thread to invoke `IpcClient::start_db_web_ui`.
    fn dispatch_ipc(&mut self, tool: DbWebUiTool, project_id: Option<i64>, client: IpcClient) {
        self.in_flight_ipc.insert(tool);
        self.last_notice = Some(format!(
            "Starting {} ({})...",
            tool.display_name(),
            tool.domain()
        ));

        let tx = self.tx.clone();

        thread::spawn(move || {
            let result = client
                .start_db_web_ui(tool, project_id)
                .map_err(|err| err.to_string());

            let _ = tx.send(DbWebUiLaunchOutcome { tool, result });
        });
    }
}

impl Default for DbWebUiController {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use phlox_core::{RuntimeCatalog, RuntimeManager};

    use super::*;

    static WEBUI_CTRL_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temporary runtimes directory for GUI controller tests.
    fn temp_runtimes_dir(label: &str) -> PathBuf {
        let id = WEBUI_CTRL_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phlox-webui-ctrl-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn maps_db_engines_to_expected_web_ui_tools() {
        assert_eq!(
            available_db_web_ui_tools(DbEngine::Mysql),
            &[DbWebUiTool::PhpMyAdmin, DbWebUiTool::Adminer]
        );
        assert_eq!(
            available_db_web_ui_tools(DbEngine::Mariadb),
            &[DbWebUiTool::PhpMyAdmin, DbWebUiTool::Adminer]
        );
        assert_eq!(
            available_db_web_ui_tools(DbEngine::Postgresql),
            &[DbWebUiTool::Adminer]
        );
    }

    #[test]
    fn queues_missing_tool_and_compatible_php_downloads_before_launching() {
        let root = temp_runtimes_dir("queue-missing");
        // Pre-install Caddy and httpd, and only PHP 8.5.8 (incompatible with 7.4-8.4).
        let caddy_dir = root.join("caddy/2.11.9");
        let httpd_dir = root.join("httpd/2.4.43/bin");
        let php85_dir = root.join("php/8.5.8");
        fs::create_dir_all(&caddy_dir).expect("create caddy dir");
        fs::create_dir_all(&httpd_dir).expect("create httpd dir");
        fs::create_dir_all(&php85_dir).expect("create php 8.5 dir");
        fs::write(caddy_dir.join("caddy"), b"caddy").expect("write caddy");
        fs::write(httpd_dir.join("httpd"), b"httpd").expect("write httpd");
        fs::write(php85_dir.join("php-fpm"), b"php-fpm").expect("write php-fpm");

        // Use a minimal offline catalog whose URLs fail fast on loopback so no real network is hit.
        let catalog_json = r#"{
          "schema_version": 1,
          "targets": ["macos-aarch64"],
          "runtimes": {
            "php": {
              "versions": {
                "8.4.23": {
                  "cli": { "macos-aarch64": { "url": "http://127.0.0.1:1/php-cli.tar.gz", "binary": "php" } },
                  "fpm": { "macos-aarch64": { "url": "http://127.0.0.1:1/php-fpm.tar.gz", "binary": "php-fpm" } }
                }
              }
            },
            "caddy": {
              "versions": {
                "2.11.9": {
                  "targets": { "macos-aarch64": { "url": "http://127.0.0.1:1/caddy.tar.gz", "binary": "caddy" } }
                }
              }
            },
            "httpd": {
              "versions": {
                "2.4.43": {
                  "targets": { "macos-aarch64": { "url": "http://127.0.0.1:1/httpd.tar.gz", "binary": "bin/httpd" } }
                }
              }
            },
            "phpmyadmin": {
              "archive_format": "tar.gz",
              "strip_components": 1,
              "versions": {
                "5.2.3": {
                  "url": "http://127.0.0.1:1/pma.tar.gz",
                  "entrypoint": "index.php"
                }
              }
            }
          }
        }"#;

        let catalog = RuntimeCatalog::from_json(catalog_json).expect("parse catalog");
        let manager = RuntimeManager::new(root.clone(), catalog);
        let mut downloads =
            RuntimeDownloadController::from_manager(manager, "macos-aarch64".to_string());
        let mut controller = DbWebUiController::new();
        let client = IpcClient::new(root.join("unused.sock"));

        controller.launch(DbWebUiTool::PhpMyAdmin, Some(1), client, &mut downloads);

        assert!(controller.is_busy(DbWebUiTool::PhpMyAdmin));
        let notice = controller.last_notice().expect("download notice");
        assert!(notice.contains("phpMyAdmin 5.2.3"));
        assert!(notice.contains("PHP 8.4.23"));

        controller.clear_last_notice();
        assert!(controller.last_notice().is_none());

        controller.last_error = Some("Failed to launch phpMyAdmin".to_string());
        controller.clear_last_error();
        assert!(controller.last_error().is_none());

        let _ = fs::remove_dir_all(&root);
    }
}
