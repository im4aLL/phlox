//! GPUI theme helpers, semantic status tags, and brand emblem for Phlox.

use gpui_kit::component::{
    alert::Alert,
    h_flex,
    tag::Tag,
    theme::{ActiveTheme as _, Theme},
    ColorName, Sizable as _, StyledExt as _,
};
use gpui_kit::*;

/// Semantic tone for status tags and alert banners across the Phlox desktop UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    /// Positive / running / healthy state.
    Success,
    /// Attention needed / setup required / warning state.
    Warning,
    /// Error / stopped due to failure / destructive state.
    Danger,
    /// Active background operation / informational state.
    Info,
    /// Neutral / stopped / default state.
    Neutral,
    /// Brand accent highlight.
    Accent,
}

/// Synchronizes `gpui-component`'s active theme with the host OS Light/Dark appearance.
pub fn sync_system_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
}

/// Builds a compact `gpui-component` [`Tag`] using semantic palette colors for [`StatusTone`].
pub fn status_tag(label: impl Into<SharedString>, tone: StatusTone) -> Tag {
    let text = label.into();
    let color = match tone {
        StatusTone::Success => ColorName::Green,
        StatusTone::Warning => ColorName::Amber,
        StatusTone::Danger => ColorName::Red,
        StatusTone::Info => ColorName::Blue,
        StatusTone::Neutral => ColorName::Gray,
        StatusTone::Accent => ColorName::Indigo,
    };

    Tag::color(color)
        .small()
        .flex_shrink_0()
        .whitespace_nowrap()
        .child(text)
}

/// Builds a `gpui-component` [`Alert`] banner styled for the requested [`StatusTone`].
pub fn status_alert(
    id: impl Into<ElementId>,
    tone: StatusTone,
    message: impl Into<SharedString>,
) -> Alert {
    let text = message.into();
    match tone {
        StatusTone::Success => Alert::success(id, text),
        StatusTone::Warning => Alert::warning(id, text),
        StatusTone::Danger => Alert::error(id, text),
        StatusTone::Info | StatusTone::Neutral | StatusTone::Accent => Alert::info(id, text),
    }
}

/// Renders the crisp Phlox `P` brand emblem badge used in the sidebar header.
pub fn brand_emblem(cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .rounded(theme.radius)
        .bg(theme.primary)
        .text_color(theme.primary_foreground)
        .text_sm()
        .font_semibold()
        .flex_shrink_0()
        .child("P")
}

/// Renders a consistent page header with title, muted subtitle, and right-aligned action controls.
pub fn page_header(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    actions: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_4()
        .pb_3p5()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_xl()
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(subtitle.into()),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(actions),
        )
}

#[cfg(test)]
mod tests {
    use super::StatusTone;

    #[test]
    fn status_tones_map_to_distinct_variants() {
        assert_ne!(StatusTone::Success, StatusTone::Danger);
        assert_ne!(StatusTone::Warning, StatusTone::Info);
        assert_ne!(StatusTone::Neutral, StatusTone::Accent);
    }
}
