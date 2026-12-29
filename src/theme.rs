//! The palette and the component theme built from it.

use gpui::{App, rgb};
use gpui_kit::scroll::ScrollbarShow;

pub(super) const BACKGROUND: u32 = 0x121216;
pub(super) const SIDEBAR: u32 = 0x19191e;
pub(super) const SURFACE: u32 = 0x202026;
pub(super) const SURFACE_RAISED: u32 = 0x2a292f;
pub(super) const BORDER: u32 = 0x36353d;
pub(super) const TEXT: u32 = 0xfff8f2;
pub(super) const MUTED: u32 = 0xafabb4;
pub(super) const ACCENT: u32 = 0x83dfba;
pub(super) const ACCENT_DARK: u32 = 0x193a32;
pub(super) const PRIMARY: u32 = 0xff916d;
const PRIMARY_DARK: u32 = 0x4b2d2b;
pub(super) const WARNING: u32 = 0xf2b66d;
pub(super) const DANGER: u32 = 0xe26670;
const INFO: u32 = 0x87b8ff;
/// Distinct from the accent, which already marks the running app, the active
/// tab and the main action.
pub(super) const FOCUS: u32 = TEXT;

pub(super) fn configure_theme(cx: &mut App) {
    // The Kit starts in the light or dark mode of the desktop. Marslight is
    // dark everywhere, so any color it leaves alone has to be a dark one.
    gpui_kit::Theme::change(gpui_kit::ThemeMode::Dark, None, cx);
    let theme = gpui_kit::Theme::global_mut(cx);
    paint(&mut theme.colors);
    theme.scrollbar_show = ScrollbarShow::Always;
}

fn paint(colors: &mut gpui_kit::ThemeColor) {
    colors.background = rgb(BACKGROUND).into();
    colors.foreground = rgb(TEXT).into();
    colors.muted_foreground = rgb(MUTED).into();
    // The background of a text field that cannot be edited right now.
    colors.muted = rgb(SURFACE_RAISED).into();
    colors.caret = rgb(TEXT).into();
    colors.border = rgb(BORDER).into();
    colors.popover = rgb(SURFACE_RAISED).into();
    colors.popover_foreground = rgb(TEXT).into();
    colors.input = rgb(BORDER).into();
    colors.tab_foreground = rgb(MUTED).into();
    colors.tab_active_foreground = rgb(TEXT).into();
    colors.switch = rgb(BORDER).into();
    colors.group_box = rgb(SURFACE).into();
    colors.group_box_foreground = rgb(TEXT).into();
    colors.sidebar = rgb(SIDEBAR).into();
    colors.sidebar_foreground = rgb(TEXT).into();
    colors.sidebar_border = rgb(BORDER).into();
    colors.sidebar_accent = rgb(PRIMARY_DARK).into();
    colors.sidebar_accent_foreground = rgb(TEXT).into();
    colors.sidebar_primary = rgb(ACCENT_DARK).into();
    colors.sidebar_primary_foreground = rgb(ACCENT).into();
    colors.list = rgb(SURFACE).into();
    colors.list_active = rgb(PRIMARY_DARK).into();
    colors.list_hover = rgb(SURFACE_RAISED).into();
    colors.list_active_border = rgb(PRIMARY).into();
    colors.primary = rgb(PRIMARY).into();
    colors.primary_hover = rgb(0xf08b70).into();
    colors.primary_active = rgb(0xc95f4a).into();
    colors.primary_foreground = rgb(0x1b1110).into();
    colors.secondary = rgb(SURFACE_RAISED).into();
    colors.secondary_hover = rgb(0x39343a).into();
    colors.secondary_active = rgb(0x453132).into();
    colors.secondary_foreground = rgb(TEXT).into();
    colors.accent = rgb(PRIMARY_DARK).into();
    colors.accent_foreground = rgb(PRIMARY).into();
    colors.success = rgb(ACCENT_DARK).into();
    colors.success_hover = rgb(0x1c5b56).into();
    colors.success_active = rgb(0x24746d).into();
    colors.success_foreground = rgb(ACCENT).into();
    colors.warning = rgb(0x4d351f).into();
    colors.warning_hover = rgb(0x694727).into();
    colors.warning_active = rgb(0x82582f).into();
    colors.warning_foreground = rgb(WARNING).into();
    colors.danger = rgb(0x4a2027).into();
    colors.danger_hover = rgb(0x642c35).into();
    colors.danger_active = rgb(0x7d3540).into();
    // The danger color itself is too dark to read on its own shades.
    colors.danger_foreground = rgb(0xffb3b8).into();
    colors.info = rgb(0x1f3658).into();
    colors.info_hover = rgb(0x294a77).into();
    colors.info_active = rgb(0x315b91).into();
    colors.info_foreground = rgb(INFO).into();
    colors.ring = rgb(FOCUS).into();
    colors.chart_1 = rgb(ACCENT).into();
    colors.chart_2 = rgb(PRIMARY).into();
    colors.chart_3 = rgb(WARNING).into();
    colors.chart_4 = rgb(INFO).into();
    colors.title_bar = rgb(SIDEBAR).into();
    colors.scrollbar = rgb(SIDEBAR).into();
    colors.scrollbar_thumb = rgb(0x596273).into();
    colors.scrollbar_thumb_hover = rgb(PRIMARY).into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Hsla, Rgba};

    /// The contrast ratio that WCAG defines for two opaque colors.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let luminance = |color: Hsla| {
            let Rgba { r, g, b, a } = color.into();
            assert_eq!(a, 1.);
            let linear = |part: f32| match part {
                part if part <= 0.040_45 => part / 12.92,
                part => ((part + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_stays_readable_whichever_palette_the_kit_started_with() {
        for base in [gpui_kit::ThemeColor::light(), gpui_kit::ThemeColor::dark()] {
            let mut colors = *base;
            paint(&mut colors);
            let c = &colors;
            for (name, text, surfaces) in [
                ("caret", c.caret, vec![c.background]),
                ("text", c.foreground, vec![c.background, c.muted]),
                ("menu", c.popover_foreground, vec![c.popover]),
                (
                    "hint",
                    c.muted_foreground,
                    vec![c.background, c.group_box, c.sidebar, c.popover],
                ),
                (
                    "main button",
                    c.primary_foreground,
                    vec![c.primary, c.primary_hover, c.primary_active],
                ),
                (
                    "button",
                    c.secondary_foreground,
                    vec![c.secondary, c.secondary_hover, c.secondary_active],
                ),
                (
                    "destructive button",
                    c.danger_foreground,
                    vec![c.danger, c.danger_hover, c.danger_active],
                ),
                ("live tag", c.success_foreground, vec![c.success]),
                ("warning tag", c.warning_foreground, vec![c.warning]),
            ] {
                for surface in surfaces {
                    let ratio = contrast(text, surface);
                    assert!(ratio >= 4.5, "{name} has a contrast of {ratio:.2}");
                }
            }
        }
    }
}
