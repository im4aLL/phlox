//! Shared GPUI modal overlay shell (backdrop + centered card + footer) for Phlox dialogs.

use gpui_kit::component::{
    h_flex, scroll::ScrollableElement as _, separator::Separator, theme::ActiveTheme as _, v_flex,
    StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Builds a blocking modal overlay: dimmed backdrop, centered card with `title`, scrollable
/// `body`, and a right-aligned `footer` button row.
///
/// The overlay occludes pointer input to the content underneath so only the modal is interactive.
pub fn modal_shell(
    id: &'static str,
    width: f32,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    body: impl IntoElement,
    footer: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();

    div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .bg(gpui_kit::black().opacity(0.5))
        .child(
            v_flex()
                .w(px(width))
                .max_w(relative(0.92))
                .max_h(relative(0.88))
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .rounded(theme.radius_lg)
                .shadow_lg()
                .child(
                    v_flex()
                        .gap_1()
                        .px_5()
                        .pt_4()
                        .pb_3p5()
                        .child(
                            div()
                                .text_base()
                                .font_semibold()
                                .text_color(theme.foreground)
                                .child(title.into()),
                        )
                        .when_some(subtitle, |el, text| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(text),
                            )
                        }),
                )
                .child(Separator::horizontal())
                .child(
                    v_flex()
                        .id(format!("{id}-body"))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .px_5()
                        .py_4()
                        .gap_3()
                        .child(body),
                )
                .child(Separator::horizontal())
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .px_5()
                        .py_3()
                        .child(footer),
                ),
        )
        .into_any_element()
}
