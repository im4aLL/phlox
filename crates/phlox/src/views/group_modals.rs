//! GPUI modals for creating, renaming, reordering, and deleting project groups.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    alert::Alert,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    separator::Separator,
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::PhloxApp;
use crate::projects_organization::GroupFormMode;
use crate::theme::{self, StatusTone};
use crate::views::modal_shell::modal_shell;

/// Renders all currently open project group modals (Manage Groups, Create / Rename Group, and
/// Delete Group confirmation) as overlay elements.
pub fn render_group_modals(
    app: &mut PhloxApp,
    window: &mut Window,
    cx: &mut Context<PhloxApp>,
) -> Vec<AnyElement> {
    sync_group_name_input(app, window, cx);

    let mut layers = Vec::new();

    if app.projects.is_manage_groups_open() {
        layers.push(render_manage_groups_modal(app, cx));
    }

    if app.projects.active_group_form().is_some() {
        layers.push(render_group_form_modal(app, cx));
    }

    if app.projects.pending_delete_group().is_some() {
        layers.push(render_delete_group_modal(app, cx));
    }

    layers
}

/// Synchronizes `PhloxApp::group_name_input` whenever the Create / Rename Group modal opens with
/// a new revision or closes so the input always reflects the active form state.
fn sync_group_name_input(app: &mut PhloxApp, window: &mut Window, cx: &mut Context<PhloxApp>) {
    let Some(form) = app.projects.active_group_form() else {
        app.loaded_group_form_revision = None;
        return;
    };

    let revision = app.projects.group_form_revision();

    if app.loaded_group_form_revision != Some(revision) {
        let initial_name = form.name.clone();
        app.group_name_input
            .update(cx, |state, cx| state.set_value(initial_name, window, cx));
        app.loaded_group_form_revision = Some(revision);
    }
}

/// Renders the Create / Rename Group modal dialog with inline validation feedback.
fn render_group_form_modal(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let Some(form) = app.projects.active_group_form() else {
        return div().into_any_element();
    };

    let is_rename = matches!(form.mode, GroupFormMode::Rename { .. });
    let muted = cx.theme().muted_foreground;

    let body = v_flex()
        .w_full()
        .gap_3()
        .when_some(form.error.clone(), |el, err| {
            el.child(theme::status_alert("gf-err", StatusTone::Danger, err))
        })
        .child(
            v_flex()
                .w_full()
                .gap_1p5()
                .child(div().text_xs().text_color(muted).child("Group name"))
                .child(Input::new(&app.group_name_input).small()),
        );

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("gf-cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.close_group_form_modal();
                    cx.notify();
                })),
        )
        .child(
            Button::new("gf-submit")
                .primary()
                .label(if is_rename {
                    "Save Name"
                } else {
                    "Create Group"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    let entered = this.group_name_input.read(cx).value().to_string();

                    if let Some(active) = this.projects.active_group_form_mut() {
                        active.name = entered;
                    }

                    this.projects.submit_group_form();
                    cx.notify();
                })),
        );

    modal_shell(
        "group-form-modal",
        440.0,
        if is_rename {
            "Rename Group"
        } else {
            "New Project Group"
        },
        Some(
            if is_rename {
                "Choose a new name for this project group."
            } else {
                "Group related projects together for filtering and batch Start/Stop."
            }
            .into(),
        ),
        body,
        footer,
        cx,
    )
}

/// Renders the Manage Groups modal listing all groups with reorder, rename, and delete actions.
fn render_manage_groups_modal(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let groups = app.projects.groups();
    let projects = app.projects.projects();
    let muted = cx.theme().muted_foreground;
    let group_count = groups.len();

    let body = if groups.is_empty() {
        div()
            .py_4()
            .text_sm()
            .text_color(muted)
            .child("No groups yet. Create a group to organize your projects.")
            .into_any_element()
    } else {
        let mut list = v_flex().w_full();

        for (idx, group) in groups.iter().enumerate() {
            if idx > 0 {
                list = list.child(Separator::horizontal());
            }

            let count = projects
                .iter()
                .filter(|project| project.group_id == Some(group.id))
                .count();
            let gid = group.id;
            let group_for_rename = group.clone();
            let group_for_delete = group.clone();
            let is_first = idx == 0;
            let is_last = idx + 1 == group_count;

            list = list.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_2()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .truncate()
                                    .child(group.name.clone()),
                            )
                            .child(theme::status_tag(
                                format!("{count}"),
                                StatusTone::Neutral,
                            )),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(format!("mg-up-{gid}"))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::ArrowUp))
                                    .tooltip("Move Up")
                                    .disabled(is_first)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.projects.move_group_up(gid);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(format!("mg-down-{gid}"))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::ArrowDown))
                                    .tooltip("Move Down")
                                    .disabled(is_last)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.projects.move_group_down(gid);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(format!("mg-rename-{gid}"))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Pencil))
                                    .tooltip("Rename Group")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.projects.open_rename_group_modal(&group_for_rename);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(format!("mg-delete-{gid}"))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Trash))
                                    .tooltip("Delete Group")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.projects
                                            .open_delete_group_modal(group_for_delete.clone());
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        list.into_any_element()
    };

    let footer = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            Button::new("mg-new-group")
                .outline()
                .icon(Icon::new(LucideIcon::FolderPlus))
                .label("New Group")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.open_create_group_modal();
                    cx.notify();
                })),
        )
        .child(
            Button::new("mg-done")
                .primary()
                .label("Done")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.close_manage_groups_modal();
                    cx.notify();
                })),
        );

    modal_shell(
        "manage-groups-modal",
        500.0,
        "Manage Project Groups",
        Some("Reorder, rename, or delete groups. Deleting a group leaves its projects intact.".into()),
        body,
        footer,
        cx,
    )
}

/// Renders the Delete Group confirmation modal reassuring the user that projects remain untouched.
fn render_delete_group_modal(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let Some(group) = app.projects.pending_delete_group() else {
        return div().into_any_element();
    };

    let group_name = group.name.clone();
    let group_for_confirm = group.clone();

    let body = v_flex().gap_2p5().child(
        Alert::warning(
            "dg-alert",
            format!(
                "Deleting \"{group_name}\" moves all projects in this group to Ungrouped. \
                 Projects, databases, and files on disk remain completely untouched."
            ),
        )
        .title("Delete project group"),
    );

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("dg-cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.close_delete_group_modal();
                    cx.notify();
                })),
        )
        .child(
            Button::new("dg-confirm")
                .danger()
                .label("Delete Group")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.projects
                        .confirm_delete_group(group_for_confirm.clone());
                    cx.notify();
                })),
        );

    modal_shell(
        "delete-group-modal",
        460.0,
        "Delete Group?",
        None,
        body,
        footer,
        cx,
    )
}
