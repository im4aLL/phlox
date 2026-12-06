//! GPUI Settings view for configuring managed database TCP ports and local service preferences.

use std::collections::BTreeMap;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    alert::Alert,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    theme::ActiveTheme as _,
    v_flex, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::*;
use phlox_core::DbEngine;

use crate::app::PhloxApp;
use crate::theme::{self, StatusTone};

/// Persistent GPUI port text inputs keyed by `(engine, version)` for the Settings view.
#[derive(Default)]
pub struct SettingsPortInputs {
    inputs: BTreeMap<(DbEngine, String), Entity<InputState>>,
}

impl SettingsPortInputs {
    /// Creates an empty [`SettingsPortInputs`] map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures an [`InputState`] exists for `(engine, version)` and returns it.
    fn get_or_create(
        &mut self,
        engine: DbEngine,
        version: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<InputState> {
        let key = (engine, version.to_string());
        self.inputs
            .entry(key)
            .or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("3306")))
            .clone()
    }
}

/// Renders the dedicated Settings page for configuring managed database ports and preferences.
pub fn render_settings_view(
    app: &mut PhloxApp,
    window: &mut Window,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    app.settings.ensure_fresh();

    let entries = app.settings.entries().to_vec();
    let sync_inputs = app.settings.take_inputs_dirty();
    let mut row_inputs = Vec::with_capacity(entries.len());

    for entry in &entries {
        let input =
            app.settings_inputs
                .get_or_create(entry.engine, &entry.version, window, cx);
        if sync_inputs {
            let port_str = entry.port.to_string();
            input.update(cx, |state, cx| state.set_value(port_str, window, cx));
        }
        row_inputs.push(input);
    }

    let feedback = app.settings.feedback().cloned();
    let theme = cx.theme();
    let card_bg = theme.background;
    let border_color = theme.border;
    let radius = theme.radius;
    let muted = theme.muted_foreground;
    let fg = theme.foreground;

    let mut content = v_flex().w_full().gap_3();

    content = content.child(
        v_flex()
            .w_full()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(fg)
                    .child("Database Ports"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Configure TCP ports for Phlox database instances. MySQL and MariaDB default to port 3306 when it is free on this machine, or you can assign any available custom port."),
            ),
    );

    if entries.is_empty() {
        content = content.child(
            div()
                .w_full()
                .p_4()
                .rounded(radius)
                .bg(card_bg)
                .border_1()
                .border_color(border_color)
                .text_xs()
                .text_color(muted)
                .child("No database instances are configured yet. Assign MySQL, MariaDB, or PostgreSQL to a project to configure its port here."),
        );
    } else {
        for (idx, (entry, input)) in entries.iter().zip(row_inputs).enumerate() {
            let engine = entry.engine;
            let version = entry.version.clone();
            let is_mysql_family = matches!(engine, DbEngine::Mysql | DbEngine::Mariadb);
            let is_default_3306 = is_mysql_family && entry.port == 3306;
            let project_label = if entry.project_count == 1 {
                "1 project".to_string()
            } else {
                format!("{} projects", entry.project_count)
            };

            let default_btn_label = if is_mysql_family {
                "Default (3306 if free)"
            } else {
                "Auto Free Port"
            };

            let input_for_save = input.clone();
            let version_for_save = version.clone();
            let version_for_default = version.clone();

            content = content.child(
                v_flex()
                    .w_full()
                    .gap_2p5()
                    .p_3p5()
                    .rounded(radius)
                    .bg(card_bg)
                    .border_1()
                    .border_color(border_color)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(fg)
                                            .child(format!(
                                                "{} {}",
                                                engine.display_name(),
                                                entry.version
                                            )),
                                    )
                                    .child(theme::status_tag(
                                        project_label,
                                        StatusTone::Neutral,
                                    )),
                            )
                            .child(theme::status_tag(
                                if is_default_3306 {
                                    "Port 3306 (Default)".to_string()
                                } else {
                                    format!("Port {}", entry.port)
                                },
                                if is_default_3306 {
                                    StatusTone::Success
                                } else {
                                    StatusTone::Info
                                },
                            )),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(120.0))
                                    .child(Input::new(&input).small()),
                            )
                            .child(
                                Button::new(("settings-save-port", idx))
                                    .primary()
                                    .small()
                                    .label("Save Port")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let raw = input_for_save.read(cx).value().to_string();
                                        let updated = this.settings.apply_custom_port(
                                            engine,
                                            &version_for_save,
                                            &raw,
                                        );
                                        if let Some((eng, ver)) = updated {
                                            this.apply_db_port_change(eng, &ver);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("settings-default-port", idx))
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(LucideIcon::RotateCcw))
                                    .label(default_btn_label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let updated = this
                                            .settings
                                            .use_default_port(engine, &version_for_default);
                                        if let Some((eng, ver)) = updated {
                                            this.apply_db_port_change(eng, &ver);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
    }

    content = content
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .pt_2()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(fg)
                        .child("System Setup"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Configure wildcard *.test DNS resolution and local HTTPS certificate trust."),
                ),
        )
        .child(crate::views::projects::render_system_setup_card(app, cx));

    let mut page = v_flex()
        .size_full()
        .min_h_0()
        .gap_3()
        .child(theme::page_header(
            "Settings",
            "Database ports, wildcard DNS, and local HTTPS preferences",
            Button::new("settings-refresh-btn")
                .outline()
                .small()
                .icon(Icon::new(LucideIcon::RefreshCw))
                .label("Refresh")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.clear_feedback();
                    this.settings.refresh();
                    this.setup.refresh_status();
                    cx.notify();
                })),
            cx,
        ));

    if let Some(result) = feedback {
        let alert = match result {
            Ok(msg) => Alert::success("settings-feedback-ok", msg).small(),
            Err(err) => Alert::error("settings-feedback-err", err).small(),
        };
        page = page.child(alert);
    }

    page.child(
        v_flex()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(content),
    )
}
