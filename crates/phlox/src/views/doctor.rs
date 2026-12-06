//! GPUI Diagnostics / Doctor view for verifying ports, DNS, CA trust, CLI shims, and daemon health.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    collapsible::Collapsible,
    h_flex,
    scroll::ScrollableElement as _,
    separator::Separator,
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{DiagnosticCheck, DiagnosticStatus};

use crate::app::{ActiveTab, DaemonState, PhloxApp};
use crate::doctor_panel::{quick_action_for_check, DoctorPanelAction};
use crate::theme::{self, StatusTone};

/// Renders the Diagnostics / Doctor view with overall health summary, copyable reports,
/// and collapsible check cards.
pub fn render_doctor_view(app: &mut PhloxApp, cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let (daemon_connected, daemon_status, daemon_error) = match &app.state {
        DaemonState::Running {
            status,
            last_error: None,
            ..
        } => (true, Some(status.as_ref().clone()), None),
        DaemonState::Running {
            last_error: Some(err),
            ..
        } => (false, None, Some(err.clone())),
        DaemonState::StartupFailed { error, .. } => (false, None, Some(error.clone())),
    };

    app.doctor.ensure_fresh(
        daemon_connected,
        daemon_status.as_ref(),
        daemon_error.as_deref(),
        app.lifecycle.running_count(),
        app.projects.projects(),
    );

    if let Some(err) = app.doctor.init_error() {
        return v_flex()
            .size_full()
            .child(theme::status_alert(
                "doc-init-err",
                StatusTone::Danger,
                format!("Doctor could not initialize: {err}"),
            ))
            .into_any_element();
    }

    let report = app.doctor.report().cloned();
    let has_report = report.is_some();

    let subtitle = match &report {
        Some(r) => format!(
            "{} passed  |  {} warnings  |  {} failed",
            r.pass_count, r.warn_count, r.fail_count
        ),
        None => "Verify ports, wildcard DNS, CA trust, CLI shims, and daemon health".to_string(),
    };

    let mut rows = v_flex().w_full();
    if let Some(r) = &report {
        for (idx, check) in r.checks.iter().enumerate() {
            if idx > 0 {
                rows = rows.child(Separator::horizontal());
            }
            rows = rows.child(render_check_row(app, check, cx));
        }
    }

    v_flex()
        .size_full()
        .min_h_0()
        .gap_3()
        .child(theme::page_header(
            "Doctor",
            subtitle,
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("doc-run-btn")
                        .primary()
                        .small()
                        .icon(Icon::new(LucideIcon::Play))
                        .label("Run Checks")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.doctor.mark_dirty();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("doc-copy-md")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::Copy))
                        .label("Copy Markdown")
                        .disabled(!has_report)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(md) = this.doctor.markdown_report() {
                                cx.write_to_clipboard(ClipboardItem::new_string(md));
                                this.doctor
                                    .set_notice("Copied Markdown diagnostic report to clipboard.");
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("doc-copy-txt")
                        .outline()
                        .small()
                        .label("Copy Text")
                        .disabled(!has_report)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(txt) = this.doctor.plain_text_report() {
                                cx.write_to_clipboard(ClipboardItem::new_string(txt));
                                this.doctor.set_notice(
                                    "Copied plain-text diagnostic report to clipboard.",
                                );
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("doc-uninstall-btn")
                        .danger()
                        .outline()
                        .small()
                        .label("Clean Uninstall...")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.uninstall.open();
                            cx.notify();
                        })),
                ),
            cx,
        ))
        .when_some(app.doctor.last_notice(), |el, msg| {
            el.child(theme::status_alert(
                "doc-notice",
                StatusTone::Success,
                msg.to_string(),
            ))
        })
        .child(
            v_flex()
                .id("doctor-checks-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(rows),
        )
        .into_any_element()
}

/// Renders one diagnostic check row with status tag, summary, quick action, and
/// spring-animated [`Collapsible`] details/remediation section.
fn render_check_row(
    app: &PhloxApp,
    check: &DiagnosticCheck,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let check_id = check.id.clone();
    let check_id_toggle = check_id.clone();
    let expanded = app.doctor.is_details_expanded(&check_id);
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();

    let tone = match check.status {
        DiagnosticStatus::Pass => StatusTone::Success,
        DiagnosticStatus::Warn => StatusTone::Warning,
        DiagnosticStatus::Fail => StatusTone::Danger,
    };

    let quick_action = quick_action_for_check(check);

    let surface_bg = cx.theme().secondary;
    let radius = cx.theme().radius;

    let mut details_list = v_flex().w_full().gap_1p5();
    for detail in &check.details {
        details_list = details_list.child(
            div()
                .text_xs()
                .font_family(mono.clone())
                .text_color(muted)
                .child(format!("- {detail}")),
        );
    }

    if let Some(remediation) = &check.fix_hint {
        details_list = details_list.child(theme::status_alert(
            format!("doc-rem-{check_id}"),
            StatusTone::Warning,
            format!("Remediation: {remediation}"),
        ));
    }

    let details_box = v_flex().w_full().pt_2p5().child(
        v_flex()
            .w_full()
            .p_3()
            .rounded(radius)
            .bg(surface_bg)
            .gap_2()
            .child(details_list),
    );

    let card_header = v_flex()
        .w_full()
        .gap_1p5()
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
                        .child(theme::status_tag(check.status.label(), tone))
                        .child(div().text_sm().font_semibold().child(check.title.clone())),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when_some(quick_action, |el, (btn_label, action)| {
                            el.child(
                                Button::new(format!("doc-qa-{check_id}"))
                                    .outline()
                                    .xsmall()
                                    .label(btn_label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        match action {
                                            DoctorPanelAction::OpenLogsTab => {
                                                this.select_tab(ActiveTab::Logs);
                                            }
                                            DoctorPanelAction::OpenProjectsTab => {
                                                this.select_tab(ActiveTab::Projects);
                                            }
                                            DoctorPanelAction::OpenSetupWizard => {
                                                this.setup.refresh_status();
                                                this.onboarding.open();
                                            }
                                            DoctorPanelAction::OpenCleanUninstall => {
                                                this.uninstall.open();
                                            }
                                        }
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            Button::new(format!("doc-det-{check_id}"))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(if expanded {
                                    LucideIcon::ChevronUp
                                } else {
                                    LucideIcon::ChevronDown
                                }))
                                .label(if expanded { "Hide" } else { "Details" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.doctor.toggle_details(&check_id_toggle);
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(check.summary.clone()),
        );

    v_flex()
        .id(format!("doctor-check-{check_id}"))
        .w_full()
        .py_3()
        .child(card_header)
        .child(
            Collapsible::new()
                .open(expanded)
                .motion_id(format!("doc-col-{check_id}"))
                .content(details_box),
        )
}
