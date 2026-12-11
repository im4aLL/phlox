//! GPUI Logs view with a resizable split pane, grouped source list, and monospace tail viewer.

use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle},
    h_flex, h_resizable,
    input::Editor,
    resizable_panel,
    scroll::ScrollableElement as _,
    separator::Separator,
    switch::Switch,
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{LogCategory, LogSource};

use crate::app::PhloxApp;
use crate::runtime_downloads::format_bytes;
use crate::theme::{self, StatusTone};

/// Renders the Logs view with toolbar controls, resizable source sidebar, and monospace tail viewer.
pub fn render_logs_view(
    app: &mut PhloxApp,
    window: &mut Window,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    if let Some(err) = app.logs.init_error() {
        return v_flex()
            .size_full()
            .child(theme::status_alert(
                "logs-init-err",
                StatusTone::Danger,
                format!("Logs unavailable: {err}"),
            ))
            .into_any_element();
    }

    app.logs.ensure_fresh(app.projects.projects());
    sync_logs_editor(app, window, cx);

    let has_selection = app.logs.selected_source().is_some();
    let auto_refresh = app.logs.auto_refresh();

    v_flex()
        .size_full()
        .min_h_0()
        .gap_3()
        .child(theme::page_header(
            "Logs",
            "Inspect per-project PHP error logs and service diagnostics",
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Switch::new("logs-auto-refresh")
                        .checked(auto_refresh)
                        .small()
                        .label("Auto-refresh")
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.logs.set_auto_refresh(*checked);
                            cx.notify();
                        })),
                )
                .child(Separator::vertical().h_4())
                .child(
                    Button::new("logs-refresh-btn")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::RefreshCw))
                        .label("Refresh")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.logs.refresh(this.projects.projects());
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("logs-copy-btn")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::Copy))
                        .label("Copy")
                        .disabled(!has_selection)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(text) = this.logs.prepare_selected_log_for_copy() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("logs-reveal-btn")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::FolderOpen))
                        .label("Reveal")
                        .disabled(!has_selection)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.logs.reveal_selected_log();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("logs-clear-btn")
                        .danger()
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::Trash))
                        .label("Clear Log")
                        .disabled(!has_selection)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.logs.clear_selected_log(this.projects.projects());
                            cx.notify();
                        })),
                ),
            cx,
        ))
        .when_some(app.logs.last_notice(), |el, msg| {
            el.child(
                theme::status_alert("logs-notice", StatusTone::Success, msg.to_string()).on_close(
                    cx.listener(|this, _, _, cx| {
                        this.logs.clear_last_notice();
                        cx.notify();
                    }),
                ),
            )
        })
        .when_some(app.logs.last_error(), |el, msg| {
            el.child(
                theme::status_alert("logs-error", StatusTone::Danger, msg.to_string()).on_close(
                    cx.listener(|this, _, _, cx| {
                        this.logs.clear_last_error();
                        cx.notify();
                    }),
                ),
            )
        })
        .child(
            div().flex_1().min_h_0().w_full().child(
                h_resizable("logs-split")
                    .with_handle_appearance(Rc::new(|_, _, _| {
                        Some(div().w(px(1.0)).h_full().into_any_element())
                    }))
                    .child(
                        resizable_panel()
                            .size(px(240.0))
                            .size_range(px(180.0)..px(380.0))
                            .child(
                                div()
                                    .size_full()
                                    .min_h_0()
                                    .pr_3()
                                    .child(render_sources_pane(app, cx)),
                            ),
                    )
                    .child(
                        resizable_panel().child(
                            div()
                                .size_full()
                                .min_h_0()
                                .pl_2()
                                .child(render_viewer_pane(app, cx)),
                        ),
                    ),
            ),
        )
        .into_any_element()
}

/// Renders the left scrollable log-source selector grouped into Project PHP & Service Logs.
fn render_sources_pane(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let sources: Vec<LogSource> = app.logs.sources().to_vec();
    let selected = app
        .logs
        .selected_source()
        .map(|s| (s.category, s.id.clone()));
    v_flex().size_full().min_h_0().child(
        v_flex()
            .id("logs-sources-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .gap_3()
            .py_1()
            .child(render_source_group(
                "PROJECT PHP ERROR LOGS",
                LogCategory::Project,
                &sources,
                selected.as_ref(),
                cx,
            ))
            .child(Separator::horizontal())
            .child(render_source_group(
                "SERVICE LOGS",
                LogCategory::Service,
                &sources,
                selected.as_ref(),
                cx,
            )),
    )
}

/// Renders one category of selectable log sources inside the left sidebar.
fn render_source_group(
    heading: &'static str,
    category: LogCategory,
    sources: &[LogSource],
    selected: Option<&(LogCategory, String)>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let selected_bg = cx.theme().accent;
    let selected_fg = cx.theme().accent_foreground;
    let hover_bg = cx.theme().secondary;
    let fg = cx.theme().foreground;
    let radius = cx.theme().radius;

    let items: Vec<&LogSource> = sources.iter().filter(|s| s.category == category).collect();

    let mut group = v_flex().w_full().gap_1().child(
        div()
            .text_xs()
            .font_semibold()
            .text_color(muted)
            .px_1()
            .child(heading),
    );

    if items.is_empty() {
        return group.child(
            div()
                .text_xs()
                .text_color(muted)
                .px_1()
                .child("No projects registered yet."),
        );
    }

    for source in items {
        let is_selected =
            selected.is_some_and(|(cat, id)| *cat == source.category && id == &source.id);
        let subtitle = if source.size_bytes > 0 {
            format_bytes(source.size_bytes)
        } else if source.exists {
            "empty".to_string()
        } else {
            "no file yet".to_string()
        };

        let cat = source.category;
        let id = source.id.clone();
        let el_id = format!("log-src-{}-{id}", category_key(cat));

        group = group.child(
            div()
                .id(el_id)
                .w_full()
                .px_2p5()
                .py_1p5()
                .rounded(radius)
                .cursor_pointer()
                .when(is_selected, |el| el.bg(selected_bg))
                .when(!is_selected, |el| el.hover(|el| el.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.logs.select_source(cat, id.clone());
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .truncate()
                                .text_color(if is_selected { selected_fg } else { fg })
                                .child(source.label.clone()),
                        )
                        .child(div().text_xs().text_color(muted).child(subtitle)),
                ),
        );
    }

    group
}

/// Renders the right monospace log tail viewer pane.
fn render_viewer_pane(app: &PhloxApp, cx: &Context<PhloxApp>) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();

    let Some(source) = app.logs.selected_source() else {
        return v_flex()
            .size_full()
            .min_h_0()
            .p_3()
            .child(
                Empty::new().header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(Icon::new(LucideIcon::ScrollText)),
                        )
                        .title(EmptyTitle::new().child("Select a log source"))
                        .description(EmptyDescription::new().child(
                            "Choose a project PHP error log or service log from the left panel.",
                        )),
                ),
            )
            .into_any_element();
    };

    let tail = app.logs.tail();
    let path_str = source.path.display().to_string();

    let body = if tail.content.is_empty() {
        Empty::new()
            .header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(Icon::new(LucideIcon::FileText)),
                    )
                    .title(EmptyTitle::new().child(if source.exists {
                        "Log file is empty"
                    } else {
                        "No log entries yet"
                    }))
                    .description(EmptyDescription::new().child(if source.exists {
                        "This log file is currently empty."
                    } else {
                        "Output will appear here automatically once this service or project runs."
                    })),
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                Editor::new(&app.logs_editor)
                    .readonly(true)
                    .text_xs()
                    .h(relative(1.0)),
            )
            .into_any_element()
    };

    v_flex()
        .size_full()
        .min_h_0()
        .py_1()
        .gap_2p5()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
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
                                .child(source.label.clone()),
                        )
                        .when(tail.truncated, |el| {
                            el.child(theme::status_tag(
                                "Showing latest tail",
                                StatusTone::Warning,
                            ))
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child(format!(
                            "{} lines  |  {}",
                            tail.line_count,
                            format_bytes(tail.file_size_bytes)
                        )),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(mono)
                        .text_color(muted)
                        .child(path_str.clone()),
                )
                .child(
                    Clipboard::new("log-path-copy")
                        .value(path_str)
                        .tooltip("Copy log file path"),
                ),
        )
        .child(Separator::horizontal())
        .child(body)
        .into_any_element()
}

/// Synchronizes the read-only log [`EditorState`] buffer only when the active tail text changes.
fn sync_logs_editor(app: &mut PhloxApp, window: &mut Window, cx: &mut Context<PhloxApp>) {
    let content = app.logs.tail().content.as_str();

    if app.logs_editor_synced_content == content {
        return;
    }

    let next = content.to_string();
    app.logs_editor_synced_content = next.clone();
    app.logs_editor.update(cx, |state, cx| {
        state.set_value(next, window, cx);
    });
}

/// Stable string key for [`LogCategory`] element IDs.
fn category_key(category: LogCategory) -> &'static str {
    match category {
        LogCategory::Project => "php",
        LogCategory::Service => "svc",
    }
}
