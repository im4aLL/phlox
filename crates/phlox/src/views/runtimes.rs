//! GPUI Runtime Manager view for inspecting, installing, uninstalling, and registering custom
//! PHP runtime archives.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    separator::Separator,
    tab::{Tab, TabBar},
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{CustomPhpRuntime, DownloadPhase, RuntimeKind, RuntimeVersionInfo};

use crate::app::PhloxApp;
use crate::runtime_downloads::format_bytes;
use crate::runtimes_panel::{format_project_ref_list, RuntimeSection, RuntimesPanel};
use crate::theme::{self, StatusTone};
use crate::views::projects::render_download_jobs;

/// Persistent GPUI [`InputState`] handles backing the inline Custom PHP URL form.
pub struct CustomPhpFormInputs {
    /// Whether the inline Custom PHP URL form card is currently visible.
    pub open: bool,
    /// Input for custom PHP version label (for example `7.4.33`).
    pub version: Entity<InputState>,
    /// Input for custom PHP CLI archive URL.
    pub cli_url: Entity<InputState>,
    /// Input for optional PHP-FPM archive URL.
    pub fpm_url: Entity<InputState>,
    /// Input for optional CLI SHA-256 checksum.
    pub cli_sha256: Entity<InputState>,
    /// Input for optional FPM SHA-256 checksum.
    pub fpm_sha256: Entity<InputState>,
}

impl CustomPhpFormInputs {
    /// Creates a new set of empty [`InputState`] entities for the Custom PHP URL form.
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            open: false,
            version: cx.new(|cx| InputState::new(window, cx).placeholder("e.g. 7.4.33 or 5.6.40")),
            cli_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("https://.../php-7.4.33-cli-macos-aarch64.tar.gz")
            }),
            fpm_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("https://.../php-7.4.33-fpm-macos-aarch64.tar.gz (optional)")
            }),
            cli_sha256: cx.new(|cx| {
                InputState::new(window, cx).placeholder("64-character hex checksum (optional)")
            }),
            fpm_sha256: cx.new(|cx| {
                InputState::new(window, cx).placeholder("64-character hex checksum (optional)")
            }),
        }
    }

    /// Reads the current form fields into a [`CustomPhpRuntime`] payload.
    pub fn read_entry(&self, cx: &App) -> CustomPhpRuntime {
        let opt = |entity: &Entity<InputState>| {
            let val = entity.read(cx).value().to_string();
            (!val.trim().is_empty()).then_some(val)
        };

        CustomPhpRuntime {
            version: self.version.read(cx).value().to_string(),
            cli_url: self.cli_url.read(cx).value().to_string(),
            fpm_url: opt(&self.fpm_url),
            cli_sha256: opt(&self.cli_sha256),
            fpm_sha256: opt(&self.fpm_sha256),
        }
    }

    /// Clears all input values and closes the form card.
    pub fn clear_and_close(&mut self, window: &mut Window, cx: &mut App) {
        self.open = false;
        self.version.update(cx, |s, cx| s.set_value("", window, cx));
        self.cli_url.update(cx, |s, cx| s.set_value("", window, cx));
        self.fpm_url.update(cx, |s, cx| s.set_value("", window, cx));
        self.cli_sha256
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.fpm_sha256
            .update(cx, |s, cx| s.set_value("", window, cx));
    }
}

/// Renders the Runtime Manager view with summary header, optional Custom PHP URL form,
/// live download progress cards, and grouped runtime inventory sections.
pub fn render_runtimes_view(app: &mut PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    if let Some(err) = app.runtime_downloads.init_error() {
        return v_flex()
            .size_full()
            .child(theme::status_alert(
                "rt-init-err",
                StatusTone::Danger,
                format!("Runtime manager unavailable: {err}"),
            ))
            .into_any_element();
    }

    app.runtimes
        .ensure_fresh(&app.runtime_downloads, app.projects.projects());

    if app.runtimes.take_catalog_changed_flag() {
        app.projects.reload_available_php_versions();
    }

    let subtitle = match app.runtime_downloads.target() {
        Some(target) => format!(
            "{} installed  |  {} on disk  |  {target}",
            app.runtimes.installed_count(),
            format_bytes(app.runtimes.total_disk_usage_bytes())
        ),
        None => format!(
            "{} installed  |  {} on disk",
            app.runtimes.installed_count(),
            format_bytes(app.runtimes.total_disk_usage_bytes())
        ),
    };

    let form_open = app.custom_php_inputs.open;
    let has_running_projects = app.lifecycle.has_running_projects();
    let entries: Vec<RuntimeVersionInfo> = app.runtimes.entries().to_vec();
    let active_section = app.runtimes.active_section();

    let available_sections: Vec<RuntimeSection> = RuntimeSection::ALL
        .into_iter()
        .filter(|section| {
            entries
                .iter()
                .any(|entry| section.kinds().contains(&entry.runtime))
        })
        .collect();

    let effective_section = if available_sections.contains(&active_section) {
        active_section
    } else {
        available_sections
            .first()
            .copied()
            .unwrap_or(RuntimeSection::Php)
    };
    let selected_ix = available_sections
        .iter()
        .position(|section| *section == effective_section)
        .unwrap_or(0);

    let active_entries: Vec<&RuntimeVersionInfo> = entries
        .iter()
        .filter(|entry| effective_section.kinds().contains(&entry.runtime))
        .collect();

    let sections_for_click = available_sections.clone();
    let mut tab_bar = TabBar::new("runtimes-section-tabs")
        .underline()
        .selected_index(selected_ix)
        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
            if let Some(section) = sections_for_click.get(*ix).copied() {
                this.runtimes.set_active_section(section);
                cx.notify();
            }
        }));
    for section in &available_sections {
        tab_bar = tab_bar.child(Tab::new().label(section.title()));
    }

    let active_list = render_section_list(app, &active_entries, has_running_projects, cx);

    v_flex()
        .size_full()
        .min_h_0()
        .gap_3()
        .child(theme::page_header(
            "Runtimes",
            subtitle,
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("rt-refresh-btn")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::RefreshCw))
                        .label("Refresh")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.runtimes
                                .refresh(&this.runtime_downloads, this.projects.projects());
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("rt-custom-php-toggle")
                        .primary()
                        .small()
                        .icon(Icon::new(if form_open {
                            LucideIcon::X
                        } else {
                            LucideIcon::Plus
                        }))
                        .label(if form_open {
                            "Close Custom PHP"
                        } else {
                            "Custom PHP URL"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.custom_php_inputs.open = !this.custom_php_inputs.open;
                            cx.notify();
                        })),
                ),
            cx,
        ))
        .when(!available_sections.is_empty(), |el| el.child(tab_bar))
        .child(
            v_flex()
                .id("runtimes-main-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .gap_3()
                .when(form_open, |el| el.child(render_custom_php_form(app, cx)))
                .when_some(app.runtimes.last_notice(), |el, msg| {
                    el.child(theme::status_alert(
                        "rt-notice",
                        StatusTone::Success,
                        msg.to_string(),
                    ))
                })
                .when_some(app.runtimes.last_error(), |el, msg| {
                    el.child(theme::status_alert(
                        "rt-error",
                        StatusTone::Danger,
                        msg.to_string(),
                    ))
                })
                .when_some(render_download_jobs(app, "runtimes-dl", cx), |el, jobs| {
                    el.child(jobs)
                })
                .child(active_list),
        )
        .into_any_element()
}

/// Renders the inline Custom PHP Runtime URL registration card.
fn render_custom_php_form(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let inputs = &app.custom_php_inputs;

    let form_row = |label: &'static str, input: Input| {
        h_flex()
            .w_full()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(155.0))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(input))
    };

    let surface_bg = cx.theme().secondary;
    let radius = cx.theme().radius;

    v_flex()
        .id("custom-php-form")
        .w_full()
        .p_4()
        .rounded(radius)
        .bg(surface_bg)
        .gap_2p5()
        .child(
            div()
                .text_sm()
                .font_semibold()
                .child("Add Custom PHP Runtime URL"),
        )
        .child(div().text_xs().text_color(muted).child(
            "Register a custom static-php-cli archive URL (such as PHP 7.4 or 5.6) \
             to download and select in projects.",
        ))
        .child(form_row(
            "Version label",
            Input::new(&inputs.version).small(),
        ))
        .child(form_row(
            "PHP CLI archive URL",
            Input::new(&inputs.cli_url).small(),
        ))
        .child(form_row(
            "PHP-FPM archive URL",
            Input::new(&inputs.fpm_url).small(),
        ))
        .child(form_row(
            "CLI SHA-256",
            Input::new(&inputs.cli_sha256).small(),
        ))
        .child(form_row(
            "FPM SHA-256",
            Input::new(&inputs.fpm_sha256).small(),
        ))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_end()
                .gap_2()
                .pt_1()
                .child(
                    Button::new("custom-php-add-install")
                        .primary()
                        .small()
                        .label("Add & Install")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let entry = this.custom_php_inputs.read_entry(cx);
                            if this.runtimes.submit_custom_php(
                                entry,
                                true,
                                &mut this.runtime_downloads,
                                this.projects.projects(),
                            ) {
                                this.custom_php_inputs.clear_and_close(window, cx);
                                if this.runtimes.take_catalog_changed_flag() {
                                    this.projects.reload_available_php_versions();
                                }
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("custom-php-save-only")
                        .outline()
                        .small()
                        .label("Save Only")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let entry = this.custom_php_inputs.read_entry(cx);
                            if this.runtimes.submit_custom_php(
                                entry,
                                false,
                                &mut this.runtime_downloads,
                                this.projects.projects(),
                            ) {
                                this.custom_php_inputs.clear_and_close(window, cx);
                                if this.runtimes.take_catalog_changed_flag() {
                                    this.projects.reload_available_php_versions();
                                }
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("custom-php-cancel")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.custom_php_inputs.clear_and_close(window, cx);
                            cx.notify();
                        })),
                ),
        )
}

/// Renders the flat runtime version list for the active runtime tab.
fn render_section_list(
    app: &PhloxApp,
    entries: &[&RuntimeVersionInfo],
    has_running_projects: bool,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let mut list = v_flex().w_full();

    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            list = list.child(Separator::horizontal());
        }
        list = list.child(render_runtime_row(app, entry, has_running_projects, cx));
    }

    list
}

/// Renders a single runtime version row with install status, disk usage, project references,
/// and Install / Uninstall / Remove URL buttons.
fn render_runtime_row(
    app: &PhloxApp,
    entry: &RuntimeVersionInfo,
    has_running_projects: bool,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let runtime = entry.runtime;
    let version = entry.version.clone();
    let is_downloading = app.runtime_downloads.is_downloading(runtime, &version);
    let progress = app.runtime_downloads.progress(runtime, &version);
    let is_custom_php =
        runtime == RuntimeKind::Php && app.runtime_downloads.is_custom_php_version(&version);
    let muted = cx.theme().muted_foreground;

    let usage_badge = if !entry.referencing_projects.is_empty() {
        let count = entry.referencing_projects.len();
        let names = format_project_ref_list(&entry.referencing_projects);
        let text = if count == 1 {
            format!("In use: {names}")
        } else {
            format!("In use ({count}): {names}")
        };
        Some(theme::status_tag(text, StatusTone::Warning).into_any_element())
    } else if matches!(runtime, RuntimeKind::Caddy | RuntimeKind::Httpd)
        && has_running_projects
        && entry.installed
    {
        Some(theme::status_tag("In use by running sites", StatusTone::Warning).into_any_element())
    } else if entry.installed {
        Some(
            div()
                .text_xs()
                .text_color(muted)
                .child("Unused")
                .into_any_element(),
        )
    } else {
        None
    };

    let mut right_actions = h_flex().items_center().gap_1p5();

    if entry.installed {
        let block_reason =
            RuntimesPanel::uninstall_block_reason(entry, is_downloading, has_running_projects);
        let v_uninst = version.clone();
        let mut btn = Button::new(format!("rt-uninst-{}-{}", runtime.as_str(), version))
            .danger()
            .outline()
            .xsmall()
            .label("Uninstall")
            .disabled(block_reason.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                let running = this.lifecycle.has_running_projects();
                this.runtimes.uninstall(
                    runtime,
                    &v_uninst,
                    &mut this.runtime_downloads,
                    this.projects.projects(),
                    running,
                );
                cx.notify();
            }));

        if let Some(reason) = block_reason {
            btn = btn.tooltip(reason);
        }

        right_actions = right_actions.child(btn);
    } else {
        if is_custom_php {
            let v_rem = version.clone();
            let disabled = is_downloading || !entry.referencing_projects.is_empty();
            right_actions = right_actions.child(
                Button::new(format!("rt-rm-custom-{version}"))
                    .ghost()
                    .xsmall()
                    .label("Remove URL")
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.runtimes.remove_custom_php(
                            &v_rem,
                            &mut this.runtime_downloads,
                            this.projects.projects(),
                        );
                        if this.runtimes.take_catalog_changed_flag() {
                            this.projects.reload_available_php_versions();
                        }
                        cx.notify();
                    })),
            );
        }

        let label = if is_downloading {
            "Installing..."
        } else if progress.is_some_and(|p| p.phase == DownloadPhase::Failed) {
            "Retry Install"
        } else {
            "Install"
        };
        let v_inst = version.clone();

        right_actions = right_actions.child(
            Button::new(format!("rt-inst-{}-{}", runtime.as_str(), version))
                .primary()
                .xsmall()
                .label(label)
                .loading(is_downloading)
                .disabled(is_downloading)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.runtimes.start_install(
                        runtime,
                        v_inst.clone(),
                        &mut this.runtime_downloads,
                    );
                    cx.notify();
                })),
        );
    }

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_3()
        .py_2p5()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(div().text_sm().font_medium().child(format!(
                    "{} {}",
                    runtime.display_name(),
                    entry.version
                )))
                .when(is_custom_php, |el| {
                    el.child(theme::status_tag("Custom URL", StatusTone::Accent))
                })
                .child(if entry.installed {
                    theme::status_tag("Installed", StatusTone::Success)
                } else if is_downloading {
                    let lbl = progress.map(|p| p.phase.label()).unwrap_or("Downloading");
                    theme::status_tag(lbl, StatusTone::Info)
                } else {
                    theme::status_tag("Available", StatusTone::Neutral)
                })
                .when(entry.installed, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format_bytes(entry.disk_usage_bytes)),
                    )
                })
                .when_some(usage_badge, |el, badge| el.child(badge)),
        )
        .child(right_actions.flex_shrink_0())
}
