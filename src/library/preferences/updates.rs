//! New versions of Marslight on the About tab: what to do about them, when
//! someone last looked and what there is to install.

use super::rows::{section, setting_row, setting_row_in_colors};
use crate::{
    elements::button,
    library::{Library, updates::Act},
    theme::{MUTED, TEXT, WARNING},
};
use gpui::{AnyElement, Context, SharedString, Window, prelude::*};
use gpui_kit::{Disableable, group_box::GroupBox};
use marslight::{config::Updates, update::Kind};
use std::time::SystemTime;

/// What the choice means on this computer.
fn meaning(choice: Updates, kind: Kind, obstacle: Option<&str>) -> SharedString {
    if let Some(obstacle) = obstacle.filter(|_| choice != Updates::Off) {
        return obstacle.to_owned().into();
    }
    let meaning = match (choice, kind) {
        (Updates::Automatic, Kind::Windows) => {
            "Marslight downloads them by itself and installs them when you close it."
        }
        (Updates::Automatic, Kind::AppImage) => {
            "Marslight downloads them by itself. They open the next time you start it."
        }
        (Updates::Automatic, Kind::Deb) => {
            "Marslight downloads them by itself. Installing them needs your password."
        }
        (Updates::Notify, _) => "Marslight tells you about them and waits for you.",
        (Updates::Off, _) => "Marslight looks for them only when you select Check now.",
    };
    meaning.into()
}

impl Library {
    pub(super) fn updates_section(&self, window: &mut Window, cx: &mut Context<Self>) -> GroupBox {
        let mut rows = Vec::new();
        if let Some(kind) = self.updates.kind {
            rows.push(self.choice(
                "New versions",
                meaning(
                    self.update_choice(),
                    kind,
                    self.updates.flow.obstacle.as_deref(),
                ),
                &self.preferences.menus.updates,
                true,
            ));
            rows.push(self.last_check_row(window, cx));
            rows.extend(self.update_row(window, cx));
        } else {
            let page = &self.preferences.scroll;
            let download = button("download-page")
                .outline()
                .label(Act::DownloadPage.label())
                .on_click(cx.listener(|library, _, _, cx| {
                    library.act_on_update(&Act::DownloadPage, cx);
                }));
            let row = setting_row(
                "New versions",
                "This copy did not come in a package, so it does not update itself.",
                true,
                page.reveal("reveal-download", download, window, cx),
            );
            rows.push(row.into_any_element());
        }
        section("Updates", rows)
    }

    fn last_check_row(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let checked = self.updates.flow.checked(SystemTime::now());
        let check = button("check-updates")
            .outline()
            .label("Check now")
            .loading(checked.waits)
            .disabled(!self.may_update())
            .on_click(cx.listener(|library, _, _, cx| library.check_for_updates(cx)));
        let hint = if self.players.len() > 0 {
            "Marslight looks for new versions while no stream is open.".into()
        } else {
            checked.hint
        };
        let page = &self.preferences.scroll;
        setting_row_in_colors(
            checked.text,
            TEXT,
            hint,
            if checked.failed { WARNING } else { MUTED },
            page.reveal("reveal-check", check, window, cx),
        )
        .into_any_element()
    }

    /// The new version, if there is one.
    fn update_row(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let card = self.updates.flow.row(self.update_choice())?;
        let page = &self.preferences.scroll;
        let buttons = self.update_buttons(&card, cx);
        let color = if card.failed { WARNING } else { TEXT };
        let row = setting_row_in_colors(
            card.text,
            color,
            card.hint,
            MUTED,
            page.reveal("reveal-update", buttons, window, cx),
        );
        Some(row.into_any_element())
    }
}
