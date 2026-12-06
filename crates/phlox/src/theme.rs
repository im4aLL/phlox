//! Design system, Light/Dark adaptive palette, and reusable `egui` UI primitives for Phlox.

use eframe::egui;

/// Semantic status tone used for badges, banners, and status indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    /// Positive / running / healthy state.
    Success,
    /// Attention needed / degraded / pending state.
    Warning,
    /// Error / failed / destructive state.
    Danger,
    /// Informational / in-progress / downloading state.
    Info,
    /// Neutral / stopped / inactive state.
    Neutral,
    /// Accent / custom / highlighted state.
    Accent,
}

/// Complete color palette for either Light or Dark appearance.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    /// Whether this palette targets dark appearance.
    pub dark: bool,
    /// Main content canvas background.
    pub canvas_bg: egui::Color32,
    /// Left navigation sidebar background.
    pub sidebar_bg: egui::Color32,
    /// Elevated card surface background.
    pub card_bg: egui::Color32,
    /// Subtle inset surface for nested sections, chips, and code blocks.
    pub subtle_bg: egui::Color32,
    /// Hover surface for interactive rows and secondary buttons.
    pub hover_bg: egui::Color32,
    /// Active/selected navigation item background.
    pub nav_active_bg: egui::Color32,
    /// Standard 1px hairline border.
    pub border: egui::Color32,
    /// Stronger border for inputs and hovered controls.
    pub border_strong: egui::Color32,
    /// Primary high-contrast body text.
    pub text_primary: egui::Color32,
    /// Secondary descriptive text.
    pub text_secondary: egui::Color32,
    /// Muted helper/caption text.
    pub text_muted: egui::Color32,
    /// Brand accent color (indigo/violet).
    pub accent: egui::Color32,
    /// Brand accent hover color.
    pub accent_hover: egui::Color32,
    /// Soft tinted accent fill for pills and highlights.
    pub accent_soft: egui::Color32,
    /// Foreground color for success states.
    pub success: egui::Color32,
    /// Soft background tint for success badges and banners.
    pub success_soft: egui::Color32,
    /// Foreground color for warning states.
    pub warning: egui::Color32,
    /// Soft background tint for warning badges and banners.
    pub warning_soft: egui::Color32,
    /// Foreground color for error / destructive states.
    pub danger: egui::Color32,
    /// Soft background tint for error badges and banners.
    pub danger_soft: egui::Color32,
    /// Foreground color for info / active transfer states.
    pub info: egui::Color32,
    /// Soft background tint for info badges and banners.
    pub info_soft: egui::Color32,
    /// Foreground color for neutral status badges.
    pub neutral: egui::Color32,
    /// Soft background tint for neutral status badges.
    pub neutral_soft: egui::Color32,
}

impl ThemePalette {
    /// Returns the Light mode palette inspired by modern native macOS developer tools.
    pub const fn light() -> Self {
        Self {
            dark: false,
            canvas_bg: egui::Color32::from_rgb(246, 247, 250),
            sidebar_bg: egui::Color32::from_rgb(237, 239, 244),
            card_bg: egui::Color32::from_rgb(255, 255, 255),
            subtle_bg: egui::Color32::from_rgb(241, 243, 248),
            hover_bg: egui::Color32::from_rgb(232, 235, 242),
            nav_active_bg: egui::Color32::from_rgb(225, 229, 246),
            border: egui::Color32::from_rgb(223, 227, 235),
            border_strong: egui::Color32::from_rgb(198, 205, 219),
            text_primary: egui::Color32::from_rgb(20, 24, 34),
            text_secondary: egui::Color32::from_rgb(75, 85, 102),
            text_muted: egui::Color32::from_rgb(112, 122, 139),
            accent: egui::Color32::from_rgb(79, 70, 229),
            accent_hover: egui::Color32::from_rgb(67, 56, 202),
            accent_soft: egui::Color32::from_rgb(236, 237, 254),
            success: egui::Color32::from_rgb(21, 128, 61),
            success_soft: egui::Color32::from_rgb(228, 247, 234),
            warning: egui::Color32::from_rgb(180, 83, 9),
            warning_soft: egui::Color32::from_rgb(254, 243, 222),
            danger: egui::Color32::from_rgb(204, 39, 39),
            danger_soft: egui::Color32::from_rgb(253, 232, 232),
            info: egui::Color32::from_rgb(37, 99, 235),
            info_soft: egui::Color32::from_rgb(228, 239, 254),
            neutral: egui::Color32::from_rgb(90, 99, 114),
            neutral_soft: egui::Color32::from_rgb(235, 238, 244),
        }
    }

    /// Returns the Dark mode palette with high contrast and calm charcoal surfaces.
    pub const fn dark() -> Self {
        Self {
            dark: true,
            canvas_bg: egui::Color32::from_rgb(20, 22, 27),
            sidebar_bg: egui::Color32::from_rgb(26, 28, 35),
            card_bg: egui::Color32::from_rgb(31, 34, 42),
            subtle_bg: egui::Color32::from_rgb(38, 41, 51),
            hover_bg: egui::Color32::from_rgb(46, 50, 62),
            nav_active_bg: egui::Color32::from_rgb(46, 48, 74),
            border: egui::Color32::from_rgb(48, 52, 65),
            border_strong: egui::Color32::from_rgb(68, 74, 92),
            text_primary: egui::Color32::from_rgb(240, 242, 247),
            text_secondary: egui::Color32::from_rgb(176, 184, 198),
            text_muted: egui::Color32::from_rgb(128, 137, 154),
            accent: egui::Color32::from_rgb(108, 114, 245),
            accent_hover: egui::Color32::from_rgb(129, 135, 250),
            accent_soft: egui::Color32::from_rgb(42, 44, 74),
            success: egui::Color32::from_rgb(63, 185, 80),
            success_soft: egui::Color32::from_rgb(28, 54, 38),
            warning: egui::Color32::from_rgb(227, 179, 65),
            warning_soft: egui::Color32::from_rgb(60, 48, 24),
            danger: egui::Color32::from_rgb(248, 81, 73),
            danger_soft: egui::Color32::from_rgb(64, 30, 32),
            info: egui::Color32::from_rgb(88, 166, 255),
            info_soft: egui::Color32::from_rgb(28, 46, 68),
            neutral: egui::Color32::from_rgb(152, 160, 175),
            neutral_soft: egui::Color32::from_rgb(44, 48, 59),
        }
    }

    /// Returns the active [`ThemePalette`] matching the given `dark_mode` boolean.
    pub const fn for_dark_mode(dark_mode: bool) -> Self {
        if dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }

    /// Returns `(foreground, soft_background)` colors for a [`StatusTone`].
    pub const fn tone_colors(self, tone: StatusTone) -> (egui::Color32, egui::Color32) {
        match tone {
            StatusTone::Success => (self.success, self.success_soft),
            StatusTone::Warning => (self.warning, self.warning_soft),
            StatusTone::Danger => (self.danger, self.danger_soft),
            StatusTone::Info => (self.info, self.info_soft),
            StatusTone::Neutral => (self.neutral, self.neutral_soft),
            StatusTone::Accent => (self.accent, self.accent_soft),
        }
    }
}

/// Returns the [`ThemePalette`] for the current `egui::Ui`.
pub fn palette(ui: &egui::Ui) -> ThemePalette {
    ThemePalette::for_dark_mode(ui.visuals().dark_mode)
}

/// Returns the [`ThemePalette`] for the current `egui::Context`.
pub fn palette_for_ctx(ctx: &egui::Context) -> ThemePalette {
    ThemePalette::for_dark_mode(ctx.style().visuals.dark_mode)
}

/// Configures Phlox's custom Light and Dark styles on the `egui::Context`.
///
/// Installs refined typography, spacing, rounded corners, and surface colors for both
/// `egui::Theme::Light` and `egui::Theme::Dark` so the application automatically follows OS
/// appearance changes without flickering.
pub fn configure_theme(ctx: &egui::Context) {
    ctx.set_style_of(egui::Theme::Light, build_style(ThemePalette::light()));
    ctx.set_style_of(egui::Theme::Dark, build_style(ThemePalette::dark()));
}

/// Builds a complete [`egui::Style`] from a [`ThemePalette`].
pub fn build_style(p: ThemePalette) -> egui::Style {
    let mut style = egui::Style::default();
    let mut visuals = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.dark_mode = p.dark;
    visuals.override_text_color = Some(p.text_primary);
    visuals.panel_fill = p.canvas_bg;
    visuals.window_fill = p.card_bg;
    visuals.extreme_bg_color = p.subtle_bg;
    visuals.faint_bg_color = p.subtle_bg;
    visuals.code_bg_color = p.subtle_bg;
    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;

    visuals.window_corner_radius = egui::CornerRadius::same(12);
    visuals.window_stroke = egui::Stroke::new(1.0, p.border_strong);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: egui::Color32::from_black_alpha(if p.dark { 140 } else { 42 }),
    };
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: egui::Color32::from_black_alpha(if p.dark { 110 } else { 32 }),
    };

    visuals.selection.bg_fill = p.accent_soft;
    visuals.selection.stroke = egui::Stroke::new(1.0, p.accent);

    let widget_radius = egui::CornerRadius::same(6);

    visuals.widgets.noninteractive.bg_fill = p.card_bg;
    visuals.widgets.noninteractive.weak_bg_fill = p.subtle_bg;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = widget_radius;

    visuals.widgets.inactive.bg_fill = p.subtle_bg;
    visuals.widgets.inactive.weak_bg_fill = p.subtle_bg;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = widget_radius;

    visuals.widgets.hovered.bg_fill = p.hover_bg;
    visuals.widgets.hovered.weak_bg_fill = p.hover_bg;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.border_strong);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = widget_radius;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = p.nav_active_bg;
    visuals.widgets.active.weak_bg_fill = p.nav_active_bg;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, p.accent);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, p.text_primary);
    visuals.widgets.active.corner_radius = widget_radius;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = p.hover_bg;
    visuals.widgets.open.weak_bg_fill = p.hover_bg;
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, p.accent);
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, p.text_primary);
    visuals.widgets.open.corner_radius = widget_radius;

    style.visuals = visuals;

    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(11.0, 5.0);
    style.spacing.window_margin = egui::Margin::same(18);
    style.spacing.indent = 16.0;
    style.spacing.interact_size = egui::vec2(36.0, 26.0);
    style.spacing.combo_width = 160.0;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.bar_inner_margin = 3.0;
    style.spacing.scroll.bar_outer_margin = 3.0;

    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(20.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(13.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(13.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(11.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(12.0, egui::FontFamily::Monospace),
    );

    style
}

/// Returns an elevated card [`egui::Frame`] with rounded corners and hairline border.
pub fn card_frame(p: ThemePalette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card_bg)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(14, 12))
}

/// Returns a subtle inset [`egui::Frame`] for nested panels, lists, or metadata blocks.
pub fn subtle_frame(p: ThemePalette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.subtle_bg)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// Returns a tinted alert banner [`egui::Frame`] for notices, warnings, and errors.
pub fn banner_frame(p: ThemePalette, tone: StatusTone) -> egui::Frame {
    let (fg, bg) = p.tone_colors(tone);
    egui::Frame::new()
        .fill(bg)
        .stroke(egui::Stroke::new(1.0, fg.linear_multiply(0.35)))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// Renders a quiet, non-interactive status indicator (small colored dot + crisp label).
///
/// Intentionally avoids button-like borders or heavy padding so status indicators never compete
/// visually with clickable controls.
pub fn status_badge(ui: &mut egui::Ui, label: &str, tone: StatusTone) -> egui::Response {
    let p = palette(ui);
    let (fg, _) = p.tone_colors(tone);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
        ui.painter().circle_filled(dot_rect.center(), 3.2, fg);
        ui.label(egui::RichText::new(label).size(12.0).color(fg));
    })
    .response
}

/// Renders a tiny inline status dot (no text) for ultra-clean list rows and headers.
pub fn status_dot(ui: &mut egui::Ui, tone: StatusTone, radius: f32) -> egui::Response {
    let p = palette(ui);
    let (fg, _) = p.tone_colors(tone);
    let diameter = (radius * 2.0 + 2.0).max(8.0);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(diameter, diameter), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, fg);
    response
}

/// Renders a quiet borderless metadata tag (for example `PHP 8.4` or `42.1 MB`) that reads as
/// informational text rather than a clickable button.
pub fn tag_pill(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = palette(ui);

    egui::Frame::new()
        .fill(p.subtle_bg)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(11.5)
                    .color(p.text_secondary),
            );
        })
        .response
}

/// Renders a subtle vertical-bar separator (`|`) between inline metadata items.
pub fn meta_separator(ui: &mut egui::Ui) {
    let p = palette(ui);
    ui.label(egui::RichText::new("|").size(11.5).color(p.border_strong));
}

/// Renders a well-proportioned compact secondary button for inline utility actions (`Copy Path`,
/// `Reveal`, `Install`, `Uninstall`, `Reload PHP`) without `small_button`'s cramped padding.
pub fn compact_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = palette(ui);
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(12.0)
            .color(p.text_primary),
    )
    .fill(p.subtle_bg)
    .stroke(egui::Stroke::new(1.0, p.border))
    .corner_radius(egui::CornerRadius::same(5))
    .min_size(egui::vec2(0.0, 24.0));

    ui.add(button)
}

/// Renders a low-emphasis ghost/text button for secondary actions like `Details`, `Edit`, `Remove`.
pub fn ghost_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = palette(ui);
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(12.0)
            .color(p.text_secondary),
    )
    .fill(egui::Color32::TRANSPARENT)
    .stroke(egui::Stroke::NONE)
    .corner_radius(egui::CornerRadius::same(5))
    .min_size(egui::vec2(0.0, 24.0));

    ui.add(button)
}

/// Renders a compact danger-tinted ghost button for subtle destructive actions (`Remove`).
pub fn ghost_danger_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = palette(ui);
    let button = egui::Button::new(egui::RichText::new(label).size(12.0).color(p.danger))
        .fill(egui::Color32::TRANSPARENT)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(5))
        .min_size(egui::vec2(0.0, 24.0));

    ui.add(button)
}

/// Renders an accent-filled primary action button.
pub fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = palette(ui);
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(12.5)
            .strong()
            .color(egui::Color32::WHITE),
    )
    .fill(p.accent)
    .stroke(egui::Stroke::NONE)
    .corner_radius(egui::CornerRadius::same(6))
    .min_size(egui::vec2(0.0, 28.0));

    ui.add(button)
}

/// Renders a danger-filled destructive action button.
pub fn danger_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let p = palette(ui);
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(12.5)
            .strong()
            .color(egui::Color32::WHITE),
    )
    .fill(p.danger)
    .stroke(egui::Stroke::NONE)
    .corner_radius(egui::CornerRadius::same(6))
    .min_size(egui::vec2(0.0, 28.0));

    ui.add(button)
}

/// Renders a soft tinted action button matching a semantic [`StatusTone`].
pub fn tonal_button(ui: &mut egui::Ui, label: &str, tone: StatusTone) -> egui::Response {
    let p = palette(ui);
    let (fg, bg) = p.tone_colors(tone);
    let button = egui::Button::new(egui::RichText::new(label).size(12.0).strong().color(fg))
        .fill(bg)
        .stroke(egui::Stroke::new(1.0, fg.linear_multiply(0.32)))
        .corner_radius(egui::CornerRadius::same(5))
        .min_size(egui::vec2(0.0, 24.0));

    ui.add(button)
}

/// Renders a full-width sidebar navigation button with optional right-aligned count badge.
pub fn sidebar_nav_button(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    badge: Option<(&str, StatusTone)>,
) -> egui::Response {
    let p = palette(ui);
    let desired_size = egui::vec2(ui.available_width(), 34.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    let fill = if selected {
        p.nav_active_bg
    } else if response.hovered() {
        p.hover_bg
    } else {
        egui::Color32::TRANSPARENT
    };

    let text_color = if selected {
        if p.dark {
            egui::Color32::WHITE
        } else {
            p.accent
        }
    } else {
        p.text_secondary
    };

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, egui::CornerRadius::same(7), fill);

        if selected {
            let bar_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 3.0, rect.top() + 7.0),
                egui::vec2(3.0, rect.height() - 14.0),
            );
            painter.rect_filled(bar_rect, egui::CornerRadius::same(2), p.accent);
        }

        let font = egui::FontId::new(13.5, egui::FontFamily::Proportional);
        painter.text(
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            font,
            text_color,
        );

        if let Some((badge_text, tone)) = badge {
            let (fg, bg) = p.tone_colors(tone);
            let badge_font = egui::FontId::new(11.0, egui::FontFamily::Proportional);
            let galley = painter.layout_no_wrap(badge_text.to_string(), badge_font, fg);
            let pill_w = (galley.size().x + 12.0).max(20.0);
            let pill_h = 18.0;
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(rect.right() - pill_w - 8.0, rect.center().y - pill_h / 2.0),
                egui::vec2(pill_w, pill_h),
            );
            painter.rect_filled(pill_rect, egui::CornerRadius::same(9), bg);
            painter.galley(
                egui::pos2(
                    pill_rect.center().x - galley.size().x / 2.0,
                    pill_rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                fg,
            );
        }
    }

    response
}

/// Renders a consistent page header with title, muted subtitle, and right-aligned action slot.
pub fn page_header(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    actions: impl FnOnce(&mut egui::Ui),
) {
    let p = palette(ui);

    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                egui::RichText::new(title)
                    .size(20.0)
                    .strong()
                    .color(p.text_primary),
            );
            if !subtitle.is_empty() {
                ui.label(
                    egui::RichText::new(subtitle)
                        .size(12.5)
                        .color(p.text_muted),
                );
            }
        });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), actions);
    });
    ui.add_space(12.0);
}

/// Renders a compact section title with subtle bottom spacing.
pub fn section_heading(ui: &mut egui::Ui, title: &str) {
    let p = palette(ui);
    ui.label(
        egui::RichText::new(title)
            .size(13.5)
            .strong()
            .color(p.text_primary),
    );
}

/// Renders a muted caption label.
pub fn muted_label(ui: &mut egui::Ui, text: impl Into<String>) -> egui::Response {
    let p = palette(ui);
    ui.label(egui::RichText::new(text.into()).size(12.0).color(p.text_muted))
}

/// Renders a styled alert banner with a title/message and semantic tone.
pub fn alert_banner(ui: &mut egui::Ui, tone: StatusTone, message: &str) {
    let p = palette(ui);
    let (fg, _) = p.tone_colors(tone);
    banner_frame(p, tone).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(egui::RichText::new(message).size(12.5).color(fg));
    });
    ui.add_space(8.0);
}

/// Renders a stylized Phlox emblem badge (rounded indigo square with a clean white `P`).
pub fn draw_brand_emblem(ui: &mut egui::Ui, size: f32) {
    let p = palette(ui);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(
        rect,
        egui::CornerRadius::same((size * 0.26).round() as u8),
        p.accent,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "P",
        egui::FontId::new(size * 0.62, egui::FontFamily::Proportional),
        egui::Color32::WHITE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palettes_match_dark_and_light_modes() {
        let light = ThemePalette::for_dark_mode(false);
        let dark = ThemePalette::for_dark_mode(true);

        assert!(!light.dark);
        assert!(dark.dark);
        assert_ne!(light.canvas_bg, dark.canvas_bg);
        assert_ne!(light.card_bg, dark.card_bg);
    }

    #[test]
    fn build_style_sets_expected_visual_mode() {
        let light_style = build_style(ThemePalette::light());
        let dark_style = build_style(ThemePalette::dark());

        assert!(!light_style.visuals.dark_mode);
        assert!(dark_style.visuals.dark_mode);
    }
}
