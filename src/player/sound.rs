//! The volume of one stream and where its window is on the desktop.

use super::Player;
use crate::{
    players::{SoundMode, screen_center},
    theme::{MUTED, TEXT},
};
use gpui::{Context, Entity, Subscription, Window, prelude::*, rgb};
use gpui_kit::slider::{Slider, SliderEvent, SliderState};
use marslight::audio::AudioPosition;
use std::time::Duration;

#[derive(Default)]
pub(super) struct ScreenSound {
    pub(super) mode: SoundMode,
    /// The decision of the user, whichever stream is selected.
    pub(super) muted: bool,
    pub(super) channels: Option<u16>,
    center: (f32, f32),
    volume: Option<Volume>,
}

/// The slider owns the current value.
struct Volume {
    slider: Entity<SliderState>,
    _changes: Subscription,
    /// Not in the configuration yet.
    unsaved: Option<u8>,
    /// Dropping the previous task restarts its delay.
    saving: Option<gpui::Task<()>>,
}

impl ScreenSound {
    /// Whether the user can hear this stream at the moment.
    pub(super) fn is_quiet(&self) -> bool {
        self.muted || !self.mode.heard()
    }

    /// What the stream has to play: its place and whether it is silent.
    fn output(&self) -> (AudioPosition, bool) {
        (self.mode.position(), self.is_quiet())
    }
}

impl Player {
    /// Start a stream as loud as the last one from the same host.
    pub(super) fn restore_volume(&mut self, saved: Option<u8>, cx: &mut Context<Self>) {
        let percent = saved.unwrap_or(100).min(100);
        if let Some(stream) = &self.native_stream {
            stream.set_audio_volume(percent);
        }
        let slider = cx.new(|_| {
            SliderState::new()
                .step(5.)
                .default_value(f32::from(percent))
        });
        let changes = cx.subscribe(&slider, |player, _, event: &SliderEvent, cx| {
            let SliderEvent::Change(value) = event;
            player.change_volume(value.end() as u8, cx);
        });
        self.sound.volume = Some(Volume {
            slider,
            _changes: changes,
            unsaved: None,
            saving: None,
        });
    }

    pub(super) fn volume_slider(&self) -> Option<Slider> {
        self.sound.volume.as_ref().map(|volume| {
            Slider::new(&volume.slider)
                .bg(rgb(MUTED))
                .text_color(rgb(TEXT))
        })
    }

    fn change_volume(&mut self, percent: u8, cx: &mut Context<Self>) {
        // Whoever turns the volume wants to hear the result.
        self.set_muted(false);
        if let Some(stream) = &self.native_stream {
            stream.set_audio_volume(percent);
        }
        // Dragging reports every step. Write the file once at the end.
        let saving = cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = view.update(cx, |player, cx| player.save_volume(cx));
        });
        if let Some(volume) = &mut self.sound.volume {
            volume.unsaved = Some(percent);
            volume.saving = Some(saving);
        }
        cx.notify();
    }

    /// Write a changed volume to the configuration. The end of a stream does
    /// this at once, because the delayed task ends with its player.
    pub(super) fn save_volume(&mut self, cx: &mut Context<Self>) {
        let unsaved = self.sound.volume.as_mut().and_then(|v| v.unsaved.take());
        let Some(percent) = unsaved else {
            return;
        };
        let (address, uuid) = (self.host.address.clone(), self.host.uuid.clone());
        // Only the library has the current configuration. The one this player
        // started with would undo later changes.
        self.tell_library(cx, move |library, _| {
            library.manager.edit_config(|config| {
                config.set_volume(&address, uuid.as_deref(), percent);
            });
            library.show_save_warning();
        });
    }

    pub(super) fn watch_sound_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "Wayland" {
            return;
        }
        self.sound.center = screen_center(window, self.sound.center);
        cx.observe_window_bounds(window, |player, window, cx| {
            let next = screen_center(window, player.sound.center);
            if player.sound.center == next {
                return;
            }
            player.sound.center = next;
            player.tell_library(cx, |library, cx| library.sync_window_audio(cx));
        })
        .detach();
    }

    pub(crate) fn sound_center(&self) -> (f32, f32) {
        self.sound.center
    }

    pub(crate) fn set_sound_mode(&mut self, mode: SoundMode, cx: &mut Context<Self>) {
        if self.sound.mode == mode {
            return;
        }
        self.sound.mode = mode;
        self.sync_sound();
        cx.notify();
    }

    pub(super) fn set_muted(&mut self, muted: bool) {
        self.sound.muted = muted;
        self.sync_sound();
    }

    /// Does not wait for a frame, because a hidden stream draws none.
    pub(super) fn sync_sound(&self) {
        if let Some(stream) = &self.native_stream {
            let (position, muted) = self.sound.output();
            stream.set_audio_position(position);
            stream.set_audio_muted(muted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_silent_while_it_is_muted_or_another_one_is_selected() {
        use SoundMode::*;
        let left = AudioPosition::Left;
        for (mode, position, heard) in [
            (Single, AudioPosition::Direct, true),
            (Standard, AudioPosition::Direct, true),
            (Spatial(left), left, true),
            (Selected(true), AudioPosition::Direct, true),
            (Selected(false), AudioPosition::Direct, false),
        ] {
            for muted in [false, true] {
                let sound = ScreenSound {
                    mode,
                    muted,
                    ..Default::default()
                };
                assert_eq!(sound.output(), (position, muted || !heard), "{mode:?}");
            }
        }
    }
}
