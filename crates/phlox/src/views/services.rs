//! GPUI Services view for managing global auxiliary services (starting with Mailpit).

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    theme::ActiveTheme as _,
    v_flex, Disableable as _, Icon, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use phlox_core::{
    AuxiliaryServiceId, AuxiliaryServiceState, AuxiliaryServiceStatus, MAILPIT_DOMAIN,
};

use crate::app::{ActiveTab, PhloxApp};
use crate::runtime_downloads::format_bytes;
use crate::theme::{self, StatusTone};

/// Persistent GPUI port text inputs for the Services view.
pub struct ServicesInputs {
    /// Editable SMTP port input for Mailpit.
    pub mailpit_smtp: Option<Entity<InputState>>,
    /// Editable HTTP Web UI port input for Mailpit.
    pub mailpit_http: Option<Entity<InputState>>,
}

impl Default for ServicesInputs {
    fn default() -> Self {
        Self::new()
    }
}

impl ServicesInputs {
    /// Creates an empty [`ServicesInputs`] holder.
    pub fn new() -> Self {
        Self {
            mailpit_smtp: None,
            mailpit_http: None,
        }
    }

    /// Ensures the Mailpit SMTP input exists and returns a cloned entity handle.
    fn smtp_input(&mut self, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        self.mailpit_smtp
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("1025")))
            .clone()
    }

    /// Ensures the Mailpit HTTP UI input exists and returns a cloned entity handle.
    fn http_input(&mut self, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        self.mailpit_http
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("8025")))
            .clone()
    }
}

/// Renders the dedicated Services tab displaying global toggleable auxiliary services.
pub fn render_services_view(
    app: &mut PhloxApp,
    window: &mut Window,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let client = app.ipc_client();
    app.services.ensure_fresh(client.as_ref());

    let mailpit = app
        .services
        .status_for(AuxiliaryServiceId::Mailpit)
        .cloned()
        .unwrap_or_else(default_mailpit_status);

    let sync_inputs = app.services.take_inputs_dirty();
    let smtp_input = app.services_inputs.smtp_input(window, cx);
    let http_input = app.services_inputs.http_input(window, cx);

    if sync_inputs {
        let smtp_str = mailpit.primary_port.to_string();
        let http_str = mailpit.secondary_port.unwrap_or(8025).to_string();
        smtp_input.update(cx, |state, cx| state.set_value(smtp_str, window, cx));
        http_input.update(cx, |state, cx| state.set_value(http_str, window, cx));
    }

    let feedback = app.services.feedback().cloned();
    let mut content = v_flex().w_full().gap_3();
    content = content.child(render_services_header(cx));

    if let Some(result) = feedback {
        let (id, tone, msg) = match result {
            Ok(msg) => ("services-feedback-ok", StatusTone::Success, msg),
            Err(msg) => ("services-feedback-err", StatusTone::Danger, msg),
        };
        content = content.child(theme::status_alert(id, tone, msg).on_close(cx.listener(
            |this, _, _, cx| {
                this.services.clear_feedback();
                cx.notify();
            },
        )));
    }

    if let Some(err) = mailpit
        .last_error
        .clone()
        .filter(|e| app.services.should_show_service_error(e))
    {
        let dismissed = err.clone();
        content = content.child(
            theme::status_alert("mailpit-last-err", StatusTone::Warning, err).on_close(
                cx.listener(move |this, _, _, cx| {
                    this.services.dismiss_service_error(dismissed.clone());
                    cx.notify();
                }),
            ),
        );
    }

    content = content.child(render_mailpit_card(&mailpit, smtp_input, http_input, cx));

    div()
        .size_full()
        .overflow_y_scrollbar()
        .p_4()
        .child(content)
}

/// Builds a stopped default [`AuxiliaryServiceStatus`] snapshot for Mailpit.
fn default_mailpit_status() -> AuxiliaryServiceStatus {
    let cfg = AuxiliaryServiceId::Mailpit.default_config();

    AuxiliaryServiceStatus {
        service_id: AuxiliaryServiceId::Mailpit,
        state: AuxiliaryServiceState::Stopped,
        version: None,
        pid: None,
        primary_port: cfg.smtp_port(),
        secondary_port: Some(cfg.http_port()),
        web_ui_url: Some(format!("http://127.0.0.1:{}", cfg.http_port())),
        https_url: None,
        expose_https: cfg.expose_https,
        enabled: cfg.enabled,
        autostart: cfg.autostart,
        memory_bytes: None,
        last_error: None,
    }
}

/// Renders the Services screen heading and refresh action button.
fn render_services_header(cx: &mut Context<PhloxApp>) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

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
                        .text_sm()
                        .font_semibold()
                        .text_color(fg)
                        .child("Global Auxiliary Services"),
                )
                .child(
                    Button::new("services-refresh")
                        .outline()
                        .small()
                        .icon(Icon::new(LucideIcon::RefreshCw))
                        .label("Refresh")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            let client = this.ipc_client();
                            this.services.refresh(client.as_ref());
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child("Standalone local developer services that stay running independently of active projects."),
        )
}

/// Renders the Mailpit status card with lifecycle actions, port settings, and optional HTTPS row.
fn render_mailpit_card(
    mailpit: &AuxiliaryServiceStatus,
    smtp_input: Entity<InputState>,
    http_input: Entity<InputState>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let theme = cx.theme();
    let card_bg = theme.background;
    let border_color = theme.border;
    let radius = theme.radius;
    let muted = theme.muted_foreground;
    let fg = theme.foreground;

    let is_running = mailpit.state == AuxiliaryServiceState::Running;
    let is_installed = mailpit.version.is_some();
    let (badge_label, badge_tone) = if is_running {
        ("Running", StatusTone::Success)
    } else if is_installed {
        ("Stopped", StatusTone::Neutral)
    } else {
        ("Not Installed", StatusTone::Warning)
    };

    let version_text = mailpit
        .version
        .as_deref()
        .map(|v| format!("v{v}"))
        .unwrap_or_else(|| "Not installed".to_string());
    let web_ui_url = mailpit
        .web_ui_url
        .clone()
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", mailpit.secondary_port.unwrap_or(8025)));

    let mut meta_parts = vec![
        format!("Version: {version_text}"),
        format!("SMTP: 127.0.0.1:{}", mailpit.primary_port),
        format!("Web UI: {web_ui_url}"),
    ];
    if let Some(bytes) = mailpit.memory_bytes {
        meta_parts.push(format!("Memory: {}", format_bytes(bytes)));
    }

    let mut card = v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded(radius)
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child("Mailpit"),
                                )
                                .child(theme::status_tag(badge_label, badge_tone)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("Local SMTP catcher and email inspection Web UI. Automatically wires PHP mail() when running."),
                        ),
                )
                .child(render_mailpit_actions(is_installed, is_running, &web_ui_url, cx)),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(meta_parts.join("  |  ")),
        )
        .child(render_mailpit_port_controls(mailpit, smtp_input, http_input, cx));

    if let Some(url) = mailpit.https_url.clone() {
        card = card.child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("Caddy HTTPS proxy: {url}")),
                )
                .child(
                    Button::new("mailpit-open-https")
                        .ghost()
                        .small()
                        .label("Open HTTPS UI")
                        .disabled(!is_running)
                        .on_click(cx.listener(move |_this, _ev, _window, cx| {
                            cx.open_url(&url);
                        })),
                ),
        );
    }

    card
}

/// Renders Start/Stop/Restart, Install link, and Open Web UI buttons for Mailpit.
fn render_mailpit_actions(
    is_installed: bool,
    is_running: bool,
    web_ui_url: &str,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let url = web_ui_url.to_string();

    h_flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .when(is_installed, |row| {
            row.child(
                Button::new("mailpit-toggle")
                    .small()
                    .when(!is_running, |btn| btn.primary())
                    .when(is_running, |btn| btn.outline())
                    .label(if is_running { "Stop" } else { "Start" })
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        let client = this.ipc_client();
                        this.services
                            .toggle_service(AuxiliaryServiceId::Mailpit, client.as_ref());
                        cx.notify();
                    })),
            )
            .when(is_running, |row| {
                row.child(
                    Button::new("mailpit-restart")
                        .outline()
                        .small()
                        .label("Restart")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            let client = this.ipc_client();
                            this.services
                                .restart_service(AuxiliaryServiceId::Mailpit, client.as_ref());
                            cx.notify();
                        })),
                )
            })
        })
        .when(!is_installed, |row| {
            row.child(
                Button::new("mailpit-install-link")
                    .primary()
                    .small()
                    .label("Install in Runtimes")
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.select_tab(ActiveTab::Runtimes);
                        cx.notify();
                    })),
            )
        })
        .child(
            Button::new("mailpit-open-ui")
                .outline()
                .small()
                .icon(Icon::new(LucideIcon::ExternalLink))
                .label("Open Web UI")
                .disabled(!is_running)
                .on_click(cx.listener(move |_this, _ev, _window, cx| {
                    cx.open_url(&url);
                })),
        )
}

/// Renders editable SMTP/HTTP port inputs, Save Ports, Autostart, and HTTPS toggles for Mailpit.
fn render_mailpit_port_controls(
    mailpit: &AuxiliaryServiceStatus,
    smtp_input: Entity<InputState>,
    http_input: Entity<InputState>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let fg = cx.theme().foreground;
    let smtp_input_save = smtp_input.clone();
    let http_input_save = http_input.clone();

    h_flex()
        .w_full()
        .items_center()
        .flex_wrap()
        .gap_3()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(div().text_xs().text_color(fg).child("SMTP Port"))
                .child(div().w_24().child(Input::new(&smtp_input).small())),
        )
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(div().text_xs().text_color(fg).child("HTTP UI Port"))
                .child(div().w_24().child(Input::new(&http_input).small())),
        )
        .child(
            Button::new("mailpit-save-ports")
                .outline()
                .small()
                .label("Save Ports")
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let smtp = smtp_input_save.read(cx).value().to_string();
                    let http = http_input_save.read(cx).value().to_string();
                    let client = this.ipc_client();
                    this.services
                        .apply_mailpit_ports(&smtp, &http, client.as_ref());
                    cx.notify();
                })),
        )
        .child(
            Button::new("mailpit-autostart")
                .outline()
                .small()
                .label(if mailpit.autostart {
                    "Autostart: On"
                } else {
                    "Autostart: Off"
                })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .toggle_autostart(AuxiliaryServiceId::Mailpit, client.as_ref());
                    cx.notify();
                })),
        )
        .child(
            Button::new("mailpit-https")
                .outline()
                .small()
                .label(if mailpit.expose_https {
                    format!("HTTPS ({MAILPIT_DOMAIN}): On")
                } else {
                    format!("HTTPS ({MAILPIT_DOMAIN}): Off")
                })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .toggle_https(AuxiliaryServiceId::Mailpit, client.as_ref());
                    cx.notify();
                })),
        )
}
