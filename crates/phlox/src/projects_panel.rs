//! Project management UI state, form logic, and `egui` rendering for Phlox.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use phlox_core::{
    default_domain_for_slug, default_project_name, detect_public_subfolder, load_projects_ui_state,
    resolve_phlox_dir, save_projects_ui_state, slugify, DbEngine, IpcClient, NewProject, Project,
    ProjectGroup, ProjectListFilter, ProjectPathHealth, ProjectRegistry, ProjectSortMode,
    ProjectsUiState, RegistryError, RuntimeKind, UpdateProject, DEFAULT_PROTOCOL,
};

use crate::db_connection::{
    format_db_selection_label, resolve_db_connection_details, DbConnectionDetails,
};
use crate::hosts_panel::HostsController;
use crate::project_actions::{ProjectActionKind, ProjectLifecycleController};
use crate::projects_organization::{
    compute_moved_ids, compute_reordered_ids, GroupFormMode, GroupFormState,
};
use crate::runtime_downloads::RuntimeDownloadController;

/// Whether the project editor modal is creating a new project or editing an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormMode {
    /// Creating a new project entry.
    Add,
    /// Editing an existing project identified by its SQLite ID.
    Edit { project_id: i64 },
}

/// Editable form state backing the Add / Edit Project modal dialog.
#[derive(Debug, Clone)]
pub struct ProjectFormState {
    /// Whether creating a new project or editing an existing one.
    pub mode: FormMode,
    /// Project display name.
    pub name: String,
    /// Tracks whether the user manually edited the name field.
    pub name_edited_manually: bool,
    /// Primary local domain (for example `blog.test`).
    pub domain: String,
    /// Tracks whether the user manually edited the domain field.
    pub domain_edited_manually: bool,
    /// Serving protocol (`http` or `https`).
    pub protocol: String,
    /// Per-project web server backend (`Apache` or `Nginx`).
    pub web_server: phlox_core::WebServer,
    /// Project root directory path.
    pub root_path: String,
    /// Optional document root subfolder (for example `public`).
    pub public_subfolder: String,
    /// Assigned PHP version.
    pub php_version: String,
    /// Optional managed Composer version, or `None` to use the machine's default `composer`.
    pub composer_version: Option<String>,
    /// Optional managed database engine.
    pub db_engine: Option<DbEngine>,
    /// Selected database engine version.
    pub db_version: String,
    /// Optional explicit database name override.
    pub db_name: String,
    /// Optional parent project group ID, or `None` when ungrouped.
    pub group_id: Option<i64>,
    /// Original database engine when editing an existing project.
    pub original_db_engine: Option<DbEngine>,
    /// Original database version when editing an existing project.
    pub original_db_version: Option<String>,
    /// Latest validation or persistence error shown inside the modal.
    pub error: Option<String>,
}

impl ProjectFormState {
    /// Creates an empty form for adding a new project with the default PHP version and optional
    /// group preselected, and database defaulting to `None / SQLite`.
    pub fn new_add(default_php_version: String, default_group_id: Option<i64>) -> Self {
        Self {
            mode: FormMode::Add,
            name: String::new(),
            name_edited_manually: false,
            domain: String::new(),
            domain_edited_manually: false,
            protocol: DEFAULT_PROTOCOL.to_string(),
            web_server: phlox_core::WebServer::Apache,
            root_path: String::new(),
            public_subfolder: String::new(),
            php_version: default_php_version,
            composer_version: None,
            db_engine: None,
            db_version: String::new(),
            db_name: String::new(),
            group_id: default_group_id,
            original_db_engine: None,
            original_db_version: None,
            error: None,
        }
    }

    /// Creates a form pre-populated from an existing [`Project`] for editing.
    pub fn from_project(project: &Project) -> Self {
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
            web_server: project.web_server,
            root_path: project.root_path.display().to_string(),
            public_subfolder: project.public_subfolder.clone().unwrap_or_default(),
            php_version: project.php_version.clone(),
            composer_version: project.composer_version.clone(),
            db_engine: parsed_engine,
            db_version,
            db_name: project.db_name.clone().unwrap_or_default(),
            group_id: project.group_id,
            original_db_engine: parsed_engine,
            original_db_version,
            error: None,
        }
    }

    /// Updates the selected database engine and keeps `db_version` bounded by `available_versions`.
    pub fn select_db_engine(&mut self, engine: Option<DbEngine>, available_versions: &[String]) {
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
    pub fn normalized_db_version(&self) -> Option<String> {
        self.db_engine?;
        normalize_optional_input(&self.db_version)
    }

    /// Returns `true` when editing an existing project and either `db_engine` or `db_version`
    /// differs from the project's persisted configuration.
    pub fn has_db_engine_or_version_changed(&self) -> bool {
        if !matches!(self.mode, FormMode::Edit { .. }) {
            return false;
        }

        self.db_engine != self.original_db_engine
            || self.normalized_db_version() != self.original_db_version
    }

    /// Returns a human-readable label describing the original database configuration.
    pub fn original_db_label(&self) -> String {
        format_db_selection_label(self.original_db_engine, self.original_db_version.as_deref())
    }

    /// Returns a human-readable label describing the newly selected database configuration.
    pub fn selected_db_label(&self) -> String {
        let version = self.normalized_db_version();
        format_db_selection_label(self.db_engine, version.as_deref())
    }

    /// Updates the form after the user selects `folder`, auto-filling name, default domain, and `/public` or `/web`.
    pub fn apply_selected_folder(&mut self, folder: &Path) {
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
    pub fn auto_detect_from_current_path(&mut self) {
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
pub struct PendingRemoveState {
    /// Project scheduled for removal from the SQLite registry.
    pub project: Project,
    /// When `true`, also drops the project's managed database via `phloxd`.
    pub also_drop_database: bool,
}

impl PendingRemoveState {
    /// Creates a new removal confirmation state with `also_drop_database` safely unchecked.
    pub fn new(project: Project) -> Self {
        Self {
            project,
            also_drop_database: false,
        }
    }
}

/// Manages the SQLite project registry view, groups, filters, modals, and organization state.
pub struct ProjectsPanel {
    registry: Option<ProjectRegistry>,
    registry_error: Option<String>,
    phlox_dir: Option<PathBuf>,
    projects: Vec<Project>,
    groups: Vec<ProjectGroup>,
    ui_state: ProjectsUiState,
    search_query: String,
    path_health: BTreeMap<i64, ProjectPathHealth>,
    db_ports: BTreeMap<(String, String), u16>,
    available_php_versions: Vec<String>,
    available_mysql_versions: Vec<String>,
    available_mariadb_versions: Vec<String>,
    available_postgres_versions: Vec<String>,
    form: Option<ProjectFormState>,
    group_form: Option<GroupFormState>,
    group_form_revision: u64,
    manage_groups_open: bool,
    pending_delete_group: Option<ProjectGroup>,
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

    /// Initializes [`ProjectsPanel`] with an injected [`ProjectRegistry`] and default `~/.phlox`
    /// UI state directory.
    pub fn from_registry(registry: ProjectRegistry) -> Self {
        Self::from_registry_with_dir(registry, resolve_phlox_dir(None).ok())
    }

    /// Initializes [`ProjectsPanel`] with an injected [`ProjectRegistry`] and explicit `phlox_dir`
    /// for loading and persisting `ui-state.json` (pass `None` to disable disk UI state I/O).
    pub fn from_registry_with_dir(registry: ProjectRegistry, phlox_dir: Option<PathBuf>) -> Self {
        let available_php_versions = registry.available_php_versions().to_vec();
        let available_mysql_versions = registry.available_mysql_versions().to_vec();
        let available_mariadb_versions = registry.available_mariadb_versions().to_vec();
        let available_postgres_versions = registry.available_postgres_versions().to_vec();
        let (projects, mut registry_error) = match registry.list_projects() {
            Ok(list) => (list, None),
            Err(err) => (Vec::new(), Some(err.to_string())),
        };
        let groups = match registry.list_groups() {
            Ok(list) => list,
            Err(err) => {
                if registry_error.is_none() {
                    registry_error = Some(err.to_string());
                }
                Vec::new()
            }
        };
        let mut ui_state = phlox_dir
            .as_deref()
            .and_then(|dir| load_projects_ui_state(dir).ok())
            .unwrap_or_default();

        if sanitize_ui_state(&mut ui_state, &groups, &projects) {
            if let Some(dir) = phlox_dir.as_deref() {
                let _ = save_projects_ui_state(dir, &ui_state);
            }
        }

        let path_health = compute_project_path_health(&projects);
        let db_ports = load_or_allocate_project_db_ports(&registry, &projects);

        Self {
            registry: Some(registry),
            registry_error,
            phlox_dir,
            projects,
            groups,
            ui_state,
            search_query: String::new(),
            path_health,
            db_ports,
            available_php_versions,
            available_mysql_versions,
            available_mariadb_versions,
            available_postgres_versions,
            form: None,
            group_form: None,
            group_form_revision: 0,
            manage_groups_open: false,
            pending_delete_group: None,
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
            groups: Vec::new(),
            ui_state: ProjectsUiState::default(),
            search_query: String::new(),
            path_health: BTreeMap::new(),
            db_ports: BTreeMap::new(),
            available_php_versions: Vec::new(),
            available_mysql_versions: Vec::new(),
            available_mariadb_versions: Vec::new(),
            available_postgres_versions: Vec::new(),
            form: None,
            group_form: None,
            group_form_revision: 0,
            manage_groups_open: false,
            pending_delete_group: None,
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

    /// Returns the currently loaded list of project groups in manual display order.
    pub fn groups(&self) -> &[ProjectGroup] {
        &self.groups
    }

    /// Returns the display name for `group_id`, if it exists in the loaded group list.
    pub fn group_name(&self, group_id: i64) -> Option<&str> {
        self.groups
            .iter()
            .find(|group| group.id == group_id)
            .map(|group| group.name.as_str())
    }

    /// Returns the persisted UI preferences for the Projects panel.
    pub fn ui_state(&self) -> &ProjectsUiState {
        &self.ui_state
    }

    /// Returns the currently active project list filter.
    pub fn selected_filter(&self) -> ProjectListFilter {
        self.ui_state.selected_filter
    }

    /// Updates the active project list filter and persists the UI state.
    pub fn set_selected_filter(&mut self, filter: ProjectListFilter) {
        if self.ui_state.selected_filter == filter {
            return;
        }

        self.ui_state.selected_filter = filter;
        self.persist_ui_state();
    }

    /// Returns the currently active project sort mode.
    pub fn sort_mode(&self) -> ProjectSortMode {
        self.ui_state.sort_mode
    }

    /// Updates the active project sort mode and persists the UI state.
    pub fn set_sort_mode(&mut self, mode: ProjectSortMode) {
        if self.ui_state.sort_mode == mode {
            return;
        }

        self.ui_state.sort_mode = mode;
        self.persist_ui_state();
    }

    /// Returns the current live search query text.
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Updates the live search query text.
    pub fn set_search_query(&mut self, query: String) {
        self.search_query = query;
    }

    /// Returns `true` when the section for `group_id` is currently collapsed.
    pub fn is_group_collapsed(&self, group_id: i64) -> bool {
        self.ui_state.collapsed_group_ids.contains(&group_id)
    }

    /// Toggles the collapsed state of `group_id` and persists the UI state.
    pub fn toggle_group_collapsed(&mut self, group_id: i64) {
        if !self.ui_state.collapsed_group_ids.remove(&group_id) {
            self.ui_state.collapsed_group_ids.insert(group_id);
        }

        self.persist_ui_state();
    }

    /// Returns `true` when the Ungrouped projects section is currently collapsed.
    pub fn is_ungrouped_collapsed(&self) -> bool {
        self.ui_state.ungrouped_collapsed
    }

    /// Toggles the collapsed state of the Ungrouped section and persists the UI state.
    pub fn toggle_ungrouped_collapsed(&mut self) {
        self.ui_state.ungrouped_collapsed = !self.ui_state.ungrouped_collapsed;
        self.persist_ui_state();
    }

    /// Opens the Create Group modal with an empty name input.
    pub fn open_create_group_modal(&mut self) {
        if self.registry.is_none() {
            return;
        }

        self.group_form = Some(GroupFormState::new_create());
        self.group_form_revision = self.group_form_revision.wrapping_add(1);
        self.banner_message = None;
    }

    /// Opens the Rename Group modal pre-populated with `group`'s current name.
    pub fn open_rename_group_modal(&mut self, group: &ProjectGroup) {
        if self.registry.is_none() {
            return;
        }

        self.group_form = Some(GroupFormState::new_rename(group));
        self.group_form_revision = self.group_form_revision.wrapping_add(1);
        self.banner_message = None;
    }

    /// Returns the revision counter incremented whenever the Create / Rename Group modal opens.
    pub fn group_form_revision(&self) -> u64 {
        self.group_form_revision
    }

    /// Closes the active Create / Rename Group modal without saving.
    pub fn close_group_form_modal(&mut self) {
        self.group_form = None;
    }

    /// Returns a reference to the active Create / Rename Group form state, if open.
    pub fn active_group_form(&self) -> Option<&GroupFormState> {
        self.group_form.as_ref()
    }

    /// Returns a mutable reference to the active Create / Rename Group form state, if open.
    pub fn active_group_form_mut(&mut self) -> Option<&mut GroupFormState> {
        self.group_form.as_mut()
    }

    /// Persists the active Create / Rename Group modal into SQLite, reloading groups on success
    /// or surfacing validation errors inline in the modal.
    pub fn submit_group_form(&mut self) {
        let Some(form) = self.group_form.clone() else {
            return;
        };

        let Some(registry) = &self.registry else {
            return;
        };

        let result = match form.mode {
            GroupFormMode::Create => registry.create_group(&form.name),
            GroupFormMode::Rename { group_id } => registry.rename_group(group_id, &form.name),
        };

        match result {
            Ok(saved) => {
                self.group_form = None;
                self.reload();
                self.banner_message = Some(match form.mode {
                    GroupFormMode::Create => format!("Created group \"{}\".", saved.name),
                    GroupFormMode::Rename { .. } => {
                        format!("Renamed group to \"{}\".", saved.name)
                    }
                });
            }
            Err(err) => {
                if let Some(active) = self.group_form.as_mut() {
                    active.error = Some(err.to_string());
                }
            }
        }
    }

    /// Opens the Manage Groups modal.
    pub fn open_manage_groups_modal(&mut self) {
        if self.registry.is_none() {
            return;
        }

        self.manage_groups_open = true;
    }

    /// Closes the Manage Groups modal.
    pub fn close_manage_groups_modal(&mut self) {
        self.manage_groups_open = false;
    }

    /// Returns `true` when the Manage Groups modal is open.
    pub fn is_manage_groups_open(&self) -> bool {
        self.manage_groups_open
    }

    /// Opens the Delete Group confirmation modal for `group`.
    pub fn open_delete_group_modal(&mut self, group: ProjectGroup) {
        self.pending_delete_group = Some(group);
    }

    /// Closes the Delete Group confirmation modal without deleting the group.
    pub fn close_delete_group_modal(&mut self) {
        self.pending_delete_group = None;
    }

    /// Returns the group pending deletion confirmation, if any.
    pub fn pending_delete_group(&self) -> Option<&ProjectGroup> {
        self.pending_delete_group.as_ref()
    }

    /// Deletes `group` from SQLite (leaving its member projects ungrouped) and reloads state.
    pub fn confirm_delete_group(&mut self, group: ProjectGroup) {
        let Some(registry) = &self.registry else {
            self.pending_delete_group = None;
            return;
        };

        match registry.delete_group(group.id) {
            Ok(_) => {
                self.pending_delete_group = None;
                self.reload();
                self.banner_message = Some(format!(
                    "Deleted group \"{}\". Its projects are now ungrouped.",
                    group.name
                ));
            }
            Err(err) => {
                self.pending_delete_group = None;
                self.registry_error = Some(err.to_string());
            }
        }
    }

    /// Moves `group_id` one position earlier in the manual group display order.
    pub fn move_group_up(&mut self, group_id: i64) {
        self.move_group_by(group_id, -1);
    }

    /// Moves `group_id` one position later in the manual group display order.
    pub fn move_group_down(&mut self, group_id: i64) {
        self.move_group_by(group_id, 1);
    }

    /// Assigns `project_id` to `group_id` (or ungroups it when `None`) and reloads the list.
    pub fn assign_project_group(&mut self, project_id: i64, group_id: Option<i64>) {
        let Some(registry) = &self.registry else {
            return;
        };

        match registry.set_project_group(project_id, group_id) {
            Ok(updated) => {
                self.reload();
                let target_label = match updated.group_id.and_then(|gid| self.group_name(gid)) {
                    Some(name) => format!("group \"{name}\""),
                    None => "Ungrouped".to_string(),
                };
                self.banner_message = Some(format!(
                    "Moved \"{}\" to {target_label}.",
                    updated.name
                ));
            }
            Err(err) => {
                self.registry_error = Some(err.to_string());
            }
        }
    }

    /// Toggles the pinned status of `project_id` in SQLite and reloads the list.
    pub fn toggle_project_pinned(&mut self, project_id: i64) {
        let Some(registry) = &self.registry else {
            return;
        };

        match registry.toggle_project_pinned(project_id) {
            Ok(_) => {
                self.reload();
            }
            Err(err) => {
                self.registry_error = Some(err.to_string());
            }
        }
    }

    /// Moves `project_id` one position up within `scope_ordered_ids`, switching to manual sort.
    pub fn move_project_up(&mut self, project_id: i64, scope_ordered_ids: &[i64]) {
        self.move_project_by(project_id, scope_ordered_ids, -1);
    }

    /// Moves `project_id` one position down within `scope_ordered_ids`, switching to manual sort.
    pub fn move_project_down(&mut self, project_id: i64, scope_ordered_ids: &[i64]) {
        self.move_project_by(project_id, scope_ordered_ids, 1);
    }

    /// Handles dropping `dragged_id` onto `target_id` inside `target_group_id`, reassigning groups
    /// and syncing pinned status when crossing boundaries, then persisting the new manual order.
    pub fn drop_project_on_project(
        &mut self,
        dragged_id: i64,
        target_id: i64,
        target_group_id: Option<i64>,
        target_scope_ids: &[i64],
    ) {
        if dragged_id == target_id {
            return;
        }

        let Some((current_group_id, dragged_is_pinned)) = self
            .projects
            .iter()
            .find(|project| project.id == dragged_id)
            .map(|project| (project.group_id, project.is_pinned))
        else {
            return;
        };

        let Some(target_is_pinned) = self
            .projects
            .iter()
            .find(|project| project.id == target_id)
            .map(|project| project.is_pinned)
        else {
            return;
        };

        let Some(registry) = &self.registry else {
            return;
        };

        if current_group_id != target_group_id {
            if let Err(err) = registry.set_project_group(dragged_id, target_group_id) {
                self.registry_error = Some(err.to_string());
                return;
            }
        }

        if dragged_is_pinned != target_is_pinned {
            if let Err(err) = registry.set_project_pinned(dragged_id, target_is_pinned) {
                self.registry_error = Some(err.to_string());
                self.reload();
                return;
            }
        }

        if let Some(reordered) = compute_reordered_ids(target_scope_ids, dragged_id, target_id) {
            if let Err(err) = registry.reorder_projects(&reordered) {
                self.registry_error = Some(err.to_string());
                self.reload();
                return;
            }

            self.ensure_manual_sort_mode();
        }

        self.reload();
    }

    /// Handles dropping `dragged_id` onto a group header (`Some(gid)`) or Ungrouped (`None`).
    pub fn drop_project_on_group(&mut self, dragged_id: i64, target_group_id: Option<i64>) {
        let current_group_id = self
            .projects
            .iter()
            .find(|project| project.id == dragged_id)
            .map(|project| project.group_id);

        if let Some(current_group_id) = current_group_id {
            if current_group_id != target_group_id {
                self.assign_project_group(dragged_id, target_group_id);
            }
        }
    }

    /// Persists the current [`ProjectsUiState`] to `<phlox_dir>/ui-state.json` when available.
    fn persist_ui_state(&self) {
        if let Some(dir) = self.phlox_dir.as_deref() {
            let _ = save_projects_ui_state(dir, &self.ui_state);
        }
    }

    /// Switches `ui_state.sort_mode` to [`ProjectSortMode::Manual`] and persists if it changed.
    fn ensure_manual_sort_mode(&mut self) {
        if self.ui_state.sort_mode != ProjectSortMode::Manual {
            self.ui_state.sort_mode = ProjectSortMode::Manual;
            self.persist_ui_state();
        }
    }

    /// Shifts `group_id` by `delta` in manual group order and persists the updated order.
    fn move_group_by(&mut self, group_id: i64, delta: isize) {
        let current_ids: Vec<i64> = self.groups.iter().map(|group| group.id).collect();
        let Some(reordered) = compute_moved_ids(&current_ids, group_id, delta) else {
            return;
        };

        let Some(registry) = &self.registry else {
            return;
        };

        match registry.reorder_groups(&reordered) {
            Ok(()) => self.reload(),
            Err(err) => self.registry_error = Some(err.to_string()),
        }
    }

    /// Shifts `project_id` by `delta` within `scope_ordered_ids`, switching to manual sort mode.
    fn move_project_by(&mut self, project_id: i64, scope_ordered_ids: &[i64], delta: isize) {
        let Some(reordered) = compute_moved_ids(scope_ordered_ids, project_id, delta) else {
            return;
        };

        let Some(registry) = &self.registry else {
            return;
        };

        match registry.reorder_projects(&reordered) {
            Ok(()) => {
                self.ensure_manual_sort_mode();
                self.reload();
            }
            Err(err) => {
                self.registry_error = Some(err.to_string());
            }
        }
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

    /// Reloads the project list, project groups, and persisted database ports from SQLite.
    pub fn reload(&mut self) {
        let Some(registry) = &self.registry else {
            return;
        };

        let mut error_message: Option<String> = None;

        match registry.list_projects() {
            Ok(projects) => {
                self.db_ports = load_or_allocate_project_db_ports(registry, &projects);
                self.path_health = compute_project_path_health(&projects);
                self.projects = projects;
            }
            Err(err) => {
                error_message = Some(err.to_string());
            }
        }

        match registry.list_groups() {
            Ok(groups) => {
                self.groups = groups;
                if sanitize_ui_state(&mut self.ui_state, &self.groups, &self.projects) {
                    self.persist_ui_state();
                }
            }
            Err(err) => {
                if error_message.is_none() {
                    error_message = Some(err.to_string());
                }
            }
        }

        self.registry_error = error_message;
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

    /// Opens the Add Project modal when the registry and PHP catalog are ready, pre-selecting the
    /// active group filter if one is currently selected.
    pub fn open_add_project_modal(&mut self) {
        if self.registry.is_none() || self.available_php_versions.is_empty() {
            return;
        }

        let default_php = self
            .available_php_versions
            .first()
            .cloned()
            .unwrap_or_default();
        let default_group_id = match self.ui_state.selected_filter {
            ProjectListFilter::Group(gid) => Some(gid),
            _ => None,
        };

        self.form = Some(ProjectFormState::new_add(default_php, default_group_id));
        self.banner_message = None;
    }

    /// Returns `true` when the registry and PHP catalog are ready to add new projects.
    pub fn can_add_project(&self) -> bool {
        self.registry.is_some() && !self.available_php_versions.is_empty()
    }

    /// Returns available catalog PHP versions for project selection.
    pub fn available_php_versions(&self) -> &[String] {
        &self.available_php_versions
    }

    /// Returns the latest registry error message, if any.
    pub fn registry_error(&self) -> Option<&str> {
        self.registry_error.as_deref()
    }

    /// Returns the latest informational banner message, if any.
    pub fn banner_message(&self) -> Option<&str> {
        self.banner_message.as_deref()
    }

    /// Sets the informational banner message shown at the top of the Projects view.
    pub fn set_banner_message(&mut self, message: Option<String>) {
        self.banner_message = message;
    }

    /// Returns `true` when the expandable details drawer for `project_id` is open.
    pub fn is_project_expanded(&self, project_id: i64) -> bool {
        self.expanded_projects.contains(&project_id)
    }

    /// Toggles the expandable details drawer for `project_id`.
    pub fn toggle_project_expanded(&mut self, project_id: i64) {
        if !self.expanded_projects.remove(&project_id) {
            self.expanded_projects.insert(project_id);
        }
    }

    /// Opens the Edit Project modal populated from `project`.
    pub fn open_edit_project_modal(&mut self, project: &Project) {
        self.form = Some(ProjectFormState::from_project(project));
        self.pending_db_switch_warning = false;
        self.banner_message = None;
    }

    /// Closes the active Add / Edit Project modal and any pending DB switch warning.
    pub fn close_form_modal(&mut self) {
        self.form = None;
        self.pending_db_switch_warning = false;
    }

    /// Returns a reference to the active Add / Edit Project form state, if open.
    pub fn active_form(&self) -> Option<&ProjectFormState> {
        self.form.as_ref()
    }

    /// Returns a mutable reference to the active Add / Edit Project form state, if open.
    pub fn active_form_mut(&mut self) -> Option<&mut ProjectFormState> {
        self.form.as_mut()
    }

    /// Returns `true` when the database engine/version switch confirmation dialog is open.
    pub fn is_db_switch_warning_open(&self) -> bool {
        self.pending_db_switch_warning
    }

    /// Dismisses the database switch confirmation dialog without closing the project form.
    pub fn cancel_db_switch_warning(&mut self) {
        self.pending_db_switch_warning = false;
    }

    /// Opens the Remove Project confirmation modal for `project`.
    pub fn open_remove_modal(&mut self, project: Project) {
        self.pending_remove = Some(PendingRemoveState::new(project));
    }

    /// Closes the Remove Project confirmation modal without removing the project.
    pub fn close_remove_modal(&mut self) {
        self.pending_remove = None;
    }

    /// Returns a reference to the pending remove confirmation state, if open.
    pub fn pending_remove(&self) -> Option<&PendingRemoveState> {
        self.pending_remove.as_ref()
    }

    /// Returns a mutable reference to the pending remove confirmation state, if open.
    pub fn pending_remove_mut(&mut self) -> Option<&mut PendingRemoveState> {
        self.pending_remove.as_mut()
    }

    /// Validates whether an edit changes the project's database engine or version (requiring
    /// explicit confirmation) before persisting the active form.
    pub fn submit_active_form(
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
    pub fn persist_active_form(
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
                    web_server: Some(form.web_server),
                    root_path,
                    public_subfolder,
                    php_version: form.php_version.clone(),
                    composer_version: form.composer_version.clone(),
                    db_engine,
                    db_version,
                    db_name,
                    group_id: form.group_id,
                })
            }
            FormMode::Edit { project_id } => registry.update_project(
                project_id,
                UpdateProject {
                    name: form.name.clone(),
                    domain: form.domain.clone(),
                    protocol: form.protocol.clone(),
                    web_server: form.web_server,
                    root_path,
                    public_subfolder,
                    php_version: form.php_version.clone(),
                    composer_version: form.composer_version.clone(),
                    db_engine,
                    db_version,
                    db_name,
                    group_id: form.group_id,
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

                if saved.web_server == phlox_core::WebServer::Nginx {
                    if let Some(nginx_version) =
                        downloads.latest_available_version(RuntimeKind::Nginx)
                    {
                        downloads.ensure_installed(RuntimeKind::Nginx, &nginx_version);
                    }
                }

                if let Some(composer_version) = saved.composer_version.as_deref() {
                    downloads.ensure_installed(RuntimeKind::Composer, composer_version);
                }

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
    pub fn toggle_project_protocol(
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
    pub fn confirm_remove(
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

/// Sanitizes `ui_state` against the loaded `groups` and `projects` lists, resetting stale group
/// or `Ungrouped` filters to [`ProjectListFilter::All`] and pruning deleted IDs from
/// `collapsed_group_ids`.
///
/// Returns `true` if any field of `ui_state` was modified.
fn sanitize_ui_state(
    ui_state: &mut ProjectsUiState,
    groups: &[ProjectGroup],
    projects: &[Project],
) -> bool {
    let valid_ids: BTreeSet<i64> = groups.iter().map(|group| group.id).collect();
    let mut changed = false;

    if let ProjectListFilter::Group(gid) = ui_state.selected_filter {
        if !valid_ids.contains(&gid) {
            ui_state.selected_filter = ProjectListFilter::All;
            changed = true;
        }
    }

    if ui_state.selected_filter == ProjectListFilter::Ungrouped
        && (groups.is_empty() || !projects.iter().any(|project| project.group_id.is_none()))
    {
        ui_state.selected_filter = ProjectListFilter::All;
        changed = true;
    }

    let before_len = ui_state.collapsed_group_ids.len();
    ui_state
        .collapsed_group_ids
        .retain(|gid| valid_ids.contains(gid));

    if ui_state.collapsed_group_ids.len() != before_len {
        changed = true;
    }

    changed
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

    use phlox_core::PROTOCOL_HTTPS;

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
        let mut form = ProjectFormState::new_add("8.4.23".to_string(), None);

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
        let mut panel = ProjectsPanel::from_registry_with_dir(registry, None);
        let mut downloads = RuntimeDownloadController::with_error("test offline".to_string());
        let mut lifecycle = ProjectLifecycleController::new();
        let mut hosts = HostsController::with_hosts_path(
            temp_hosts,
            phlox_core::SetupPlatform::MacOs,
            panel.projects(),
        );
        let php_ver = panel.available_php_versions[0].clone();

        // Add via form.
        let mut add_form = ProjectFormState::new_add(php_ver.clone(), None);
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
        let mut dup_form = ProjectFormState::new_add(php_ver, None);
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
        let mut panel = ProjectsPanel::from_registry_with_dir(
            registry,
            Some(PathBuf::from("/tmp/phlox-test-dir")),
        );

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
        let mut add_form = ProjectFormState::new_add(php_ver, None);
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

        // Connection details resolve with persisted port and socket path.
        let conn = panel
            .project_db_connection_details(&panel.projects[0])
            .expect("mysql connection details");
        assert_eq!(conn.engine, DbEngine::Mysql);
        assert!(conn.port > 0);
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
                composer_version: None,
                web_server: None,
                db_engine: Some("mysql".to_string()),
                db_version: Some(mysql_ver.clone()),
                db_name: Some("preserve_db".to_string()),
                group_id: None,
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
                composer_version: None,
                web_server: None,
                db_engine: Some("mysql".to_string()),
                db_version: Some(mysql_ver),
                db_name: Some("drop_db".to_string()),
                group_id: None,
            })
            .expect("add proj b");

        let mut panel = ProjectsPanel::from_registry_with_dir(registry, None);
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
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("register project");

        let mut panel = ProjectsPanel::from_registry_with_dir(registry, None);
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

    #[test]
    fn panel_creates_renames_reorders_deletes_groups_and_sanitizes_stale_filter() {
        let phlox_dir = create_temp_project("ui-state-groups", None);
        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let mut panel = ProjectsPanel::from_registry_with_dir(registry, Some(phlox_dir.clone()));

        // Create two groups via modal.
        panel.open_create_group_modal();
        panel.active_group_form_mut().expect("group form").name = "Clients".to_string();
        panel.submit_group_form();
        assert!(panel.active_group_form().is_none());
        assert_eq!(panel.groups().len(), 1);
        assert_eq!(panel.groups()[0].name, "Clients");

        panel.open_create_group_modal();
        panel.active_group_form_mut().expect("group form").name = "Internal".to_string();
        panel.submit_group_form();
        assert_eq!(panel.groups().len(), 2);

        let clients_id = panel.groups()[0].id;
        let internal_id = panel.groups()[1].id;

        // Duplicate group name surfaces an inline form error and keeps modal open.
        panel.open_create_group_modal();
        panel.active_group_form_mut().expect("group form").name = "clients".to_string();
        panel.submit_group_form();
        assert!(panel
            .active_group_form()
            .and_then(|f| f.error.as_deref())
            .is_some());
        panel.close_group_form_modal();

        // Rename "Internal" -> "Tools".
        let internal_group = panel.groups()[1].clone();
        panel.open_rename_group_modal(&internal_group);
        panel.active_group_form_mut().expect("rename form").name = "Tools".to_string();
        panel.submit_group_form();
        assert_eq!(panel.group_name(internal_id), Some("Tools"));

        // Reorder: move "Tools" up ahead of "Clients".
        panel.move_group_up(internal_id);
        assert_eq!(
            panel.groups().iter().map(|g| g.id).collect::<Vec<_>>(),
            vec![internal_id, clients_id]
        );

        // Select "Clients" filter and collapse it; pre-selects group in Add Project modal.
        panel.set_selected_filter(ProjectListFilter::Group(clients_id));
        panel.toggle_group_collapsed(clients_id);
        assert!(panel.is_group_collapsed(clients_id));
        panel.open_add_project_modal();
        assert_eq!(
            panel.active_form().expect("add form").group_id,
            Some(clients_id)
        );
        panel.close_form_modal();

        // Deleting the selected group resets `selected_filter` to `All` and prunes collapsed IDs.
        let clients_group = panel
            .groups()
            .iter()
            .find(|g| g.id == clients_id)
            .expect("clients group")
            .clone();
        panel.open_delete_group_modal(clients_group.clone());
        assert_eq!(
            panel.pending_delete_group().map(|g| g.id),
            Some(clients_id)
        );
        panel.confirm_delete_group(clients_group);

        assert!(panel.pending_delete_group().is_none());
        assert_eq!(panel.groups().len(), 1);
        assert_eq!(panel.selected_filter(), ProjectListFilter::All);
        assert!(!panel.is_group_collapsed(clients_id));

        let _ = fs::remove_dir_all(&phlox_dir);
    }

    #[test]
    fn panel_toggles_pin_assigns_groups_and_switches_to_manual_sort_on_reorder() {
        let phlox_dir = create_temp_project("ui-state-org", None);
        let dir_a = create_temp_project("org-a", None);
        let dir_b = create_temp_project("org-b", None);
        let dir_c = create_temp_project("org-c", None);

        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let php_ver = registry.available_php_versions()[0].clone();
        let group = registry.create_group("Work").expect("create group");

        let proj_a = registry
            .add_project(NewProject {
                name: Some("Alpha".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_a.clone(),
                public_subfolder: None,
                php_version: php_ver.clone(),
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: Some(group.id),
            })
            .expect("add alpha");
        let proj_b = registry
            .add_project(NewProject {
                name: Some("Beta".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_b.clone(),
                public_subfolder: None,
                php_version: php_ver.clone(),
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: Some(group.id),
            })
            .expect("add beta");
        let proj_c = registry
            .add_project(NewProject {
                name: Some("Gamma".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_c.clone(),
                public_subfolder: None,
                php_version: php_ver,
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("add gamma");

        let mut panel = ProjectsPanel::from_registry_with_dir(registry, Some(phlox_dir.clone()));

        // Toggle pin on Alpha.
        panel.toggle_project_pinned(proj_a.id);
        assert!(
            panel
                .projects()
                .iter()
                .find(|p| p.id == proj_a.id)
                .expect("alpha")
                .is_pinned
        );

        // Assign Gamma to Work group.
        panel.assign_project_group(proj_c.id, Some(group.id));
        assert_eq!(
            panel
                .projects()
                .iter()
                .find(|p| p.id == proj_c.id)
                .expect("gamma")
                .group_id,
            Some(group.id)
        );

        // Switch to NameAsc, then manually move Beta up: sort_mode must switch to Manual.
        panel.set_sort_mode(ProjectSortMode::NameAsc);
        assert_eq!(panel.sort_mode(), ProjectSortMode::NameAsc);

        panel.move_project_up(proj_b.id, &[proj_a.id, proj_b.id, proj_c.id]);
        assert_eq!(panel.sort_mode(), ProjectSortMode::Manual);

        let beta = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_b.id)
            .expect("beta");
        let alpha = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_a.id)
            .expect("alpha");
        assert!(beta.sort_order < alpha.sort_order);

        // Cross-group drop: move Gamma back to Ungrouped via drop_project_on_group.
        panel.drop_project_on_group(proj_c.id, None);
        assert_eq!(
            panel
                .projects()
                .iter()
                .find(|p| p.id == proj_c.id)
                .expect("gamma")
                .group_id,
            None
        );

        // Drop Gamma onto Alpha inside Work group: reassigns group and reorders to index 0.
        panel.set_sort_mode(ProjectSortMode::RecentlyStarted);
        panel.drop_project_on_project(
            proj_c.id,
            proj_a.id,
            Some(group.id),
            &[proj_a.id, proj_b.id],
        );
        assert_eq!(panel.sort_mode(), ProjectSortMode::Manual);
        let gamma = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_c.id)
            .expect("gamma");
        assert_eq!(gamma.group_id, Some(group.id));
        assert_eq!(gamma.sort_order, 0);

        let _ = fs::remove_dir_all(&phlox_dir);
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
        let _ = fs::remove_dir_all(&dir_c);
    }

    #[test]
    fn sanitizes_ungrouped_filter_when_no_ungrouped_projects_or_no_groups_remain() {
        let phlox_dir = create_temp_project("ui-state-ungrouped", None);
        let dir_a = create_temp_project("ungrouped-a", None);

        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let php_ver = registry.available_php_versions()[0].clone();
        let group = registry.create_group("Clients").expect("create group");
        let proj = registry
            .add_project(NewProject {
                name: Some("Solo".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_a.clone(),
                public_subfolder: None,
                php_version: php_ver,
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("add ungrouped project");

        let mut panel = ProjectsPanel::from_registry_with_dir(registry, Some(phlox_dir.clone()));
        panel.set_selected_filter(ProjectListFilter::Ungrouped);
        assert_eq!(panel.selected_filter(), ProjectListFilter::Ungrouped);

        // Assigning the last ungrouped project into a group resets filter to All and persists.
        panel.assign_project_group(proj.id, Some(group.id));
        assert_eq!(panel.selected_filter(), ProjectListFilter::All);
        let persisted = load_projects_ui_state(&phlox_dir).expect("load persisted ui state");
        assert_eq!(persisted.selected_filter, ProjectListFilter::All);

        // Move project back to Ungrouped, re-select Ungrouped, then delete the only group.
        panel.assign_project_group(proj.id, None);
        panel.set_selected_filter(ProjectListFilter::Ungrouped);
        assert_eq!(panel.selected_filter(), ProjectListFilter::Ungrouped);

        panel.confirm_delete_group(group);
        assert!(panel.groups().is_empty());
        assert_eq!(panel.selected_filter(), ProjectListFilter::All);
        let persisted_after_delete =
            load_projects_ui_state(&phlox_dir).expect("load persisted ui state after delete");
        assert_eq!(persisted_after_delete.selected_filter, ProjectListFilter::All);

        let _ = fs::remove_dir_all(&phlox_dir);
        let _ = fs::remove_dir_all(&dir_a);
    }

    #[test]
    fn drop_project_on_project_syncs_pinned_status_across_partitions() {
        let phlox_dir = create_temp_project("ui-state-pin-drop", None);
        let dir_a = create_temp_project("pin-a", None);
        let dir_b = create_temp_project("pin-b", None);
        let dir_c = create_temp_project("pin-c", None);

        let registry = ProjectRegistry::open_in_memory().expect("open in-memory registry");
        let php_ver = registry.available_php_versions()[0].clone();

        let proj_a = registry
            .add_project(NewProject {
                name: Some("Alpha".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_a.clone(),
                public_subfolder: None,
                php_version: php_ver.clone(),
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("add alpha");
        let proj_b = registry
            .add_project(NewProject {
                name: Some("Beta".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_b.clone(),
                public_subfolder: None,
                php_version: php_ver.clone(),
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("add beta");
        let proj_c = registry
            .add_project(NewProject {
                name: Some("Gamma".to_string()),
                domain: None,
                protocol: None,
                root_path: dir_c.clone(),
                public_subfolder: None,
                php_version: php_ver,
                composer_version: None,
                web_server: None,
                db_engine: None,
                db_version: None,
                db_name: None,
                group_id: None,
            })
            .expect("add gamma");

        let mut panel = ProjectsPanel::from_registry_with_dir(registry, Some(phlox_dir.clone()));
        panel.toggle_project_pinned(proj_a.id);

        // Drag unpinned Gamma onto pinned Alpha (target partition is pinned: [Alpha]).
        panel.drop_project_on_project(proj_c.id, proj_a.id, None, &[proj_a.id]);
        let gamma_after_pin = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_c.id)
            .expect("gamma");
        let alpha_after_pin = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_a.id)
            .expect("alpha");
        assert!(gamma_after_pin.is_pinned);
        assert!(gamma_after_pin.sort_order < alpha_after_pin.sort_order);

        // Drag pinned Gamma onto unpinned Beta (target partition is unpinned: [Beta]).
        panel.drop_project_on_project(proj_c.id, proj_b.id, None, &[proj_b.id]);
        let gamma_after_unpin = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_c.id)
            .expect("gamma");
        let beta_after_unpin = panel
            .projects()
            .iter()
            .find(|p| p.id == proj_b.id)
            .expect("beta");
        assert!(!gamma_after_unpin.is_pinned);
        assert!(gamma_after_unpin.sort_order < beta_after_unpin.sort_order);

        let _ = fs::remove_dir_all(&phlox_dir);
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
        let _ = fs::remove_dir_all(&dir_c);
    }
}
