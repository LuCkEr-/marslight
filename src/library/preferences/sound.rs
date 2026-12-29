//! The Sound tab: format, the sound of several streams and the speakers of the
//! host.

use super::{rows::section, switches::Toggle};
use crate::{library::Library, sound_output::SOUND_OUTPUT, theme::MUTED};
use gpui::{Context, Div, Window, div, prelude::*, rgb};
use gpui_kit::{Icon, IconName, Sizable};
use marslight::protocol::{AudioConfiguration, SoundMix, StreamSettings};

fn audio_hint(settings: &StreamSettings) -> &'static str {
    match settings.audio {
        _ if !cfg!(feature = "audio-output") => "Audio playback is unavailable in this build.",
        AudioConfiguration::Stereo => {
            "Request two channels from each host. Streams placed around you still use surround speakers."
        }
        _ if settings.play_audio_on_host => {
            "The host is also playing sound, so it needs surround speakers of its own to send every channel."
        }
        AudioConfiguration::Surround51 => {
            "Request six channels. The host must stay quiet or have surround speakers of its own."
        }
        AudioConfiguration::Surround71 => {
            "Request eight channels. The host must stay quiet or have surround speakers of its own."
        }
    }
}

/// `placed_by_order` is for a desktop that does not say where windows are.
fn mix_hint(mix: SoundMix, placed_by_order: bool) -> &'static str {
    match mix {
        SoundMix::All => "Hear every stream on all speakers.",
        SoundMix::Placed if placed_by_order => {
            "Wayland assigns speakers in launch order. Use the tiled view to move sound with each screen."
        }
        SoundMix::Placed => {
            "Match sound to each screen. Headphones separate left and right, surround speakers also front and rear."
        }
        SoundMix::Selected => {
            "Hear the stream that receives your input. The others stay quiet until you select them."
        }
    }
}

impl Library {
    pub(super) fn sound_preferences(
        &self,
        content: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let placed_by_order = cfg!(target_os = "linux")
            && self.settings.separate_windows
            && cx.compositor_name() == "Wayland";
        content
            .child(section(
                "Playback",
                [
                    self.choice(
                        "Stream audio format",
                        audio_hint(&self.settings),
                        &self.preferences.menus.audio,
                        cfg!(feature = "audio-output"),
                    ),
                    self.choice(
                        "Sound of several streams",
                        mix_hint(self.settings.sound_mix, placed_by_order),
                        &self.preferences.menus.sound_mix,
                        cfg!(feature = "audio-output"),
                    ),
                    self.switch_row(
                        Toggle::HostSound,
                        "Also play sound on the host",
                        "Keep the host speakers active during a remote stream.",
                        window,
                        cx,
                    ),
                ],
            ))
            .when(cfg!(feature = "audio-output"), |this| {
                this.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_start()
                        .px_1()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(Icon::new(IconName::Info).small().mt_0p5())
                        .child(div().flex_1().min_w_0().child(SOUND_OUTPUT.help())),
                )
            })
    }
}

#[cfg(all(test, feature = "audio-output"))]
mod tests {
    use super::*;

    #[test]
    fn surround_hints_warn_when_the_host_also_plays_sound() {
        for audio in [
            AudioConfiguration::Surround51,
            AudioConfiguration::Surround71,
        ] {
            let quiet = StreamSettings {
                audio,
                ..StreamSettings::default()
            };
            assert!(audio_hint(&quiet).contains("must stay quiet"));
            let loud = StreamSettings {
                play_audio_on_host: true,
                ..quiet
            };
            assert!(audio_hint(&loud).contains("also playing sound"));
        }
    }
}
