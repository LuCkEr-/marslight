//! The bar above the pages and the buttons that it shares with Preferences.

use super::{Act, Card};
use crate::{
    elements::{button, dismiss_button, row},
    library::{Library, Page, notice},
};
use gpui::{Context, Div, prelude::*};
use gpui_kit::{Disableable, button::ButtonVariants};

impl Library {
    /// Missing where it would be in the way: while a stream is open, beside the
    /// PIN of a pairing and above the tab that says the same.
    pub(in crate::library) fn update_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let elsewhere = match self.page {
            Page::Preferences => self.preferences.shows_updates(),
            page => page == Page::Pairing,
        };
        if self.players.len() > 0 || self.closing || elsewhere {
            return None;
        }
        let card = self.updates.flow.bar(self.update_choice())?;
        let mut text = card.text.clone();
        if !card.hint.is_empty() {
            text = format!("{text} {}", card.hint);
        }
        let dismiss = (!card.waits).then(|| {
            dismiss_button("dismiss-update").on_click(cx.listener(|library, _, _, cx| {
                library.updates.flow.dismiss();
                cx.notify();
            }))
        });
        let bar = notice::bar(text, card.failed);
        Some(bar.child(self.update_buttons(&card, cx)).children(dismiss))
    }

    pub(in crate::library) fn update_buttons(&self, card: &Card, cx: &mut Context<Self>) -> Div {
        let idle = self.may_update();
        let act = |id: &'static str, act: &Act| {
            let copied = matches!(act, Act::CopyCommand(command)
                if self.updates.copied.as_ref() == Some(command));
            let choice = act.clone();
            button(id)
                .label(if copied { "Copied" } else { act.label() })
                .on_click(
                    cx.listener(move |library, event: &gpui::ClickEvent, _, cx| {
                        // "Cancel" can appear below the pointer after "Update".
                        if event.click_count() < 2 {
                            library.act_on_update(&choice, cx);
                        }
                    }),
                )
        };
        // Each has a name of its own, because a button that turns into another
        // one keeps the keyboard.
        let side = card.side.as_ref().map(|side| {
            let id = match side {
                Act::Cancel => "update-cancel",
                Act::CopyCommand(_) => "update-copy",
                _ => "update-more",
            };
            // Alone it would look like a part of the text.
            if card.main.is_some() {
                act(id, side).ghost()
            } else {
                act(id, side).outline()
            }
        });
        let main = card.main.as_ref().map(|main| {
            act("update-main", main)
                .outline()
                .loading(card.waits)
                .disabled(!idle)
        });
        row().flex_none().children(side).children(main)
    }
}
