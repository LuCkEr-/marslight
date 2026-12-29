//! The controls above the picture.

use super::Player;
use crate::{
    elements::{button, icon, muted, row},
    fullscreen::fullscreen_key,
    players,
    theme::SIDEBAR,
};
use gpui::{
    Context, MouseButton as GpuiMouseButton, MouseDownEvent, Window, div, img, prelude::*, px, rgb,
};
use gpui_kit::{IconName, Selectable, StyledExt, button::ButtonVariants};

const TOOLBAR_HEIGHT: f32 = 48.;

pub(super) fn toolbar_height(fullscreen: bool) -> f32 {
    if fullscreen { 0. } else { TOOLBAR_HEIGHT }
}

fn toolbar_hint(width: f32, local: bool, capture_hint: &'static str) -> Option<&'static str> {
    // Reserve room for the speaker, volume, statistics, full screen and disconnect
    // controls. The host name can truncate independently of the controls.
    match (width >= 960., local) {
        (true, false) => Some(capture_hint),
        (false, false) => None,
        (true, true) => Some("Local preview  ·  Input and audio off"),
        (false, true) => Some("Local preview"),
    }
}

/// Small tiles keep the mute button and leave the rest to the host name.
#[cfg(feature = "audio-output")]
fn volume_fits(width: f32) -> bool {
    width >= 640.
}

#[cfg(feature = "audio-output")]
struct AudioControl {
    id: &'static str,
    icon: &'static str,
    tooltip: &'static str,
}

#[cfg(feature = "audio-output")]
fn audio_control(local: Option<bool>, muted: bool, heard: bool) -> Option<AudioControl> {
    // A window can be visible before its native stream has been created.
    if local != Some(false) {
        return None;
    }
    Some(if muted {
        AudioControl {
            id: "player-unmute",
            icon: "volume-x",
            tooltip: "Unmute this stream",
        }
    } else if !heard {
        AudioControl {
            id: "player-select",
            icon: "volume",
            tooltip: "Only the selected stream is heard. Click to select this one.",
        }
    } else {
        AudioControl {
            id: "player-mute",
            icon: "volume-2",
            tooltip: "Mute this stream",
        }
    })
}

impl Player {
    pub(super) fn toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(self.viewport(window).width);
        let tools = row()
            .flex_none()
            .h(px(TOOLBAR_HEIGHT))
            .px_3()
            .bg(rgb(SIDEBAR))
            // The thumb of the volume keeps its press to itself, but whoever
            // turns the volume of a stream wants to hear it.
            .capture_any_mouse_down(cx.listener(|player, event: &MouseDownEvent, window, _| {
                if event.button == GpuiMouseButton::Left {
                    player.focus.focus(window);
                }
            }))
            .child(img(self.logo.clone()).size_6().flex_none())
            .child(self.stream_title(width));
        #[cfg(feature = "audio-output")]
        let tools = self.sound_controls(tools, width, cx);
        tools
            .child(
                button("player-stats")
                    .ghost()
                    .icon(icon("signal"))
                    .selected(self.show_native_stats)
                    .tooltip("Stream diagnostics · Network, decoder and playback")
                    .on_click(cx.listener(|player, _, window, cx| {
                        player.focus.focus(window);
                        player.show_native_stats = !player.show_native_stats;
                        cx.notify();
                    })),
            )
            .when(!self.in_board(), |tools| {
                tools.child(
                    button("fullscreen")
                        .ghost()
                        .icon(IconName::Maximize)
                        .tooltip(format!(
                            "Full screen · Press {} to exit",
                            fullscreen_key(self.settings.f11_fullscreen)
                        ))
                        .on_click(cx.listener(|player, _, window, cx| {
                            player.focus.focus(window);
                            player.toggle_fullscreen(window, cx);
                        })),
                )
            })
            .child(
                button("disconnect")
                    .outline()
                    .icon(icon("power"))
                    .label("Disconnect")
                    .tooltip(format!(
                        "{} (Ctrl + Alt + Shift + Q)",
                        players::disconnect_effect(&self.settings)
                    ))
                    .on_click(cx.listener(|player, _, _, cx| player.disconnect(cx))),
            )
    }

    /// The name of the host, which is also the handle to move its tile, and
    /// how to capture the mouse.
    fn stream_title(&self, width: f32) -> impl IntoElement {
        let capture_hint = match &self.pointer_capture {
            Some(capture) if capture.is_pending() => "Waiting for pointer capture…",
            Some(_) => "Ctrl + Alt + Shift + Z   Release mouse",
            None if self.capture_wish.waits_for_click(false) => {
                "Click the video to capture the mouse"
            }
            None => "Ctrl + Alt + Shift + Z   Capture mouse",
        };
        let local = self.native_stream.as_ref().is_some_and(|s| s.is_loopback());
        let name = self.host.name.clone();
        row()
            .flex_1()
            .min_w_0()
            .gap_3()
            .id("stream-title")
            .when(self.can_rearrange, |title| {
                title.cursor(gpui::CursorStyle::OpenHand).on_drag(
                    players::TileDrag(self.host.id, name.clone()),
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .max_w(px(238.))
                    .truncate()
                    .font_semibold()
                    .child(name),
            )
            .children(toolbar_hint(width, local, capture_hint).map(|text| muted(text).flex_none()))
    }

    #[cfg(feature = "audio-output")]
    fn sound_controls(&self, tools: gpui::Div, width: f32, cx: &mut Context<Self>) -> gpui::Div {
        let local = self.native_stream.as_ref().map(|s| s.is_loopback());
        let mode = self.sound.mode;
        let Some(control) = audio_control(local, self.sound.muted, mode.heard()) else {
            return tools;
        };
        let label = mode.label(
            self.in_board(),
            self.sound.muted,
            self.audio_notice.is_some(),
            self.sound.channels,
        );
        let name = if !self.in_board() && mode.spatial() && !self.sound.muted {
            "spatial-audio"
        } else {
            control.icon
        };
        let tooltip = if label == Some("Stereo") {
            "Both speakers play this stream. Front and rear separation requires surround output. Click to mute."
        } else {
            control.tooltip
        };
        // The press already selects a quiet stream, and its release must not
        // mute it then. So this follows what the button showed at the press,
        // and each state has an ID of its own.
        let selects = !self.sound.muted && !mode.heard();
        let mute = button(control.id)
            .ghost()
            .icon(icon(name))
            .selected(self.sound.muted)
            .when_some(label, |button, label| button.label(label))
            .tooltip(tooltip)
            .on_click(cx.listener(move |player, _, window, cx| {
                player.focus.focus(window);
                if !selects {
                    player.set_muted(!player.sound.muted);
                }
                cx.notify();
            }));
        let slider = self.volume_slider().filter(|_| volume_fits(width));
        tools.child(mute).children(slider.map(|slider| {
            div()
                .flex_none()
                .w(px(72.))
                .mx_2()
                .when(self.sound.is_quiet(), |volume| volume.opacity(0.4))
                .child(slider)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "audio-output")]
    use crate::assets;

    #[test]
    fn compact_player_prioritizes_controls_over_the_capture_hint() {
        let capture = "Ctrl + Alt + Shift + Z   Release mouse";
        assert_eq!(toolbar_hint(480., false, capture), None);
        assert_eq!(toolbar_hint(640., false, capture), None);
        assert_eq!(toolbar_hint(1120., false, capture), Some(capture));
        assert_eq!(toolbar_hint(480., true, capture), Some("Local preview"));
        assert_eq!(
            toolbar_hint(1120., true, capture),
            Some("Local preview  ·  Input and audio off")
        );
    }

    #[cfg(feature = "audio-output")]
    #[test]
    fn the_volume_slider_leaves_room_for_controls_in_small_tiles() {
        assert!(!volume_fits(480.));
        assert!(volume_fits(640.) && volume_fits(1120.));
    }

    #[cfg(feature = "audio-output")]
    #[test]
    fn audio_control_requires_a_remote_stream_and_shows_its_current_state() {
        use gpui::AssetSource as _;

        for (muted, heard) in [(false, false), (false, true), (true, false), (true, true)] {
            assert!(audio_control(None, muted, heard).is_none());
            assert!(audio_control(Some(true), muted, heard).is_none());
        }
        let control = |muted, heard| audio_control(Some(false), muted, heard).unwrap();
        let states = [
            (control(false, true), "volume-2", "Mute this stream"),
            (control(true, true), "volume-x", "Unmute this stream"),
            // Selecting the stream would not bring back its sound.
            (control(true, false), "volume-x", "Unmute this stream"),
            (
                control(false, false),
                "volume",
                "Only the selected stream is heard. Click to select this one.",
            ),
        ];
        for (control, icon, tooltip) in &states {
            assert_eq!((control.icon, control.tooltip), (*icon, *tooltip));
            let picture = assets::Assets.load(&format!("icons/{icon}.svg"));
            assert!(picture.unwrap().is_some(), "{icon}");
        }
        // A press on a quiet stream selects it. Its release must not count as
        // a click on the button that is there by then.
        assert_ne!(states[0].0.id, states[3].0.id);
    }
}
