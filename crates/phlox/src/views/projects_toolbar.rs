//! GPUI Projects view tabs and search/sort toolbar for filtering and organizing local sites.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::{Tab, TabBar},
    v_flex, Icon, Sizable as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{ProjectListFilter, ProjectSortMode};

use crate::app::PhloxApp;

/// Renders the Projects group filter tabs row and the search/sort toolbar row.
///
/// Returns `None` when no projects and no groups exist so the initial empty state stays clean.
pub fn render_projects_toolbar(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> Option<AnyElement> {
    let projects = app.projects.projects();
    let groups = app.projects.groups();

    if projects.is_empty() && groups.is_empty() {
        return None;
    }

    Some(
        v_flex()
            .w_full()
            .gap_2p5()
            .child(render_group_tabs_row(app, cx))
            .child(render_search_and_sort_row(app, cx))
            .into_any_element(),
    )
}

/// Renders the horizontal group filter [`TabBar`] alongside the `New Group` and `Manage` actions.
fn render_group_tabs_row(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let projects = app.projects.projects();
    let groups = app.projects.groups();
    let running_ids = app.lifecycle.running_project_ids();
    let selected_filter = app.projects.selected_filter();

    let total_count = projects.len();
    let running_count = projects
        .iter()
        .filter(|project| running_ids.contains(&project.id))
        .count();
    let ungrouped_count = projects
        .iter()
        .filter(|project| project.group_id.is_none())
        .count();

    let mut tabs: Vec<(String, ProjectListFilter)> = Vec::with_capacity(groups.len() + 3);
    tabs.push((format!("All ({total_count})"), ProjectListFilter::All));
    tabs.push((
        format!("Running ({running_count})"),
        ProjectListFilter::Running,
    ));

    for group in groups {
        let count = projects
            .iter()
            .filter(|project| project.group_id == Some(group.id))
            .count();
        tabs.push((
            format!("{} ({count})", group.name),
            ProjectListFilter::Group(group.id),
        ));
    }

    if !groups.is_empty() && ungrouped_count > 0 {
        tabs.push((
            format!("Ungrouped ({ungrouped_count})"),
            ProjectListFilter::Ungrouped,
        ));
    }

    let selected_ix = tabs
        .iter()
        .position(|(_, filter)| *filter == selected_filter)
        .unwrap_or(0);

    let filters_for_click: Vec<ProjectListFilter> = tabs.iter().map(|(_, f)| *f).collect();
    let has_groups = !groups.is_empty();

    let mut tab_bar = TabBar::new("project-group-tabs")
        .underline()
        .selected_index(selected_ix)
        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
            if let Some(filter) = filters_for_click.get(*ix).copied() {
                this.projects.set_selected_filter(filter);
                cx.notify();
            }
        }));

    for (label, _) in tabs {
        tab_bar = tab_bar.child(Tab::new().label(label));
    }

    let group_actions = h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .child(
            Button::new("new-group-cta")
                .outline()
                .xsmall()
                .icon(Icon::new(LucideIcon::FolderPlus))
                .label("New Group")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.open_create_group_modal();
                    cx.notify();
                })),
        )
        .when(has_groups, |el| {
            el.child(
                Button::new("manage-groups-cta")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(LucideIcon::SlidersHorizontal))
                    .label("Manage")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.projects.open_manage_groups_modal();
                        cx.notify();
                    })),
            )
        });

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().flex_1().min_w_0().child(tab_bar))
        .child(group_actions)
}

/// Renders the search input and sort mode dropdown menu below the group tabs.
fn render_search_and_sort_row(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let current_sort = app.projects.sort_mode();
    let weak = cx.weak_entity();

    let sort_btn = Button::new("projects-sort-btn")
        .outline()
        .xsmall()
        .icon(Icon::new(LucideIcon::ArrowUpDown))
        .label(format!("Sort: {}", current_sort.label()))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            for mode in ProjectSortMode::ALL {
                let weak_item = weak.clone();
                menu = menu.item(
                    PopupMenuItem::new(mode.label())
                        .checked(mode == current_sort)
                        .on_click(move |_, _, cx| {
                            weak_item
                                .update(cx, |this, cx| {
                                    this.projects.set_sort_mode(mode);
                                    cx.notify();
                                })
                                .ok();
                        }),
                );
            }

            menu
        });

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div().w(px(260.0)).max_w_full().child(
                Input::new(&app.projects_search_input)
                    .xsmall()
                    .cleanable(true)
                    .prefix(Icon::new(LucideIcon::Search)),
            ),
        )
        .child(sort_btn)
}
