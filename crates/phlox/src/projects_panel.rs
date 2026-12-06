//! Project management UI state, form logic, and `egui` rendering for Phlox.

use std::path::{Path, PathBuf};

use eframe::egui;
use phlox_core::{
    default_domain_for_slug, default_project_name, detect_public_subfolder,
    requires_hosts_fallback, slugify, IpcClient, NewProject, Project, ProjectRegistry,
    RegistryError, RuntimeKind, UpdateProject, DEFAULT_PROTOCOL, PROTOCOL_HTTP, PROTOCOL_HTTPS,
};

use crate::hosts_panel::HostsController;
use crate::php_ini::PhpIniController;
use crate::project_actions::{ProjectActionKind, ProjectLifecycleController};
use crate::runtime_downloads::RuntimeDownloadController;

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
    error: Option<String>,
}

impl ProjectFormState {
    /// Creates an empty form for adding a new project with the default PHP version preselected.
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
            error: None,
        }
    }

    /// Creates a form pre-populated from an existing [`Project`] for editing.
    fn from_project(project: &Project) -> Self {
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
            error: None,
        }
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

/// Manages the SQLite project registry view, add/edit modal, and remove confirmation in `egui`.
pub struct ProjectsPanel {
    registry: Option<ProjectRegistry>,
    registry_error: Option<String>,
    projects: Vec<Project>,
    available_php_versions: Vec<String>,
    form: Option<ProjectFormState>,
    pending_remove: Option<Project>,
    banner_message: Option<String>,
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
        let (projects, registry_error) = match registry.list_projects() {
            Ok(list) => (list, None),
            Err(err) => (Vec::new(), Some(err.to_string())),
        };

        Self {
            registry: Some(registry),
            registry_error,
            projects,
            available_php_versions,
            form: None,
            pending_remove: None,
            banner_message: None,
        }
    }

    /// Initializes [`ProjectsPanel`] in an error state when opening the SQLite registry failed.
    pub fn with_error(error: String) -> Self {
        Self {
            registry: None,
            registry_error: Some(error),
            projects: Vec::new(),
            available_php_versions: Vec::new(),
            form: None,
            pending_remove: None,
            banner_message: None,
        }
    }

    /// Returns the currently loaded list of registered projects.
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// Reloads the project list from SQLite and updates any cached registry error.
    pub fn reload(&mut self) {
        let Some(registry) = &self.registry else {
            return;
        };

        match registry.list_projects() {
            Ok(projects) => {
                self.projects = projects;
                self.registry_error = None;
            }
            Err(err) => {
                self.registry_error = Some(err.to_string());
            }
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
        php_ini: &mut PhpIniController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        ui.horizontal(|ui| {
            ui.heading("Projects");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_add = self.registry.is_some() && !self.available_php_versions.is_empty();

                if ui
                    .add_enabled(can_add, egui::Button::new("+ Add Project"))
                    .clicked()
                {
                    let default_php = self
                        .available_php_versions
                        .first()
                        .cloned()
                        .unwrap_or_default();

                    self.form = Some(ProjectFormState::new_add(default_php));
                    self.banner_message = None;
                }
            });
        });

        ui.add_space(6.0);

        if let Some(err) = &self.registry_error {
            ui.colored_label(
                egui::Color32::from_rgb(218, 54, 51),
                format!("Registry error: {err}"),
            );
            ui.add_space(6.0);
        }

        if let Some(err) = lifecycle.last_error() {
            ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
            ui.add_space(6.0);
        } else if let Some(notice) = lifecycle.last_notice() {
            ui.colored_label(egui::Color32::from_rgb(46, 160, 67), notice);
            ui.add_space(6.0);
        }

        if let Some(err) = php_ini.last_error() {
            ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
            ui.add_space(6.0);
        } else if let Some(notice) = php_ini.last_notice() {
            ui.colored_label(egui::Color32::from_rgb(46, 160, 67), notice);
            ui.add_space(6.0);
        }

        if let Some(message) = &self.banner_message {
            ui.colored_label(egui::Color32::from_rgb(46, 160, 67), message);
            ui.add_space(6.0);
        }

        self.render_project_list(ctx, ui, downloads, lifecycle, php_ini, hosts, ipc_client);
        self.render_form_modal(ctx, downloads, lifecycle, hosts, ipc_client);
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
        php_ini: &mut PhpIniController,
        hosts: &HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        if self.projects.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(16.0);
                    ui.strong("No PHP projects registered yet");
                    ui.add_space(4.0);
                    ui.label("Click \"+ Add Project\" to point Phlox at any local project directory.");
                    ui.add_space(16.0);
                });
            });
            return;
        }

        let mut edit_target: Option<Project> = None;
        let mut remove_target: Option<Project> = None;
        let mut toggle_protocol_id: Option<i64> = None;
        let mut install_php_version: Option<String> = None;
        let mut lifecycle_request: Option<(i64, String, ProjectActionKind)> = None;
        let mut copy_ini_version: Option<String> = None;
        let mut reveal_ini_version: Option<String> = None;
        let mut reload_php_version: Option<String> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for project in &self.projects {
                    let is_running = lifecycle.is_running(project.id);
                    let pending_action = lifecycle.pending_action(project.id);

                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        ui.horizontal(|ui| {
                            if let Some(action) = pending_action {
                                ui.colored_label(
                                    egui::Color32::from_rgb(56, 139, 253),
                                    action.in_progress_label(),
                                );
                            } else if is_running {
                                ui.colored_label(
                                    egui::Color32::from_rgb(46, 160, 67),
                                    "Running",
                                );
                            } else {
                                ui.colored_label(
                                    egui::Color32::from_rgb(139, 148, 158),
                                    "Stopped",
                                );
                            }

                            ui.strong(&project.name);
                            ui.label(format!("({})", project.domain));

                            let protocol_button = if project.is_https() {
                                egui::Button::new(
                                    egui::RichText::new("HTTPS")
                                        .color(egui::Color32::from_rgb(46, 160, 67))
                                        .strong(),
                                )
                                .small()
                            } else {
                                egui::Button::new(egui::RichText::new("HTTP")).small()
                            };
                            let protocol_tooltip = if project.is_https() {
                                "Serving over HTTPS (local CA). Click to switch to HTTP."
                            } else {
                                "Serving over HTTP. Click to switch to HTTPS (local CA)."
                            };

                            if ui
                                .add_enabled(pending_action.is_none(), protocol_button)
                                .on_hover_text(protocol_tooltip)
                                .clicked()
                            {
                                toggle_protocol_id = Some(project.id);
                            }

                            if requires_hosts_fallback(&project.domain) {
                                if hosts.is_domain_synced(&project.domain) {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(46, 160, 67),
                                        "/etc/hosts",
                                    );
                                } else {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(210, 153, 34),
                                        "Needs /etc/hosts sync",
                                    );
                                }
                            }

                            ui.label(format!("PHP {}", project.php_version));

                            if downloads.is_installed(RuntimeKind::Php, &project.php_version) {
                                ui.colored_label(
                                    egui::Color32::from_rgb(46, 160, 67),
                                    "Installed",
                                );
                            } else if downloads
                                .is_downloading(RuntimeKind::Php, &project.php_version)
                            {
                                let phase_text = downloads
                                    .progress(RuntimeKind::Php, &project.php_version)
                                    .map(|p| p.phase.label())
                                    .unwrap_or("Downloading");
                                ui.colored_label(
                                    egui::Color32::from_rgb(56, 139, 253),
                                    phase_text,
                                );
                            } else if ui.small_button("Install PHP").clicked() {
                                install_php_version = Some(project.php_version.clone());
                            }

                            if !project.root_exists() {
                                ui.colored_label(
                                    egui::Color32::from_rgb(218, 54, 51),
                                    "Missing folder",
                                );
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Remove").clicked() {
                                        remove_target = Some(project.clone());
                                    }

                                    if ui.button("Edit").clicked() {
                                        edit_target = Some(project.clone());
                                    }

                                    let can_control =
                                        ipc_client.is_some() && pending_action.is_none();

                                    if is_running {
                                        if ui
                                            .add_enabled(can_control, egui::Button::new("Restart"))
                                            .clicked()
                                        {
                                            lifecycle_request = Some((
                                                project.id,
                                                project.name.clone(),
                                                ProjectActionKind::Restart,
                                            ));
                                        }

                                        if ui
                                            .add_enabled(can_control, egui::Button::new("Stop"))
                                            .clicked()
                                        {
                                            lifecycle_request = Some((
                                                project.id,
                                                project.name.clone(),
                                                ProjectActionKind::Stop,
                                            ));
                                        }
                                    } else {
                                        let can_start = can_control && project.root_exists();

                                        if ui
                                            .add_enabled(can_start, egui::Button::new("Start"))
                                            .clicked()
                                        {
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

                        ui.add_space(2.0);
                        ui.small(format!("Root: {}", project.root_path.display()));

                        let doc_root_label = match &project.public_subfolder {
                            Some(sub) => format!("Document Root: /{sub}"),
                            None => "Document Root: (project root)".to_string(),
                        };

                        if let Some(runtime_state) = lifecycle.runtime_state(project.id) {
                            ui.small(format!("{doc_root_label} | URL: {}", runtime_state.url));
                        } else {
                            ui.small(doc_root_label);
                        }

                        if let Some(ini_path) = php_ini.ini_path(&project.php_version) {
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.small("php.ini:");
                                ui.label(
                                    egui::RichText::new(ini_path.display().to_string())
                                        .monospace()
                                        .small(),
                                );

                                if ui.small_button("Copy Path").clicked() {
                                    copy_ini_version = Some(project.php_version.clone());
                                }

                                if ui.small_button("Reveal").clicked() {
                                    reveal_ini_version = Some(project.php_version.clone());
                                }

                                let is_reloading = php_ini.is_reloading(&project.php_version);
                                let reload_label = if is_reloading {
                                    "Reloading..."
                                } else {
                                    "Reload PHP"
                                };
                                let can_reload = ipc_client.is_some() && !is_reloading;

                                if ui
                                    .add_enabled(can_reload, egui::Button::new(reload_label).small())
                                    .clicked()
                                {
                                    reload_php_version = Some(project.php_version.clone());
                                }
                            });
                        }
                    });

                    ui.add_space(6.0);
                }
            });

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

        if let Some(version) = install_php_version {
            downloads.start_install(RuntimeKind::Php, version);
        }

        if let Some(project) = edit_target {
            self.form = Some(ProjectFormState::from_project(&project));
            self.banner_message = None;
        }

        if let Some(project) = remove_target {
            self.pending_remove = Some(project);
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

                    if ui.button(submit_label).clicked() {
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
        }
    }

    /// Renders the removal confirmation dialog reassuring the user that disk files remain intact.
    fn render_remove_confirmation(
        &mut self,
        ctx: &egui::Context,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(project) = self.pending_remove.clone() else {
            return;
        };

        let mut is_open = true;
        let mut confirm_remove = false;
        let mut cancel_remove = false;

        egui::Window::new("Remove Project")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut is_open)
            .show(ctx, |ui| {
                ui.label(format!("Remove \"{}\" from Phlox?", project.name));
                ui.add_space(4.0);
                ui.small("Project files on disk will NOT be deleted.");
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    if ui.button("Remove from Phlox").clicked() {
                        confirm_remove = true;
                    }

                    if ui.button("Cancel").clicked() {
                        cancel_remove = true;
                    }
                });
            });

        if confirm_remove {
            if lifecycle.is_running(project.id) {
                if let Some(client) = ipc_client {
                    let _ = client.stop_project(project.id);
                }
            }

            self.confirm_remove(project, hosts);
        } else if cancel_remove || !is_open {
            self.pending_remove = None;
        }
    }

    /// Persists the currently active add/edit form into SQLite, queues PHP runtime download if
    /// needed, refreshes `/etc/hosts` sync status, and reloads routes if a running project was edited.
    fn submit_active_form(
        &mut self,
        downloads: &mut RuntimeDownloadController,
        lifecycle: &mut ProjectLifecycleController,
        hosts: &mut HostsController,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(form) = self.form.clone() else {
            return;
        };

        let Some(registry) = &self.registry else {
            return;
        };

        let public_subfolder = normalize_optional_input(&form.public_subfolder);
        let root_path = PathBuf::from(form.root_path.trim());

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
                    db_engine: None,
                    db_version: None,
                    db_name: None,
                })
            }
            FormMode::Edit { project_id } => {
                let existing = self.projects.iter().find(|project| project.id == project_id);

                registry.update_project(
                    project_id,
                    UpdateProject {
                        name: form.name.clone(),
                        domain: form.domain.clone(),
                        protocol: form.protocol.clone(),
                        root_path,
                        public_subfolder,
                        php_version: form.php_version.clone(),
                        db_engine: existing.and_then(|project| project.db_engine.clone()),
                        db_version: existing.and_then(|project| project.db_version.clone()),
                        db_name: existing.and_then(|project| project.db_name.clone()),
                    },
                )
            }
        };

        match result {
            Ok(saved) => {
                let verb = match form.mode {
                    FormMode::Add => "Added",
                    FormMode::Edit { .. } => "Updated",
                };

                downloads.ensure_installed(RuntimeKind::Php, &saved.php_version);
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

                self.banner_message =
                    Some(format!("{verb} project \"{}\" ({}).", saved.name, saved.domain));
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

    /// Removes `project` from SQLite without deleting any files on disk and reloads the list.
    fn confirm_remove(&mut self, project: Project, hosts: &mut HostsController) {
        let Some(registry) = &self.registry else {
            self.pending_remove = None;
            return;
        };

        match registry.remove_project(project.id) {
            Ok(_) => {
                self.pending_remove = None;
                self.banner_message = Some(format!(
                    "Removed \"{}\" from Phlox (files on disk were left untouched).",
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
        let to_remove = panel.projects[0].clone();
        panel.confirm_remove(to_remove, &mut hosts);

        assert!(panel.projects.is_empty());
        assert!(sentinel.is_file());

        let _ = fs::remove_dir_all(&project_dir);
        let _ = fs::remove_dir_all(&second_dir);
    }
}
