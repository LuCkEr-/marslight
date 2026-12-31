//! The groups and rows that every tab is made of.

use crate::{
    elements::{row, stack},
    theme::{BORDER, MUTED, TEXT},
};
use gpui::{AnyElement, Div, SharedString, StyleRefinement, div, prelude::*, px, rgb};
use gpui_kit::{StyledExt, group_box::GroupBox};

pub(super) const CONTROL_WIDTH: f32 = 236.;

pub(super) fn section(title: &'static str, rows: impl IntoIterator<Item = AnyElement>) -> GroupBox {
    GroupBox::new()
        .id(title)
        .fill()
        .flex_shrink_0()
        .gap_2()
        .title(
            div()
                .text_sm()
                .font_semibold()
                .text_color(rgb(TEXT))
                .child(title),
        )
        .content_style(
            StyleRefinement::default()
                .gap_0()
                .px_4()
                .py_0()
                .rounded_lg()
                .border_1()
                .border_color(rgb(BORDER)),
        )
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .w_full()
                .flex_shrink_0()
                .when(index > 0, |row| row.border_t_1().border_color(rgb(BORDER)))
                .child(row)
        }))
}

pub(super) fn setting_row(
    label: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    enabled: bool,
    control: impl IntoElement,
) -> Div {
    let color = if enabled { TEXT } else { MUTED };
    setting_row_in_colors(label, color, hint, MUTED, control)
}

pub(super) fn setting_row_in_colors(
    label: impl Into<SharedString>,
    label_color: u32,
    hint: impl Into<SharedString>,
    hint_color: u32,
    control: impl IntoElement,
) -> Div {
    let hint = hint.into();
    row()
        .relative()
        .w_full()
        .min_h(px(46.))
        .py_2()
        .gap_4()
        .child(
            stack()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(label_color))
                        .child(label.into()),
                )
                .when(!hint.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(rgb(hint_color))
                            .child(hint),
                    )
                }),
        )
        .child(row().flex_none().justify_end().child(control))
}
