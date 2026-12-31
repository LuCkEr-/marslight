//! The About tab: version, diagnostics and the profile itself.

use super::{
    options::Display,
    rows::{section, setting_row},
};
use crate::{
    elements::{button, muted},
    library::Library,
};
use gpui::{Context, Div, KeyDownEvent, Timer, Window, div, prelude::*};
use gpui_kit::{
    Disableable, IconName,
    button::{Button, ButtonVariants},
};
use marslight::{
    config::{AppConfig, Updates},
    discovery::Host,
    protocol::StreamSettings,
};
use std::{fmt::Write as _, path::PathBuf, time::Duration};

/// Facts that help with a bug report. Computers are only counted: their names
/// and addresses describe the user's network.
struct Report<'a> {
    desktop: &'a str,
    gpu: Option<String>,
    display: Display,
    scale: f32,
    hosts: &'a [Host],
    streams: usize,
    settings: &'a StreamSettings,
}

impl Report<'_> {
    fn text(&self) -> String {
        let mut text = format!(
            "Marslight {}\nSystem: {} {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        if !self.desktop.is_empty() {
            let _ = write!(text, ", {}", self.desktop);
        }
        if let Some(gpu) = &self.gpu {
            let _ = write!(text, "\nGPU: {gpu}");
        }
        let _ = match self.display.resolution {
            Some((width, height)) => write!(text, "\nDisplay: {width} × {height}"),
            None => write!(text, "\nDisplay: unknown size"),
        };
        if let Some(rate) = self.display.frame_rate {
            let _ = write!(text, " at {rate} Hz");
        }
        let _ = write!(text, ", scale {}", self.scale);
        let features: Vec<_> = [
            ("H.264", cfg!(feature = "software-video")),
            ("HEVC", cfg!(feature = "software-hevc")),
            ("AV1", cfg!(feature = "software-av1")),
            ("hardware decoding", cfg!(hardware_decoder)),
            ("audio", cfg!(feature = "audio-output")),
            ("controllers", cfg!(feature = "gamepad-input")),
        ]
        .into_iter()
        .filter_map(|(name, built)| built.then_some(name))
        .collect();
        let _ = write!(text, "\nBuilt with: {}", features.join(", "));
        let paired = self.hosts.iter().filter(|host| host.paired).count();
        let _ = write!(
            text,
            "\nComputers: {} known, {paired} paired, {} streaming\n\n[stream]\n{}",
            self.hosts.len(),
            self.streams,
            toml::to_string(self.settings).unwrap_or_default()
        );
        text
    }
}

/// The profile file, or its folder before anything has been saved.
fn profile_location() -> Option<PathBuf> {
    let path = AppConfig::default_path()?;
    if path.exists() {
        return Some(path);
    }
    path.parent()
        .filter(|folder| folder.is_dir())
        .map(Into::into)
}

fn open_folder_button() -> Button {
    let location = profile_location();
    button("open-profile-folder")
        .outline()
        .label("Open folder")
        .disabled(location.is_none())
        .on_click(move |_, _, cx| {
            if let Some(path) = &location {
                cx.reveal_path(path);
            }
        })
}

/// Settings after a reset. Open streams already occupy the current window
/// mode, which can only change once they have all ended.
fn defaults(current: StreamSettings, streams: usize) -> StreamSettings {
    let fresh = StreamSettings::default();
    StreamSettings {
        separate_windows: if streams == 0 {
            fresh.separate_windows
        } else {
            current.separate_windows
        },
        ..fresh
    }
}

impl Library {
    fn copy_diagnostics(&mut self, window: &Window, cx: &mut Context<Self>) {
        let text = Report {
            desktop: cx.compositor_name(),
            gpu: window.gpu_specs().map(|gpu| {
                format!(
                    "{}, {} {}",
                    gpu.device_name, gpu.driver_name, gpu.driver_info
                )
            }),
            display: self.preferences.display,
            scale: window.scale_factor(),
            hosts: &self.hosts,
            streams: self.players.len(),
            settings: &self.settings,
        }
        .text();
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.preferences.copied = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            Timer::after(Duration::from_secs(2)).await;
            let _ = view.update(cx, |library, cx| {
                library.preferences.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// A choice that is not on this tab is not a part of the question either.
    fn has_defaults(&self) -> bool {
        self.settings == defaults(self.settings, self.players.len())
            && (self.updates.kind.is_none() || self.update_choice() == Updates::default())
    }

    fn reset_preferences(&mut self, cx: &mut Context<Self>) {
        self.preferences.confirm_reset = false;
        self.apply_settings(defaults(self.settings, self.players.len()));
        if self.updates.kind.is_some() {
            self.choose_updates(Updates::default(), cx);
        }
        cx.notify();
    }

    pub(super) fn about(&self, content: Div, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let folder = AppConfig::default_path()
            .and_then(|path| Some(path.parent()?.display().to_string()))
            .unwrap_or_else(|| "No folder is available.".to_owned());
        let reset_hint = if self.preferences.confirm_reset {
            "Replace every preference with its default? This cannot be undone."
        } else {
            "Return every preference to its default. Computers and pairings stay."
        };
        let page = &self.preferences.scroll;
        content
            .child(section(
                "Marslight",
                [
                    setting_row("Version", "", true, muted(env!("CARGO_PKG_VERSION"))).into_any_element(),
                    setting_row(
                        "License",
                        "Free software. You may use, study, share and change it.",
                        true,
                        muted(env!("CARGO_PKG_LICENSE")),
                    )
                    .into_any_element(),
                    setting_row(
                        "Diagnostics",
                        "Version, display and stream settings for a bug report. No names or addresses.",
                        true,
                        page.reveal("reveal-diagnostics", self.copy_button(cx), window, cx),
                    )
                    .into_any_element(),
                ],
            ))
            .child(self.updates_section(window, cx))
            .child(section(
                "Profile",
                [
                    setting_row(
                        "Profile folder",
                        folder,
                        true,
                        page.reveal("reveal-folder", open_folder_button(), window, cx),
                    )
                    .into_any_element(),
                    setting_row(
                        "Reset preferences",
                        reset_hint,
                        true,
                        self.reset_control(window, cx),
                    )
                    .into_any_element(),
                ],
            ))
    }

    fn copy_button(&self, cx: &mut Context<Self>) -> Button {
        let (symbol, label) = if self.preferences.copied {
            (IconName::Check, "Copied")
        } else {
            (IconName::Copy, "Copy diagnostics")
        };
        button("copy-diagnostics")
            .outline()
            .icon(symbol)
            .label(label)
            .on_click(cx.listener(|library, _, window, cx| library.copy_diagnostics(window, cx)))
    }

    /// The button that resets the preferences, or the question it asks.
    fn reset_control(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let page = &self.preferences.scroll;
        if !self.preferences.confirm_reset {
            let reset = button("reset-preferences")
                .outline()
                .label("Reset…")
                .disabled(self.has_defaults())
                .on_click(cx.listener(|library, _, _, cx| {
                    library.preferences.confirm_reset = true;
                    cx.notify();
                }));
            return page.reveal("reveal-reset", reset, window, cx);
        }
        let confirm = button("confirm-reset")
            .danger()
            .label("Reset")
            .on_click(cx.listener(|library, _, _, cx| library.reset_preferences(cx)));
        let cancel = button("keep-preferences")
            .outline()
            .label("Cancel")
            .on_click(cx.listener(|library, _, _, cx| {
                library.preferences.confirm_reset = false;
                cx.notify();
            }));
        // Cancel takes the place of the button that asked, so a double
        // click never answers yes.
        let answers = div().flex().gap_2().child(confirm).child(cancel);
        page.ask("reset-focus", answers, window, cx)
            // Escape answers no before it leaves the page.
            .on_key_down(cx.listener(|library, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    library.preferences.confirm_reset = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marslight::{backend::HostManager, config::HostRecord, protocol::VideoCodec};

    #[test]
    fn a_reset_restores_every_default_but_the_mode_of_open_streams() {
        let changed = StreamSettings {
            width: 2560,
            height: 1440,
            codec: VideoCodec::Hevc,
            enable_gamepad: false,
            separate_windows: true,
            start_fullscreen: true,
            ..StreamSettings::default()
        };
        assert_eq!(defaults(changed, 0), StreamSettings::default());
        assert_eq!(
            defaults(changed, 2),
            StreamSettings {
                separate_windows: true,
                ..StreamSettings::default()
            }
        );
    }

    #[test]
    fn copied_diagnostics_never_identify_a_computer() {
        let mut config = AppConfig::default();
        config.upsert_host(HostRecord {
            uuid: Some("0F1E2D3C-SECRET-UUID".to_owned()),
            mac_address: Some("AA:BB:CC:DD:EE:FF".to_owned()),
            paired: true,
            ..HostRecord::new("Private Tower", "192.0.2.17:47989")
        });
        let hosts = HostManager::new(config).stored_hosts();
        assert_eq!(hosts.len(), 1);
        let settings = StreamSettings {
            width: 2560,
            height: 1440,
            ..StreamSettings::default()
        };
        let text = Report {
            desktop: "X11",
            gpu: None,
            display: Display {
                resolution: Some((2560, 1440)),
                frame_rate: Some(165),
            },
            scale: 1.25,
            hosts: &hosts,
            streams: 0,
            settings: &settings,
        }
        .text();
        for private in ["Private", "192.0.2.17", "SECRET", "AA:BB"] {
            assert!(!text.contains(private), "{text}");
        }
        for expected in [
            env!("CARGO_PKG_VERSION"),
            "2560 × 1440 at 165 Hz, scale 1.25",
            "Computers: 1 known",
            "width = 2560",
            #[cfg(feature = "gamepad-input")]
            "controllers\n",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }
}
