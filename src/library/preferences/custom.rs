//! Typing a value that the menu does not offer.

use super::{options::Resolution, rows::setting_row_in_colors};
use crate::{
    elements::{button, row},
    library::Library,
    theme::{MUTED, TEXT, WARNING},
};
use gpui::{AnyElement, Context, Focusable, KeyDownEvent, Window, div, prelude::*, px};
use gpui_kit::{button::ButtonVariants, input::TextInput};
use marslight::protocol::{
    BITRATES, FRAME_RATES, StreamSettings, check_bitrate, check_frame_rate, check_resolution,
};

/// A setting that also accepts a typed value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CustomField {
    Resolution,
    FrameRate,
    Bitrate,
}

impl CustomField {
    fn label(self) -> &'static str {
        match self {
            Self::Resolution => "Custom resolution",
            Self::FrameRate => "Custom frame rate",
            Self::Bitrate => "Custom bitrate",
        }
    }

    fn hint(self) -> String {
        let (unit, range) = match self {
            Self::Resolution => return "Width and height in pixels, such as 2560 × 1080.".into(),
            Self::FrameRate => ("Frames", FRAME_RATES),
            Self::Bitrate => ("Megabits", BITRATES),
        };
        format!(
            "{unit} per second, from {} to {}.",
            range.start(),
            range.end()
        )
    }

    /// Automatic bitrate leaves nothing to type.
    pub(super) fn editable(self, settings: &StreamSettings) -> bool {
        self != Self::Bitrate || !settings.auto_adjust_bitrate
    }

    /// The current setting as the editor's starting text.
    fn text(self, settings: &StreamSettings) -> String {
        match self {
            Self::Resolution => format!("{} × {}", settings.width, settings.height),
            Self::FrameRate => settings.fps.to_string(),
            Self::Bitrate => settings.bitrate_mbps.to_string(),
        }
    }

    /// Write the typed value into `settings`, or say what to type instead.
    fn apply(self, text: &str, settings: &mut StreamSettings) -> Result<(), String> {
        match self {
            Self::Resolution => {
                (settings.width, settings.height) = parse_resolution(text)?;
            }
            Self::FrameRate => {
                settings.fps =
                    check_frame_rate(parse_number(text)?).map_err(|error| error.to_string())?;
            }
            Self::Bitrate => {
                settings.bitrate_mbps =
                    check_bitrate(parse_number(text)?).map_err(|error| error.to_string())?;
                settings.auto_adjust_bitrate = false;
            }
        }
        Ok(())
    }
}

fn parse_number(text: &str) -> Result<u32, String> {
    // Accept the unit people see in the menu, such as "75 FPS".
    text.trim()
        .trim_end_matches(|c: char| c.is_alphabetic() || c.is_whitespace())
        .parse()
        .map_err(|_| "Enter a whole number, such as 75.".into())
}

fn parse_resolution(text: &str) -> Result<Resolution, String> {
    let sides: Vec<_> = text
        .split(|c: char| matches!(c, 'x' | 'X' | '×') || c.is_whitespace())
        .filter(|side| !side.is_empty())
        .map(str::parse::<u32>)
        .collect();
    let [Ok(width), Ok(height)] = sides[..] else {
        return Err("Enter a width and a height, such as 2560 × 1080.".into());
    };
    check_resolution(width, height).map_err(|error| error.to_string())
}

impl Library {
    pub(super) fn edit_custom(
        &mut self,
        field: CustomField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = field.text(&self.settings);
        self.preferences.custom = Some(field);
        self.preferences.custom_error = None;
        self.preferences.custom_input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn close_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(field) = self.preferences.custom.take() {
            self.preferences.menus.focus(field, window);
            cx.notify();
        }
    }

    pub(super) fn apply_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.preferences.custom else {
            return;
        };
        let text = self.preferences.custom_input.read(cx).value();
        let mut settings = self.settings;
        match field.apply(&text, &mut settings) {
            Ok(()) => {
                self.apply_settings(settings);
                self.close_custom(window, cx);
            }
            Err(error) => {
                self.preferences.custom_error = Some(error);
                cx.notify();
            }
        }
    }

    /// A row to type a value the menu does not offer, shown under that menu.
    pub(super) fn custom_row(
        &self,
        field: CustomField,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.preferences.custom != Some(field) {
            return None;
        }
        let error = self.preferences.custom_error.clone();
        let controls =
            row()
                .child(
                    div()
                        .w(px(140.))
                        .child(TextInput::new(&self.preferences.custom_input).w_full()),
                )
                .child(button("apply-custom").primary().label("Apply").on_click(
                    cx.listener(|library, _, window, cx| library.apply_custom(window, cx)),
                ))
                .child(button("cancel-custom").ghost().label("Cancel").on_click(
                    cx.listener(|library, _, window, cx| library.close_custom(window, cx)),
                ));
        let input = self.preferences.custom_input.focus_handle(cx);
        let (hint, color) = error.map_or_else(|| (field.hint(), MUTED), |error| (error, WARNING));
        Some(
            setting_row_in_colors(field.label(), TEXT, hint, color, controls)
                .child(self.preferences.scroll.follow(&input))
                // Escape closes the editor before it leaves the page.
                .on_key_down(cx.listener(|library, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        library.close_custom(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_resolutions_are_read_the_way_people_write_them() {
        for text in ["2560x1080", " 2560 X 1080 ", "2560 × 1080", "2560 1080"] {
            assert_eq!(parse_resolution(text), Ok((2560, 1080)), "{text}");
        }
        for (text, reason) in [
            ("", "Enter a width"),
            ("1080p", "Enter a width"),
            ("2560", "Enter a width"),
            ("2560x1080x60", "Enter a width"),
            ("99999x1080", "Each side"),
            ("2560x-1080", "Enter a width"),
            ("2561x1080", "Use even numbers"),
            ("2560x1081", "Use even numbers"),
            ("100x100", "Each side"),
            ("8194x1080", "Each side"),
        ] {
            let error = parse_resolution(text).unwrap_err();
            assert!(error.starts_with(reason), "{text}: {error}");
        }
    }

    #[test]
    fn a_rejected_custom_value_changes_no_setting() {
        let original = StreamSettings::default();
        for (field, text) in [
            (CustomField::Resolution, "1921 × 1080"),
            (CustomField::FrameRate, "0"),
            (CustomField::FrameRate, "481"),
            (CustomField::FrameRate, "59.94"),
            (CustomField::Bitrate, "501"),
            (CustomField::Bitrate, "fast"),
        ] {
            let mut settings = original;
            assert!(field.apply(text, &mut settings).is_err(), "{text}");
            assert_eq!(settings, original, "{text}");
        }
    }

    #[test]
    fn the_command_line_refuses_what_preferences_refuse_and_says_the_same() {
        let command_line = |field: CustomField, value: &str| {
            let option = match field {
                CustomField::Resolution => "--resolution",
                CustomField::FrameRate => "--fps",
                CustomField::Bitrate => "--bitrate",
            };
            marslight::cli::parse_args(["marslight", "stream", "pc", "Desktop", option, value])
                .map(|_| ())
                .map_err(|error| error.to_string())
        };
        // The command line reads a bitrate in kilobits.
        for (field, typed, option) in [
            (CustomField::Resolution, "1367x769", "1367x769"),
            (CustomField::Resolution, "1920x1081", "1920x1081"),
            (CustomField::Resolution, "1x1", "1x1"),
            (CustomField::Resolution, "0x720", "0x720"),
            (CustomField::Resolution, "8194x4320", "8194x4320"),
            (CustomField::Resolution, "99999x1080", "99999x1080"),
            (CustomField::FrameRate, "0", "0"),
            (CustomField::FrameRate, "481", "481"),
            (CustomField::FrameRate, "99999", "99999"),
            (CustomField::Bitrate, "0", "0"),
            (CustomField::Bitrate, "501", "500001"),
            (CustomField::Bitrate, "60000", "60000000"),
        ] {
            let mut settings = StreamSettings::default();
            let reason = field.apply(typed, &mut settings).unwrap_err();
            let refused = command_line(field, option).unwrap_err();
            assert!(refused.ends_with(&reason), "{refused}\n{reason}");
        }
        for (field, typed, option) in [
            (CustomField::Resolution, "256x8192", "256x8192"),
            (CustomField::FrameRate, "480", "480"),
            (CustomField::Bitrate, "500", "500000"),
        ] {
            let mut settings = StreamSettings::default();
            assert_eq!(field.apply(typed, &mut settings), Ok(()));
            assert_eq!(command_line(field, option), Ok(()));
        }
    }

    #[test]
    fn automatic_bitrate_leaves_nothing_to_type() {
        let mut settings = StreamSettings {
            auto_adjust_bitrate: false,
            ..StreamSettings::default()
        };
        assert!(CustomField::Bitrate.editable(&settings));
        settings.auto_adjust_bitrate = true;
        assert!(!CustomField::Bitrate.editable(&settings));
        assert!(CustomField::Resolution.editable(&settings));
        assert!(CustomField::FrameRate.editable(&settings));
    }

    #[test]
    fn custom_values_reach_their_own_setting_and_start_from_it() {
        let original = StreamSettings::default();
        for field in [
            CustomField::Resolution,
            CustomField::FrameRate,
            CustomField::Bitrate,
        ] {
            let mut settings = StreamSettings {
                auto_adjust_bitrate: false,
                ..original
            };
            let before = settings;
            field.apply(&field.text(&before), &mut settings).unwrap();
            assert_eq!(settings, before);
        }
        let mut settings = original;
        CustomField::FrameRate
            .apply("75 FPS", &mut settings)
            .unwrap();
        CustomField::Bitrate
            .apply("85 Mbps", &mut settings)
            .unwrap();
        assert_eq!((settings.fps, settings.bitrate_mbps), (75, 85));
        // Typing a bitrate is a request to keep it.
        assert!(!settings.auto_adjust_bitrate);
    }
}
