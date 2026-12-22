//! GPUI project modals: Add/Edit Project form, Database Switch Confirmation, Remove Project
//! Confirmation, and Quit Confirmation.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    alert::Alert,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    tag::Tag,
    theme::ActiveTheme as _,
    v_flex, ColorName, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{DbEngine, PROTOCOL_HTTP, PROTOCOL_HTTPS};

use crate::app::PhloxApp;
use crate::projects_panel::FormMode;
use crate::theme::{self, StatusTone};
use crate::views::modal_shell::modal_shell;

/// Persistent GPUI text inputs backing the Add / Edit Project modal.
pub struct ProjectFormInputs {
    /// Project display name.
    pub name: Entity<InputState>,
    /// Primary local domain.
    pub domain: Entity<InputState>,
    /// Project root directory path.
    pub root_path: Entity<InputState>,
    /// Optional document root subfolder.
    pub public_subfolder: Entity<InputState>,
    /// Optional explicit database name.
    pub db_name: Entity<InputState>,
    /// Whether the inputs currently mirror the active form state.
    pub is_loaded: bool,
}

impl ProjectFormInputs {
    /// Creates empty project form inputs.
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let mk = |window: &mut Window, cx: &mut App, hint: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        Self {
            name: mk(window, cx, "My Project"),
            domain: mk(window, cx, "my-project.test"),
            root_path: mk(window, cx, "/path/to/project"),
            public_subfolder: mk(window, cx, "public (optional)"),
            db_name: mk(window, cx, "Defaults to project slug"),
            is_loaded: false,
        }
    }
}

impl PhloxApp {
    /// Copies the active form state into the text inputs (after open, browse, or auto-detect).
    fn load_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.projects.active_form() else {
            self.project_inputs.is_loaded = false;
            return;
        };
        let (name, domain, root, public, db) = (
            form.name.clone(),
            form.domain.clone(),
            form.root_path.clone(),
            form.public_subfolder.clone(),
            form.db_name.clone(),
        );
        let inputs = &self.project_inputs;
        inputs
            .name
            .update(cx, |s, cx| s.set_value(name, window, cx));
        inputs
            .domain
            .update(cx, |s, cx| s.set_value(domain, window, cx));
        inputs
            .root_path
            .update(cx, |s, cx| s.set_value(root, window, cx));
        inputs
            .public_subfolder
            .update(cx, |s, cx| s.set_value(public, window, cx));
        inputs
            .db_name
            .update(cx, |s, cx| s.set_value(db, window, cx));
        self.project_inputs.is_loaded = true;
    }

    /// Copies text input values back into the active form, tracking manual name/domain edits.
    fn sync_form_from_inputs(&mut self, cx: &App) {
        let inputs = &self.project_inputs;
        let name = inputs.name.read(cx).value().to_string();
        let domain = inputs.domain.read(cx).value().to_string();
        let root = inputs.root_path.read(cx).value().to_string();
        let public = inputs.public_subfolder.read(cx).value().to_string();
        let db = inputs.db_name.read(cx).value().to_string();

        if let Some(form) = self.projects.active_form_mut() {
            if name != form.name {
                form.name_edited_manually = true;
            }
            if domain != form.domain {
                form.domain_edited_manually = true;
            }
            form.name = name;
            form.domain = domain;
            form.root_path = root;
            form.public_subfolder = public;
            form.db_name = db;
        }
    }
}

/// Renders all currently open project/quit modals as overlay elements.
pub fn render_project_modals(
    app: &mut PhloxApp,
    window: &mut Window,
    cx: &mut Context<PhloxApp>,
) -> Vec<AnyElement> {
    let mut layers = Vec::new();

    if app.projects.active_form().is_some() && !app.project_inputs.is_loaded {
        app.load_form_inputs(window, cx);
    } else if app.projects.active_form().is_none() {
        app.project_inputs.is_loaded = false;
    }

    if app.projects.active_form().is_some() {
        layers.push(render_project_form(app, cx));
    }
    if app.projects.is_db_switch_warning_open() {
        layers.push(render_db_switch_warning(app, cx));
    }
    if app.projects.pending_remove().is_some() {
        layers.push(render_remove_confirmation(app, cx));
    }
    if app.tray_state.quit_confirmation().is_some() {
        layers.push(render_quit_confirmation(app, cx));
    }

    layers
}

/// Builds a selectable option tag using `Tag::color(ColorName::Indigo)` when selected and an
/// outlined secondary tag otherwise.
fn option_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_selected: bool,
) -> Stateful<Div> {
    let tag = if is_selected {
        Tag::color(ColorName::Indigo)
    } else {
        Tag::secondary().outline()
    }
    .flex_shrink_0()
    .whitespace_nowrap()
    .child(label.into());

    div().id(id).cursor_pointer().child(tag)
}

/// Renders a labeled form row with a fixed-width caption.
fn form_row(label: &'static str, field: impl IntoElement, muted: Hsla) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .gap_3()
        .child(
            div()
                .w(px(130.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(muted)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(field))
}

/// Renders the Add / Edit Project modal.
fn render_project_form(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let Some(form) = app.projects.active_form() else {
        return div().into_any_element();
    };
    let muted = cx.theme().muted_foreground;
    let is_edit = matches!(form.mode, FormMode::Edit { .. });
    let inputs = &app.project_inputs;

    let mut php_row = h_flex().flex_wrap().gap_1p5();
    for version in app.projects.available_php_versions() {
        let v = version.clone();
        php_row = php_row.child(
            option_chip(
                format!("pf-php-{version}"),
                version.clone(),
                &form.php_version == version,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sync_form_from_inputs(cx);
                if let Some(f) = this.projects.active_form_mut() {
                    f.php_version = v.clone();
                }
                cx.notify();
            })),
        );
    }

    let installed_composers = app.runtime_downloads.installed_composer_versions();
    let mut composer_chips = h_flex().flex_wrap().gap_1p5().child(
        option_chip(
            "pf-composer-default",
            "System default",
            form.composer_version.is_none(),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.sync_form_from_inputs(cx);
            if let Some(f) = this.projects.active_form_mut() {
                f.composer_version = None;
            }
            cx.notify();
        })),
    );
    for version in &installed_composers {
        let v = version.clone();
        composer_chips = composer_chips.child(
            option_chip(
                format!("pf-composer-{version}"),
                version.clone(),
                form.composer_version.as_deref() == Some(version.as_str()),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sync_form_from_inputs(cx);
                if let Some(f) = this.projects.active_form_mut() {
                    f.composer_version = Some(v.clone());
                }
                cx.notify();
            })),
        );
    }
    if let Some(selected) = form.composer_version.as_deref() {
        if !installed_composers.iter().any(|ver| ver == selected) {
            let v = selected.to_string();
            composer_chips = composer_chips.child(
                option_chip(
                    format!("pf-composer-missing-{selected}"),
                    format!("{selected} (not installed)"),
                    true,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sync_form_from_inputs(cx);
                    if let Some(f) = this.projects.active_form_mut() {
                        f.composer_version = Some(v.clone());
                    }
                    cx.notify();
                })),
            );
        }
    }

    let composer_compat_warning = form.composer_version.as_deref().and_then(|selected| {
        if app
            .runtime_downloads
            .is_php_compatible_with_composer(&form.php_version, selected)
        {
            None
        } else {
            let min_php = app
                .runtime_downloads
                .composer_min_php(selected)
                .unwrap_or("newer PHP");
            Some(format!(
                "Composer {selected} requires PHP >= {min_php} (selected PHP is {}).",
                form.php_version
            ))
        }
    });

    let composer_field = v_flex()
        .gap_1()
        .child(composer_chips)
        .when(installed_composers.is_empty(), |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Install Composer versions in Runtimes to choose a managed version."),
            )
        })
        .when_some(composer_compat_warning, |el, warning| {
            el.child(theme::status_alert(
                "pf-composer-compat-warn",
                StatusTone::Warning,
                warning,
            ))
        });

    let proto_btn = |id: &'static str, label: &'static str, value: &'static str| {
        option_chip(id, label, form.protocol == value).on_click(cx.listener(
            move |this, _, _, cx| {
                if let Some(f) = this.projects.active_form_mut() {
                    f.protocol = value.to_string();
                }
                cx.notify();
            },
        ))
    };

    let nginx_latest = app
        .runtime_downloads
        .latest_available_version(phlox_core::RuntimeKind::Nginx);
    let nginx_installed = nginx_latest
        .as_deref()
        .is_some_and(|v| app.runtime_downloads.is_installed(phlox_core::RuntimeKind::Nginx, v));

    let web_server_btn = |id: &'static str, server: phlox_core::WebServer| {
        option_chip(id, server.display_name(), form.web_server == server).on_click(cx.listener(
            move |this, _, _, cx| {
                if let Some(f) = this.projects.active_form_mut() {
                    f.web_server = server;
                }
                cx.notify();
            },
        ))
    };

    let web_server_hint = if form.web_server == phlox_core::WebServer::Nginx && !nginx_installed {
        "Note: .htaccess files are only evaluated by Apache. Nginx will be downloaded automatically when you save."
    } else {
        ".htaccess files are only evaluated by Apache."
    };

    let web_server_field = v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_1p5()
                .child(web_server_btn("pf-ws-apache", phlox_core::WebServer::Apache))
                .child(web_server_btn("pf-ws-nginx", phlox_core::WebServer::Nginx)),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(web_server_hint),
        );

    let mut engine_row = h_flex().flex_wrap().gap_1p5().child(
        option_chip("pf-db-none", "None / SQLite", form.db_engine.is_none()).on_click(
            cx.listener(|this, _, _, cx| {
                this.sync_form_from_inputs(cx);
                if let Some(f) = this.projects.active_form_mut() {
                    f.select_db_engine(None, &[]);
                }
                cx.notify();
            }),
        ),
    );
    for engine in [DbEngine::Mysql, DbEngine::Mariadb, DbEngine::Postgresql] {
        engine_row = engine_row.child(
            option_chip(
                format!("pf-db-{}", engine.as_str()),
                engine.display_name(),
                form.db_engine == Some(engine),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sync_form_from_inputs(cx);
                let versions = this.projects.available_db_versions(engine).to_vec();
                if let Some(f) = this.projects.active_form_mut() {
                    f.select_db_engine(Some(engine), &versions);
                }
                cx.notify();
            })),
        );
    }

    let mut version_row = h_flex().flex_wrap().gap_1p5();
    if let Some(engine) = form.db_engine {
        for version in app.projects.available_db_versions(engine) {
            let v = version.clone();
            version_row = version_row.child(
                option_chip(
                    format!("pf-dbv-{version}"),
                    version.clone(),
                    &form.db_version == version,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(f) = this.projects.active_form_mut() {
                        f.db_version = v.clone();
                    }
                    cx.notify();
                })),
            );
        }
    }

    let mut group_row = h_flex().flex_wrap().gap_1p5().child(
        option_chip("pf-group-none", "Ungrouped", form.group_id.is_none()).on_click(
            cx.listener(|this, _, _, cx| {
                this.sync_form_from_inputs(cx);
                if let Some(f) = this.projects.active_form_mut() {
                    f.group_id = None;
                }
                cx.notify();
            }),
        ),
    );
    for group in app.projects.groups() {
        let gid = group.id;
        group_row = group_row.child(
            option_chip(
                format!("pf-group-{gid}"),
                group.name.clone(),
                form.group_id == Some(gid),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sync_form_from_inputs(cx);
                if let Some(f) = this.projects.active_form_mut() {
                    f.group_id = Some(gid);
                }
                cx.notify();
            })),
        );
    }

    let has_groups = !app.projects.groups().is_empty();

    let body = v_flex()
        .w_full()
        .gap_3()
        .when_some(form.error.clone(), |el, err| {
            el.child(theme::status_alert("pf-err", StatusTone::Danger, err))
        })
        .child(form_row(
            "Project folder",
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&inputs.root_path).small()),
                )
                .child(
                    Button::new("pf-browse")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::FolderOpen))
                        .label("Browse")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.sync_form_from_inputs(cx);
                            let paths_rx = cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: Some("Select Project Folder".into()),
                            });
                            let window_handle = window.window_handle();
                            cx.spawn(async move |weak, cx| {
                                let Ok(Ok(Some(paths))) = paths_rx.await else {
                                    return;
                                };
                                let Some(folder) = paths.into_iter().next() else {
                                    return;
                                };
                                let _ = cx.update_window(window_handle, |_, window, cx| {
                                    if let Some(entity) = weak.upgrade() {
                                        entity.update(cx, |this, cx| {
                                            if let Some(f) = this.projects.active_form_mut() {
                                                f.apply_selected_folder(&folder);
                                            }
                                            this.load_form_inputs(window, cx);
                                            cx.notify();
                                        });
                                    }
                                });
                            })
                            .detach();
                        })),
                )
                .child(
                    Button::new("pf-detect")
                        .ghost()
                        .small()
                        .label("Auto-detect")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.sync_form_from_inputs(cx);
                            if let Some(f) = this.projects.active_form_mut() {
                                f.auto_detect_from_current_path();
                            }
                            this.load_form_inputs(window, cx);
                            cx.notify();
                        })),
                ),
            muted,
        ))
        .child(form_row("Name", Input::new(&inputs.name).small(), muted))
        .when(has_groups, |el| {
            el.child(form_row("Group", group_row, muted))
        })
        .child(form_row(
            "Domain",
            Input::new(&inputs.domain).small(),
            muted,
        ))
        .child(form_row(
            "Public subfolder",
            Input::new(&inputs.public_subfolder).small(),
            muted,
        ))
        .child(form_row(
            "Protocol",
            h_flex()
                .gap_1p5()
                .child(proto_btn("pf-http", "HTTP", PROTOCOL_HTTP))
                .child(proto_btn("pf-https", "HTTPS", PROTOCOL_HTTPS)),
            muted,
        ))
        .child(form_row("Web server", web_server_field, muted))
        .child(form_row("PHP version", php_row, muted))
        .child(form_row("Composer", composer_field, muted))
        .child(form_row("Database", engine_row, muted))
        .when(form.db_engine.is_some(), |el| {
            el.child(form_row("DB version", version_row, muted))
                .child(form_row(
                    "DB name",
                    Input::new(&inputs.db_name).small(),
                    muted,
                ))
        });

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("pf-cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.close_form_modal();
                    cx.notify();
                })),
        )
        .child(
            Button::new("pf-save")
                .primary()
                .label(if is_edit {
                    "Save Changes"
                } else {
                    "Add Project"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sync_form_from_inputs(cx);
                    let client = this.ipc_client();
                    this.projects.submit_active_form(
                        &mut this.runtime_downloads,
                        &mut this.lifecycle,
                        &mut this.hosts,
                        client.as_ref(),
                    );
                    cx.notify();
                })),
        );

    modal_shell(
        "project-form-modal",
        640.0,
        if is_edit {
            "Edit Project"
        } else {
            "Add Project"
        },
        Some(
            if is_edit {
                "Update project settings, PHP version, protocol, or managed database."
            } else {
                "Register a local PHP folder to serve over a local domain."
            }
            .into(),
        ),
        body,
        footer,
        cx,
    )
}

/// Renders the database engine/version switch confirmation modal.
fn render_db_switch_warning(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let (from, to) = app
        .projects
        .active_form()
        .map(|f| (f.original_db_label(), f.selected_db_label()))
        .unwrap_or_default();

    let body = v_flex().gap_2().child(
        Alert::warning(
            "dbsw-alert",
            format!(
                "Switching from {from} to {to} points this project at a different database \
                     instance. Existing data stays in the old database and is NOT migrated."
            ),
        )
        .title("Confirm database change"),
    );

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("dbsw-cancel")
                .outline()
                .label("Go Back")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.cancel_db_switch_warning();
                    cx.notify();
                })),
        )
        .child(
            Button::new("dbsw-confirm")
                .danger()
                .label("Switch Database")
                .on_click(cx.listener(|this, _, _, cx| {
                    let client = this.ipc_client();
                    this.projects.persist_active_form(
                        &mut this.runtime_downloads,
                        &mut this.lifecycle,
                        &mut this.hosts,
                        client.as_ref(),
                    );
                    cx.notify();
                })),
        );

    modal_shell(
        "db-switch-modal",
        480.0,
        "Switch Database?",
        None,
        body,
        footer,
        cx,
    )
}

/// Renders the Remove Project confirmation modal (database preserved by default).
fn render_remove_confirmation(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let Some(pending) = app.projects.pending_remove() else {
        return div().into_any_element();
    };
    let name = pending.project.name.clone();
    let has_db = pending.project.parsed_db_engine().is_some();
    let drop_db = pending.also_drop_database;
    let weak = cx.weak_entity();

    let body = v_flex()
        .gap_2p5()
        .child(div().text_sm().child(format!(
            "Remove \"{name}\" from Phlox? Files on disk are never deleted."
        )))
        .when(has_db, |el| {
            el.child(
                Checkbox::new("rm-drop-db")
                    .checked(drop_db)
                    .label("Also permanently drop this project's managed database")
                    .on_click(move |checked: &bool, _, cx| {
                        let value = *checked;
                        weak.update(cx, |this, cx| {
                            if let Some(p) = this.projects.pending_remove_mut() {
                                p.also_drop_database = value;
                            }
                            cx.notify();
                        })
                        .ok();
                    }),
            )
        });

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("rm-cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.close_remove_modal();
                    cx.notify();
                })),
        )
        .child(
            Button::new("rm-confirm")
                .danger()
                .label("Remove Project")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(pending) = this.projects.pending_remove().cloned() {
                        let client = this.ipc_client();
                        this.projects.confirm_remove(
                            pending,
                            &this.lifecycle,
                            &mut this.hosts,
                            client.as_ref(),
                        );
                    }
                    cx.notify();
                })),
        );

    modal_shell(
        "remove-project-modal",
        480.0,
        "Remove Project",
        None,
        body,
        footer,
        cx,
    )
}

/// Renders the Quit Confirmation modal listing running projects.
fn render_quit_confirmation(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let Some(confirmation) = app.tray_state.quit_confirmation() else {
        return div().into_any_element();
    };
    let tray_active = app.tray_state.is_tray_active();
    let muted = cx.theme().muted_foreground;
    let count = confirmation.running_projects.len();

    let theme = cx.theme();
    let mut list = v_flex()
        .w_full()
        .gap_1p5()
        .p_3()
        .rounded(theme.radius)
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border);
    for project in &confirmation.running_projects {
        list = list.child(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(theme::status_tag("Running", StatusTone::Success))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .truncate()
                        .child(format!("{} ({})", project.name, project.domain)),
                ),
        );
    }

    let body = v_flex()
        .gap_3()
        .child(div().text_sm().font_medium().child(match count {
            0 => "No projects are currently running.".to_string(),
            1 => "1 project is currently running:".to_string(),
            n => format!("{n} projects are currently running:"),
        }))
        .when(count > 0, |el| el.child(list))
        .child(div().text_xs().text_color(muted).child(
            "Quitting Phlox will cleanly stop phloxd and all active PHP, web server, and \
             database services.",
        ));

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("quit-cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.tray_state.on_quit_cancelled();
                    cx.notify();
                })),
        )
        .when(tray_active, |el| {
            el.child(
                Button::new("quit-tray")
                    .outline()
                    .label("Minimize to Tray")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let effects = this.tray_state.on_minimize_to_tray();
                        this.apply_lifecycle_effects(effects, window, cx);
                        cx.notify();
                    })),
            )
        })
        .child(
            Button::new("quit-confirm")
                .danger()
                .label("Stop Services & Quit")
                .on_click(cx.listener(|this, _, window, cx| {
                    let effects = this.tray_state.on_quit_confirmed();
                    this.apply_lifecycle_effects(effects, window, cx);
                    cx.notify();
                })),
        );

    modal_shell("quit-modal", 480.0, "Quit Phlox?", None, body, footer, cx)
}
