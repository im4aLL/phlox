//! GPUI project group section layouts, batch Start/Stop controls, and drag-and-drop payload types.

use std::collections::BTreeSet;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    collapsible::Collapsible,
    empty::{
        Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant,
        EmptyTitle,
    },
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::*;
use phlox_core::{Project, ProjectGroup, ProjectListFilter};

use crate::app::PhloxApp;
use crate::projects_organization::{
    filter_and_sort_projects, project_matches_search, sort_projects,
};
use crate::theme::{self, StatusTone};
use crate::views::projects::{render_empty_search_state, render_flat_project_rows};

/// Drag payload carried while dragging a project row to reorder or reassign its group.
#[derive(Clone)]
pub(crate) struct DraggedProject {
    /// SQLite ID of the project being dragged.
    pub(crate) project_id: i64,
    /// Display name shown in [`DraggedProjectPreview`].
    pub(crate) name: String,
}

/// Compact floating pill preview rendered under the cursor while dragging a project row.
pub(crate) struct DraggedProjectPreview(pub(crate) String);

impl Render for DraggedProjectPreview {
    /// Renders the floating drag preview pill with a grip icon and project name.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        h_flex()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_1p5()
            .rounded(theme.radius)
            .bg(theme.background)
            .border_1()
            .border_color(theme.primary)
            .shadow_md()
            .text_xs()
            .font_medium()
            .text_color(theme.foreground)
            .child(
                Icon::new(LucideIcon::GripVertical)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
            .child(self.0.clone())
    }
}

/// Renders collapsible custom group sections followed by an Ungrouped section when `All` is
/// selected and at least one group exists.
pub(crate) fn render_grouped_projects_list(
    app: &PhloxApp,
    running_ids: &BTreeSet<i64>,
    cx: &mut Context<PhloxApp>,
) -> AnyElement {
    let projects = app.projects.projects();
    let groups = app.projects.groups();
    let sort_mode = app.projects.sort_mode();
    let search_query = app.projects.search_query();
    let query_lower = search_query.trim().to_ascii_lowercase();
    let is_searching = !query_lower.is_empty();

    let mut sections = v_flex().w_full().gap_3();
    let mut total_matches = 0usize;
    let group_count = groups.len();

    for (idx, group) in groups.iter().enumerate() {
        let mut group_items: Vec<&Project> = projects
            .iter()
            .filter(|project| project.group_id == Some(group.id))
            .filter(|project| project_matches_search(project, &query_lower))
            .collect();
        sort_projects(&mut group_items, running_ids, sort_mode);

        if is_searching && group_items.is_empty() {
            continue;
        }

        total_matches += group_items.len();
        sections = sections.child(render_group_section(
            app,
            group,
            idx,
            group_count,
            &group_items,
            running_ids,
            cx,
        ));
    }

    let mut ungrouped_items: Vec<&Project> = projects
        .iter()
        .filter(|project| project.group_id.is_none())
        .filter(|project| project_matches_search(project, &query_lower))
        .collect();
    sort_projects(&mut ungrouped_items, running_ids, sort_mode);

    if !ungrouped_items.is_empty() {
        total_matches += ungrouped_items.len();
        sections = sections.child(render_ungrouped_section(
            app,
            &ungrouped_items,
            running_ids,
            cx,
        ));
    }

    if is_searching && total_matches == 0 {
        return render_empty_search_state(search_query, cx);
    }

    sections.into_any_element()
}

/// Renders a single collapsible custom group section with batch Start/Stop controls, overflow
/// management menu, and drag-and-drop reassignment onto the group header.
fn render_group_section(
    app: &PhloxApp,
    group: &ProjectGroup,
    group_idx: usize,
    group_count: usize,
    items: &[&Project],
    running_ids: &BTreeSet<i64>,
    cx: &mut Context<PhloxApp>,
) -> AnyElement {
    let gid = group.id;
    let collapsed = app.projects.is_group_collapsed(gid);
    let count = items.len();
    let is_first = group_idx == 0;
    let is_last = group_idx + 1 == group_count;
    let weak = cx.weak_entity();
    let group_for_rename = group.clone();
    let group_for_delete = group.clone();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let radius = theme.radius;
    let header_bg = theme.secondary.opacity(0.65);
    let border_color = theme.border;

    let overflow_btn = Button::new(format!("grp-menu-{gid}"))
        .ghost()
        .xsmall()
        .icon(Icon::new(LucideIcon::Ellipsis))
        .tooltip("Group Actions")
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let weak_rename = weak.clone();
            let grp_rename = group_for_rename.clone();
            let weak_up = weak.clone();
            let weak_down = weak.clone();
            let weak_del = weak.clone();
            let grp_del = group_for_delete.clone();

            menu.item(
                PopupMenuItem::new("Rename Group")
                    .icon(LucideIcon::Pencil)
                    .on_click(move |_, _, cx| {
                        weak_rename
                            .update(cx, |this, cx| {
                                this.projects.open_rename_group_modal(&grp_rename);
                                cx.notify();
                            })
                            .ok();
                    }),
            )
            .item(
                PopupMenuItem::new("Move Up")
                    .icon(LucideIcon::ArrowUp)
                    .disabled(is_first)
                    .on_click(move |_, _, cx| {
                        weak_up
                            .update(cx, |this, cx| {
                                this.projects.move_group_up(gid);
                                cx.notify();
                            })
                            .ok();
                    }),
            )
            .item(
                PopupMenuItem::new("Move Down")
                    .icon(LucideIcon::ArrowDown)
                    .disabled(is_last)
                    .on_click(move |_, _, cx| {
                        weak_down
                            .update(cx, |this, cx| {
                                this.projects.move_group_down(gid);
                                cx.notify();
                            })
                            .ok();
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Delete Group")
                    .icon(LucideIcon::Trash)
                    .danger()
                    .on_click(move |_, _, cx| {
                        weak_del
                            .update(cx, |this, cx| {
                                this.projects.open_delete_group_modal(grp_del.clone());
                                cx.notify();
                            })
                            .ok();
                    }),
            )
        });

    let header = h_flex()
        .id(format!("group-header-{gid}"))
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(radius)
        .bg(header_bg)
        .border_1()
        .border_color(border_color)
        .drag_over::<DraggedProject>(|style, _, _, cx| {
            style
                .bg(cx.theme().primary.opacity(0.12))
                .border_color(cx.theme().primary)
        })
        .on_drop::<DraggedProject>(cx.listener(move |this, dragged: &DraggedProject, _, cx| {
            this.projects
                .drop_project_on_group(dragged.project_id, Some(gid));
            cx.notify();
        }))
        .child(
            h_flex()
                .id(format!("group-toggle-{gid}"))
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.projects.toggle_group_collapsed(gid);
                    cx.notify();
                }))
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .xsmall()
                    .text_color(muted),
                )
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .truncate()
                        .child(group.name.clone()),
                )
                .child(theme::status_tag(format!("{count}"), StatusTone::Neutral)),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .children(render_group_batch_buttons(
                    app,
                    &format!("grp-{gid}"),
                    Some(group.name.clone()),
                    items,
                    running_ids,
                    cx,
                ))
                .child(overflow_btn),
        );

    let body = if items.is_empty() {
        div()
            .id(format!("group-empty-drop-{gid}"))
            .w_full()
            .px_3()
            .py_3()
            .rounded(radius)
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .text_xs()
            .text_color(muted)
            .drag_over::<DraggedProject>(|style, _, _, cx| {
                style
                    .bg(cx.theme().primary.opacity(0.08))
                    .border_color(cx.theme().primary)
            })
            .on_drop::<DraggedProject>(cx.listener(move |this, dragged: &DraggedProject, _, cx| {
                this.projects
                    .drop_project_on_group(dragged.project_id, Some(gid));
                cx.notify();
            }))
            .child("No projects in this group yet - drag a project here or assign one.")
            .into_any_element()
    } else {
        render_flat_project_rows(app, items, Some(Some(gid)), cx)
    };

    v_flex()
        .id(format!("group-section-{gid}"))
        .w_full()
        .child(header)
        .child(
            Collapsible::new()
                .open(!collapsed)
                .motion_id(format!("group-body-{gid}"))
                .content(div().w_full().pl_2().child(body)),
        )
        .into_any_element()
}

/// Renders the collapsible `Ungrouped` section beneath custom groups in the `All` view.
fn render_ungrouped_section(
    app: &PhloxApp,
    items: &[&Project],
    running_ids: &BTreeSet<i64>,
    cx: &mut Context<PhloxApp>,
) -> AnyElement {
    let collapsed = app.projects.is_ungrouped_collapsed();
    let count = items.len();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let radius = theme.radius;
    let header_bg = theme.secondary.opacity(0.65);
    let border_color = theme.border;

    let header = h_flex()
        .id("ungrouped-section-header")
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(radius)
        .bg(header_bg)
        .border_1()
        .border_color(border_color)
        .drag_over::<DraggedProject>(|style, _, _, cx| {
            style
                .bg(cx.theme().primary.opacity(0.12))
                .border_color(cx.theme().primary)
        })
        .on_drop::<DraggedProject>(cx.listener(|this, dragged: &DraggedProject, _, cx| {
            this.projects.drop_project_on_group(dragged.project_id, None);
            cx.notify();
        }))
        .child(
            h_flex()
                .id("ungrouped-section-toggle")
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.toggle_ungrouped_collapsed();
                    cx.notify();
                }))
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .xsmall()
                    .text_color(muted),
                )
                .child(div().text_sm().font_semibold().child("Ungrouped"))
                .child(theme::status_tag(format!("{count}"), StatusTone::Neutral)),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .children(render_group_batch_buttons(
                    app,
                    "grp-ungrouped",
                    Some("Ungrouped".to_string()),
                    items,
                    running_ids,
                    cx,
                )),
        );

    v_flex()
        .id("ungrouped-section")
        .w_full()
        .child(header)
        .child(
            Collapsible::new()
                .open(!collapsed)
                .motion_id("ungrouped-section-body")
                .content(
                    div()
                        .w_full()
                        .pl_2()
                        .child(render_flat_project_rows(app, items, Some(None), cx)),
                ),
        )
        .into_any_element()
}

/// Renders the focused single-group view when a specific group tab is active.
pub(crate) fn render_single_group_view(
    app: &PhloxApp,
    group: &ProjectGroup,
    running_ids: &BTreeSet<i64>,
    cx: &mut Context<PhloxApp>,
) -> AnyElement {
    let gid = group.id;
    let projects = app.projects.projects();
    let sort_mode = app.projects.sort_mode();
    let search_query = app.projects.search_query();
    let items = filter_and_sort_projects(
        projects,
        running_ids,
        ProjectListFilter::Group(gid),
        sort_mode,
        search_query,
    );
    let count = items.len();
    let can_add = app.projects.can_add_project();
    let group_for_rename = group.clone();
    let group_for_delete = group.clone();
    let theme = cx.theme();

    let header = h_flex()
        .id(format!("single-group-header-{gid}"))
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(theme.radius)
        .bg(theme.secondary.opacity(0.65))
        .border_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .truncate()
                        .child(group.name.clone()),
                )
                .child(theme::status_tag(format!("{count}"), StatusTone::Neutral)),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .children(render_group_batch_buttons(
                    app,
                    &format!("single-grp-{gid}"),
                    Some(group.name.clone()),
                    &items,
                    running_ids,
                    cx,
                ))
                .child(
                    Button::new(format!("single-grp-rename-{gid}"))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(LucideIcon::Pencil))
                        .label("Rename")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.projects.open_rename_group_modal(&group_for_rename);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new(format!("single-grp-delete-{gid}"))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(LucideIcon::Trash))
                        .label("Delete")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.projects
                                .open_delete_group_modal(group_for_delete.clone());
                            cx.notify();
                        })),
                ),
        );

    let body = if items.is_empty() {
        if !search_query.trim().is_empty() {
            render_empty_search_state(search_query, cx)
        } else {
            Empty::new()
                .py_10()
                .header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(Icon::new(LucideIcon::Folder)),
                        )
                        .title(EmptyTitle::new().child(format!("No projects in {}", group.name)))
                        .description(EmptyDescription::new().child(
                            "Add a new project to this group or move an existing project here.",
                        )),
                )
                .content(
                    EmptyContent::new().child(
                        Button::new(format!("empty-add-to-group-{gid}"))
                            .primary()
                            .small()
                            .icon(Icon::new(LucideIcon::Plus))
                            .label(format!("Add Project to {}", group.name))
                            .disabled(!can_add)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.projects.open_add_project_modal();
                                cx.notify();
                            })),
                    ),
                )
                .into_any_element()
        }
    } else {
        render_flat_project_rows(app, &items, Some(Some(gid)), cx)
    };

    v_flex()
        .w_full()
        .gap_2()
        .child(header)
        .child(body)
        .into_any_element()
}

/// Renders batch `Start Group` and `Stop Group` buttons for a group or ungrouped project subset.
fn render_group_batch_buttons(
    app: &PhloxApp,
    id_prefix: &str,
    group_label: Option<String>,
    items: &[&Project],
    running_ids: &BTreeSet<i64>,
    cx: &mut Context<PhloxApp>,
) -> Vec<AnyElement> {
    let has_ipc = app.ipc_client().is_some();
    let item_ids: Vec<i64> = items.iter().map(|project| project.id).collect();
    let has_pending = app.lifecycle.has_pending_for_ids(&item_ids);

    let start_targets: Vec<(i64, String)> = items
        .iter()
        .filter(|project| {
            !running_ids.contains(&project.id) && app.projects.can_start_project(project.id)
        })
        .map(|project| (project.id, project.name.clone()))
        .collect();

    let stop_targets: Vec<(i64, String)> = items
        .iter()
        .filter(|project| running_ids.contains(&project.id))
        .map(|project| (project.id, project.name.clone()))
        .collect();

    let mut buttons = Vec::new();

    if !start_targets.is_empty() {
        let start_label = group_label.clone();
        buttons.push(
            Button::new(format!("{id_prefix}-start-batch"))
                .outline()
                .xsmall()
                .icon(Icon::new(LucideIcon::Play))
                .label("Start Group")
                .disabled(!has_ipc || has_pending)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(client) = this.ipc_client() {
                        this.lifecycle.dispatch_batch_start(
                            client,
                            start_targets.clone(),
                            start_label.clone(),
                        );
                        cx.notify();
                    }
                }))
                .into_any_element(),
        );
    }

    if !stop_targets.is_empty() {
        buttons.push(
            Button::new(format!("{id_prefix}-stop-batch"))
                .danger()
                .outline()
                .xsmall()
                .icon(Icon::new(LucideIcon::Square))
                .label("Stop Group")
                .disabled(!has_ipc || has_pending)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(client) = this.ipc_client() {
                        this.lifecycle.dispatch_batch_stop(
                            client,
                            stop_targets.clone(),
                            group_label.clone(),
                        );
                        cx.notify();
                    }
                }))
                .into_any_element(),
        );
    }

    buttons
}
