//! Small elements that the pages and the players share.

use crate::theme::{FOCUS, MUTED, SURFACE_RAISED, WARNING};
use gpui::{div, prelude::*, px, rgb};
use gpui_kit::{
    Icon, IconName, StyledExt,
    button::{Button, ButtonVariants},
    scroll::ScrollbarAxis,
};

pub(super) fn row() -> gpui::Div {
    div().flex().items_center().gap_2()
}

pub(super) fn stack() -> gpui::Div {
    div().flex().flex_col().gap_2()
}

pub(super) fn title(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div().text_2xl().font_semibold().child(text.into())
}

pub(super) fn label(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .text_xs()
        .font_semibold()
        .text_color(rgb(MUTED))
        .child(text.into())
}

pub(super) fn muted(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div().text_sm().text_color(rgb(MUTED)).child(text.into())
}

pub(super) fn dot(color: u32) -> gpui::Div {
    div().size(px(7.)).flex_none().rounded_full().bg(rgb(color))
}

pub(super) fn icon(name: &str) -> Icon {
    Icon::default().path(format!("icons/{name}.svg"))
}

/// A Kit button with a clear outline when the keyboard is on it. The Kit draws
/// its own ring at a fifth of the ring color, too faint to find.
///
/// While it is `loading` it ignores clicks by itself. Do not disable it for that
/// time as well, because a disabled button loses the keyboard.
pub(super) fn button(id: impl Into<gpui::ElementId>) -> Button {
    Button::new(id).focus(|button| button.border_color(rgb(FOCUS)))
}

pub(super) fn dismiss_button(id: impl Into<gpui::ElementId>) -> Button {
    button(id).ghost().icon(IconName::Close).tooltip("Dismiss")
}

/// The surface of a message over the video or the board.
pub(super) fn notice_card() -> gpui::Div {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(SURFACE_RAISED))
        .text_sm()
        .text_color(rgb(WARNING))
}

pub(super) fn scroll(id: &'static str, content: impl IntoElement) -> impl IntoElement {
    div()
        .id(id)
        .size_full()
        .scrollable(ScrollbarAxis::Vertical)
        .child(content)
}
