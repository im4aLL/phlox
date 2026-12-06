//! GPUI First-Run Setup Wizard and Clean Uninstall modals.

use gpui_kit::component::{
    alert::Alert,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    clipboard::Clipboard,
    collapsible::Collapsible,
    h_flex,
    separator::Separator,
    stepper::{Stepper, StepperItem},
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{ShellKind, PROJECT_FILES_PRESERVED_NOTICE};

use crate::app::PhloxApp;
use crate::onboarding_wizard::OnboardingStep;
use crate::theme::{self, StatusTone};
use crate::uninstall_modal::UninstallModalAction;
use crate::views::modal_shell::modal_shell;

/// Renders the setup wizard and clean uninstall modals when open.
pub fn render_system_modals(app: &mut PhloxApp, cx: &mut Context<PhloxApp>) -> Vec<AnyElement> {
    let mut layers = Vec::new();
    if app.onboarding.is_open() {
        layers.push(render_wizard(app, cx));
    }
    if app.uninstall.is_open() {
        layers.push(render_uninstall(app, cx));
    }
    layers
}

/// Renders one monospace code block with a compact header bar and copy button.
fn code_block(id: &'static str, code: String, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .w_full()
        .rounded(theme.radius)
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Shell snippet"),
                )
                .child(Clipboard::new(id).value(code.clone()).label("Copy")),
        )
        .child(
            div()
                .w_full()
                .p_3()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .child(code),
        )
}

/// Renders the four-step First-Run Setup Wizard.
fn render_wizard(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let step = app.onboarding.step();
    let muted = cx.theme().muted_foreground;
    let weak = cx.weak_entity();

    let stepper = Stepper::new("wizard-stepper")
        .selected_index(step.index())
        .items(OnboardingStep::ALL.map(|s| StepperItem::new().child(s.label())))
        .on_click(move |ix: &usize, _, cx| {
            let target = OnboardingStep::ALL[*ix];
            weak.update(cx, |this, cx| {
                this.onboarding.go_to_step(target);
                cx.notify();
            })
            .ok();
        });

    let content: AnyElement =
        match step {
            OnboardingStep::Welcome => v_flex()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child("Fast, Native Local PHP Development"),
                )
                .child(div().text_sm().child(
                    "Phlox runs real native PHP-FPM, Apache httpd, Caddy, MySQL, MariaDB, and \
                 PostgreSQL processes in isolation inside ~/.phlox - with zero Docker overhead.",
                ))
                .child(div().text_xs().text_color(muted).child(
                    "Every step is optional and can be re-run anytime from Projects or Doctor.",
                ))
                .into_any_element(),
            OnboardingStep::SystemSetup => render_wizard_system_step(app, cx),
            OnboardingStep::CliShimsAndPath => render_wizard_cli_step(app, cx),
            OnboardingStep::Ready => {
                let shells = app.onboarding.configured_shell_names();
                let summary_row = |label: &'static str, tag: gpui_kit::component::tag::Tag| {
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_3()
                        .child(div().w(px(140.0)).flex_shrink_0().text_sm().child(label))
                        .child(tag)
                };

                v_flex()
                    .gap_2p5()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child("You're ready to build with Phlox"),
                    )
                    .child(summary_row(
                        "Wildcard DNS",
                        if app.setup.status().is_dns_ready() {
                            theme::status_tag("Configured", StatusTone::Success)
                        } else {
                            theme::status_tag("Pending", StatusTone::Warning)
                        },
                    ))
                    .child(summary_row(
                        "Local HTTPS CA",
                        if app.setup.ca_status().is_fully_trusted() {
                            theme::status_tag("Trusted", StatusTone::Success)
                        } else {
                            theme::status_tag("Pending", StatusTone::Neutral)
                        },
                    ))
                    .child(summary_row(
                        "CLI shims",
                        if app.onboarding.shims_installed() {
                            theme::status_tag("Installed", StatusTone::Success)
                        } else {
                            theme::status_tag("Not installed", StatusTone::Warning)
                        },
                    ))
                    .child(summary_row(
                        "Shell PATH",
                        if shells.is_empty() {
                            theme::status_tag("Not configured", StatusTone::Warning)
                        } else {
                            theme::status_tag(shells.join(", "), StatusTone::Success)
                        },
                    ))
                    .child(div().pt_1().text_xs().text_color(muted).child(
                        "Next: click New Project on the Projects tab. Open a new terminal after \
                     changing your shell profile.",
                    ))
                    .into_any_element()
            }
        };

    let body = v_flex().gap_4().child(stepper).child(content).when_some(
        app.onboarding.last_error(),
        |el, e| {
            el.child(theme::status_alert(
                "wiz-err",
                StatusTone::Danger,
                e.to_string(),
            ))
        },
    );

    let footer =
        h_flex()
            .w_full()
            .justify_between()
            .child(h_flex().when(step != OnboardingStep::Ready, |el| {
                el.child(
                    Button::new("wiz-skip")
                        .ghost()
                        .label("Skip Setup")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let _ = this.onboarding.skip_wizard();
                            cx.notify();
                        })),
                )
            }))
            .child(
                h_flex()
                    .gap_2()
                    .when(step.prev().is_some(), |el| {
                        el.child(Button::new("wiz-back").outline().label("Back").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.onboarding.prev_step();
                                cx.notify();
                            }),
                        ))
                    })
                    .child(if step == OnboardingStep::Ready {
                        Button::new("wiz-finish")
                            .primary()
                            .label("Finish & Open Phlox")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = this.onboarding.finish_wizard();
                                this.doctor.mark_dirty();
                                cx.notify();
                            }))
                    } else {
                        Button::new("wiz-next")
                            .primary()
                            .label("Next")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.onboarding.next_step();
                                cx.notify();
                            }))
                    }),
            );

    modal_shell(
        "wizard-modal",
        680.0,
        "Welcome to Phlox - First-Run Setup",
        None,
        body,
        footer,
        cx,
    )
}

/// Renders wizard step 2: wildcard DNS and local CA trust.
fn render_wizard_system_step(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let setup = &app.setup;
    let dns_ready = setup.status().is_dns_ready();
    let ca = setup.ca_status();

    v_flex()
        .gap_3()
        .child(div().text_sm().child(
            "Configure wildcard *.test DNS and local HTTPS CA trust. This needs a single OS \
             administrator prompt and never touches your project files.",
        ))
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
                        .child(div().text_sm().font_medium().child("Wildcard *.test DNS"))
                        .child(if dns_ready {
                            theme::status_tag("Configured", StatusTone::Success)
                        } else {
                            theme::status_tag("Setup Required", StatusTone::Warning)
                        }),
                )
                .child(
                    Button::new("wiz-dns-run")
                        .primary()
                        .small()
                        .label(if dns_ready {
                            "Re-run Setup"
                        } else {
                            "Run One-Time Setup"
                        })
                        .loading(setup.is_setup_running())
                        .disabled(setup.is_setup_running())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.setup.trigger_setup();
                            cx.notify();
                        })),
                ),
        )
        .child(div().text_xs().text_color(muted).child(format!(
            "{} | {}",
            setup.status().platform.display_name(),
            setup.status().dns_config_path.display()
        )))
        .child(Separator::horizontal())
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
                        .child(div().text_sm().font_medium().child("Local HTTPS CA"))
                        .child(if !ca.ca_cert_exists {
                            theme::status_tag("Pending first HTTPS site", StatusTone::Neutral)
                        } else if ca.is_fully_trusted() {
                            theme::status_tag("Trusted", StatusTone::Success)
                        } else {
                            theme::status_tag("Not yet trusted", StatusTone::Warning)
                        }),
                )
                .child(
                    Button::new("wiz-ca-run")
                        .outline()
                        .small()
                        .label("Trust Local CA")
                        .loading(setup.is_ca_trust_running())
                        .disabled(!ca.ca_cert_exists || setup.is_ca_trust_running())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.setup.trigger_ca_trust();
                            cx.notify();
                        })),
                ),
        )
        .when_some(setup.last_notice(), |el, m| {
            el.child(theme::status_alert(
                "wiz-s-ok",
                StatusTone::Success,
                m.to_string(),
            ))
        })
        .when_some(setup.last_error(), |el, m| {
            el.child(theme::status_alert(
                "wiz-s-err",
                StatusTone::Danger,
                m.to_string(),
            ))
        })
        .when_some(setup.ca_last_notice(), |el, m| {
            el.child(theme::status_alert(
                "wiz-c-ok",
                StatusTone::Success,
                m.to_string(),
            ))
        })
        .when_some(setup.ca_last_error(), |el, m| {
            el.child(theme::status_alert(
                "wiz-c-err",
                StatusTone::Danger,
                m.to_string(),
            ))
        })
        .into_any_element()
}

/// Renders wizard step 3: CLI shims and shell PATH.
fn render_wizard_cli_step(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let ob = &app.onboarding;
    let selected = ob.selected_shell();

    let mut shells = h_flex().flex_wrap().gap_1p5();
    for shell in ShellKind::ALL {
        let configured = ob
            .shell_statuses()
            .iter()
            .any(|s| s.shell == shell && s.configured);
        let mut label = shell.display_name().to_string();
        if shell == ob.detected_shell() {
            label.push_str(" (detected)");
        }
        if configured {
            label.push_str(" [OK]");
        }
        shells = shells.child(
            Button::new(format!("wiz-shell-{}", shell.as_str()))
                .small()
                .outline()
                .selected(selected == shell)
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.onboarding.select_shell(shell);
                    cx.notify();
                })),
        );
    }

    v_flex()
        .gap_3()
        .child(div().text_sm().child(
            "Install CLI shims (php, composer, mysql, psql) into ~/.phlox/bin and add it to \
             your shell profile so terminals use each project's PHP version.",
        ))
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
                        .child(div().text_sm().font_medium().child("CLI shims"))
                        .child(if ob.shims_installed() {
                            theme::status_tag("Installed", StatusTone::Success)
                        } else {
                            theme::status_tag("Not installed", StatusTone::Warning)
                        }),
                )
                .child(
                    Button::new("wiz-shims-install")
                        .primary()
                        .small()
                        .label(if ob.shims_installed() {
                            "Reinstall"
                        } else {
                            "Install CLI Shims"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.onboarding.install_cli_shims().is_ok() {
                                this.doctor.mark_dirty();
                            }
                            cx.notify();
                        })),
                ),
        )
        .when(ob.shim_binary().is_none(), |el| {
            el.child(Alert::warning(
                "wiz-no-shim",
                "phlox-shim was not found next to phlox; set PHLOX_SHIM_BIN or reinstall.",
            ))
        })
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(muted)
                .child("SHELL PROFILE"),
        )
        .child(shells)
        .when_some(ob.selected_shell_status().cloned(), |el, status| {
            el.child(div().text_xs().text_color(muted).child(format!(
                "{} - {}",
                status.config_path.display(),
                if status.configured {
                    "PATH block configured"
                } else {
                    "not yet configured"
                }
            )))
            .child(code_block("wiz-snippet", status.manual_snippet.clone(), cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("wiz-path-apply")
                            .outline()
                            .small()
                            .label(format!("Add to {}", status.config_path.display()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.onboarding.configure_selected_shell_path().is_ok() {
                                    this.doctor.mark_dirty();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("wiz-path-recheck")
                            .ghost()
                            .small()
                            .label("Recheck")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.onboarding.refresh_cli_status();
                                cx.notify();
                            })),
                    ),
            )
        })
        .when_some(ob.last_notice(), |el, m| {
            el.child(theme::status_alert(
                "wiz-cli-ok",
                StatusTone::Success,
                m.to_string(),
            ))
        })
        .into_any_element()
}

/// Renders the Clean Uninstall modal (checklist, guide, confirmation gate, completion summary).
fn render_uninstall(app: &PhloxApp, cx: &mut Context<PhloxApp>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let un = &app.uninstall;
    let weak = cx.weak_entity();

    if let Some(report) = un.report() {
        let mut steps = v_flex().gap_2();
        for step in &report.steps {
            steps = steps.child(
                h_flex()
                    .w_full()
                    .gap_2p5()
                    .items_start()
                    .child(div().pt_0p5().child(if step.completed {
                        theme::status_tag("OK", StatusTone::Success)
                    } else {
                        theme::status_tag("Skipped", StatusTone::Neutral)
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .child(format!("{}. {}", step.step_number, step.title)),
                            )
                            .child(div().text_xs().text_color(muted).child(step.detail.clone())),
                    ),
            );
        }

        let footer = h_flex()
            .gap_2()
            .child(
                Button::new("un-close")
                    .outline()
                    .label("Close")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.uninstall.close();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("un-quit")
                    .primary()
                    .label("Quit Phlox")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.handle_uninstall_action(UninstallModalAction::QuitRequested, cx);
                    })),
            );

        return modal_shell(
            "uninstall-modal",
            640.0,
            "Clean Uninstall Complete",
            None,
            v_flex().gap_3().child(steps).child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("You can now quit Phlox and move the application to the Trash."),
            ),
            footer,
            cx,
        );
    }

    let mut checklist = v_flex().gap_2p5();
    for item in un.checklist_items() {
        checklist = checklist.child(
            h_flex()
                .w_full()
                .gap_2p5()
                .items_start()
                .child(div().pt_0p5().child(if item.detected {
                    theme::status_tag("Detected", StatusTone::Warning)
                } else {
                    theme::status_tag("Nothing to remove", StatusTone::Neutral)
                }))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().font_medium().child(format!(
                            "{}. {}{}",
                            item.step_number,
                            item.title,
                            if item.requires_elevation {
                                " (admin)"
                            } else {
                                ""
                            }
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(item.summary.clone()),
                        ),
                ),
        );
    }

    let guide = un.manual_guide().unwrap_or_default();
    let show_guide = un.show_guide();
    let confirmed = un.is_confirmed();
    let can_execute = un.can_execute();

    let body = v_flex()
        .gap_3()
        .child(Alert::success("un-preserved", PROJECT_FILES_PRESERVED_NOTICE))
        .when_some(un.plan_error(), |el, e| {
            el.child(theme::status_alert("un-plan-err", StatusTone::Danger, e.to_string()))
        })
        .when_some(un.last_error(), |el, e| {
            el.child(theme::status_alert("un-err", StatusTone::Danger, e.to_string()))
        })
        .child(checklist)
        .child(
            v_flex()
                .w_full()
                .child(
                    h_flex().gap_2().child(
                        Button::new("un-guide-toggle")
                            .ghost()
                            .small()
                            .label(if show_guide {
                                "Hide Manual Guide"
                            } else {
                                "View Manual Guide"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.uninstall.toggle_guide();
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    Collapsible::new()
                        .open(show_guide)
                        .motion_id("un-guide-collapse")
                        .content(div().pt_2().child(code_block("un-guide-copy", guide, cx))),
                ),
        )
        .child(
            Checkbox::new("un-confirm")
                .checked(confirmed)
                .label("I understand this stops Phlox services and removes ~/.phlox (my project files are NOT touched).")
                .on_click(move |checked: &bool, _, cx| {
                    let value = *checked;
                    weak.update(cx, |this, cx| {
                        this.uninstall.set_confirmed(value);
                        cx.notify();
                    })
                    .ok();
                }),
        );

    let footer = h_flex()
        .gap_2()
        .child(
            Button::new("un-cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.uninstall.close();
                    cx.notify();
                })),
        )
        .child(
            Button::new("un-run")
                .danger()
                .label("Run Clean Uninstall")
                .disabled(!can_execute)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.handle_uninstall_action(UninstallModalAction::ExecuteRequested, cx);
                })),
        );

    modal_shell(
        "uninstall-modal",
        680.0,
        "Clean Uninstall Phlox",
        None,
        body,
        footer,
        cx,
    )
}
