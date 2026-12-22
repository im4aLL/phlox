//! GPUI Projects view, quiet system status strip, live download progress cards, and expandable
//! `php.ini` / managed database details drawers.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    collapsible::Collapsible,
    empty::{
        Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant,
        EmptyTitle,
    },
    h_flex,
    link::Link,
    menu::{DropdownMenu as _, PopupMenuItem},
    progress::Progress,
    scroll::ScrollableElement as _,
    separator::Separator,
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{
    requires_hosts_fallback, DownloadPhase, Project, ProjectListFilter, RuntimeKind,
    PROTOCOL_HTTPS,
};

use crate::app::PhloxApp;
use crate::db_webui_actions::available_db_web_ui_tools;
use crate::hosts_panel::format_sync_delta;
use crate::project_actions::ProjectActionKind;
use crate::projects_organization::filter_and_sort_projects;
use crate::runtime_downloads::format_bytes;
use crate::theme::{self, StatusTone};
use crate::views::project_groups::{
    render_grouped_projects_list, render_single_group_view, DraggedProject, DraggedProjectPreview,
};

/// Renders the complete Projects view including header, quiet system status strip, active
/// runtime downloads, and scrollable project cards with expandable details drawers.
pub fn render_projects_view(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let can_add = app.projects.can_add_project();
    let fg = cx.theme().foreground;

    v_flex()
        .size_full()
        .min_h_0()
        .gap_3()
        .child(theme::page_header(
            "Projects",
            "Manage local PHP sites, runtimes, and databases",
            Button::new("new-project-cta")
                .primary()
                .small()
                .icon(Icon::new(LucideIcon::Plus))
                .label("New Project")
                .disabled(!can_add)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.projects.open_add_project_modal();
                    cx.notify();
                })),
            cx,
        ))
        .child(
            v_flex()
                .id("projects-main-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .gap_3()
                .child(render_setup_strip(app, cx))
                .when_some(render_hosts_strip(app, cx), |el, strip| el.child(strip))
                .when_some(render_core_runtimes_strip(app, cx), |el, strip| {
                    el.child(strip)
                })
                .when_some(render_download_jobs(app, "projects-dl", cx), |el, jobs| {
                    el.child(jobs)
                })
                .when_some(render_projects_feedback(app, cx), |el, fb| el.child(fb))
                .when_some(
                    crate::views::projects_toolbar::render_projects_toolbar(app, cx),
                    |el, toolbar| el.child(toolbar),
                )
                .child(render_projects_list(app, cx))
                .text_color(fg),
        )
}

/// Renders the `Stop All` button when at least one project is running or currently stopping.
fn render_stop_all_button(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> Option<AnyElement> {
    let has_running = app.lifecycle.has_running_projects();
    let is_stopping = app.lifecycle.has_pending_stop();

    if !has_running && !is_stopping {
        return None;
    }

    let has_ipc = app.ipc_client().is_some();

    Some(
        Button::new("stop-all-projects-cta")
            .danger()
            .xsmall()
            .icon(Icon::new(LucideIcon::Square))
            .label("Stop All")
            .loading(is_stopping)
            .disabled(is_stopping || !has_ipc)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(client) = this.ipc_client() {
                    let targets: Vec<(i64, String)> = this
                        .active_project_summaries()
                        .into_iter()
                        .map(|summary| (summary.id, summary.name))
                        .collect();
                    this.lifecycle.dispatch_stop_all(client, targets);
                    cx.notify();
                }
            }))
            .into_any_element(),
    )
}

/// Renders the quiet one-time DNS & Local CA trust status strip (or expanded setup card when
/// system action is required), aligned with the right-hand `Stop All` button.
fn render_setup_strip(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let dns = app.dns_status();
    let dns_running = dns.as_ref().is_some_and(|d| d.running);
    let setup_status = app.setup.status();
    let ca_status = app.setup.ca_status();
    let needs_dns_setup = !setup_status.is_dns_ready() || !dns_running;
    let needs_ca_trust = ca_status.ca_cert_exists && !ca_status.is_fully_trusted();
    let has_feedback = app.setup.last_notice().is_some()
        || app.setup.last_error().is_some()
        || app.setup.ca_last_notice().is_some()
        || app.setup.ca_last_error().is_some();
    let stop_all_btn = render_stop_all_button(app, cx);

    // Quiet single-line status strip when healthy so projects remain the focus.
    // Full DNS and Local CA configuration lives on the Settings page.
    if !needs_dns_setup && !needs_ca_trust && !has_feedback {
        return h_flex()
            .id("setup-strip-quiet")
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .py_1()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(theme::status_tag("DNS *.test Ready", StatusTone::Success))
                    .child(if !ca_status.ca_cert_exists {
                        theme::status_tag("HTTPS CA: Pending first HTTPS site", StatusTone::Neutral)
                    } else {
                        theme::status_tag("HTTPS CA Trusted", StatusTone::Success)
                    }),
            )
            .when_some(stop_all_btn, |el, btn| el.child(btn))
            .into_any_element();
    }

    let setup_card = render_system_setup_card(app, cx);

    match stop_all_btn {
        Some(btn) => v_flex()
            .w_full()
            .gap_2()
            .child(setup_card)
            .child(h_flex().w_full().justify_end().child(btn))
            .into_any_element(),
        None => setup_card,
    }
}

/// Renders the interactive Wildcard DNS (`*.test`) and Local CA Trust configuration card with
/// expandable technical details and script previews.
pub(crate) fn render_system_setup_card(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let dns = app.dns_status();
    let setup_status = app.setup.status();
    let ca_status = app.setup.ca_status();
    let needs_ca_trust = ca_status.ca_cert_exists && !ca_status.is_fully_trusted();
    let show_details = app.setup.show_details();

    let dns_badge = match &dns {
        Some(d) if d.running => {
            let addr = d.listen_addr.as_deref().unwrap_or("127.0.0.1");
            theme::status_tag(format!("Running ({addr})"), StatusTone::Success)
        }
        Some(d) => {
            let msg = d.error.as_deref().unwrap_or("Stopped");
            theme::status_tag(format!("Error: {msg}"), StatusTone::Danger)
        }
        None => theme::status_tag("Daemon Offline", StatusTone::Neutral),
    };

    let sys_badge = if setup_status.is_dns_ready() {
        theme::status_tag("System Configured", StatusTone::Success)
    } else {
        theme::status_tag("Setup Required", StatusTone::Warning)
    };

    let setup_btn_label = if app.setup.is_setup_running() {
        "Running Setup..."
    } else if setup_status.is_dns_ready() {
        "Re-run Setup"
    } else {
        "Run One-Time Setup"
    };

    let ca_badge = if !ca_status.ca_cert_exists {
        theme::status_tag("Pending (start an HTTPS site first)", StatusTone::Neutral)
    } else if ca_status.is_fully_trusted() {
        let label = if ca_status.firefox_profiles_found > 0 {
            format!(
                "Trusted (OS + {} Firefox profile{})",
                ca_status.firefox_profiles_found,
                if ca_status.firefox_profiles_found == 1 {
                    ""
                } else {
                    "s"
                }
            )
        } else {
            "Trusted (OS)".to_string()
        };
        theme::status_tag(label, StatusTone::Success)
    } else {
        let os_lbl = if ca_status.os_trusted {
            "OS: Trusted"
        } else {
            "OS: Not Trusted"
        };
        let ff_lbl = if ca_status.firefox_profiles_found == 0 {
            "Firefox: No Profiles".to_string()
        } else if ca_status.firefox_policy_fallback_configured {
            "Firefox: Policy Configured".to_string()
        } else {
            format!(
                "Firefox: {}/{} Trusted",
                ca_status.firefox_profiles_trusted, ca_status.firefox_profiles_found
            )
        };
        theme::status_tag(
            format!("Action Required ({os_lbl}, {ff_lbl})"),
            StatusTone::Warning,
        )
    };

    let ca_btn_label = if app.setup.is_ca_trust_running() {
        "Trusting CA..."
    } else if ca_status.is_fully_trusted() {
        "Re-trust Local CA"
    } else {
        "Trust Local CA"
    };
    let can_trust_ca = ca_status.ca_cert_exists && !app.setup.is_ca_trust_running();

    let dns_script = app.setup.current_plan().render_shell_script();
    let ca_script = app
        .setup
        .current_ca_trust_plan()
        .map(|p| p.render_full_script_preview())
        .unwrap_or_else(|e| format!("CA trust plan pending: {e}"));

    let setup_header =
        v_flex()
            .w_full()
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
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().font_medium().child("Wildcard DNS (*.test)"))
                            .child(dns_badge)
                            .child(sys_badge),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("setup-run-btn")
                                    .when(!setup_status.is_dns_ready(), |b| b.primary())
                                    .when(setup_status.is_dns_ready(), |b| b.outline())
                                    .xsmall()
                                    .label(setup_btn_label)
                                    .loading(app.setup.is_setup_running())
                                    .disabled(app.setup.is_setup_running())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.setup.trigger_setup();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("setup-recheck-btn")
                                    .outline()
                                    .xsmall()
                                    .label("Recheck")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.setup.refresh_status();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("setup-details-toggle")
                                    .ghost()
                                    .xsmall()
                                    .label(if show_details { "Collapse" } else { "Details" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.setup.toggle_details();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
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
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .child("Local CA Trust (HTTPS)"),
                            )
                            .child(ca_badge),
                    )
                    .child(
                        Button::new("setup-trust-ca-btn")
                            .when(needs_ca_trust, |b| b.primary())
                            .when(!needs_ca_trust, |b| b.outline())
                            .xsmall()
                            .label(ca_btn_label)
                            .loading(app.setup.is_ca_trust_running())
                            .disabled(!can_trust_ca)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setup.trigger_ca_trust();
                                cx.notify();
                            })),
                    ),
            )
            .when_some(app.setup.last_notice(), |el, msg| {
                el.child(
                    theme::status_alert("setup-notice", StatusTone::Success, msg.to_string())
                        .on_close(cx.listener(|this, _, _, cx| {
                            this.setup.clear_last_notice();
                            cx.notify();
                        })),
                )
            })
            .when_some(app.setup.last_error(), |el, msg| {
                el.child(
                    theme::status_alert("setup-err", StatusTone::Danger, msg.to_string()).on_close(
                        cx.listener(|this, _, _, cx| {
                            this.setup.clear_last_error();
                            cx.notify();
                        }),
                    ),
                )
            })
            .when_some(app.setup.ca_last_notice(), |el, msg| {
                el.child(
                    theme::status_alert("ca-notice", StatusTone::Success, msg.to_string())
                        .on_close(cx.listener(|this, _, _, cx| {
                            this.setup.clear_ca_last_notice();
                            cx.notify();
                        })),
                )
            })
            .when_some(app.setup.ca_last_error(), |el, msg| {
                el.child(
                    theme::status_alert("ca-err", StatusTone::Danger, msg.to_string()).on_close(
                        cx.listener(|this, _, _, cx| {
                            this.setup.clear_ca_last_error();
                            cx.notify();
                        }),
                    ),
                )
            });

    let card_bg = cx.theme().background;
    let border_color = cx.theme().border;
    let radius = cx.theme().radius;

    v_flex()
        .id("setup-strip-expanded")
        .w_full()
        .p_3p5()
        .rounded(radius)
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .child(setup_header)
        .child(
            Collapsible::new()
                .open(show_details)
                .motion_id("setup-details-drawer")
                .content(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .pt_3()
                        .child(Separator::horizontal())
                        .child(render_detail_table(
                            vec![
                                (
                                    "Platform".to_string(),
                                    render_detail_text(
                                        setup_status.platform.display_name(),
                                        false,
                                        cx,
                                    ),
                                ),
                                (
                                    "DNS Config Path".to_string(),
                                    render_detail_text(
                                        setup_status.dns_config_path.display().to_string(),
                                        true,
                                        cx,
                                    ),
                                ),
                                (
                                    "Ports 80/443".to_string(),
                                    render_detail_text(
                                        setup_status.port_binding_note.clone(),
                                        false,
                                        cx,
                                    ),
                                ),
                                (
                                    "Local CA Path".to_string(),
                                    render_detail_text(
                                        ca_status.ca_cert_path.display().to_string(),
                                        true,
                                        cx,
                                    ),
                                ),
                            ],
                            cx,
                        ))
                        .child(render_code_preview(
                            "setup-dns-script",
                            "Planned DNS setup script",
                            dns_script,
                            cx,
                        ))
                        .child(render_code_preview(
                            "setup-ca-script",
                            "Planned CA trust commands",
                            ca_script,
                            cx,
                        )),
                ),
        )
        .into_any_element()
}

/// Renders the `/etc/hosts` custom-TLD fallback banner when non-`.test` domains exist.
fn render_hosts_strip(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> Option<AnyElement> {
    if !app.hosts.should_show() {
        return None;
    }

    let needs_sync = app.hosts.status().is_some_and(|s| s.needs_sync);
    let is_syncing = app.hosts.is_syncing();
    let show_details = app.hosts.show_details();

    let status_tag = if let Some(err) = app.hosts.inspect_error() {
        theme::status_tag(format!("Inspection error: {err}"), StatusTone::Danger)
    } else if let Some(status) = app.hosts.status() {
        if status.needs_sync {
            theme::status_tag(
                format!("Sync Required ({})", format_sync_delta(status)),
                StatusTone::Warning,
            )
        } else {
            theme::status_tag(
                format!(
                    "Synced ({} custom domain{})",
                    status.desired_domains.len(),
                    if status.desired_domains.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                ),
                StatusTone::Success,
            )
        }
    } else {
        theme::status_tag("Checking...", StatusTone::Neutral)
    };

    let sync_label = if is_syncing {
        "Syncing /etc/hosts..."
    } else if needs_sync {
        "Sync /etc/hosts..."
    } else {
        "Re-sync /etc/hosts..."
    };

    let hosts_script = app
        .hosts
        .current_plan(app.projects.projects())
        .map(|p| p.render_shell_script())
        .unwrap_or_else(|e| format!("Error planning hosts sync: {e}"));

    let hosts_header =
        v_flex()
            .w_full()
            .gap_2()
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
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .child("Custom TLD (/etc/hosts)"),
                            )
                            .child(status_tag),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("hosts-sync-btn")
                                    .when(needs_sync, |b| b.primary())
                                    .when(!needs_sync, |b| b.outline())
                                    .xsmall()
                                    .label(sync_label)
                                    .loading(is_syncing)
                                    .disabled(is_syncing)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.hosts.trigger_sync(this.projects.projects());
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("hosts-recheck-btn")
                                    .outline()
                                    .xsmall()
                                    .label("Recheck")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.hosts.refresh(this.projects.projects());
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("hosts-details-btn")
                                    .ghost()
                                    .xsmall()
                                    .label(if show_details {
                                        "Hide Details"
                                    } else {
                                        "Details"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.hosts.toggle_details();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when_some(app.hosts.last_notice(), |el, msg| {
                el.child(
                    theme::status_alert("hosts-notice", StatusTone::Success, msg.to_string())
                        .on_close(cx.listener(|this, _, _, cx| {
                            this.hosts.clear_last_notice();
                            cx.notify();
                        })),
                )
            })
            .when_some(app.hosts.last_error(), |el, msg| {
                el.child(
                    theme::status_alert("hosts-error", StatusTone::Danger, msg.to_string())
                        .on_close(cx.listener(|this, _, _, cx| {
                            this.hosts.clear_last_error();
                            cx.notify();
                        })),
                )
            });

    let surface_bg = cx.theme().secondary;
    let radius = cx.theme().radius;

    Some(
        v_flex()
            .id("hosts-strip")
            .w_full()
            .p_3p5()
            .rounded(radius)
            .bg(surface_bg)
            .child(hosts_header)
            .child(
                Collapsible::new()
                    .open(show_details)
                    .motion_id("hosts-details-drawer")
                    .content(
                        v_flex()
                            .w_full()
                            .gap_2()
                            .pt_3()
                            .child(Separator::horizontal())
                            .child(render_code_preview(
                                "hosts-script-preview",
                                format!("Hosts File: {}", app.hosts.hosts_path().display()),
                                hosts_script,
                                cx,
                            )),
                    ),
            )
            .into_any_element(),
    )
}

/// Renders compact install controls for Caddy and Apache `httpd` when either is not installed.
fn render_core_runtimes_strip(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> Option<AnyElement> {
    if let Some(err) = app.runtime_downloads.init_error() {
        return Some(
            theme::status_alert(
                "runtime-init-err",
                StatusTone::Danger,
                format!("Runtime manager unavailable: {err}"),
            )
            .into_any_element(),
        );
    }

    if app.runtime_downloads.are_core_runtimes_ready() {
        return None;
    }

    let mut row = h_flex()
        .w_full()
        .items_center()
        .flex_wrap()
        .gap_3()
        .child(div().text_sm().font_medium().child("Core Web Runtimes"));

    for kind in [RuntimeKind::Caddy, RuntimeKind::Httpd] {
        let Some(version) = app.runtime_downloads.latest_available_version(kind) else {
            row = row.child(theme::status_tag(
                format!("{}: unavailable", kind.display_name()),
                StatusTone::Neutral,
            ));
            continue;
        };

        let installed = app.runtime_downloads.is_installed(kind, &version);
        let downloading = app.runtime_downloads.is_downloading(kind, &version);
        let phase_label = app
            .runtime_downloads
            .progress(kind, &version)
            .map(|p| p.phase.label().to_string());

        let version_clone = version.clone();
        row = row.child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{} {version}", kind.display_name())),
                )
                .child(if installed {
                    theme::status_tag("Installed", StatusTone::Success).into_any_element()
                } else if downloading {
                    theme::status_tag(
                        phase_label.unwrap_or_else(|| "Downloading".to_string()),
                        StatusTone::Info,
                    )
                    .into_any_element()
                } else {
                    let btn_id = format!("install-core-{}", kind.as_str());
                    Button::new(btn_id)
                        .primary()
                        .xsmall()
                        .label(if phase_label.is_some() {
                            "Retry"
                        } else {
                            "Install"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.runtime_downloads
                                .start_install(kind, version_clone.clone());
                            cx.notify();
                        }))
                        .into_any_element()
                }),
        );
    }

    Some(
        div()
            .id("core-runtimes-strip")
            .w_full()
            .p_3p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary)
            .child(row)
            .into_any_element(),
    )
}

/// Renders live download/verification/extraction progress cards for active or recent runtime jobs.
pub fn render_download_jobs(
    app: &PhloxApp,
    id_prefix: &str,
    cx: &mut Context<PhloxApp>,
) -> Option<AnyElement> {
    let jobs = app.runtime_downloads.tracked_jobs();
    if jobs.is_empty() {
        return None;
    }

    let mut stack = v_flex().w_full().gap_2();

    for progress in jobs {
        let runtime = progress.runtime;
        let version = progress.version.clone();
        let phase_tone = match progress.phase {
            DownloadPhase::Ready => StatusTone::Success,
            DownloadPhase::Failed => StatusTone::Danger,
            _ => StatusTone::Info,
        };

        let is_terminal = matches!(progress.phase, DownloadPhase::Ready | DownloadPhase::Failed);
        let is_failed = progress.phase == DownloadPhase::Failed;
        let retry_version = version.clone();
        let dismiss_version = version.clone();

        let progress_body = match progress.phase {
            DownloadPhase::Downloading => {
                let (pct, detail, indeterminate) = match progress.total_bytes {
                    Some(total) if total > 0 => {
                        let ratio =
                            (progress.bytes_downloaded as f32 / total as f32).clamp(0.0, 1.0);
                        (
                            ratio * 100.0,
                            format!(
                                "{} / {} ({:.0}%)",
                                format_bytes(progress.bytes_downloaded),
                                format_bytes(total),
                                ratio * 100.0
                            ),
                            false,
                        )
                    }
                    _ => (
                        0.0,
                        format!("{} downloaded", format_bytes(progress.bytes_downloaded)),
                        true,
                    ),
                };

                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        Progress::new(format!("{id_prefix}-prog-{}-{}", runtime.as_str(), version))
                            .value(pct)
                            .loading(indeterminate),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    )
                    .into_any_element()
            }
            DownloadPhase::Verifying | DownloadPhase::Extracting => v_flex()
                .w_full()
                .gap_1()
                .child(
                    Progress::new(format!("{id_prefix}-ind-{}-{}", runtime.as_str(), version))
                        .loading(true),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(progress.phase.label()),
                )
                .into_any_element(),
            DownloadPhase::Ready => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(progress.message.clone().unwrap_or_default())
                .into_any_element(),
            DownloadPhase::Failed => div()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(
                    progress
                        .message
                        .clone()
                        .unwrap_or_else(|| "Download failed".to_string()),
                )
                .into_any_element(),
        };

        let surface_bg = cx.theme().secondary;
        let radius = cx.theme().radius;

        stack =
            stack.child(
                v_flex()
                    .id(format!("{id_prefix}-job-{}-{}", runtime.as_str(), version))
                    .w_full()
                    .p_3()
                    .rounded(radius)
                    .bg(surface_bg)
                    .gap_2()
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
                                    .child(div().text_sm().font_medium().child(format!(
                                        "{} {}",
                                        runtime.display_name(),
                                        version
                                    )))
                                    .when(progress.artifact_count > 1, |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "({} {}/{})",
                                                    progress.artifact_label,
                                                    progress.artifact_index,
                                                    progress.artifact_count
                                                )),
                                        )
                                    })
                                    .child(theme::status_tag(progress.phase.label(), phase_tone)),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .when(is_failed, |el| {
                                        el.child(
                                            Button::new(format!(
                                                "{id_prefix}-retry-{}-{}",
                                                runtime.as_str(),
                                                retry_version
                                            ))
                                            .outline()
                                            .xsmall()
                                            .label("Retry")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.runtime_downloads
                                                    .start_install(runtime, retry_version.clone());
                                                cx.notify();
                                            })),
                                        )
                                    })
                                    .when(is_terminal, |el| {
                                        el.child(
                                            Button::new(format!(
                                                "{id_prefix}-dismiss-{}-{}",
                                                runtime.as_str(),
                                                dismiss_version
                                            ))
                                            .ghost()
                                            .xsmall()
                                            .label("Dismiss")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.runtime_downloads
                                                    .dismiss_job(runtime, &dismiss_version);
                                                cx.notify();
                                            })),
                                        )
                                    }),
                            ),
                    )
                    .child(progress_body),
            );
    }

    Some(stack.into_any_element())
}

/// Renders transient notice/error banners from Projects, Lifecycle, DB Web UI, and `php.ini`.
fn render_projects_feedback(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> Option<AnyElement> {
    let mut stack = v_flex().w_full().gap_2();
    let mut any = false;

    if let Some(err) = app.projects.registry_error() {
        any = true;
        stack = stack.child(theme::status_alert(
            "proj-reg-err",
            StatusTone::Danger,
            err.to_string(),
        ));
    }

    if let Some(msg) = app.projects.banner_message() {
        any = true;
        stack = stack.child(
            theme::status_alert("proj-banner", StatusTone::Success, msg.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.projects.set_banner_message(None);
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(err) = app.lifecycle.last_error() {
        any = true;
        stack = stack.child(
            theme::status_alert("lc-err", StatusTone::Danger, err.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.lifecycle.clear_last_error();
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(msg) = app.lifecycle.last_notice() {
        any = true;
        stack = stack.child(
            theme::status_alert("lc-notice", StatusTone::Success, msg.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.lifecycle.clear_last_notice();
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(err) = app.db_webui.last_error() {
        any = true;
        stack = stack.child(
            theme::status_alert("dbweb-err", StatusTone::Danger, err.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.db_webui.clear_last_error();
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(msg) = app.db_webui.last_notice() {
        any = true;
        stack = stack.child(
            theme::status_alert("dbweb-notice", StatusTone::Info, msg.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.db_webui.clear_last_notice();
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(err) = app.php_ini.last_error() {
        any = true;
        stack = stack.child(
            theme::status_alert("ini-err", StatusTone::Danger, err.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.php_ini.clear_last_error();
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(msg) = app.php_ini.last_notice() {
        any = true;
        stack = stack.child(
            theme::status_alert("ini-notice", StatusTone::Success, msg.to_string()).on_close(
                cx.listener(|this, _, _, cx| {
                    this.php_ini.clear_last_notice();
                    cx.notify();
                }),
            ),
        );
    }

    if !any {
        return None;
    }

    Some(stack.into_any_element())
}

/// Renders the projects list according to the active group filter, sort mode, and search query.
fn render_projects_list(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let projects = app.projects.projects();
    let groups = app.projects.groups();

    if projects.is_empty() && groups.is_empty() {
        let can_add = app.projects.can_add_project();
        return Empty::new()
            .py_12()
            .header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(Icon::new(LucideIcon::FolderCode)),
                    )
                    .title(EmptyTitle::new().child("No projects yet"))
                    .description(EmptyDescription::new().child(
                        "Register a local PHP folder to serve it over *.test with isolated PHP-FPM \
                         and optional MySQL, MariaDB, or PostgreSQL.",
                    )),
            )
            .content(
                EmptyContent::new().child(
                    Button::new("empty-add-project")
                        .primary()
                        .icon(Icon::new(LucideIcon::Plus))
                        .label("Add Your First Project")
                        .disabled(!can_add)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.projects.open_add_project_modal();
                            cx.notify();
                        })),
                ),
            )
            .into_any_element();
    }

    let running_ids = app.lifecycle.running_project_ids();
    let selected_filter = app.projects.selected_filter();

    if selected_filter == ProjectListFilter::All && !groups.is_empty() {
        return render_grouped_projects_list(app, &running_ids, cx);
    }

    if let ProjectListFilter::Group(gid) = selected_filter {
        if let Some(group) = groups.iter().find(|g| g.id == gid) {
            return render_single_group_view(app, group, &running_ids, cx);
        }
    }

    let sort_mode = app.projects.sort_mode();
    let search_query = app.projects.search_query();
    let items =
        filter_and_sort_projects(projects, &running_ids, selected_filter, sort_mode, search_query);

    if items.is_empty() {
        if !search_query.trim().is_empty() {
            return render_empty_search_state(search_query, cx);
        }

        if selected_filter == ProjectListFilter::Running {
            return Empty::new()
                .py_10()
                .header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .child(Icon::new(LucideIcon::Play)),
                        )
                        .title(EmptyTitle::new().child("No running projects"))
                        .description(EmptyDescription::new().child(
                            "Start any registered project to see it listed here.",
                        )),
                )
                .content(
                    EmptyContent::new().child(
                        Button::new("empty-running-show-all")
                            .outline()
                            .small()
                            .label("Show All Projects")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.projects.set_selected_filter(ProjectListFilter::All);
                                cx.notify();
                            })),
                    ),
                )
                .into_any_element();
        }

        return Empty::new()
            .py_10()
            .header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(Icon::new(LucideIcon::FolderCode)),
                    )
                    .title(EmptyTitle::new().child("No ungrouped projects"))
                    .description(EmptyDescription::new().child(
                        "Every project is currently assigned to a group.",
                    )),
            )
            .into_any_element();
    }

    let fixed_group = match selected_filter {
        ProjectListFilter::Ungrouped => Some(None),
        _ => None,
    };

    render_flat_project_rows(app, &items, fixed_group, cx)
}

/// Renders a flat vertical stack of project rows separated by horizontal dividers.
///
/// Partitions row ordering scopes by `is_pinned` so `Move Up` / `Move Down` never cross the
/// pinned/unpinned boundary, and disables drag/drop and move controls during search or in the
/// `Running` filter.
///
/// When `fixed_group_id` is `Some(gid)`, every row uses `gid` as its drop target group; otherwise
/// each row uses its own `project.group_id`.
pub(crate) fn render_flat_project_rows(
    app: &PhloxApp,
    items: &[&Project],
    fixed_group_id: Option<Option<i64>>,
    cx: &mut Context<PhloxApp>,
) -> AnyElement {
    let can_reorder = app.projects.search_query().trim().is_empty()
        && !matches!(app.projects.selected_filter(), ProjectListFilter::Running);
    let pinned_ids: Vec<i64> = items
        .iter()
        .filter(|project| project.is_pinned)
        .map(|project| project.id)
        .collect();
    let unpinned_ids: Vec<i64> = items
        .iter()
        .filter(|project| !project.is_pinned)
        .map(|project| project.id)
        .collect();
    let mut list = v_flex().w_full();

    for (idx, project) in items.iter().enumerate() {
        if idx > 0 {
            list = list.child(Separator::horizontal());
        }

        let row_group_id = fixed_group_id.unwrap_or(project.group_id);
        let partition_ids = if project.is_pinned {
            &pinned_ids
        } else {
            &unpinned_ids
        };
        list = list.child(render_project_row(
            app,
            project,
            partition_ids,
            row_group_id,
            can_reorder,
            cx,
        ));
    }

    list.into_any_element()
}

/// Renders an empty state when the active search query matches zero projects, with a button to
/// clear both the search state and the search input field.
pub(crate) fn render_empty_search_state(search_query: &str, cx: &mut Context<PhloxApp>) -> AnyElement {
    Empty::new()
        .py_10()
        .header(
            EmptyHeader::new()
                .media(
                    EmptyMedia::new()
                        .with_variant(EmptyMediaVariant::Icon)
                        .child(Icon::new(LucideIcon::Search)),
                )
                .title(EmptyTitle::new().child("No matching projects"))
                .description(EmptyDescription::new().child(format!(
                    "No projects match \"{}\". Try a different name, domain, PHP version, or path.",
                    search_query.trim()
                ))),
        )
        .content(
            EmptyContent::new().child(
                Button::new("empty-clear-search")
                    .outline()
                    .small()
                    .icon(Icon::new(LucideIcon::X))
                    .label("Clear Search")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.projects.set_search_query(String::new());
                        this.projects_search_input
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        cx.notify();
                    })),
            ),
        )
        .into_any_element()
}

/// Renders a single project row with drag handle, lifecycle actions, pin toggle, quick group and
/// order menu, URL link, metadata tags, and expandable `php.ini` / database details drawer.
fn render_project_row(
    app: &PhloxApp,
    project: &Project,
    scope_ids: &[i64],
    row_group_id: Option<i64>,
    can_reorder: bool,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let pid = project.id;
    let runtime_state = app.lifecycle.runtime_state(pid);
    let is_running = runtime_state.is_some();
    let project_memory_label = runtime_state.and_then(|state| {
        state.memory_bytes.map(|bytes| {
            if state.memory_shared {
                format!("RAM {} (shared)", format_bytes(bytes))
            } else {
                format!("RAM {}", format_bytes(bytes))
            }
        })
    });
    let pending_action = app.lifecycle.pending_action(pid);
    let is_busy = pending_action.is_some();
    let can_start = app.projects.can_start_project(pid);
    let path_health = app.projects.project_path_health(pid);
    let is_https = project.protocol == PROTOCOL_HTTPS;
    let url = format!("{}://{}", project.protocol, project.domain);
    let expanded = app.projects.is_project_expanded(pid);
    let has_ipc = app.ipc_client().is_some();
    let needs_hosts_sync =
        requires_hosts_fallback(&project.domain) && !app.hosts.is_domain_synced(&project.domain);

    let (status_dot_color, extra_state_tag) = if let Some(action) = pending_action {
        (
            cx.theme().blue,
            Some(theme::status_tag(action.in_progress_label(), StatusTone::Info)),
        )
    } else if is_running {
        (cx.theme().green, None)
    } else if !can_start {
        (
            cx.theme().red,
            Some(theme::status_tag("Path Missing", StatusTone::Danger)),
        )
    } else {
        (cx.theme().muted_foreground.opacity(0.45), None)
    };

    let status_dot = div()
        .size(px(10.0))
        .rounded_full()
        .flex_shrink_0()
        .bg(status_dot_color);

    let db_tag_label = match (project.parsed_db_engine(), project.db_version.as_deref()) {
        (Some(engine), Some(ver)) => format!("{} {ver}", engine.display_name()),
        (Some(engine), None) => engine.display_name().to_string(),
        (None, _) => "SQLite / None".to_string(),
    };

    let project_for_edit = project.clone();
    let project_for_remove = project.clone();
    let project_name_start = project.name.clone();
    let project_name_restart = project.name.clone();

    let mut actions = h_flex().items_center().gap_1p5();

    if is_running {
        let stop_name = project_name_start.clone();
        actions = actions
            .child(
                Button::new(format!("proj-restart-{pid}"))
                    .outline()
                    .small()
                    .icon(Icon::new(LucideIcon::RotateCw))
                    .tooltip("Restart")
                    .disabled(is_busy || !has_ipc)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(client) = this.ipc_client() {
                            this.lifecycle.dispatch(
                                client,
                                pid,
                                project_name_restart.clone(),
                                ProjectActionKind::Restart,
                            );
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new(format!("proj-stop-{pid}"))
                    .danger()
                    .small()
                    .icon(Icon::new(LucideIcon::Square))
                    .label("Stop")
                    .loading(is_busy)
                    .disabled(is_busy || !has_ipc)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(client) = this.ipc_client() {
                            this.lifecycle.dispatch(
                                client,
                                pid,
                                stop_name.clone(),
                                ProjectActionKind::Stop,
                            );
                            cx.notify();
                        }
                    })),
            );
    } else {
        actions = actions.child(
            Button::new(format!("proj-start-{pid}"))
                .primary()
                .small()
                .icon(Icon::new(LucideIcon::Play))
                .label("Start")
                .loading(is_busy)
                .disabled(is_busy || !has_ipc || !can_start)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(client) = this.ipc_client() {
                        this.lifecycle.dispatch(
                            client,
                            pid,
                            project_name_start.clone(),
                            ProjectActionKind::Start,
                        );
                        cx.notify();
                    }
                })),
        );
    }

    // DB Web UI quick launch buttons (phpMyAdmin / Adminer) for managed DB projects
    if let Some(engine) = project.parsed_db_engine() {
        for &tool in available_db_web_ui_tools(engine) {
            let tool_busy = app.db_webui.is_busy(tool);
            actions = actions.child(
                Button::new(format!("proj-dbui-{pid}-{}", tool.as_str()))
                    .outline()
                    .small()
                    .label(tool.display_name())
                    .loading(tool_busy)
                    .disabled(tool_busy || !has_ipc)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(client) = this.ipc_client() {
                            this.db_webui.launch(
                                tool,
                                Some(pid),
                                client,
                                &mut this.runtime_downloads,
                            );
                            cx.notify();
                        }
                    })),
            );
        }
    }

    let is_pinned = project.is_pinned;
    let project_group_id = project.group_id;
    let scope_ids_owned = scope_ids.to_vec();
    let scope_pos = scope_ids.iter().position(|id| *id == pid);
    let is_first_in_scope = scope_pos == Some(0);
    let is_last_in_scope = scope_pos.is_some_and(|idx| idx + 1 == scope_ids.len());
    let group_choices: Vec<(i64, String)> = app
        .projects
        .groups()
        .iter()
        .map(|g| (g.id, g.name.clone()))
        .collect();
    let weak = cx.weak_entity();
    let scope_for_menu = scope_ids_owned.clone();

    let pin_btn = if is_pinned {
        Button::new(format!("proj-pin-{pid}"))
            .ghost()
            .small()
            .icon(
                Icon::new(LucideIcon::Pin)
                    .text_color(cx.theme().primary),
            )
            .tooltip("Unpin")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.projects.toggle_project_pinned(pid);
                cx.notify();
            }))
    } else {
        Button::new(format!("proj-pin-{pid}"))
            .ghost()
            .small()
            .icon(Icon::new(LucideIcon::Pin))
            .tooltip("Pin to top")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.projects.toggle_project_pinned(pid);
                cx.notify();
            }))
    };

    let group_order_btn = Button::new(format!("proj-group-order-{pid}"))
        .ghost()
        .small()
        .icon(Icon::new(LucideIcon::Folder))
        .tooltip("Group & Order")
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            let weak_ungroup = weak.clone();
            menu = menu.item(
                PopupMenuItem::new("Ungrouped")
                    .checked(project_group_id.is_none())
                    .on_click(move |_, _, cx| {
                        weak_ungroup
                            .update(cx, |this, cx| {
                                this.projects.assign_project_group(pid, None);
                                cx.notify();
                            })
                            .ok();
                    }),
            );

            for (gid, gname) in &group_choices {
                let target_gid = *gid;
                let weak_assign = weak.clone();
                menu = menu.item(
                    PopupMenuItem::new(gname.clone())
                        .checked(project_group_id == Some(target_gid))
                        .on_click(move |_, _, cx| {
                            weak_assign
                                .update(cx, |this, cx| {
                                    this.projects.assign_project_group(pid, Some(target_gid));
                                    cx.notify();
                                })
                                .ok();
                        }),
                );
            }

            let weak_new_group = weak.clone();
            let weak_move_up = weak.clone();
            let weak_move_down = weak.clone();
            let scope_up = scope_for_menu.clone();
            let scope_down = scope_for_menu.clone();

            menu.separator()
                .item(
                    PopupMenuItem::new("New Group...")
                        .icon(LucideIcon::FolderPlus)
                        .on_click(move |_, _, cx| {
                            weak_new_group
                                .update(cx, |this, cx| {
                                    this.projects.open_create_group_modal();
                                    cx.notify();
                                })
                                .ok();
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Move Up")
                        .icon(LucideIcon::ArrowUp)
                        .disabled(!can_reorder || is_first_in_scope)
                        .on_click(move |_, _, cx| {
                            weak_move_up
                                .update(cx, |this, cx| {
                                    this.projects.move_project_up(pid, &scope_up);
                                    cx.notify();
                                })
                                .ok();
                        }),
                )
                .item(
                    PopupMenuItem::new("Move Down")
                        .icon(LucideIcon::ArrowDown)
                        .disabled(!can_reorder || is_last_in_scope)
                        .on_click(move |_, _, cx| {
                            weak_move_down
                                .update(cx, |this, cx| {
                                    this.projects.move_project_down(pid, &scope_down);
                                    cx.notify();
                                })
                                .ok();
                        }),
                )
        });

    actions = actions
        .child(pin_btn)
        .child(group_order_btn)
        .child(
            Button::new(format!("proj-edit-{pid}"))
                .ghost()
                .small()
                .icon(Icon::new(LucideIcon::Pencil))
                .tooltip("Edit Project")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.projects.open_edit_project_modal(&project_for_edit);
                    cx.notify();
                })),
        )
        .child(
            Button::new(format!("proj-remove-{pid}"))
                .ghost()
                .small()
                .icon(Icon::new(LucideIcon::Trash))
                .tooltip("Remove Project")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.projects.open_remove_modal(project_for_remove.clone());
                    cx.notify();
                })),
        )
        .child(
            Button::new(format!("proj-details-{pid}"))
                .ghost()
                .small()
                .icon(Icon::new(if expanded {
                    LucideIcon::ChevronUp
                } else {
                    LucideIcon::ChevronDown
                }))
                .tooltip(if expanded {
                    "Hide Details"
                } else {
                    "Show php.ini & Database Details"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.projects.toggle_project_expanded(pid);
                    cx.notify();
                })),
        );

    let details_drawer = render_project_details_drawer(app, project, cx);

    let drag_handle = can_reorder.then(|| {
        div()
            .id(format!("proj-drag-{pid}"))
            .flex_shrink_0()
            .cursor_grab()
            .px_0p5()
            .py_1()
            .text_color(cx.theme().muted_foreground.opacity(0.6))
            .on_drag(
                DraggedProject {
                    project_id: pid,
                    name: project.name.clone(),
                },
                |dragged, _, _, cx| cx.new(|_| DraggedProjectPreview(dragged.name.clone())),
            )
            .child(Icon::new(LucideIcon::GripVertical).small())
    });

    let card_header = v_flex()
        .w_full()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .when_some(drag_handle, |el, handle| el.child(handle))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(status_dot)
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_semibold()
                                                .text_color(cx.theme().foreground)
                                                .child(project.name.clone()),
                                        )
                                        .when_some(extra_state_tag, |el, tag| el.child(tag))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    Link::new(format!("proj-url-{pid}"))
                                                        .href(url.clone())
                                                        .text_xs()
                                                        .child(url.clone()),
                                                )
                                                .child(
                                                    Clipboard::new(format!("proj-url-copy-{pid}"))
                                                        .value(url)
                                                        .tooltip("Copy project URL"),
                                                ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_1p5()
                                        .child(theme::status_tag(
                                            format!("PHP {}", project.php_version),
                                            StatusTone::Accent,
                                        ))
                                        .child(theme::status_tag(
                                            project.web_server.display_name(),
                                            if project.web_server == phlox_core::WebServer::Nginx {
                                                StatusTone::Info
                                            } else {
                                                StatusTone::Neutral
                                            },
                                        ))
                                        .when_some(
                                            project.composer_version.as_ref(),
                                            |el, composer_ver| {
                                                el.child(theme::status_tag(
                                                    format!("Composer {composer_ver}"),
                                                    StatusTone::Neutral,
                                                ))
                                            },
                                        )
                                        .child(theme::status_tag(db_tag_label, StatusTone::Neutral))
                                        .child(
                                            Button::new(format!("proj-proto-{pid}"))
                                                .outline()
                                                .small()
                                                .icon(Icon::new(if is_https {
                                                    LucideIcon::Lock
                                                } else {
                                                    LucideIcon::LockOpen
                                                }))
                                                .label(if is_https { "HTTPS" } else { "HTTP" })
                                                .tooltip("Toggle HTTP / HTTPS")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let client = this.ipc_client();
                                                    this.projects.toggle_project_protocol(
                                                        pid,
                                                        &mut this.lifecycle,
                                                        client.as_ref(),
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                        .when_some(project_memory_label, |el, mem_label| {
                                            el.child(theme::status_tag(
                                                mem_label,
                                                StatusTone::Neutral,
                                            ))
                                        })
                                        .when(needs_hosts_sync, |el| {
                                            el.child(theme::status_tag(
                                                "Needs /etc/hosts sync",
                                                StatusTone::Warning,
                                            ))
                                        }),
                                ),
                        ),
                )
                .child(actions.flex_shrink_0()),
        )
        .when_some(
            path_health.and_then(|h| match h {
                phlox_core::ProjectPathHealth::Available => None,
                phlox_core::ProjectPathHealth::RootMissing { root_path } => Some(format!(
                    "Project root directory is missing: {}",
                    root_path.display()
                )),
                phlox_core::ProjectPathHealth::PublicSubfolderMissing {
                    public_subfolder,
                    document_root,
                    ..
                } => Some(format!(
                    "Configured public subfolder '{public_subfolder}' is missing: {}",
                    document_root.display()
                )),
            }),
            |el, warning| {
                el.child(theme::status_alert(
                    format!("proj-path-warn-{pid}"),
                    StatusTone::Danger,
                    warning,
                ))
            },
        );

    let row = v_flex()
        .id(format!("project-row-{pid}"))
        .w_full()
        .py_3()
        .border_t_2()
        .border_color(gpui_kit::transparent_black())
        .when(can_reorder, |el| {
            el.drag_over::<DraggedProject>(|style, _, _, cx| {
                style.border_t_2().border_color(cx.theme().primary)
            })
            .on_drop::<DraggedProject>(cx.listener(
                move |this, dragged: &DraggedProject, _, cx| {
                    this.projects.drop_project_on_project(
                        dragged.project_id,
                        pid,
                        row_group_id,
                        &scope_ids_owned,
                    );
                    cx.notify();
                },
            ))
        })
        .child(card_header)
        .child(
            Collapsible::new()
                .open(expanded)
                .motion_id(format!("proj-drawer-{pid}"))
                .content(details_drawer),
        );

    row
}

/// Renders the expandable details drawer inside a project row showing filesystem paths,
/// shared `php.ini` controls, and managed database connection parameters.
fn render_project_details_drawer(
    app: &PhloxApp,
    project: &Project,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let pid = project.id;
    let php_version = project.php_version.clone();
    let php_ver_reveal = php_version.clone();
    let php_ver_reload = php_version.clone();
    let php_ver_copy = php_version.clone();
    let is_reloading = app.php_ini.is_reloading(&php_version);
    let ini_display = app
        .php_ini
        .ini_path(&php_version)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "Unavailable".to_string());
    let has_ipc = app.ipc_client().is_some();

    let doc_root = project.document_root().display().to_string();
    let root_dir = project.root_path.display().to_string();
    let db_details = app.projects.project_db_connection_details(project);

    let theme = cx.theme();
    let card_bg = theme.background;
    let border_color = theme.border;
    let radius = theme.radius;
    let muted = theme.muted_foreground;
    let fg = theme.foreground;

    let kv_row = |label: String, value: String, cx: &App| {
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .child(
                div()
                    .w(px(120.0))
                    .flex_shrink_0()
                    .text_xs()
                    .font_medium()
                    .text_color(muted)
                    .child(label),
            )
            .child(render_detail_text(value, true, cx))
    };

    let mut card = v_flex()
        .w_full()
        .p_3p5()
        .gap_3()
        .rounded(radius)
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(fg)
                                .child(format!("Paths & PHP {php_version}")),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new(format!("ini-copy-{pid}"))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(LucideIcon::Copy))
                                        .label("Copy php.ini Path")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(path) =
                                                this.php_ini.prepare_path_for_copy(&php_ver_copy)
                                            {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    path,
                                                ));
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(format!("ini-reveal-{pid}"))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(LucideIcon::FolderOpen))
                                        .label("Reveal")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.php_ini.reveal_file(&php_ver_reveal);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(format!("ini-reload-{pid}"))
                                        .outline()
                                        .xsmall()
                                        .icon(Icon::new(LucideIcon::RefreshCw))
                                        .label("Reload PHP")
                                        .loading(is_reloading)
                                        .disabled(is_reloading || !has_ipc)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(client) = this.ipc_client() {
                                                this.php_ini.dispatch_reload(
                                                    client,
                                                    php_ver_reload.clone(),
                                                );
                                                cx.notify();
                                            }
                                        })),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .child(kv_row("Project Root".to_string(), root_dir, cx))
                        .child(kv_row("Document Root".to_string(), doc_root, cx))
                        .child(kv_row("php.ini".to_string(), ini_display, cx)),
                ),
        );

    if let Some(db) = &db_details {
        let env_snippet = db.env_snippet();
        card = card.child(Separator::horizontal()).child(
            v_flex()
                .w_full()
                .gap_2()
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
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child("Database"),
                                )
                                .child(theme::status_tag(
                                    format!(
                                        "{} {} ({})",
                                        db.engine.display_name(),
                                        db.version,
                                        db.db_name
                                    ),
                                    StatusTone::Neutral,
                                )),
                        )
                        .child(
                            Clipboard::new(format!("db-env-copy-{pid}"))
                                .value(env_snippet)
                                .label("Copy .env"),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .child(kv_row(
                            "Host & Port".to_string(),
                            format!("{} (port {})", db.host_display(), db.port),
                            cx,
                        ))
                        .child(kv_row(
                            "Credentials".to_string(),
                            db.credentials_display(),
                            cx,
                        ))
                        .child(kv_row("Unix Socket".to_string(), db.socket_display(), cx)),
                ),
        );
    }

    v_flex().w_full().pt_2p5().child(card)
}

/// Renders a clean key-value detail text cell using consistent `text_xs` typography.
fn render_detail_text(value: impl Into<SharedString>, mono: bool, cx: &App) -> AnyElement {
    let mono_font = cx.theme().mono_font_family.clone();
    div()
        .flex_1()
        .min_w_0()
        .text_xs()
        .text_color(cx.theme().foreground)
        .when(mono, |el| el.font_family(mono_font))
        .child(value.into())
        .into_any_element()
}

/// Renders a clean, borderless key-value detail table with uniform `text_xs` typography and
/// comfortable row padding.
fn render_detail_table(rows: Vec<(String, AnyElement)>, cx: &App) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let mut table = v_flex().w_full();

    for (idx, (label, value)) in rows.into_iter().enumerate() {
        if idx > 0 {
            table = table.child(Separator::horizontal());
        }
        table = table.child(
            h_flex()
                .w_full()
                .items_center()
                .gap_4()
                .py_2()
                .child(
                    div()
                        .w(px(140.0))
                        .flex_shrink_0()
                        .text_xs()
                        .font_medium()
                        .text_color(muted)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(value)),
        );
    }

    table
}

/// Renders a read-only monospace script preview block with a one-click [`Clipboard`] button.
fn render_code_preview(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    code: String,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let id = id.into();

    v_flex()
        .w_full()
        .gap_1()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(title.into()),
                )
                .child(Clipboard::new(id).value(code.clone()).label("Copy")),
        )
        .child(
            div()
                .w_full()
                .p_2p5()
                .rounded(theme.radius)
                .bg(theme.background)
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .text_color(theme.foreground)
                .child(code),
        )
}
