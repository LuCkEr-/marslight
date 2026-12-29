//! The Session tab: the connection and what a stream does on this computer.

use super::{
    rows::{section, setting_row},
    switches::Toggle,
};
use crate::{elements::button, library::Library};
use gpui::{Context, Div, Window, prelude::*};
use marslight::config::AppConfig;

impl Library {
    pub(super) fn session_preferences(
        &self,
        content: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use Toggle::*;
        content
            .child(section(
                "Connection",
                [
                    self.choice(
                        "UDP packet size",
                        "Use Auto unless your network needs smaller packets.",
                        &self.preferences.menus.packet_size,
                        true,
                    ),
                    self.switch_row(
                        Optimize,
                        "Request game optimizations",
                        "Let supported hosts adjust game settings.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        Stats,
                        "Stream diagnostics",
                        "Show network, decoder and playback history. Ctrl + Alt + Shift + S toggles it.",
                        window,
                        cx,
                    ),
                ],
            ))
            .child(section(
                "This device",
                [
                    self.switch_row(
                        SeparateWindows,
                        "Open streams in separate windows",
                        if self.players.len() == 0 {
                            "Keep streams together by default. Separate windows let you move streams between displays."
                        } else {
                            "Disconnect all streams to change how Marslight opens them."
                        },
                        window,
                        cx,
                    ),
                    self.switch_row(
                        StartFullscreen,
                        "Start streams in full screen",
                        if self.settings.f11_fullscreen {
                            "Press F11 to switch during a stream."
                        } else {
                            "Press Ctrl + Alt + Shift + X to switch during a stream."
                        },
                        window,
                        cx,
                    ),
                    self.switch_row(
                        KeepAwake,
                        "Keep the display awake",
                        "Prevent display sleep during a stream.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        QuitHostApp,
                        "Quit the app after disconnecting",
                        "Ends it on the host as soon as you leave its stream. Unsaved progress is lost.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        ExitAfterwards,
                        "Exit Marslight after disconnecting",
                        "Once the last stream has ended without an error.",
                        window,
                        cx,
                    ),
                    setting_row(
                        "Log files",
                        "Attach these to a bug report. They can name your hosts, but hold no keys or PINs.",
                        true,
                        self.preferences.scroll.reveal(
                            "reveal-log-folder",
                            button("open-log-folder")
                                .outline()
                                .label("Open log folder")
                                .on_click(cx.listener(|library, _, _, cx| library.open_log_folder(cx))),
                            window,
                            cx,
                        ),
                    )
                    .into_any_element(),
                ],
            ))
    }

    fn open_log_folder(&mut self, cx: &mut Context<Self>) {
        let folder = AppConfig::default_path().map(|path| marslight::logging::directory(&path));
        match folder.filter(|folder| folder.is_dir()) {
            Some(folder) => cx.open_with_system(&folder),
            None => {
                self.notice = Some(
                    "There is no log folder. Check that Marslight can write to its profile folder."
                        .into(),
                );
                cx.notify();
            }
        }
    }
}
