//! The messages above the page.

use super::Library;
use crate::{
    elements::{dismiss_button, row},
    theme::{BORDER, SURFACE_RAISED, WARNING},
};
use gpui::{Context, Div, SharedString, div, prelude::*, rgb};
use gpui_kit::indicator::Indicator;
use marslight::config::AppConfig;

fn frame() -> Div {
    row()
        .flex_none()
        .gap_3()
        .px_5()
        .py_2()
        .bg(rgb(SURFACE_RAISED))
        .border_b_1()
        .border_color(rgb(BORDER))
}

/// Wraps in a narrow window and leaves room for the buttons beside it.
fn text(text: impl Into<SharedString>) -> Div {
    div().flex_1().min_w_0().text_sm().child(text.into())
}

/// A bar with a message. What is added to it goes to the right.
pub(super) fn bar(message: impl Into<SharedString>, warning: bool) -> Div {
    let message = text(message).when(warning, |text| text.text_color(rgb(WARNING)));
    frame().child(message)
}

/// Add a message to one the user may not have read yet, unless it says the
/// same. Errors from libraries come without a full stop.
pub(super) fn joined(earlier: Option<String>, message: String) -> String {
    match earlier {
        Some(earlier) if earlier.contains(&message) => earlier,
        Some(earlier) if earlier.ends_with(['.', '!', '?', '…']) => {
            format!("{earlier} {message}")
        }
        Some(earlier) => format!("{earlier}. {message}"),
        None => message,
    }
}

impl Library {
    /// Add a message without hiding one the user may not have read yet.
    pub(crate) fn add_notice(&mut self, message: String) {
        self.notice = Some(joined(self.notice.take(), message));
    }

    /// Everything still works when the profile cannot be written, but the user
    /// has to know that this session's changes will be lost.
    pub(crate) fn show_save_warning(&mut self) {
        if let Some(warning) = self.manager.take_save_warning() {
            self.add_notice(warning);
        }
    }

    pub(crate) fn show_portable_warning(&mut self) {
        if let Some(warning) = AppConfig::portable_warning() {
            marslight::log!("{warning}");
            self.add_notice(warning);
        }
    }

    /// Why the window is still open although it is about to close.
    pub(super) fn leaving_bar(message: String) -> impl IntoElement {
        frame()
            .child(Indicator::new().color(rgb(WARNING).into()))
            .child(text(message))
    }

    pub(super) fn notice_bar(&self, message: &str, cx: &mut Context<Self>) -> impl IntoElement {
        bar(message.to_owned(), false).child(dismiss_button("dismiss").on_click(cx.listener(
            |library, _, _, cx| {
                library.notice = None;
                cx.notify();
            },
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_add_up_to_sentences_and_none_is_shown_twice() {
        let lost = "Changes could not be saved: disk full";
        let notice = joined(None, lost.into());
        assert_eq!(notice, lost);
        let notice = joined(Some(notice), "Tower is awake.".into());
        assert_eq!(notice, format!("{lost}. Tower is awake."));
        let notice = joined(Some(notice), lost.into());
        assert_eq!(notice, format!("{lost}. Tower is awake."));
        let notice = joined(Some(notice), "Pair it again.".into());
        assert_eq!(notice, format!("{lost}. Tower is awake. Pair it again."));
    }
}
