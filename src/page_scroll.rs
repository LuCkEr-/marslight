//! A scrolling page that keeps keyboard focus in view. GPUI moves focus
//! without scrolling, and the Kit container keeps its scroll handle private.

use gpui::{
    App, Div, ElementId, FocusHandle, Pixels, ScrollHandle, Window, canvas, div, point, prelude::*,
    px,
};
use gpui_kit::scroll::{Scrollbar, ScrollbarState};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

/// Space kept between a focused control and the edge of the page.
const MARGIN: f32 = 24.;

/// A control that is due to get the keyboard back.
struct Due {
    wrapper: FocusHandle,
    /// Go on to the control itself. Otherwise the focus waits in front of it,
    /// where Enter and Space do nothing.
    inside: bool,
}

#[derive(Clone, Default)]
pub(super) struct PageScroll {
    handle: ScrollHandle,
    bar: ScrollbarState,
    /// The control last brought into view. Scrolling away from it with the
    /// wheel must not pull the page back.
    shown: Rc<RefCell<Option<FocusHandle>>>,
    /// The handles of the wrapped controls. They outlive the controls, which
    /// are gone while a question or another page takes their place.
    controls: Rc<RefCell<HashMap<ElementId, FocusHandle>>>,
    /// The control that had the keyboard before something took its place.
    due: Rc<RefCell<Option<Due>>>,
    /// Whether the frame being built shows a question.
    asking: Rc<Cell<bool>>,
}

impl PageScroll {
    /// The scroll position kept under `key` for as long as its page is shown.
    pub(super) fn keyed(key: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Self {
        window
            .use_keyed_state(key, cx, |_, _| Self::default())
            .read(cx)
            .clone()
    }

    pub(super) fn view(&self, id: &'static str, content: impl IntoElement) -> impl IntoElement {
        // A control that did not return with the page must not take the
        // keyboard whenever it shows up again.
        if !self.asking.take() {
            self.due.take();
        }
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .id(id)
                    .size_full()
                    .track_scroll(&self.handle)
                    .overflow_y_scroll()
                    .child(div().w_full().child(content)),
            )
            .child(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .child(Scrollbar::vertical(&self.bar, &self.handle)),
            )
    }

    pub(super) fn to_top(&self) {
        self.handle.set_offset(point(px(0.), px(0.)));
        self.shown.take();
    }

    /// Remember which control has the keyboard before something else takes the
    /// place of the page. It gets the keyboard back when the page returns.
    pub(super) fn leave(&self) {
        self.due.replace(self.shown.take().map(|wrapper| Due {
            wrapper,
            inside: true,
        }));
    }

    /// Let the keyboard wait in front of one control as soon as the page shows
    /// it. Tab leads to the control. A key that was meant for something else,
    /// or is only let go now, does not press it.
    pub(super) fn wait_at(&self, key: impl Into<ElementId>, cx: &App) {
        let wrapper = self.wrapper(key.into(), cx);
        self.due.replace(Some(Due {
            wrapper,
            inside: false,
        }));
    }

    /// Go on to the control if the keyboard only waits in front of it.
    pub(super) fn enter(&self, window: &mut Window) {
        let controls = self.controls.borrow();
        if controls.values().any(|wrapper| wrapper.is_focused(window)) {
            window.focus_next();
        }
    }

    fn wrapper(&self, key: ElementId, cx: &App) -> FocusHandle {
        let mut controls = self.controls.borrow_mut();
        controls
            .entry(key)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// Move the keyboard to a question when it appears, so Tab reaches the
    /// answers next instead of starting over at the top of the window.
    pub(super) fn ask(
        &self,
        key: impl Into<ElementId>,
        question: Div,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        let focus = window.use_keyed_state(key, cx, |window, cx| {
            self.leave();
            let focus = cx.focus_handle();
            focus.focus(window);
            focus
        });
        self.asking.set(true);
        question.track_focus(focus.read(cx))
    }

    /// Wrap a control that keeps its focus handle private, such as a Kit
    /// button, so the page follows the keyboard to it.
    pub(super) fn reveal(
        &self,
        key: impl Into<ElementId>,
        control: impl IntoElement,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        let focus = self.wrapper(key.into(), cx);
        let due = self.due.borrow_mut().take_if(|due| due.wrapper == focus);
        if let Some(due) = due {
            focus.focus(window);
            if due.inside {
                focus_inside(focus.clone(), window);
            }
        }
        // The page stays where it is until the keyboard is on the control.
        let waiting = focus.is_focused(window);
        div()
            .relative()
            .track_focus(&focus)
            .child(control)
            .children((!waiting).then(|| self.follow(&focus)))
    }

    /// Whether the keyboard is on the control itself and not on its wrapper.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn is_on(&self, key: ElementId, window: &Window, cx: &App) -> bool {
        self.controls.borrow().get(&key).is_some_and(|wrapper| {
            wrapper.contains_focused(window, cx) && !wrapper.is_focused(window)
        })
    }

    #[cfg(all(test, video_player, target_os = "linux"))]
    pub(super) fn is_scrolled(&self) -> bool {
        self.handle.offset().y != px(0.)
    }

    /// Place this inside a `relative` element that holds `focus` to scroll the
    /// element into view when the keyboard reaches it.
    pub(super) fn follow(&self, focus: &FocusHandle) -> impl IntoElement + use<> {
        let page = self.clone();
        let focus = focus.clone();
        canvas(
            move |bounds, window, cx| {
                let shown = page.shown.borrow().as_ref() == Some(&focus);
                match (focus.contains_focused(window, cx), shown) {
                    (true, false) => page.shown.replace(Some(focus)),
                    (false, true) => {
                        page.shown.take();
                        return;
                    }
                    _ => return,
                };
                let view = page.handle.bounds();
                let offset = page.handle.offset();
                let shift =
                    shift_into_view((view.top(), view.bottom()), (bounds.top(), bounds.bottom()));
                let furthest = -page.handle.max_offset().height;
                let y = (offset.y + shift).max(furthest).min(px(0.));
                if y != offset.y {
                    page.handle.set_offset(point(offset.x, y));
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

/// Only the wrapper of a Kit button can be focused from outside. Move on to the
/// button once both are drawn, unless it is disabled.
fn focus_inside(wrapper: FocusHandle, window: &Window) {
    window.on_next_frame(move |window, cx| {
        if !wrapper.is_focused(window) {
            return;
        }
        window.focus_next();
        if !wrapper.contains_focused(window, cx) {
            wrapper.focus(window);
        }
    });
}

/// How far to move the page so `item` lies within `view`. An item that cannot
/// fit shows its top.
fn shift_into_view(view: (Pixels, Pixels), item: (Pixels, Pixels)) -> Pixels {
    let (top, bottom) = (view.0 + px(MARGIN), view.1 - px(MARGIN));
    if item.0 < top || item.1 - item.0 > bottom - top {
        top - item.0
    } else if item.1 > bottom {
        bottom - item.1
    } else {
        px(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_focused_control_is_scrolled_just_far_enough_to_be_seen() {
        let view = (px(100.), px(500.));
        for (item, shift) in [
            ((200., 250.), 0.),
            ((124., 476.), 0.),
            // Below and above the page.
            ((600., 650.), -174.),
            ((-40., 10.), 164.),
            // Partly hidden by either edge.
            ((460., 510.), -34.),
            ((90., 140.), 34.),
            // Taller than the page.
            ((300., 900.), -176.),
        ] {
            assert_eq!(
                shift_into_view(view, (px(item.0), px(item.1))),
                px(shift),
                "{item:?}"
            );
        }
    }
}
