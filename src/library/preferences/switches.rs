//! The preferences that are on or off.

use super::rows::setting_row;
use crate::{
    library::Library,
    supported::{advanced_color_available, full_chroma_available},
    theme::{FOCUS, SURFACE_RAISED},
};
use gpui::{AnyElement, Context, MouseButton, Window, prelude::*, px, rgb, transparent_black};
use gpui_kit::{Disableable, switch::Switch};
use marslight::{input::BACKGROUND_GAMEPAD_AVAILABLE, protocol::StreamSettings};

#[derive(Clone, Copy)]
pub(super) enum Toggle {
    AutoBitrate,
    #[cfg(hardware_decoder)]
    Hardware,
    Hdr,
    FullChroma,
    HostSound,
    Keyboard,
    SystemShortcuts,
    F11Fullscreen,
    CaptureInFullscreen,
    AbsoluteMouse,
    ReverseScroll,
    SwapMouse,
    Gamepad,
    GamepadMouse,
    MultipleGamepads,
    BackgroundGamepad,
    SwapButtons,
    PersistentGamepads,
    SeparateWindows,
    StartFullscreen,
    KeepAwake,
    Optimize,
    QuitHostApp,
    ExitAfterwards,
    Stats,
}

impl Toggle {
    fn field(self, settings: &mut StreamSettings) -> &mut bool {
        match self {
            Self::AutoBitrate => &mut settings.auto_adjust_bitrate,
            #[cfg(hardware_decoder)]
            Self::Hardware => &mut settings.hardware_acceleration,
            Self::Hdr => &mut settings.hdr,
            Self::FullChroma => &mut settings.enable_yuv444,
            Self::HostSound => &mut settings.play_audio_on_host,
            Self::Keyboard => &mut settings.enable_keyboard,
            Self::SystemShortcuts => &mut settings.system_shortcuts,
            Self::F11Fullscreen => &mut settings.f11_fullscreen,
            Self::CaptureInFullscreen => &mut settings.capture_in_fullscreen,
            Self::AbsoluteMouse => &mut settings.absolute_mouse_mode,
            Self::ReverseScroll => &mut settings.reverse_scroll,
            Self::SwapMouse => &mut settings.swap_mouse_buttons,
            Self::Gamepad => &mut settings.enable_gamepad,
            Self::GamepadMouse => &mut settings.gamepad_mouse,
            Self::MultipleGamepads => &mut settings.multi_controller,
            Self::BackgroundGamepad => &mut settings.background_gamepad,
            Self::SwapButtons => &mut settings.swap_face_buttons,
            Self::PersistentGamepads => &mut settings.persist_gamepads,
            Self::SeparateWindows => &mut settings.separate_windows,
            Self::StartFullscreen => &mut settings.start_fullscreen,
            Self::KeepAwake => &mut settings.keep_awake,
            Self::Optimize => &mut settings.game_optimizations,
            Self::QuitHostApp => &mut settings.quit_host_app,
            Self::ExitAfterwards => &mut settings.exit_after_stream,
            Self::Stats => &mut settings.show_stats,
        }
    }

    pub(super) fn enabled(self, settings: StreamSettings, streams: usize) -> bool {
        match self {
            Self::SeparateWindows => streams == 0,
            Self::Hdr => advanced_color_available(settings.codec),
            Self::FullChroma => full_chroma_available(&settings),
            Self::SystemShortcuts => settings.enable_keyboard,
            Self::Gamepad => cfg!(feature = "gamepad-input"),
            Self::BackgroundGamepad => {
                settings.enable_gamepad
                    && cfg!(feature = "gamepad-input")
                    && BACKGROUND_GAMEPAD_AVAILABLE
            }
            Self::GamepadMouse
            | Self::MultipleGamepads
            | Self::SwapButtons
            | Self::PersistentGamepads => {
                settings.enable_gamepad && cfg!(feature = "gamepad-input")
            }
            Self::Stats => cfg!(feature = "native-core"),
            _ => true,
        }
    }
}

impl Library {
    pub(super) fn switch_row(
        &self,
        key: Toggle,
        label: &'static str,
        hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut settings = self.settings;
        let enabled = key.enabled(settings, self.players.len());
        let checked = *key.field(&mut settings);
        // The Kit switch only answers the mouse, so the row takes the focus
        // and the click, and the switch just shows the state.
        let focus = window.use_keyed_state(label, cx, |_, cx| cx.focus_handle().tab_stop(true));
        let focus = focus.read(cx).clone();
        let row = setting_row(
            label,
            hint,
            enabled,
            Switch::new("switch").checked(checked).disabled(!enabled),
        );
        if !enabled {
            return row.into_any_element();
        }
        row.child(self.preferences.scroll.follow(&focus))
            .id(label)
            .track_focus(&focus)
            .w_auto()
            .mx(px(-9.))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(transparent_black())
            .hover(|row| row.bg(rgb(SURFACE_RAISED)))
            .focus(|row| row.border_color(rgb(FOCUS)))
            // Like the Kit buttons, a click leaves the focus where it was.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |library, _, _, cx| library.toggle(key, cx)))
            .into_any_element()
    }

    fn toggle(&mut self, key: Toggle, cx: &mut Context<Self>) {
        let mut settings = self.settings;
        if key.enabled(settings, self.players.len()) {
            let value = key.field(&mut settings);
            *value = !*value;
            self.apply_settings(settings);
            let custom = &mut self.preferences.custom;
            *custom = custom.filter(|field| field.editable(&self.settings));
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supported::compatible_settings;

    #[test]
    fn changing_window_mode_requires_every_stream_to_finish() {
        for separate_windows in [false, true] {
            let settings = StreamSettings {
                separate_windows,
                ..StreamSettings::default()
            };
            assert!(Toggle::SeparateWindows.enabled(settings, 0));
            for count in 1..=crate::players::LIMIT {
                assert!(!Toggle::SeparateWindows.enabled(settings, count));
                assert!(Toggle::KeepAwake.enabled(settings, count));
            }
        }
    }

    #[test]
    fn disabled_inputs_preserve_subordinate_choices() {
        let muted = StreamSettings {
            enable_keyboard: false,
            enable_gamepad: false,
            gamepad_mouse: true,
            system_shortcuts: true,
            ..StreamSettings::default()
        };
        assert!(!Toggle::SystemShortcuts.enabled(muted, 0));
        assert!(!Toggle::GamepadMouse.enabled(muted, 0));
        assert!(!Toggle::BackgroundGamepad.enabled(muted, 0));
        let listening = StreamSettings {
            enable_gamepad: true,
            ..muted
        };
        assert_eq!(
            Toggle::BackgroundGamepad.enabled(listening, 0),
            cfg!(all(feature = "gamepad-input", not(windows)))
        );
        assert!(Toggle::ReverseScroll.enabled(muted, 0));
        assert_eq!(compatible_settings(muted), muted);
    }

    #[test]
    fn switches_write_only_their_own_preference() {
        use Toggle::*;
        let original = StreamSettings::default();
        let baseline = toml::Value::try_from(original).unwrap();
        for (toggle, field) in [
            (AutoBitrate, "auto_adjust_bitrate"),
            #[cfg(hardware_decoder)]
            (Hardware, "hardware_acceleration"),
            (Hdr, "hdr"),
            (FullChroma, "enable_yuv444"),
            (HostSound, "play_audio_on_host"),
            (Keyboard, "enable_keyboard"),
            (SystemShortcuts, "system_shortcuts"),
            (F11Fullscreen, "f11_fullscreen"),
            (CaptureInFullscreen, "capture_in_fullscreen"),
            (AbsoluteMouse, "absolute_mouse_mode"),
            (ReverseScroll, "reverse_scroll"),
            (SwapMouse, "swap_mouse_buttons"),
            (Gamepad, "enable_gamepad"),
            (GamepadMouse, "gamepad_mouse"),
            (MultipleGamepads, "multi_controller"),
            (BackgroundGamepad, "background_gamepad"),
            (SwapButtons, "swap_face_buttons"),
            (PersistentGamepads, "persist_gamepads"),
            (SeparateWindows, "separate_windows"),
            (StartFullscreen, "start_fullscreen"),
            (KeepAwake, "keep_awake"),
            (Optimize, "game_optimizations"),
            (QuitHostApp, "quit_host_app"),
            (ExitAfterwards, "exit_after_stream"),
            (Stats, "show_stats"),
        ] {
            let mut changed = original;
            let value = toggle.field(&mut changed);
            *value = !*value;
            let mut expected = baseline.clone();
            expected[field] = toml::Value::Boolean(!baseline[field].as_bool().unwrap());
            assert_eq!(toml::Value::try_from(changed).unwrap(), expected, "{field}");
        }
    }
}
