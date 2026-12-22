//! GPUI Services view for managing global auxiliary services (Mailpit, Valkey, Memcached).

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
    AuxiliaryServiceId, AuxiliaryServiceState, AuxiliaryServiceStatus, LogCategory,
    PhpMemcachedStatus, DEFAULT_MEMCACHED_MEMORY_MB, MAILPIT_DOMAIN,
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
    /// Editable TCP port input for Valkey.
    pub valkey_port: Option<Entity<InputState>>,
    /// Editable TCP port input for Memcached.
    pub memcached_port: Option<Entity<InputState>>,
    /// Editable memory limit (MB) input for Memcached.
    pub memcached_memory: Option<Entity<InputState>>,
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
            valkey_port: None,
            memcached_port: None,
            memcached_memory: None,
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

    /// Ensures the Valkey TCP port input exists and returns a cloned entity handle.
    fn valkey_port_input(&mut self, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        self.valkey_port
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("6379")))
            .clone()
    }

    /// Ensures the Memcached TCP port input exists and returns a cloned entity handle.
    fn memcached_port_input(&mut self, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        self.memcached_port
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("11211")))
            .clone()
    }

    /// Ensures the Memcached memory limit (MB) input exists and returns a cloned entity handle.
    fn memcached_memory_input(&mut self, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        self.memcached_memory
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder("64")))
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
    let valkey = app
        .services
        .status_for(AuxiliaryServiceId::Valkey)
        .cloned()
        .unwrap_or_else(default_valkey_status);
    let memcached = app
        .services
        .status_for(AuxiliaryServiceId::Memcached)
        .cloned()
        .unwrap_or_else(default_memcached_status);
    let php_memcached = app.services.php_memcached_statuses().to_vec();

    let sync_inputs = app.services.take_inputs_dirty();
    let smtp_input = app.services_inputs.smtp_input(window, cx);
    let http_input = app.services_inputs.http_input(window, cx);
    let valkey_port_input = app.services_inputs.valkey_port_input(window, cx);
    let memcached_port_input = app.services_inputs.memcached_port_input(window, cx);
    let memcached_memory_input = app.services_inputs.memcached_memory_input(window, cx);

    if sync_inputs {
        let smtp_str = mailpit.primary_port.to_string();
        let http_str = mailpit.secondary_port.unwrap_or(8025).to_string();
        let valkey_port_str = valkey.primary_port.to_string();
        let memcached_port_str = memcached.primary_port.to_string();
        let memcached_mem_str = memcached
            .memory_mb
            .unwrap_or(DEFAULT_MEMCACHED_MEMORY_MB)
            .to_string();
        smtp_input.update(cx, |state, cx| state.set_value(smtp_str, window, cx));
        http_input.update(cx, |state, cx| state.set_value(http_str, window, cx));
        valkey_port_input.update(cx, |state, cx| state.set_value(valkey_port_str, window, cx));
        memcached_port_input.update(cx, |state, cx| {
            state.set_value(memcached_port_str, window, cx)
        });
        memcached_memory_input.update(cx, |state, cx| {
            state.set_value(memcached_mem_str, window, cx)
        });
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
        .filter(|e| app.services.should_show_service_error(AuxiliaryServiceId::Mailpit, e))
    {
        let dismissed = err.clone();
        content = content.child(
            theme::status_alert("mailpit-last-err", StatusTone::Warning, err).on_close(
                cx.listener(move |this, _, _, cx| {
                    this.services
                        .dismiss_service_error(AuxiliaryServiceId::Mailpit, dismissed.clone());
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(err) = valkey
        .last_error
        .clone()
        .filter(|e| app.services.should_show_service_error(AuxiliaryServiceId::Valkey, e))
    {
        let dismissed = err.clone();
        content = content.child(
            theme::status_alert("valkey-last-err", StatusTone::Warning, err).on_close(
                cx.listener(move |this, _, _, cx| {
                    this.services
                        .dismiss_service_error(AuxiliaryServiceId::Valkey, dismissed.clone());
                    cx.notify();
                }),
            ),
        );
    }

    if let Some(err) = memcached
        .last_error
        .clone()
        .filter(|e| {
            app.services
                .should_show_service_error(AuxiliaryServiceId::Memcached, e)
        })
    {
        let dismissed = err.clone();
        content = content.child(
            theme::status_alert("memcached-last-err", StatusTone::Warning, err).on_close(
                cx.listener(move |this, _, _, cx| {
                    this.services
                        .dismiss_service_error(AuxiliaryServiceId::Memcached, dismissed.clone());
                    cx.notify();
                }),
            ),
        );
    }

    content = content.child(render_mailpit_card(&mailpit, smtp_input, http_input, cx));
    content = content.child(render_valkey_card(&valkey, valkey_port_input, cx));
    content = content.child(render_memcached_card(
        &memcached,
        &php_memcached,
        memcached_port_input,
        memcached_memory_input,
        cx,
    ));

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
        memory_mb: None,
        memory_bytes: None,
        last_error: None,
    }
}

/// Builds a stopped default [`AuxiliaryServiceStatus`] snapshot for Valkey.
fn default_valkey_status() -> AuxiliaryServiceStatus {
    let cfg = AuxiliaryServiceId::Valkey.default_config();

    AuxiliaryServiceStatus {
        service_id: AuxiliaryServiceId::Valkey,
        state: AuxiliaryServiceState::Stopped,
        version: None,
        pid: None,
        primary_port: cfg.valkey_port(),
        secondary_port: None,
        web_ui_url: None,
        https_url: None,
        expose_https: false,
        enabled: cfg.enabled,
        autostart: cfg.autostart,
        memory_mb: None,
        memory_bytes: None,
        last_error: None,
    }
}

/// Builds a stopped default [`AuxiliaryServiceStatus`] snapshot for Memcached.
fn default_memcached_status() -> AuxiliaryServiceStatus {
    let cfg = AuxiliaryServiceId::Memcached.default_config();

    AuxiliaryServiceStatus {
        service_id: AuxiliaryServiceId::Memcached,
        state: AuxiliaryServiceState::Stopped,
        version: None,
        pid: None,
        primary_port: cfg.memcached_port(),
        secondary_port: None,
        web_ui_url: None,
        https_url: None,
        expose_https: false,
        enabled: cfg.enabled,
        autostart: cfg.autostart,
        memory_mb: Some(cfg.memcached_memory_mb()),
        memory_bytes: None,
        last_error: None,
    }
}

/// Returns the status badge label and tone for an auxiliary service snapshot.
fn service_status_badge(is_installed: bool, is_running: bool) -> (&'static str, StatusTone) {
    if !is_installed {
        ("Not Installed", StatusTone::Warning)
    } else if is_running {
        ("Running", StatusTone::Success)
    } else {
        ("Stopped", StatusTone::Neutral)
    }
}

/// Renders the shared title, status badge, and description block for an auxiliary service card.
fn render_service_card_heading(
    title: &'static str,
    description: &'static str,
    badge_label: &'static str,
    badge_tone: StatusTone,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().text_sm().font_semibold().text_color(fg).child(title))
                .child(theme::status_tag(badge_label, badge_tone)),
        )
        .child(div().text_xs().text_color(muted).child(description))
}

/// Renders the Valkey auxiliary service card with status, controls, and port settings.
fn render_valkey_card(
    valkey: &AuxiliaryServiceStatus,
    port_input: Entity<InputState>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let border_color = theme.border;
    let card_bg = theme.background;
    let radius = theme.radius;
    let is_running = valkey.state == AuxiliaryServiceState::Running;
    let is_installed = valkey.version.is_some();
    let (badge_label, badge_tone) = service_status_badge(is_installed, is_running);
    let version_text = valkey.version.as_deref().unwrap_or("not installed");
    let conn_addr = format!("127.0.0.1:{}", valkey.primary_port);

    let mut meta_parts = vec![
        format!("Version: {version_text}"),
        format!("Endpoint: {conn_addr} (ext-redis compatible)"),
    ];
    if let Some(pid) = valkey.pid {
        meta_parts.push(format!("PID: {pid}"));
    }
    if let Some(mem) = valkey.memory_bytes {
        meta_parts.push(format!("Memory: {}", format_bytes(mem)));
    }

    let copy_addr = conn_addr.clone();
    let feedback_addr = conn_addr.clone();
    let info_row = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().text_xs().text_color(muted).child(meta_parts.join("  |  ")))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("valkey-copy-endpoint")
                        .outline()
                        .small()
                        .label("Copy Endpoint")
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_addr.clone()));
                            this.services.set_feedback(Ok(format!(
                                "Copied Valkey endpoint {feedback_addr}."
                            )));
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("valkey-view-logs")
                        .outline()
                        .small()
                        .label("Logs")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.active_tab = ActiveTab::Logs;
                            this.logs.select_source(LogCategory::Service, "valkey");
                            cx.notify();
                        })),
                ),
        );

    v_flex()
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
                .child(render_service_card_heading(
                    "Valkey",
                    "Local Redis-compatible cache, session, and queue service.",
                    badge_label,
                    badge_tone,
                    cx,
                ))
                .child(render_valkey_actions(is_installed, is_running, cx)),
        )
        .child(info_row)
        .child(render_valkey_port_controls(valkey, port_input, cx))
}

/// Renders Install/Start/Stop/Restart buttons for Valkey.
fn render_valkey_actions(
    is_installed: bool,
    is_running: bool,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let mut actions = h_flex().flex_wrap().items_center().gap_2();

    if !is_installed {
        return actions.child(
            Button::new("valkey-go-runtimes")
                .primary()
                .small()
                .label("Install in Runtimes")
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.active_tab = ActiveTab::Runtimes;
                    this.runtimes.mark_dirty();
                    cx.notify();
                })),
        );
    }

    actions = actions
        .child(
            Button::new("valkey-toggle")
                .when(is_running, |b| b.danger().outline())
                .when(!is_running, |b| b.primary())
                .small()
                .label(if is_running { "Stop" } else { "Start" })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .toggle_service(AuxiliaryServiceId::Valkey, client.as_ref());
                    cx.notify();
                })),
        )
        .child(
            Button::new("valkey-restart")
                .outline()
                .small()
                .label("Restart")
                .disabled(!is_running)
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .restart_service(AuxiliaryServiceId::Valkey, client.as_ref());
                    cx.notify();
                })),
        );

    actions
}

/// Renders editable port and autostart controls for Valkey.
fn render_valkey_port_controls(
    valkey: &AuxiliaryServiceStatus,
    port_input: Entity<InputState>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let port_for_apply = port_input.clone();

    h_flex()
        .items_center()
        .gap_2()
        .flex_wrap()
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(div().text_xs().text_color(muted).child("Port"))
                .child(div().w(px(88.0)).child(Input::new(&port_input).small())),
        )
        .child(
            Button::new("valkey-apply-port")
                .outline()
                .small()
                .label("Apply Port")
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let raw = port_for_apply.read(cx).value().to_string();
                    let client = this.ipc_client();
                    this.services.apply_valkey_port(&raw, client.as_ref());
                    cx.notify();
                })),
        )
        .child(
            Button::new("valkey-autostart")
                .outline()
                .small()
                .label(if valkey.autostart {
                    "Autostart: On"
                } else {
                    "Autostart: Off"
                })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .toggle_autostart(AuxiliaryServiceId::Valkey, client.as_ref());
                    cx.notify();
                })),
        )
}

/// Renders the Memcached auxiliary service card with status, controls, settings, and `ext-memcached` notice.
fn render_memcached_card(
    memcached: &AuxiliaryServiceStatus,
    php_memcached: &[PhpMemcachedStatus],
    port_input: Entity<InputState>,
    memory_input: Entity<InputState>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let border_color = theme.border;
    let card_bg = theme.background;
    let radius = theme.radius;
    let is_running = memcached.state == AuxiliaryServiceState::Running;
    let is_installed = memcached.version.is_some();
    let (badge_label, badge_tone) = service_status_badge(is_installed, is_running);
    let version_text = memcached.version.as_deref().unwrap_or("not installed");
    let conn_addr = format!("127.0.0.1:{}", memcached.primary_port);
    let memory_limit_mb = memcached.memory_mb.unwrap_or(DEFAULT_MEMCACHED_MEMORY_MB);

    let mut meta_parts = vec![
        format!("Version: {version_text}"),
        format!("Endpoint: {conn_addr}"),
        format!("Limit: {memory_limit_mb} MB"),
    ];
    if let Some(pid) = memcached.pid {
        meta_parts.push(format!("PID: {pid}"));
    }
    if let Some(mem) = memcached.memory_bytes {
        meta_parts.push(format!("Memory: {}", format_bytes(mem)));
    }

    let copy_addr = conn_addr.clone();
    let feedback_addr = conn_addr.clone();
    let info_row = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().text_xs().text_color(muted).child(meta_parts.join("  |  ")))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("memcached-copy-endpoint")
                        .outline()
                        .small()
                        .label("Copy Endpoint")
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_addr.clone()));
                            this.services.set_feedback(Ok(format!(
                                "Copied Memcached endpoint {feedback_addr}."
                            )));
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("memcached-view-logs")
                        .outline()
                        .small()
                        .label("Logs")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.active_tab = ActiveTab::Logs;
                            this.logs.select_source(LogCategory::Service, "memcached");
                            cx.notify();
                        })),
                ),
        );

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
                .child(render_service_card_heading(
                    "Memcached",
                    "In-memory object and session caching daemon.",
                    badge_label,
                    badge_tone,
                    cx,
                ))
                .child(render_memcached_actions(is_installed, is_running, cx)),
        )
        .child(info_row)
        .child(render_memcached_controls(
            memcached,
            port_input,
            memory_input,
            cx,
        ));

    if !php_memcached.is_empty() {
        let with_ext: Vec<&str> = php_memcached
            .iter()
            .filter(|s| s.has_extension)
            .map(|s| s.version.as_str())
            .collect();
        let without_ext: Vec<&str> = php_memcached
            .iter()
            .filter(|s| !s.has_extension)
            .map(|s| s.version.as_str())
            .collect();
        let (tone, message) = if with_ext.is_empty() {
            (
                StatusTone::Warning,
                format!(
                    "PHP ext-memcached is not loaded in installed runtimes ({}). Default static-php-cli/bulk builds omit ext-memcached; install a Phlox +memcached PHP variant or custom PHP build in Runtimes for new Memcached().",
                    without_ext.join(", ")
                ),
            )
        } else if without_ext.is_empty() {
            (
                StatusTone::Success,
                format!(
                    "PHP ext-memcached loaded in all installed runtimes ({}).",
                    with_ext.join(", ")
                ),
            )
        } else {
            (
                StatusTone::Info,
                format!(
                    "PHP ext-memcached loaded in [{}], missing in [{}]. Install a Phlox +memcached PHP variant or custom PHP build for versions that need ext-memcached.",
                    with_ext.join(", "),
                    without_ext.join(", ")
                ),
            )
        };
        card = card.child(theme::status_alert("memcached-php-ext", tone, message));
    }

    card
}

/// Renders Install/Start/Stop/Restart buttons for Memcached.
fn render_memcached_actions(
    is_installed: bool,
    is_running: bool,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let mut actions = h_flex().flex_wrap().items_center().gap_2();

    if !is_installed {
        return actions.child(
            Button::new("memcached-go-runtimes")
                .primary()
                .small()
                .label("Install in Runtimes")
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.active_tab = ActiveTab::Runtimes;
                    this.runtimes.mark_dirty();
                    cx.notify();
                })),
        );
    }

    actions = actions
        .child(
            Button::new("memcached-toggle")
                .when(is_running, |b| b.danger().outline())
                .when(!is_running, |b| b.primary())
                .small()
                .label(if is_running { "Stop" } else { "Start" })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .toggle_service(AuxiliaryServiceId::Memcached, client.as_ref());
                    cx.notify();
                })),
        )
        .child(
            Button::new("memcached-restart")
                .outline()
                .small()
                .label("Restart")
                .disabled(!is_running)
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .restart_service(AuxiliaryServiceId::Memcached, client.as_ref());
                    cx.notify();
                })),
        );

    actions
}

/// Renders editable port, memory limit (MB), and autostart controls for Memcached.
fn render_memcached_controls(
    memcached: &AuxiliaryServiceStatus,
    port_input: Entity<InputState>,
    memory_input: Entity<InputState>,
    cx: &mut Context<PhloxApp>,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let port_for_apply = port_input.clone();
    let mem_for_apply = memory_input.clone();

    h_flex()
        .items_center()
        .gap_2()
        .flex_wrap()
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(div().text_xs().text_color(muted).child("Port"))
                .child(div().w(px(88.0)).child(Input::new(&port_input).small())),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(div().text_xs().text_color(muted).child("Memory (MB)"))
                .child(div().w(px(80.0)).child(Input::new(&memory_input).small())),
        )
        .child(
            Button::new("memcached-apply-settings")
                .outline()
                .small()
                .label("Apply")
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let raw_port = port_for_apply.read(cx).value().to_string();
                    let raw_mem = mem_for_apply.read(cx).value().to_string();
                    let client = this.ipc_client();
                    this.services
                        .apply_memcached_settings(&raw_port, &raw_mem, client.as_ref());
                    cx.notify();
                })),
        )
        .child(
            Button::new("memcached-autostart")
                .outline()
                .small()
                .label(if memcached.autostart {
                    "Autostart: On"
                } else {
                    "Autostart: Off"
                })
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    let client = this.ipc_client();
                    this.services
                        .toggle_autostart(AuxiliaryServiceId::Memcached, client.as_ref());
                    cx.notify();
                })),
        )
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

    let is_running = mailpit.state == AuxiliaryServiceState::Running;
    let is_installed = mailpit.version.is_some();
    let (badge_label, badge_tone) = service_status_badge(is_installed, is_running);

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
                .child(render_service_card_heading(
                    "Mailpit",
                    "Local SMTP catcher and email inspection Web UI. Automatically wires PHP mail() when running.",
                    badge_label,
                    badge_tone,
                    cx,
                ))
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
