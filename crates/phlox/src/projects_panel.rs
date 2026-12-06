//! Project management UI state, form logic, and `egui` rendering for Phlox.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use eframe::egui;
use phlox_core::{
    default_domain_for_slug, default_project_name, derive_db_name, detect_public_subfolder,
    requires_hosts_fallback, resolve_phlox_dir, slugify, DbEngine, DbWebUiTool, IpcClient,
    NewProject, Project, ProjectPathHealth, ProjectRegistry, RegistryError, RuntimeKind,
    UpdateProject, DEFAULT_PROTOCOL, PROTOCOL_HTTP, PROTOCOL_HTTPS,
};

use crate::db_connection::{
    format_db_selection_label, resolve_db_connection_details, DbConnectionDetails,
};
use crate::db_webui_actions::{available_db_web_ui_tools, DbWebUiController};
use crate::hosts_panel::HostsController;
use crate::php_ini::PhpIniController;
use crate::project_actions::{ProjectActionKind, ProjectLifecycleController};
use crate::runtime_downloads::RuntimeDownloadController;
use crate::theme::{self, StatusTone};

/// Whether the project editor modal is creating a new project or editing an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormMode {
    /// Creating a new project entry.
    Add,
    /// Editing an existing project identified by its SQLite ID.
    Edit { project_id: i64 },
}

/// Editable form state backing the Add / Edit Project modal dialog.
#[derive(Debug, Clone)]
struct ProjectFormState {
    mode: FormMode,
    name: String,
    name_edited_manually: bool,
    domain: String,
    domain_edited_manually: bool,
    protocol: String,
    root_path: String,
    public_subfolder: String,
    php_version: String,
    db_engine: Option<DbEngine>,
    db_version: String,
    db_name: String,
    original_db_engine: Option<DbEngine>,
    original_db_version: Option<String>,
    error: Option<String>,
}

impl ProjectFormState {
    /// Creates an empty form for adding a new project with the default PHP version preselected
    /// and database defaulting to `None / SQLite`.
    fn new_add(default_php_version: String) -> Self {
        Self {
            mode: FormMode::Add,
            name: String::new(),
            name_edited_manually: false,
            domain: String::new(),
            domain_edited_manually: false,
            protocol: DEFAULT_PROTOCOL.to_string(),
            root_path: String::new(),
            public_subfolder: String::new(),
            php_version: default_php_version,
            db_engine: None,
            db_version: String::new(),
            db_name: String::new(),
            original_db_engine: None,
            original_db_version: None,
            error: None,
        }
    }

    /// Creates a form pre-populated from an existing [`Project`] for editing.
    fn from_project(project: &Project) -> Self {
        let parsed_engine = project.parsed_db_engine();
        let db_version = project.db_version.clone().unwrap_or_default();
        let original_db_version = parsed_engine.and_then(|_| normalize_optional_input(&db_version));

        Self {
            mode: FormMode::Edit {
                project_id: project.id,
            },
            name: project.name.clone(),
            name_edited_manually: true,
            domain: project.domain.clone(),
            domain_edited_manually: true,
            protocol: project.protocol.clone(),
            root_path: project.root_path.display().to_string(),
            public_subfolder: project.public_subfolder.clone().unwrap_or_default(),
            php_version: project.php_version.clone(),
            db_engine: parsed_engine,
            db_version,
            db_name: project.db_name.clone().unwrap_or_default(),
            original_db_engine: parsed_engine,
            original_db_version,
            error: None,
        }
    }

    /// Updates the selected database engine and keeps `db_version` bounded by `available_versions`.
    fn select_db_engine(&mut self, engine: Option<DbEngine>, available_versions: &[String]) {
        self.db_engine = engine;

        match engine {
            None => {
                self.db_version.clear();
            }
            Some(_) => {
                if !available_versions.iter().any(|ver| ver == &self.db_version) {
                    self.db_version = available_versions.first().cloned().unwrap_or_default();
                }
            }
        }
    }

    /// Returns the normalized selected database version when a managed engine is active.
    fn normalized_db_version(&self) -> Option<String> {
        self.db_engine?;
        normalize_optional_input(&self.db_version)
    }

    /// Returns `true` when editing an existing project and either `db_engine` or `db_version`
    /// differs from the project's persisted configuration.
    fn has_db_engine_or_version_changed(&self) -> bool {
        if !matches!(self.mode, FormMode::Edit { .. }) {
            return false;
        }

        self.db_engine != self.original_db_engine
            || self.normalized_db_version() != self.original_db_version
    }

    /// Returns a human-readable label describing the original database configuration.
    fn original_db_label(&self) -> String {
        format_db_selection_label(self.original_db_engine, self.original_db_version.as_deref())
    }

    /// Returns a human-readable label describing the newly selected database configuration.
    fn selected_db_label(&self) -> String {
        let version = self.normalized_db_version();
        format_db_selection_label(self.db_engine, version.as_deref())
    }

    /// Updates the form after the user selects `folder`, auto-filling name, default domain, and `/public` or `/web`.
    fn apply_selected_folder(&mut self, folder: &Path) {
        self.root_path = folder.display().to_string();

        if !self.name_edited_manually || self.name.trim().is_empty() {
            self.name = default_project_name(folder);
        }

        if !self.domain_edited_manually || self.domain.trim().is_empty() {
            self.domain = default_domain_for_slug(&slugify(&self.name));
        }

        self.public_subfolder = detect_public_subfolder(folder).unwrap_or_default();
        self.error = None;
    }

    /// Auto-detects `/public` or `/web` (and default name/domain if blank) from the typed `root_path`.
    fn auto_detect_from_current_path(&mut self) {
        let trimmed = self.root_path.trim();

        if trimmed.is_empty() {
            self.error = Some("Enter or browse for a project root path first.".to_string());
            return;
        }

        let path = Path::new(trimmed);

        if !path.is_dir() {
            self.error = Some(format!("Directory does not exist: {}", path.display()));
            return;
        }

        if self.name.trim().is_empty() {
            self.name = default_project_name(path);
        }

        if !self.domain_edited_manually || self.domain.trim().is_empty() {
            self.domain = default_domain_for_slug(&slugify(&self.name));
        }

        self.public_subfolder = detect_public_subfolder(path).unwrap_or_default();
        self.error = None;
    }
}

/// State for the Remove Project confirmation dialog, preserving databases by default.
#[derive(Debug, Clone)]
struct PendingRemoveState {
    project: Project,
    also_drop_database: bool,
}

impl PendingRemoveState {
    /// Creates a new removal confirmation state with `also_drop_database` safely unchecked.
    fn new(project: Project) -> Self {
        Self {
            project,
            also_drop_database: false,
        }
    }
}

/// Manages the SQLite project registry view, add/edit modal, and remove confirmation in `egui`.
pub struct ProjectsPanel {
    registry: Option<ProjectRegistry>,
    registry_error: Option<String>,
    phlox_dir: Option<PathBuf>,
    projects: Vec<Project>,
    path_health: BTreeMap<i64, ProjectPathHealth>,
    db_ports: BTreeMap<(String, String), u16>,
    available_php_versions: Vec<String>,
    available_mysql_versions: Vec<String>,
    available_mariadb_versions: Vec<String>,
    available_postgres_versions: Vec<String>,
    form: Option<ProjectFormState>,
    pending_db_switch_warning: bool,
    pending_remove: Option<PendingRemoveState>,
    banner_message: Option<String>,
    expanded_projects: BTreeSet<i64>,
}

impl ProjectsPanel {
    /// Initializes [`ProjectsPanel`] backed by the default SQLite registry (`~/.phlox/phlox.db`).
    pub fn open_default() -> Self {
        match ProjectRegistry::open_default() {
            Ok(registry) => Self::from_registry(registry),
            Err(err) => Self::with_error(err.to_string()),
        }
    }

    /// Initializes [`ProjectsPanel`] with an injected [`ProjectRegistry`].
    pub fn from_registry(registry: ProjectRegistry) -> Self {
        let available_php_versions = registry.available_php_versions().to_vec();
        let available_mysql_versions = registry.available_mysql_versions().to_vec();
        let available_mariadb_versions = registry.available_mariadb_versions().to_vec();
        let available_postgres_versions = registry.available_postgres_versions().to_vec();
        let phlox_dir = resolve_phlox_dir(None).ok();
        let (projects, registry_error) = match registry.list_projects() {
            Ok(list) => (list, None),
            Err(err) => (Vec::new(), Some(err.to_string())),
        };
        let path_health = compute_project_path_health(&projects);
        let db_ports = load_or_allocate_project_db_ports(&registry, &projects);

        Self {
            registry: Some(registry),
            registry_error,
            phlox_dir,
            projects,
            path_health,
            db_ports,
            available_php_versions,
            available_mysql_versions,
            available_mariadb_versions,
            available_postgres_versions,
            form: None,
            pending_db_switch_warning: false,
            pending_remove: None,
            banner_message: None,
            expanded_projects: BTreeSet::new(),
        }
    }

    /// Initializes [`ProjectsPanel`] in an error state when opening the SQLite registry failed.
    pub fn with_error(error: String) -> Self {
        Self {
            registry: None,
            registry_error: Some(error),
            phlox_dir: resolve_phlox_dir(None).ok(),
            projects: Vec::new(),
            path_health: BTreeMap::new(),
            db_ports: BTreeMap::new(),
            available_php_versions: Vec::new(),
            available_mysql_versions: Vec::new(),
            available_mariadb_versions: Vec::new(),
            available_postgres_versions: Vec::new(),
            form: None,
            pending_db_switch_warning: false,
            pending_remove: None,
            banner_message: None,
            expanded_projects: BTreeSet::new(),
        }
    }

    /// Returns the currently loaded list of registered projects.
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// Re-checks disk availability for every loaded project without mutating project metadata.
    pub fn refresh_path_health(&mut self) {
        self.path_health = compute_project_path_health(&self.projects);
    }

    /// Returns the cached [`ProjectPathHealth`] for `project_id`, if loaded.
    pub fn project_path_health(&self, project_id: i64) -> Option<&ProjectPathHealth> {
        self.path_health.get(&project_id)
    }

    /// Returns `true` when `project_id` exists and its root and document root directories are available.
    pub fn can_start_project(&self, project_id: i64) -> bool {
        self.path_health
            .get(&project_id)
            .is_some_and(ProjectPathHealth::is_available)
    }

    /// Returns available catalog database versions for `engine` on the current host platform.
    pub fn available_db_versions(&self, engine: DbEngine) -> &[String] {
        match engine {
            DbEngine::Mysql => &self.available_mysql_versions,
            DbEngine::Mariadb => &self.available_mariadb_versions,
            DbEngine::Postgresql => &self.available_postgres_versions,
        }
    }

    /// Resolves local [`DbConnectionDetails`] for `project` using its persisted port and Phlox dir.
    pub fn project_db_connection_details(&self, project: &Project) -> Option<DbConnectionDetails> {
        let engine = project.parsed_db_engine()?;
        let version = project
            .db_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())?;
        let port = *self
            .db_ports
            .get(&(engine.as_str().to_string(), version.to_string()))?;
        let phlox_dir = self.phlox_dir.as_deref()?;

        resolve_db_connection_details(project, port, phlox_dir)
    }

    /// Reloads the project list and persisted database ports from SQLite.
    pub fn reload(&mut self) {
        let Some(registry) = &self.registry else {
            return;
        };

        match registry.list_projects() {
            Ok(projects) => {
                self.db_ports = load_or_allocate_project_db_ports(registry, &projects);
                self.path_health = compute_project_path_health(&projects);
                self.projects = projects;
                self.registry_error = None;
            }
            Err(err) => {
                self.registry_error = Some(err.to_string());
            }
        }
    }

    /// Reloads the selectable PHP versions list after custom PHP URLs are added or removed.
    pub fn reload_available_php_versions(&mut self) {
        let (Some(registry), Some(phlox_dir)) = (&mut self.registry, &self.phlox_dir) else {
            return;
        };

        if registry.reload_available_php_versions(phlox_dir).is_ok() {
            self.available_php_versions = registry.available_php_versions().to_vec();
        }
    }

    /// Opens the Add Project modal when the registry and PHP catalog are ready.
    pub fn open_add_project_modal(&mut self) {
        if self.registry.is_none() || self.available_php_versions.is_empty() {
            return;
        }

        let default_php = self
            .available_php_versions
            .first()
            .cloned()
            .unwrap_or_default();

        self.form = Some(ProjectFormState::new_add(default_php));
        self.banner_message = None;
    }

    /// Renders the Projects page header with primary **+ New Project** CTA.
    pub fn render_header(&mut self, ui: &mut egui::Ui) {
        let can_add = self.registry.is_some() && !self.available_php_versions.is_empty();
        let mut add_clicked = false;

        theme::page_header(
            ui,
            "Projects",
            "Manage local PHP sites, runtimes, and databases",
            |ui| {
                if ui
                    .add_enabled_ui(can_add, |ui| theme::primary_button(ui, "+ New Project"))
                    .inner
                    .clicked()
                {
                    add_clicked = true;
                }
            },
        );

        if add_clicked {
            self.open_add_project_modal();
        }
    }

    /// Renders the project list, Add/Edit dialog, and Remove confirmation dialog.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        db_webui: &mut DbWebUiController,
        php_ini: &mut PhpIniController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        if let Some(err) = &self.registry_error {
            theme::alert_banner(ui, StatusTone::Danger, &format!("Registry error: {err}"));
        }

        if let Some(err) = lifecycle.last_error() {
            theme::alert_banner(ui, StatusTone::Danger, err);
        } else if let Some(notice) = lifecycle.last_notice() {
            theme::alert_banner(ui, StatusTone::Success, notice);
        }

        if let Some(err) = db_webui.last_error() {
            theme::alert_banner(ui, StatusTone::Danger, err);
        } else if let Some(notice) = db_webui.last_notice() {
            theme::alert_banner(ui, StatusTone::Success, notice);
        }

        if let Some(err) = php_ini.last_error() {
            theme::alert_banner(ui, StatusTone::Danger, err);
        } else if let Some(notice) = php_ini.last_notice() {
            theme::alert_banner(ui, StatusTone::Success, notice);
        }

        if let Some(message) = &self.banner_message {
            theme::alert_banner(ui, StatusTone::Success, message);
        }

        self.render_project_list(
            ctx, ui, downloads, lifecycle, db_webui, php_ini, hosts, ipc_client,
        );
        self.render_form_modal(ctx, downloads, lifecycle, hosts, ipc_client);
        self.render_db_switch_warning(ctx, downloads, lifecycle, hosts, ipc_client);
        self.render_remove_confirmation(ctx, lifecycle, hosts, ipc_client);
    }

    /// Renders either the empty state or the scrollable list of registered project cards.
    #[allow(clippy::too_many_arguments)]
    fn render_project_list(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        db_webui: &mut DbWebUiController,
        php_ini: &mut PhpIniController,
        hosts: &HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        let p = theme::palette(ui);

        if self.projects.is_empty() {
            theme::card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(28.0);
                    ui.label(
                        egui::RichText::new("No PHP projects registered yet")
                            .size(15.0)
                            .strong()
                            .color(p.text_primary),
                    );
                    ui.add_space(6.0);
                    theme::muted_label(
                        ui,
                        "Click \"+ New Project\" (or press Cmd+N) to point Phlox at any local project directory.",
                    );
                    ui.add_space(28.0);
                });
            });
            return;
        }

        let mut edit_target: Option<Project> = None;
        let mut remove_target: Option<Project> = None;
        let mut toggle_protocol_id: Option<i64> = None;
        let mut install_runtime_request: Option<(RuntimeKind, String)> = None;
        let mut lifecycle_request: Option<(i64, String, ProjectActionKind)> = None;
        let mut copy_ini_version: Option<String> = None;
        let mut reveal_ini_version: Option<String> = None;
        let mut reload_php_version: Option<String> = None;
        let mut copy_clipboard_request: Option<(String, String)> = None;
        let mut open_db_webui_request: Option<(DbWebUiTool, i64)> = None;
        let mut toggle_expand_id: Option<i64> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for project in &self.projects {
                    let is_running = lifecycle.is_running(project.id);
                    let pending_action = lifecycle.pending_action(project.id);
                    let is_expanded = self.expanded_projects.contains(&project.id);
                    let path_health = self
                        .path_health
                        .get(&project.id)
                        .cloned()
                        .unwrap_or_else(|| project.check_path_health());

                    theme::card_frame(p).show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        // Tier 1: Status dot, project name, live domain link, and primary controls
                        ui.horizontal(|ui| {
                            let status_tone = if pending_action.is_some() {
                                StatusTone::Info
                            } else if is_running {
                                StatusTone::Success
                            } else {
                                StatusTone::Neutral
                            };
                            let status_tip = if let Some(action) = pending_action {
                                action.in_progress_label()
                            } else if is_running {
                                "Running"
                            } else {
                                "Stopped"
                            };
                            theme::status_dot(ui, status_tone, 4.5).on_hover_text(status_tip);

                            ui.label(
                                egui::RichText::new(&project.name)
                                    .size(15.0)
                                    .strong()
                                    .color(p.text_primary),
                            );

                            if let Some(runtime_state) = lifecycle.runtime_state(project.id) {
                                ui.hyperlink_to(
                                    egui::RichText::new(&runtime_state.url)
                                        .size(12.5)
                                        .color(p.accent),
                                    &runtime_state.url,
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new(&project.domain)
                                        .size(12.5)
                                        .color(p.text_muted),
                                );
                            }

                            if let Some(action) = pending_action {
                                theme::status_badge(ui, action.in_progress_label(), StatusTone::Info);
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::ghost_danger_button(ui, "Remove").clicked() {
                                        remove_target = Some(project.clone());
                                    }

                                    if theme::ghost_button(ui, "Edit").clicked() {
                                        edit_target = Some(project.clone());
                                    }

                                    let details_label = if is_expanded { "Hide" } else { "Details" };
                                    if theme::ghost_button(ui, details_label).clicked() {
                                        toggle_expand_id = Some(project.id);
                                    }

                                    let can_control =
                                        ipc_client.is_some() && pending_action.is_none();

                                    if is_running {
                                        let can_restart =
                                            can_control && path_health.is_available();
                                        let mut restart_resp = ui
                                            .add_enabled_ui(can_restart, |ui| {
                                                theme::compact_button(ui, "Restart")
                                            })
                                            .inner;

                                        if let Some(detail) = path_health.detail_message() {
                                            restart_resp = restart_resp.on_disabled_hover_text(detail);
                                        }

                                        if restart_resp.clicked() {
                                            lifecycle_request = Some((
                                                project.id,
                                                project.name.clone(),
                                                ProjectActionKind::Restart,
                                            ));
                                        }

                                        if ui
                                            .add_enabled_ui(can_control, |ui| {
                                                theme::tonal_button(ui, "Stop", StatusTone::Danger)
                                            })
                                            .inner
                                            .clicked()
                                        {
                                            lifecycle_request = Some((
                                                project.id,
                                                project.name.clone(),
                                                ProjectActionKind::Stop,
                                            ));
                                        }
                                    } else {
                                        let can_start =
                                            can_control && path_health.is_available();
                                        let mut start_resp = ui
                                            .add_enabled_ui(can_start, |ui| {
                                                theme::tonal_button(ui, "Start", StatusTone::Success)
                                            })
                                            .inner;

                                        if let Some(detail) = path_health.detail_message() {
                                            start_resp = start_resp.on_disabled_hover_text(detail);
                                        }

                                        if start_resp.clicked() {
                                            lifecycle_request = Some((
                                                project.id,
                                                project.name.clone(),
                                                ProjectActionKind::Start,
                                            ));
                                        }
                                    }
                                },
                            );
                        });

                        ui.add_space(6.0);

                        // Tier 2: Quiet inline metadata (Protocol toggle, PHP, DB, path)
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;

                            let protocol_label = if project.is_https() { "HTTPS" } else { "HTTP" };
                            let protocol_tooltip = if project.is_https() {
                                "Serving over HTTPS (local CA). Click to switch to HTTP."
                            } else {
                                "Serving over HTTP. Click to switch to HTTPS (local CA)."
                            };
                            let protocol_resp = ui
                                .add_enabled_ui(pending_action.is_none(), |ui| {
                                    if project.is_https() {
                                        theme::tonal_button(ui, protocol_label, StatusTone::Success)
                                    } else {
                                        theme::compact_button(ui, protocol_label)
                                    }
                                })
                                .inner
                                .on_hover_text(protocol_tooltip);
                            if protocol_resp.clicked() {
                                toggle_protocol_id = Some(project.id);
                            }

                            theme::meta_separator(ui);
                            theme::tag_pill(ui, &format!("PHP {}", project.php_version));

                            if downloads.is_downloading(RuntimeKind::Php, &project.php_version) {
                                let phase_text = downloads
                                    .progress(RuntimeKind::Php, &project.php_version)
                                    .map(|p| p.phase.label())
                                    .unwrap_or("Downloading");
                                theme::status_badge(ui, phase_text, StatusTone::Info);
                            } else if !downloads.is_installed(RuntimeKind::Php, &project.php_version)
                                && theme::tonal_button(ui, "Install PHP", StatusTone::Accent)
                                    .clicked()
                            {
                                install_runtime_request =
                                    Some((RuntimeKind::Php, project.php_version.clone()));
                            }

                            theme::meta_separator(ui);

                            if let (Some(db_engine), Some(db_version)) =
                                (project.parsed_db_engine(), project.db_version.as_deref())
                            {
                                let db_kind = db_engine.runtime_kind();
                                theme::tag_pill(
                                    ui,
                                    &format!("{} {db_version}", db_engine.display_name()),
                                );

                                if downloads.is_downloading(db_kind, db_version) {
                                    let phase_text = downloads
                                        .progress(db_kind, db_version)
                                        .map(|p| p.phase.label())
                                        .unwrap_or("Downloading");
                                    theme::status_badge(ui, phase_text, StatusTone::Info);
                                } else if !downloads.is_installed(db_kind, db_version)
                                    && theme::tonal_button(
                                        ui,
                                        &format!("Install {}", db_engine.display_name()),
                                        StatusTone::Accent,
                                    )
                                    .clicked()
                                {
                                    install_runtime_request =
                                        Some((db_kind, db_version.to_string()));
                                }
                            } else {
                                theme::tag_pill(ui, "SQLite");
                            }

                            if requires_hosts_fallback(&project.domain) {
                                theme::meta_separator(ui);
                                if hosts.is_domain_synced(&project.domain) {
                                    theme::status_badge(ui, "/etc/hosts", StatusTone::Success);
                                } else {
                                    theme::status_badge(
                                        ui,
                                        "Needs /etc/hosts sync",
                                        StatusTone::Warning,
                                    );
                                }
                            }

                            if let Some(badge) = path_health.short_badge() {
                                theme::meta_separator(ui);
                                let badge_tone = match &path_health {
                                    ProjectPathHealth::RootMissing { .. } => StatusTone::Danger,
                                    ProjectPathHealth::PublicSubfolderMissing { .. } => {
                                        StatusTone::Warning
                                    }
                                    ProjectPathHealth::Available => StatusTone::Success,
                                };
                                theme::status_badge(ui, badge, badge_tone);
                            }

                            theme::meta_separator(ui);
                            let path_summary = match &project.public_subfolder {
                                Some(sub) => format!("{} (/{sub})", project.root_path.display()),
                                None => project.root_path.display().to_string(),
                            };
                            theme::muted_label(ui, path_summary);
                        });

                        if let Some(detail) = path_health.detail_message() {
                            let (warn_tone, hint) = match &path_health {
                                ProjectPathHealth::RootMissing { .. } => (
                                    StatusTone::Danger,
                                    "Reconnect the drive or click Edit to relink the project path.",
                                ),
                                ProjectPathHealth::PublicSubfolderMissing { .. } => (
                                    StatusTone::Warning,
                                    "Restore the folder or click Edit to update the public subfolder.",
                                ),
                                ProjectPathHealth::Available => (StatusTone::Success, ""),
                            };
                            ui.add_space(6.0);
                            theme::alert_banner(ui, warn_tone, &format!("{detail} {hint}"));
                        }

                        // Tier 3: Expandable Details drawer (php.ini & database connection/tools)
                        if is_expanded {
                            let ini_path = php_ini.ini_path(&project.php_version);
                            let conn = self.project_db_connection_details(project);

                            if ini_path.is_some() || conn.is_some() {
                                ui.add_space(8.0);
                                theme::subtle_frame(p).show(ui, |ui| {
                                    ui.set_width(ui.available_width());

                                    if let Some(ref ini_path) = ini_path {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                egui::RichText::new("php.ini")
                                                    .size(12.0)
                                                    .strong()
                                                    .color(p.text_secondary),
                                            );
                                            ui.label(
                                                egui::RichText::new(ini_path.display().to_string())
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(p.text_muted),
                                            );
                                        });
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if theme::compact_button(ui, "Copy Path").clicked() {
                                                copy_ini_version =
                                                    Some(project.php_version.clone());
                                            }
                                            if theme::compact_button(ui, "Reveal").clicked() {
                                                reveal_ini_version =
                                                    Some(project.php_version.clone());
                                            }

                                            let is_reloading =
                                                php_ini.is_reloading(&project.php_version);
                                            let reload_label = if is_reloading {
                                                "Reloading..."
                                            } else {
                                                "Reload PHP"
                                            };
                                            let can_reload =
                                                ipc_client.is_some() && !is_reloading;

                                            if ui
                                                .add_enabled_ui(can_reload, |ui| {
                                                    theme::compact_button(ui, reload_label)
                                                })
                                                .inner
                                                .clicked()
                                            {
                                                reload_php_version =
                                                    Some(project.php_version.clone());
                                            }
                                        });
                                    }

                                    if let Some(conn) = conn {
                                        if ini_path.is_some() {
                                            ui.add_space(8.0);
                                            ui.separator();
                                            ui.add_space(6.0);
                                        }

                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                egui::RichText::new("Database")
                                                    .size(12.0)
                                                    .strong()
                                                    .color(p.text_secondary),
                                            );
                                            theme::muted_label(
                                                ui,
                                                format!(
                                                    "{}  |  {}:{}  |  {}",
                                                    conn.db_name,
                                                    conn.host_display(),
                                                    conn.port,
                                                    conn.credentials_display(),
                                                ),
                                            );
                                        });
                                        ui.add_space(2.0);
                                        ui.horizontal_wrapped(|ui| {
                                            theme::muted_label(ui, "Socket:");
                                            ui.label(
                                                egui::RichText::new(conn.socket_display())
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(p.text_muted),
                                            );
                                        });
                                        ui.add_space(6.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if theme::compact_button(ui, "Copy .env").clicked() {
                                                copy_clipboard_request = Some((
                                                    conn.env_snippet(),
                                                    format!(
                                                        "Copied {} .env connection snippet to clipboard.",
                                                        conn.engine.display_name()
                                                    ),
                                                ));
                                            }
                                            if theme::compact_button(ui, "Copy Host:Port").clicked()
                                            {
                                                copy_clipboard_request = Some((
                                                    conn.host_port(),
                                                    format!(
                                                        "Copied {} to clipboard.",
                                                        conn.host_port()
                                                    ),
                                                ));
                                            }
                                            if theme::compact_button(ui, "Copy DB Name").clicked() {
                                                copy_clipboard_request = Some((
                                                    conn.db_name.clone(),
                                                    format!(
                                                        "Copied database name `{}` to clipboard.",
                                                        conn.db_name
                                                    ),
                                                ));
                                            }
                                            if theme::compact_button(ui, "Copy Socket").clicked() {
                                                copy_clipboard_request = Some((
                                                    conn.socket_display(),
                                                    format!(
                                                        "Copied {} socket path to clipboard.",
                                                        conn.engine.display_name()
                                                    ),
                                                ));
                                            }

                                            theme::meta_separator(ui);

                                            for &tool in available_db_web_ui_tools(conn.engine) {
                                                let is_tool_busy = db_webui.is_busy(tool);
                                                let label = if is_tool_busy {
                                                    format!("Opening {}...", tool.display_name())
                                                } else {
                                                    tool.display_name().to_string()
                                                };
                                                let tooltip = format!(
                                                    "Open {} ({}) for `{}` (auto-downloads tool or compatible PHP 7.4-8.4 if needed)",
                                                    tool.display_name(),
                                                    tool.domain(),
                                                    conn.db_name
                                                );
                                                let can_open =
                                                    ipc_client.is_some() && !is_tool_busy;

                                                if ui
                                                    .add_enabled_ui(can_open, |ui| {
                                                        theme::tonal_button(
                                                            ui,
                                                            &label,
                                                            StatusTone::Accent,
                                                        )
                                                    })
                                                    .inner
                                                    .on_hover_text(tooltip)
                                                    .clicked()
                                                {
                                                    open_db_webui_request =
                                                        Some((tool, project.id));
                                                }
                                            }
                                        });
                                    }
                                });
                            }
                        }
                    });

                    ui.add_space(6.0);
                }
            });

        if let Some(project_id) = toggle_expand_id {
            if !self.expanded_projects.remove(&project_id) {
                self.expanded_projects.insert(project_id);
            }
        }

        if let Some(project_id) = toggle_protocol_id {
            self.toggle_project_protocol(project_id, lifecycle, ipc_client);
        }

        if let (Some(client), Some((project_id, project_name, action))) =
            (ipc_client, lifecycle_request)
        {
            lifecycle.dispatch(client.clone(), project_id, project_name, action);
            self.banner_message = None;
        }

        if let Some(version) = copy_ini_version {
            php_ini.copy_path(ctx, &version);
            self.banner_message = None;
        }

        if let Some(version) = reveal_ini_version {
            php_ini.reveal_file(&version);
            self.banner_message = None;
        }

        if let (Some(client), Some(version)) = (ipc_client, reload_php_version) {
            php_ini.dispatch_reload(client.clone(), version);
            self.banner_message = None;
        }

        if let Some((text, notice)) = copy_clipboard_request {
            ctx.copy_text(text);
            self.banner_message = Some(notice);
        }

        if let (Some(client), Some((tool, project_id))) = (ipc_client, open_db_webui_request) {
            db_webui.launch(tool, Some(project_id), client.clone(), downloads);
            self.banner_message = None;
        }

        if let Some((kind, version)) = install_runtime_request {
            downloads.start_install(kind, version);
        }

        if let Some(project) = edit_target {
            self.form = Some(ProjectFormState::from_project(&project));
            self.pending_db_switch_warning = false;
            self.banner_message = None;
        }

        if let Some(project) = remove_target {
            self.pending_remove = Some(PendingRemoveState::new(project));
            self.banner_message = None;
        }
    }

    /// Renders the Add / Edit Project modal window when a form is active.
    fn render_form_modal(
        &mut self,
        ctx: &egui::Context,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(mode) = self.form.as_ref().map(|form| form.mode) else {
            return;
        };

        let title = match mode {
            FormMode::Add => "Add Project",
            FormMode::Edit { .. } => "Edit Project",
        };

        let mut is_open = true;
        let mut should_submit = false;
        let mut should_cancel = false;
        let php_versions = self.available_php_versions.clone();
        let mysql_versions = self.available_mysql_versions.clone();
        let mariadb_versions = self.available_mariadb_versions.clone();
        let postgres_versions = self.available_postgres_versions.clone();

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut is_open)
            .show(ctx, |ui| {
                let Some(form) = self.form.as_mut() else {
                    return;
                };

                egui::Grid::new("project_form_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Project Root:");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut form.root_path)
                                    .desired_width(280.0)
                                    .hint_text("/path/to/your-project"),
                            );

                            if ui.button("Browse...").clicked() {
                                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                    form.apply_selected_folder(&folder);
                                }
                            }
                        });
                        ui.end_row();

                        ui.label("Project Name:");
                        let name_response = ui.add(
                            egui::TextEdit::singleline(&mut form.name)
                                .desired_width(280.0)
                                .hint_text("Defaults to folder name"),
                        );

                        if name_response.changed() {
                            form.name_edited_manually = !form.name.trim().is_empty();

                            if matches!(form.mode, FormMode::Add) && !form.domain_edited_manually {
                                if form.name.trim().is_empty() {
                                    form.domain.clear();
                                } else {
                                    form.domain = default_domain_for_slug(&slugify(&form.name));
                                }
                            }
                        }
                        ui.end_row();

                        ui.label("Domain:");
                        let domain_response = ui.add(
                            egui::TextEdit::singleline(&mut form.domain)
                                .desired_width(280.0)
                                .hint_text("e.g. api.myapp.test or myapp.local"),
                        );

                        if domain_response.changed() {
                            form.domain_edited_manually = !form.domain.trim().is_empty();
                        }
                        ui.end_row();

                        if !form.domain.trim().is_empty()
                            && requires_hosts_fallback(&form.domain)
                        {
                            ui.label("");
                            ui.colored_label(
                                egui::Color32::from_rgb(210, 153, 34),
                                "Non-.test TLD uses /etc/hosts fallback (requires elevation prompt to sync).",
                            );
                            ui.end_row();
                        }

                        ui.label("Protocol:");
                        ui.horizontal(|ui| {
                            ui.selectable_value(
                                &mut form.protocol,
                                PROTOCOL_HTTP.to_string(),
                                "HTTP",
                            );
                            ui.selectable_value(
                                &mut form.protocol,
                                PROTOCOL_HTTPS.to_string(),
                                "HTTPS (Local CA)",
                            );
                        });
                        ui.end_row();

                        ui.label("Public Subfolder:");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut form.public_subfolder)
                                    .desired_width(190.0)
                                    .hint_text("optional (e.g. public or web)"),
                            );

                            if ui.button("Auto-detect").clicked() {
                                form.auto_detect_from_current_path();
                            }
                        });
                        ui.end_row();

                        ui.label("PHP Version:");
                        let selected_label = if downloads
                            .is_installed(RuntimeKind::Php, &form.php_version)
                        {
                            format!("{} (installed)", form.php_version)
                        } else {
                            format!("{} (will download)", form.php_version)
                        };

                        egui::ComboBox::from_id_salt("project_php_version_combo")
                            .selected_text(selected_label)
                            .width(210.0)
                            .show_ui(ui, |ui| {
                                for version in &php_versions {
                                    let option_label =
                                        if downloads.is_installed(RuntimeKind::Php, version) {
                                            format!("{version} (installed)")
                                        } else {
                                            format!("{version} (will download)")
                                        };

                                    ui.selectable_value(
                                        &mut form.php_version,
                                        version.clone(),
                                        option_label,
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label("Database Engine:");
                        let engine_label = match form.db_engine {
                            None => "None / SQLite",
                            Some(engine) => engine.display_name(),
                        };
                        let mut next_engine = form.db_engine;

                        egui::ComboBox::from_id_salt("project_db_engine_combo")
                            .selected_text(engine_label)
                            .width(210.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut next_engine, None, "None / SQLite");
                                ui.selectable_value(
                                    &mut next_engine,
                                    Some(DbEngine::Mysql),
                                    DbEngine::Mysql.display_name(),
                                );
                                ui.selectable_value(
                                    &mut next_engine,
                                    Some(DbEngine::Mariadb),
                                    DbEngine::Mariadb.display_name(),
                                );
                                ui.selectable_value(
                                    &mut next_engine,
                                    Some(DbEngine::Postgresql),
                                    DbEngine::Postgresql.display_name(),
                                );
                            });

                        if next_engine != form.db_engine {
                            let target_versions: &[String] = match next_engine {
                                None => &[],
                                Some(DbEngine::Mysql) => &mysql_versions,
                                Some(DbEngine::Mariadb) => &mariadb_versions,
                                Some(DbEngine::Postgresql) => &postgres_versions,
                            };
                            form.select_db_engine(next_engine, target_versions);
                        }
                        ui.end_row();

                        if let Some(selected_engine) = form.db_engine {
                            let engine_versions: &[String] = match selected_engine {
                                DbEngine::Mysql => &mysql_versions,
                                DbEngine::Mariadb => &mariadb_versions,
                                DbEngine::Postgresql => &postgres_versions,
                            };
                            let db_kind = selected_engine.runtime_kind();

                            ui.label("Database Version:");
                            if engine_versions.is_empty() {
                                ui.colored_label(
                                    egui::Color32::from_rgb(210, 153, 34),
                                    format!(
                                        "No {} builds available for this OS/arch.",
                                        selected_engine.display_name()
                                    ),
                                );
                            } else {
                                let selected_db_label = if form.db_version.trim().is_empty() {
                                    "Select version".to_string()
                                } else if downloads.is_installed(db_kind, &form.db_version) {
                                    format!("{} (installed)", form.db_version)
                                } else {
                                    format!("{} (will download)", form.db_version)
                                };

                                egui::ComboBox::from_id_salt("project_db_version_combo")
                                    .selected_text(selected_db_label)
                                    .width(210.0)
                                    .show_ui(ui, |ui| {
                                        for version in engine_versions {
                                            let option_label =
                                                if downloads.is_installed(db_kind, version) {
                                                    format!("{version} (installed)")
                                                } else {
                                                    format!("{version} (will download)")
                                                };

                                            ui.selectable_value(
                                                &mut form.db_version,
                                                version.clone(),
                                                option_label,
                                            );
                                        }
                                    });
                            }
                            ui.end_row();

                            ui.label("Database Name:");
                            let default_db_hint = derive_db_name(&slugify(
                                if form.name.trim().is_empty() {
                                    "project"
                                } else {
                                    form.name.trim()
                                },
                            ));
                            ui.add(
                                egui::TextEdit::singleline(&mut form.db_name)
                                    .desired_width(210.0)
                                    .hint_text(format!("default: {default_db_hint}")),
                            );
                            ui.end_row();
                        } else {
                            ui.label("");
                            ui.small(
                                "Uses PHP's built-in pdo_sqlite / sqlite3 extensions (no DB daemon).",
                            );
                            ui.end_row();
                        }
                    });

                if let Some(err) = &form.error {
                    ui.add_space(6.0);
                    ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let submit_label = match form.mode {
                        FormMode::Add => "Add Project",
                        FormMode::Edit { .. } => "Save Changes",
                    };

                    if theme::primary_button(ui, submit_label).clicked() {
                        should_submit = true;
                    }

                    if ui.button("Cancel").clicked() {
                        should_cancel = true;
                    }
                });
            });

        if should_submit {
            self.submit_active_form(downloads, lifecycle, hosts, ipc_client);
        } else if should_cancel || !is_open {
            self.form = None;
            self.pending_db_switch_warning = false;
        }
    }

    /// Renders a warning confirmation modal when editing an existing project changes its database
    /// engine or version, explaining that Phlox does not automatically migrate database data.
    fn render_db_switch_warning(
        &mut self,
        ctx: &egui::Context,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        if !self.pending_db_switch_warning {
            return;
        }

        let Some(form) = self.form.as_ref() else {
            self.pending_db_switch_warning = false;
            return;
        };

        let old_label = form.original_db_label();
        let new_label = form.selected_db_label();
        let mut is_open = true;
        let mut confirm_switch = false;
        let mut cancel_switch = false;

        egui::Window::new("Confirm Database Change")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut is_open)
            .show(ctx, |ui| {
                ui.colored_label(
                    egui::Color32::from_rgb(210, 153, 34),
                    format!("Switching database from {old_label} -> {new_label}."),
                );
                ui.add_space(6.0);
                ui.label(
                    "Phlox does NOT automatically migrate database data between engines or versions.",
                );
                ui.small(
                    "Existing data remains untouched in the previous database's data directory. Export and import manually if you need to transfer data.",
                );
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    if ui.button("Confirm & Save").clicked() {
                        confirm_switch = true;
                    }

                    if ui.button("Cancel").clicked() {
                        cancel_switch = true;
                    }
                });
            });

        if confirm_switch {
            self.persist_active_form(downloads, lifecycle, hosts, ipc_client);
        } else if cancel_switch || !is_open {
            self.pending_db_switch_warning = false;
        }
    }

    /// Renders the removal confirmation dialog reassuring the user that disk files remain intact
    /// and preserving managed databases by default unless the user explicitly checks the drop box.
    fn render_remove_confirmation(
        &mut self,
        ctx: &egui::Context,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        if self.pending_remove.is_none() {
            return;
        }

        let mut is_open = true;
        let mut confirm_remove = false;
        let mut cancel_remove = false;

        egui::Window::new("Remove Project")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut is_open)
            .show(ctx, |ui| {
                let Some(pending) = self.pending_remove.as_mut() else {
                    return;
                };

                ui.label(format!("Remove \"{}\" from Phlox?", pending.project.name));
                ui.add_space(4.0);
                ui.small("Project files on disk will NOT be deleted.");

                if let (Some(engine), Some(db_name)) = (
                    pending.project.parsed_db_engine(),
                    pending.project.effective_db_name(),
                ) {
                    ui.add_space(8.0);
                    ui.small(format!(
                        "By default, the {} database `{db_name}` is preserved.",
                        engine.display_name()
                    ));
                    ui.checkbox(
                        &mut pending.also_drop_database,
                        format!("Also drop database ({db_name})"),
                    );

                    if pending.also_drop_database {
                        ui.colored_label(
                            egui::Color32::from_rgb(218, 54, 51),
                            format!(
                                "Warning: Dropping `{db_name}` permanently deletes its tables and data. Project files on disk will still NOT be deleted."
                            ),
                        );
                    }
                }

                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    if theme::danger_button(ui, "Remove from Phlox").clicked() {
                        confirm_remove = true;
                    }

                    if ui.button("Cancel").clicked() {
                        cancel_remove = true;
                    }
                });
            });

        if confirm_remove {
            if let Some(pending) = self.pending_remove.take() {
                self.confirm_remove(pending, lifecycle, hosts, ipc_client);
            }
        } else if cancel_remove || !is_open {
            self.pending_remove = None;
        }
    }

    /// Validates whether an edit changes the project's database engine or version (requiring
    /// explicit confirmation) before persisting the active form.
    fn submit_active_form(
        &mut self,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(form) = self.form.as_ref() else {
            return;
        };

        if form.has_db_engine_or_version_changed() && !self.pending_db_switch_warning {
            self.pending_db_switch_warning = true;
            return;
        }

        self.persist_active_form(downloads, lifecycle, hosts, ipc_client);
    }

    /// Persists the currently active add/edit form into SQLite, queues PHP and DB runtime downloads
    /// if needed, refreshes `/etc/hosts` sync status, and reloads routes if a running project was edited.
    fn persist_active_form(
        &mut self,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        self.pending_db_switch_warning = false;

        let Some(form) = self.form.clone() else {
            return;
        };

        let Some(registry) = &self.registry else {
            return;
        };

        let public_subfolder = normalize_optional_input(&form.public_subfolder);
        let root_path = PathBuf::from(form.root_path.trim());
        let db_engine = form.db_engine.map(|engine| engine.as_str().to_string());
        let db_version = form.normalized_db_version();
        let db_name = if form.db_engine.is_some() {
            normalize_optional_input(&form.db_name)
        } else {
            None
        };

        let result: Result<Project, RegistryError> = match form.mode {
            FormMode::Add => {
                let explicit_domain = if form.domain_edited_manually {
                    normalize_optional_input(&form.domain)
                } else {
                    None
                };

                registry.add_project(NewProject {
                    name: normalize_optional_input(&form.name),
                    domain: explicit_domain,
                    protocol: Some(form.protocol.clone()),
                    root_path,
                    public_subfolder,
                    php_version: form.php_version.clone(),
                    db_engine,
                    db_version,
                    db_name,
                })
            }
            FormMode::Edit { project_id } => registry.update_project(
                project_id,
                UpdateProject {
                    name: form.name.clone(),
                    domain: form.domain.clone(),
                    protocol: form.protocol.clone(),
                    root_path,
                    public_subfolder,
                    php_version: form.php_version.clone(),
                    db_engine,
                    db_version,
                    db_name,
                },
            ),
        };

        match result {
            Ok(saved) => {
                let verb = match form.mode {
                    FormMode::Add => "Added",
                    FormMode::Edit { .. } => "Updated",
                };

                downloads.ensure_installed(RuntimeKind::Php, &saved.php_version);

                if let (Some(engine), Some(version)) =
                    (saved.parsed_db_engine(), saved.db_version.as_deref())
                {
                    downloads.ensure_installed(engine.runtime_kind(), version);
                }

                self.form = None;
                self.reload();
                hosts.refresh(&self.projects);

                if matches!(form.mode, FormMode::Edit { .. }) && lifecycle.is_running(saved.id) {
                    if let Some(client) = ipc_client {
                        lifecycle.dispatch(
                            client.clone(),
                            saved.id,
                            saved.name.clone(),
                            ProjectActionKind::Restart,
                        );
                        self.banner_message = Some(format!(
                            "{verb} project \"{}\" ({}) and reloading routes.",
                            saved.name, saved.domain
                        ));
                        return;
                    }
                }

                self.banner_message = Some(format!(
                    "{verb} project \"{}\" ({}).",
                    saved.name, saved.domain
                ));
            }
            Err(err) => {
                if let Some(active) = self.form.as_mut() {
                    active.error = Some(err.to_string());
                }
            }
        }
    }

    /// Toggles `project_id` between HTTP and HTTPS in SQLite and reloads Caddy routes with
    /// zero downtime if the project is currently running.
    fn toggle_project_protocol(
        &mut self,
        project_id: i64,
        lifecycle: &mut ProjectLifecycleController,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(registry) = &self.registry else {
            return;
        };

        match registry.toggle_project_protocol(project_id) {
            Ok(updated) => {
                let protocol_upper = updated.protocol.to_ascii_uppercase();
                self.reload();

                if lifecycle.is_running(updated.id) {
                    if let Some(client) = ipc_client {
                        lifecycle.dispatch(
                            client.clone(),
                            updated.id,
                            updated.name.clone(),
                            ProjectActionKind::Restart,
                        );
                        self.banner_message = Some(format!(
                            "Switched \"{}\" ({}) to {} and reloading routes.",
                            updated.name, updated.domain, protocol_upper
                        ));
                        return;
                    }
                }

                self.banner_message = Some(format!(
                    "Switched \"{}\" ({}) to {}.",
                    updated.name, updated.domain, protocol_upper
                ));
            }
            Err(err) => {
                self.registry_error = Some(err.to_string());
            }
        }
    }

    /// Removes `pending.project` from SQLite without deleting any files on disk.
    ///
    /// Stops the project if running, and drops its managed database via `phloxd` ONLY when
    /// `pending.also_drop_database` is explicitly `true`.
    fn confirm_remove(
        &mut self,
        pending: PendingRemoveState,
        lifecycle: &ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        let project = pending.project;

        if lifecycle.is_running(project.id) {
            if let Some(client) = ipc_client {
                let _ = client.stop_project(project.id);
            }
        }

        let mut db_note: Option<String> = None;

        if project.parsed_db_engine().is_some() {
            if pending.also_drop_database {
                if let Some(client) = ipc_client {
                    match client.drop_project_database(project.id) {
                        Ok(status) => {
                            db_note = Some(status.message);
                        }
                        Err(err) => {
                            db_note = Some(format!("Warning: failed to drop database: {err}"));
                        }
                    }
                } else {
                    db_note = Some(
                        "Warning: phloxd is offline, so the database was not dropped.".to_string(),
                    );
                }
            } else if let Some(db_name) = project.effective_db_name() {
                db_note = Some(format!("Database `{db_name}` was preserved."));
            }
        }

        let Some(registry) = &self.registry else {
            self.pending_remove = None;
            return;
        };

        match registry.remove_project(project.id) {
            Ok(_) => {
                self.pending_remove = None;
                let suffix = match db_note {
                    Some(note) => format!(" {note}"),
                    None => String::new(),
                };
                self.banner_message = Some(format!(
                    "Removed \"{}\" from Phlox (files on disk were left untouched).{suffix}",
                    project.name
                ));
                self.reload();
                hosts.refresh(&self.projects);
            }
            Err(err) => {
                self.pending_remove = None;
                self.registry_error = Some(err.to_string());
            }
        }
    }
}

/// Evaluates disk availability for every project in `projects` without mutating metadata.
fn compute_project_path_health(projects: &[Project]) -> BTreeMap<i64, ProjectPathHealth> {
    projects
        .iter()
        .map(|project| (project.id, project.check_path_health()))
        .collect()
}

/// Resolves or allocates persisted TCP ports for every managed `(engine, version)` pair used by
/// `projects` so the UI always displays stable ports matching `phloxd`.
fn load_or_allocate_project_db_ports(
    registry: &ProjectRegistry,
    projects: &[Project],
) -> BTreeMap<(String, String), u16> {
    let mut ports = BTreeMap::new();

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

        let key = (engine.as_str().to_string(), version.to_string());

        if ports.contains_key(&key) {
            continue;
        }

        if let Ok(port) = registry.get_or_allocate_db_port(engine.as_str(), version) {
            ports.insert(key, port);
        }
    }

    ports
}

/// Converts a trimmed text input into `None` when empty or `Some(trimmed)` otherwise.
fn normalize_optional_input(value: &str) -> Option<String> {
    let trimmed = value.trim();

    if trimmed.is_empty() {
        return None;
    }

    Some(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

    /// Creates a unique temp directory for UI panel unit tests.
    fn create_temp_project(name: &str, subfolder: Option<&str>) -> PathBuf {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "phlox-ui-test-{}-{}-{name}",
            std::process::id(),
            id
        ));

        fs::create_dir_all(&root).expect("create temp project");

        if let Some(sub) = subfolder {
            fs::create_dir_all(root.join(sub)).expect("create subfolder");
        }

        root
    }

    #[test]
    fn form_auto_populates_name_and_public_subfolder_on_folder_pick() {
        let project_dir = create_temp_project("my-laravel-site", Some("public"));
        let mut form = ProjectFormState::new_add("8.4.23".to_string());

        form.apply_selected_folder(&project_dir);

        assert_eq!(form.name, default_project_name(&project_dir));
        assert_eq!(form.public_subfolder, "public");
        assert_eq!(form.root_path, project_dir.display().to_string());

        let _ = fs::remove_dir_all(&project_dir);
    }

    #[test]
    fn panel_adds_edits_and_removes_project_without_deleting_files() {
        let project_dir = create_temp_project("shop", Some("web"));
        let second_dir = create_temp_project("blog", None);
        let sentinel = project_dir.join("web").join("index.php");
        fs::write(&sentinel, "<?php echo 'ok';").expect("write sentinel");

        let temp_hosts = project_dir.join("hosts.test");
        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let mut panel = ProjectsPanel::from_registry(registry);
        let mut downloads = RuntimeDownloadController::with_error("test offline".to_string());
        let mut lifecycle = ProjectLifecycleController::new();
        let mut hosts = HostsController::with_hosts_path(
            temp_hosts,
            phlox_core::SetupPlatform::MacOs,
            panel.projects(),
        );
        let php_ver = panel.available_php_versions[0].clone();

        // Add via form.
        let mut add_form = ProjectFormState::new_add(php_ver.clone());
        add_form.apply_selected_folder(&project_dir);
        panel.form = Some(add_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        assert!(panel.form.is_none());
        assert_eq!(panel.projects.len(), 1);
        assert_eq!(panel.projects[0].public_subfolder.as_deref(), Some("web"));

        // Edit domain to a custom non-.test TLD and switch protocol to HTTPS via form.
        let mut edit_form = ProjectFormState::from_project(&panel.projects[0]);
        edit_form.name = "My Shop".to_string();
        edit_form.domain = "shop.local".to_string();
        edit_form.protocol = PROTOCOL_HTTPS.to_string();
        panel.form = Some(edit_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        assert_eq!(panel.projects[0].name, "My Shop");
        assert_eq!(panel.projects[0].domain, "shop.local");
        assert_eq!(panel.projects[0].protocol, "https");
        assert!(hosts.status().expect("hosts status").needs_sync);

        // Inline row protocol toggle flips HTTPS -> HTTP cleanly.
        let project_id = panel.projects[0].id;
        panel.toggle_project_protocol(project_id, &mut lifecycle, None);
        assert_eq!(panel.projects[0].protocol, "http");

        // Inline row protocol toggle flips HTTP -> HTTPS cleanly.
        panel.toggle_project_protocol(project_id, &mut lifecycle, None);
        assert_eq!(panel.projects[0].protocol, "https");

        // Adding a second project with a duplicate domain surfaces an inline validation error.
        let mut dup_form = ProjectFormState::new_add(php_ver);
        dup_form.apply_selected_folder(&second_dir);
        dup_form.domain = "shop.local".to_string();
        dup_form.domain_edited_manually = true;
        panel.form = Some(dup_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        assert!(panel.form.is_some());
        assert!(panel
            .form
            .as_ref()
            .and_then(|f| f.error.as_deref())
            .is_some_and(|err| err.contains("already used")));
        panel.form = None;

        // Remove via confirmation handler.
        let to_remove = PendingRemoveState::new(panel.projects[0].clone());
        panel.confirm_remove(to_remove, &lifecycle, &mut hosts, None);

        assert!(panel.projects.is_empty());
        assert!(sentinel.is_file());

        let _ = fs::remove_dir_all(&project_dir);
        let _ = fs::remove_dir_all(&second_dir);
    }

    #[test]
    fn form_selects_db_engine_version_resolves_connection_details_and_gates_db_switch() {
        let project_dir = create_temp_project("crm", Some("public"));
        let temp_hosts = project_dir.join("hosts.test");
        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let mut panel = ProjectsPanel::from_registry(registry);
        panel.phlox_dir = Some(PathBuf::from("/tmp/phlox-test-dir"));

        let mut downloads = RuntimeDownloadController::with_error("test offline".to_string());
        let mut lifecycle = ProjectLifecycleController::new();
        let mut hosts = HostsController::with_hosts_path(
            temp_hosts,
            phlox_core::SetupPlatform::MacOs,
            panel.projects(),
        );

        let php_ver = panel.available_php_versions[0].clone();
        let mysql_versions = panel.available_db_versions(DbEngine::Mysql).to_vec();
        let pg_versions = panel.available_db_versions(DbEngine::Postgresql).to_vec();
        assert!(!mysql_versions.is_empty());
        assert!(!pg_versions.is_empty());

        // 1. Add project with MySQL selected from catalog versions.
        let mut add_form = ProjectFormState::new_add(php_ver);
        add_form.apply_selected_folder(&project_dir);
        add_form.select_db_engine(Some(DbEngine::Mysql), &mysql_versions);
        assert_eq!(add_form.db_engine, Some(DbEngine::Mysql));
        assert_eq!(add_form.db_version, mysql_versions[0]);
        assert!(!add_form.has_db_engine_or_version_changed());

        panel.form = Some(add_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        assert!(panel.form.is_none());
        assert!(!panel.pending_db_switch_warning);
        assert_eq!(panel.projects.len(), 1);
        assert_eq!(panel.projects[0].parsed_db_engine(), Some(DbEngine::Mysql));
        assert_eq!(
            panel.projects[0].db_version.as_deref(),
            Some(mysql_versions[0].as_str())
        );

        // Connection details resolve with persisted non-3306 port and socket path.
        let conn = panel
            .project_db_connection_details(&panel.projects[0])
            .expect("mysql connection details");
        assert_eq!(conn.engine, DbEngine::Mysql);
        assert_ne!(conn.port, 3306);
        assert_eq!(conn.username, "root");
        assert!(conn.socket_display().ends_with(".sock"));

        // 2. Edit project and switch MySQL -> PostgreSQL: must gate behind switch warning dialog.
        let mut edit_form = ProjectFormState::from_project(&panel.projects[0]);
        assert!(!edit_form.has_db_engine_or_version_changed());
        edit_form.select_db_engine(Some(DbEngine::Postgresql), &pg_versions);
        assert!(edit_form.has_db_engine_or_version_changed());

        panel.form = Some(edit_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        // First submit opens warning modal and does NOT overwrite DB config yet.
        assert!(panel.pending_db_switch_warning);
        assert!(panel.form.is_some());
        assert_eq!(panel.projects[0].parsed_db_engine(), Some(DbEngine::Mysql));

        // Explicit confirmation persists PostgreSQL and resolves PostgreSQL connection details.
        panel.persist_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);
        assert!(!panel.pending_db_switch_warning);
        assert!(panel.form.is_none());
        assert_eq!(
            panel.projects[0].parsed_db_engine(),
            Some(DbEngine::Postgresql)
        );
        assert_eq!(
            panel.projects[0].db_version.as_deref(),
            Some(pg_versions[0].as_str())
        );

        let pg_conn = panel
            .project_db_connection_details(&panel.projects[0])
            .expect("postgres connection details");
        assert_eq!(pg_conn.engine, DbEngine::Postgresql);
        assert_ne!(pg_conn.port, 5432);
        assert_eq!(pg_conn.username, "postgres");

        // 3. Edit project without changing DB engine/version: saves immediately with no warning.
        let mut rename_form = ProjectFormState::from_project(&panel.projects[0]);
        rename_form.name = "CRM Renamed".to_string();
        assert!(!rename_form.has_db_engine_or_version_changed());
        panel.form = Some(rename_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        assert!(!panel.pending_db_switch_warning);
        assert!(panel.form.is_none());
        assert_eq!(panel.projects[0].name, "CRM Renamed");

        let _ = fs::remove_dir_all(&project_dir);
    }

    #[test]
    fn remove_preserves_db_by_default_and_drops_only_when_checkbox_checked() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let dir_a = create_temp_project("preserve-db", None);
        let dir_b = create_temp_project("drop-db", None);
        let sentinel_a = dir_a.join("index.php");
        let sentinel_b = dir_b.join("index.php");
        fs::write(&sentinel_a, "<?php echo 'a';").expect("write sentinel a");
        fs::write(&sentinel_b, "<?php echo 'b';").expect("write sentinel b");

        let sock_path = PathBuf::from("/tmp").join(format!(
            "phx-ui-ipc-{}-{}.sock",
            std::process::id(),
            TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind mock ipc socket");
        let received_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = Arc::clone(&received_lines);

        let server_handle = thread::spawn(move || {
            // Expect exactly one IPC request (from the checked drop removal).
            if let Ok((stream, _)) = listener.accept() {
                let mut writer = stream.try_clone().expect("clone stream");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);

                recorded_clone
                    .lock()
                    .expect("lock")
                    .push(line.trim().to_string());

                let payload = "{\"status\":\"database_dropped\",\"project_id\":2,\"engine\":\"mysql\",\"version\":\"8.4.13.1\",\"db_name\":\"drop_db\",\"dropped\":true,\"message\":\"Dropped MySQL database `drop_db`.\"}\n";
                let _ = writer.write_all(payload.as_bytes());
                let _ = writer.flush();
            }
        });

        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let php_ver = registry.available_php_versions()[0].clone();
        let mysql_ver = registry.available_mysql_versions()[0].clone();

        let proj_a = registry
            .add_project(NewProject {
                name: Some("Preserve DB".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_a.clone(),
                public_subfolder: None,
                php_version: php_ver.clone(),
                db_engine: Some("mysql".to_string()),
                db_version: Some(mysql_ver.clone()),
                db_name: Some("preserve_db".to_string()),
            })
            .expect("add proj a");
        let proj_b = registry
            .add_project(NewProject {
                name: Some("Drop DB".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_b.clone(),
                public_subfolder: None,
                php_version: php_ver,
                db_engine: Some("mysql".to_string()),
                db_version: Some(mysql_ver),
                db_name: Some("drop_db".to_string()),
            })
            .expect("add proj b");

        let mut panel = ProjectsPanel::from_registry(registry);
        let lifecycle = ProjectLifecycleController::new();
        let mut hosts = HostsController::with_hosts_path(
            dir_a.join("hosts.test"),
            phlox_core::SetupPlatform::MacOs,
            panel.projects(),
        );
        let ipc_client = IpcClient::new(sock_path.clone());

        // 1. Default removal leaves `also_drop_database == false` and sends ZERO drop IPC calls.
        let default_remove = PendingRemoveState::new(proj_a);
        assert!(!default_remove.also_drop_database);
        panel.confirm_remove(default_remove, &lifecycle, &mut hosts, Some(&ipc_client));

        assert!(received_lines.lock().expect("lock").is_empty());
        assert!(panel
            .banner_message
            .as_deref()
            .is_some_and(|msg| msg.contains("preserved")));
        assert!(sentinel_a.is_file());

        // 2. Checked removal triggers DropProjectDatabase IPC while still preserving files on disk.
        let mut checked_remove = PendingRemoveState::new(proj_b.clone());
        checked_remove.also_drop_database = true;
        panel.confirm_remove(checked_remove, &lifecycle, &mut hosts, Some(&ipc_client));

        server_handle.join().expect("join mock ipc server");

        let recorded = received_lines.lock().expect("lock");
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0].contains("\"method\":\"drop_project_database\""));
        assert!(recorded[0].contains(&format!("\"project_id\":{}", proj_b.id)));
        assert!(panel
            .banner_message
            .as_deref()
            .is_some_and(|msg| msg.contains("Dropped MySQL database")));
        assert!(sentinel_b.is_file());
        assert!(panel.projects.is_empty());

        let _ = fs::remove_file(&sock_path);
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn flags_missing_root_and_public_subfolder_preserves_metadata_and_recovers_cleanly() {
        let project_dir = create_temp_project("fs-resilient", Some("public"));
        let relink_dir = create_temp_project("fs-relinked", Some("public"));
        let moved_root = project_dir.with_file_name(format!(
            "{}-moved",
            project_dir.file_name().unwrap().to_string_lossy()
        ));
        let public_dir = project_dir.join("public");
        let moved_public = project_dir.join("public-moved");

        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let php_ver = registry.available_php_versions()[0].clone();
        let created = registry
            .add_project(NewProject {
                name: Some("External Drive App".to_string()),
                domain: Some("extapp.test".to_string()),
                protocol: Some(PROTOCOL_HTTPS.to_string()),
                root_path: project_dir.clone(),
                public_subfolder: Some("public".to_string()),
                php_version: php_ver.clone(),
                db_engine: None,
                db_version: None,
                db_name: None,
            })
            .expect("register project");

        let mut panel = ProjectsPanel::from_registry(registry);
        let mut downloads = RuntimeDownloadController::with_error("test offline".to_string());
        let mut lifecycle = ProjectLifecycleController::new();
        let mut hosts = HostsController::with_hosts_path(
            relink_dir.join("hosts.test"),
            phlox_core::SetupPlatform::MacOs,
            panel.projects(),
        );

        assert_eq!(
            panel.project_path_health(created.id),
            Some(&ProjectPathHealth::Available)
        );
        assert!(panel.can_start_project(created.id));

        // 1. Temporarily rename `public/` subfolder: UI flags it and disables Start while preserving metadata.
        fs::rename(&public_dir, &moved_public).expect("rename public");
        panel.refresh_path_health();

        assert!(matches!(
            panel.project_path_health(created.id),
            Some(ProjectPathHealth::PublicSubfolderMissing {
                public_subfolder,
                ..
            }) if public_subfolder == "public"
        ));
        assert!(!panel.can_start_project(created.id));
        assert_eq!(panel.projects()[0].name, "External Drive App");
        assert_eq!(panel.projects()[0].domain, "extapp.test");
        assert_eq!(panel.projects()[0].protocol, PROTOCOL_HTTPS);

        // Restoring `public/` and refreshing restores Available health.
        fs::rename(&moved_public, &public_dir).expect("restore public");
        panel.refresh_path_health();
        assert_eq!(
            panel.project_path_health(created.id),
            Some(&ProjectPathHealth::Available)
        );
        assert!(panel.can_start_project(created.id));

        // 2. Temporarily rename entire project root (simulating unmounted external drive).
        fs::rename(&project_dir, &moved_root).expect("rename root");
        panel.refresh_path_health();

        assert!(matches!(
            panel.project_path_health(created.id),
            Some(ProjectPathHealth::RootMissing { .. })
        ));
        assert!(!panel.can_start_project(created.id));
        assert_eq!(panel.projects()[0].php_version, php_ver);

        // 3. Edit allows relinking the missing project to a valid directory without losing settings.
        let mut edit_form = ProjectFormState::from_project(&panel.projects()[0]);
        edit_form.root_path = relink_dir.display().to_string();
        panel.form = Some(edit_form);
        panel.submit_active_form(&mut downloads, &mut lifecycle, &mut hosts, None);

        assert!(panel.form.is_none());
        assert_eq!(
            panel.project_path_health(created.id),
            Some(&ProjectPathHealth::Available)
        );
        assert!(panel.can_start_project(created.id));
        assert_eq!(panel.projects()[0].domain, "extapp.test");
        assert_eq!(panel.projects()[0].protocol, PROTOCOL_HTTPS);

        // 4. Remove works cleanly even when the project directory is missing on disk.
        fs::remove_dir_all(&relink_dir).expect("delete relinked dir");
        panel.refresh_path_health();
        assert!(!panel.can_start_project(created.id));

        let to_remove = PendingRemoveState::new(panel.projects()[0].clone());
        panel.confirm_remove(to_remove, &lifecycle, &mut hosts, None);
        assert!(panel.projects().is_empty());

        let _ = fs::remove_dir_all(&moved_root);
        let _ = fs::remove_dir_all(&project_dir);
    }
}
