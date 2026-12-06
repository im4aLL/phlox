//! GPUI theme helpers, semantic status tags, and brand emblem for Phlox.

use std::sync::{Arc, OnceLock};

use gpui_kit::component::{
    alert::Alert,
    h_flex,
    tag::Tag,
    theme::{ActiveTheme as _, Theme},
    ColorName, Sizable as _, StyledExt as _,
};
use gpui_kit::*;

/// Embedded PNG bytes of the Phlox application icon shared with desktop packaging.
const PHLOX_ICON_PNG: &[u8] = include_bytes!("../../../packaging/icons/phlox.png");

/// Cached GPUI [`Image`] handle for the embedded Phlox application icon.
static PHLOX_ICON_IMAGE: OnceLock<Arc<Image>> = OnceLock::new();

/// Returns a shared [`Arc<Image>`] handle for the embedded Phlox application icon.
pub fn brand_icon_image() -> Arc<Image> {
    PHLOX_ICON_IMAGE
        .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, PHLOX_ICON_PNG.to_vec())))
        .clone()
}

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

/// Renders the Phlox application icon at the requested square pixel size.
pub fn brand_icon(size: Pixels) -> impl IntoElement {
    img(brand_icon_image())
        .size(size)
        .object_fit(ObjectFit::Contain)
        .flex_shrink_0()
}

/// Renders the Phlox application icon badge used in the sidebar header.
pub fn brand_emblem(_cx: &App) -> impl IntoElement {
    brand_icon(px(28.0))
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
    use super::{brand_icon_image, StatusTone};

    #[test]
    fn status_tones_map_to_distinct_variants() {
        assert_ne!(StatusTone::Success, StatusTone::Danger);
        assert_ne!(StatusTone::Warning, StatusTone::Info);
        assert_ne!(StatusTone::Neutral, StatusTone::Accent);
    }

    #[test]
    fn embedded_brand_icon_is_valid_png() {
        let image = brand_icon_image();
        assert!(!image.bytes().is_empty());
        assert_eq!(&image.bytes()[..8], b"\x89PNG\r\n\x1a\n");
    }
}
