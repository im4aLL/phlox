//! GPUI Runtime Manager view for inspecting, installing, uninstalling, and registering custom
//! PHP runtime archives.

use std::path::{Path, PathBuf};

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
use phlox_core::{
    infer_php_version_from_source, is_archive_source, CustomPhpRuntime, DownloadPhase, RuntimeKind,
    RuntimeVersionInfo,
};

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
            version: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("e.g. 7.4.33 or 5.6.40 (auto-detected if blank)")
            }),
            cli_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("https://.../php-7.4.33-cli.tar.gz or /path/to/php")
            }),
            fpm_url: cx.new(|cx| {
                InputState::new(window, cx).placeholder(
                    "https://.../php-7.4.33-fpm.tar.gz or /path/to/php-fpm (optional for combined archives)",
                )
            }),
            cli_sha256: cx.new(|cx| {
                InputState::new(window, cx).placeholder("64-character hex checksum (optional)")
            }),
            fpm_sha256: cx.new(|cx| {
                InputState::new(window, cx).placeholder("64-character hex checksum (optional)")
            }),
        }
    }

    /// Reads the current form fields into a [`CustomPhpRuntime`] payload, inferring the version
    /// from the CLI or FPM source when the version field is left blank.
    pub fn read_entry(&self, cx: &App) -> CustomPhpRuntime {
        let opt = |entity: &Entity<InputState>| {
            let val = entity.read(cx).value().to_string();
            (!val.trim().is_empty()).then_some(val)
        };

        let cli_url = self.cli_url.read(cx).value().to_string();
        let fpm_url = opt(&self.fpm_url);
        let raw_version = self.version.read(cx).value().to_string();
        let version = if raw_version.trim().is_empty() {
            infer_php_version_from_source(&cli_url)
                .or_else(|| fpm_url.as_deref().and_then(infer_php_version_from_source))
                .unwrap_or(raw_version)
        } else {
            raw_version
        };

        CustomPhpRuntime {
            version,
            cli_url,
            fpm_url,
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
                            "Add Custom PHP"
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
                    el.child(
                        theme::status_alert("rt-notice", StatusTone::Success, msg.to_string())
                            .on_close(cx.listener(|this, _, _, cx| {
                                this.runtimes.clear_last_notice();
                                cx.notify();
                            })),
                    )
                })
                .when_some(app.runtimes.last_error(), |el, msg| {
                    el.child(
                        theme::status_alert("rt-error", StatusTone::Danger, msg.to_string())
                            .on_close(cx.listener(|this, _, _, cx| {
                                this.runtimes.clear_last_error();
                                cx.notify();
                            })),
                    )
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

    let form_row = |label: &'static str, field: AnyElement| {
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
            .child(div().flex_1().min_w_0().child(field))
    };

    let card_bg = cx.theme().background;
    let border_color = cx.theme().border;
    let radius = cx.theme().radius;

    let cli_field = h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&inputs.cli_url).small()),
        )
        .child(
            Button::new("custom-php-browse-cli")
                .outline()
                .small()
                .icon(Icon::new(LucideIcon::FolderOpen))
                .label("Browse...")
                .on_click(cx.listener(|_, _, window, cx| {
                    let paths_rx = cx.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Select PHP CLI Binary or Archive".into()),
                    });
                    let window_handle = window.window_handle();
                    cx.spawn(async move |weak, cx| {
                        let Ok(Ok(Some(paths))) = paths_rx.await else {
                            return;
                        };
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            if let Some(entity) = weak.upgrade() {
                                entity.update(cx, |this, cx| {
                                    let path_str = path.to_string_lossy().to_string();
                                    this.custom_php_inputs.cli_url.update(cx, |s, cx| {
                                        s.set_value(path_str.clone(), window, cx)
                                    });

                                    if this
                                        .custom_php_inputs
                                        .version
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .is_empty()
                                    {
                                        if let Some(inferred) =
                                            infer_php_version_from_source(&path_str)
                                        {
                                            this.custom_php_inputs.version.update(cx, |s, cx| {
                                                s.set_value(inferred, window, cx)
                                            });
                                        }
                                    }

                                    if !is_archive_source(&path_str)
                                        && this
                                            .custom_php_inputs
                                            .fpm_url
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .is_empty()
                                    {
                                        if let Some(fpm_path) = detect_sibling_php_fpm(&path) {
                                            let fpm_str = fpm_path.to_string_lossy().to_string();
                                            this.custom_php_inputs.fpm_url.update(cx, |s, cx| {
                                                s.set_value(fpm_str, window, cx)
                                            });
                                        }
                                    }
                                    cx.notify();
                                });
                            }
                        });
                    })
                    .detach();
                })),
        )
        .into_any_element();

    let fpm_field = h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&inputs.fpm_url).small()),
        )
        .child(
            Button::new("custom-php-browse-fpm")
                .outline()
                .small()
                .icon(Icon::new(LucideIcon::FolderOpen))
                .label("Browse...")
                .on_click(cx.listener(|_, _, window, cx| {
                    let paths_rx = cx.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Select PHP-FPM Binary or Archive".into()),
                    });
                    let window_handle = window.window_handle();
                    cx.spawn(async move |weak, cx| {
                        let Ok(Ok(Some(paths))) = paths_rx.await else {
                            return;
                        };
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            if let Some(entity) = weak.upgrade() {
                                entity.update(cx, |this, cx| {
                                    let path_str = path.to_string_lossy().to_string();
                                    this.custom_php_inputs.fpm_url.update(cx, |s, cx| {
                                        s.set_value(path_str.clone(), window, cx)
                                    });

                                    if this
                                        .custom_php_inputs
                                        .version
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .is_empty()
                                    {
                                        if let Some(inferred) =
                                            infer_php_version_from_source(&path_str)
                                        {
                                            this.custom_php_inputs.version.update(cx, |s, cx| {
                                                s.set_value(inferred, window, cx)
                                            });
                                        }
                                    }
                                    cx.notify();
                                });
                            }
                        });
                    })
                    .detach();
                })),
        )
        .into_any_element();

    v_flex()
        .id("custom-php-form")
        .w_full()
        .p_4()
        .rounded(radius)
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .gap_2p5()
        .child(
            div()
                .text_sm()
                .font_semibold()
                .child("Add Custom PHP Runtime (5.x / 7.x / Custom)"),
        )
        .child(div().text_xs().text_color(muted).child(
            "Paste an HTTP(S) archive URL (.tar.gz, .tar.xz, .zip) or browse for a local archive \
             or local php / php-fpm binaries (such as Homebrew shivammathur/php or static-php-cli builds). \
             Archives must contain `php` and `php-fpm` executables.",
        ))
        .child(form_row(
            "Version label",
            Input::new(&inputs.version).small().into_any_element(),
        ))
        .child(form_row("PHP CLI URL / path", cli_field))
        .child(form_row("PHP-FPM URL / path", fpm_field))
        .child(form_row(
            "CLI SHA-256",
            Input::new(&inputs.cli_sha256).small().into_any_element(),
        ))
        .child(form_row(
            "FPM SHA-256",
            Input::new(&inputs.fpm_sha256).small().into_any_element(),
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
    } else if matches!(
        runtime,
        RuntimeKind::Caddy | RuntimeKind::Httpd | RuntimeKind::Nginx
    ) && has_running_projects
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
        let mailpit_status = app.services.status_for(phlox_core::AuxiliaryServiceId::Mailpit);
        let mailpit_running = mailpit_status
            .is_some_and(|s| s.state == phlox_core::AuxiliaryServiceState::Running);
        let mailpit_https_active =
            mailpit_running && mailpit_status.is_some_and(|s| s.https_url.is_some());
        let mut running_services = Vec::new();
        if mailpit_running {
            running_services.push(phlox_core::AuxiliaryServiceId::Mailpit);
        }
        if app
            .services
            .status_for(phlox_core::AuxiliaryServiceId::Valkey)
            .is_some_and(|s| s.state == phlox_core::AuxiliaryServiceState::Running)
        {
            running_services.push(phlox_core::AuxiliaryServiceId::Valkey);
        }
        if app
            .services
            .status_for(phlox_core::AuxiliaryServiceId::Memcached)
            .is_some_and(|s| s.state == phlox_core::AuxiliaryServiceState::Running)
        {
            running_services.push(phlox_core::AuxiliaryServiceId::Memcached);
        }
        let guard_ctx = crate::runtimes_panel::UninstallGuardContext {
            has_running_projects,
            running_services,
            mailpit_https_active,
        };
        let block_reason =
            RuntimesPanel::uninstall_block_reason_with_context(entry, is_downloading, &guard_ctx);
        let v_uninst = version.clone();
        let mut btn = Button::new(format!("rt-uninst-{}-{}", runtime.as_str(), version))
            .danger()
            .outline()
            .xsmall()
            .label("Uninstall")
            .disabled(block_reason.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                let running = this.lifecycle.has_running_projects();
                let mp_status = this.services.status_for(phlox_core::AuxiliaryServiceId::Mailpit);
                let mp_running = mp_status
                    .is_some_and(|s| s.state == phlox_core::AuxiliaryServiceState::Running);
                let mp_https =
                    mp_running && mp_status.is_some_and(|s| s.https_url.is_some());
                let vk_running = this
                    .services
                    .status_for(phlox_core::AuxiliaryServiceId::Valkey)
                    .is_some_and(|s| s.state == phlox_core::AuxiliaryServiceState::Running);
                let mc_running = this
                    .services
                    .status_for(phlox_core::AuxiliaryServiceId::Memcached)
                    .is_some_and(|s| s.state == phlox_core::AuxiliaryServiceState::Running);
                let blocked_by_aux = (runtime == RuntimeKind::Mailpit && mp_running)
                    || (runtime == RuntimeKind::Valkey && vk_running)
                    || (runtime == RuntimeKind::Memcached && mc_running)
                    || (runtime == RuntimeKind::Caddy && mp_https);
                if blocked_by_aux {
                    cx.notify();
                    return;
                }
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
                    el.child(theme::status_tag("Custom", StatusTone::Accent))
                })
                .when_some(
                    (runtime == RuntimeKind::Composer)
                        .then(|| app.runtime_downloads.composer_min_php(&entry.version))
                        .flatten(),
                    |el, min_php| {
                        el.child(theme::status_tag(
                            format!("PHP >= {min_php}"),
                            StatusTone::Neutral,
                        ))
                    },
                )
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

/// Attempts to locate a matching `php-fpm` binary next to a selected `php` CLI binary
/// (e.g. `<prefix>/bin/php` -> `<prefix>/sbin/php-fpm` for Homebrew or same-directory builds).
fn detect_sibling_php_fpm(cli_path: &Path) -> Option<PathBuf> {
    let same_dir = cli_path.with_file_name("php-fpm");
    if same_dir.is_file() {
        return Some(same_dir);
    }

    let sbin_sibling = cli_path.parent()?.parent()?.join("sbin").join("php-fpm");
    if sbin_sibling.is_file() {
        return Some(sbin_sibling);
    }

    None
}
