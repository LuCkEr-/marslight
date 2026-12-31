//! The values Preferences offers for each stream setting. Menus carry the
//! value itself, so nothing is ever parsed back out of a label.

use crate::supported::playable;
use gpui::Window;
use gpui_kit::dropdown::DropdownItem;
use marslight::{
    config::Updates,
    protocol::{AudioConfiguration, FRAME_RATES, SIDES, SoundMix, VideoCodec},
};

pub(super) type Resolution = (u16, u16);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Pick<T> {
    Value(T),
    Custom,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Choice<T> {
    label: gpui::SharedString,
    pub(super) pick: Pick<T>,
}

impl<T> Choice<T> {
    fn new(value: T, label: impl Into<gpui::SharedString>) -> Self {
        Self {
            label: label.into(),
            pick: Pick::Value(value),
        }
    }

    fn custom() -> Self {
        Self {
            label: "Custom…".into(),
            pick: Pick::Custom,
        }
    }
}

impl<T: Clone> DropdownItem for Choice<T> {
    type Value = Pick<T>;

    fn title(&self) -> gpui::SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.pick
    }
}

/// The mode of the monitor showing the window, in terms a stream can request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Display {
    pub resolution: Option<Resolution>,
    pub frame_rate: Option<u16>,
}

impl Display {
    pub(super) fn of(window: &Window) -> Self {
        window.display_mode().map_or_else(Self::default, |mode| {
            Self::from_mode(
                mode.size.width.into(),
                mode.size.height.into(),
                mode.refresh_millihertz,
            )
        })
    }

    fn from_mode(width: i32, height: i32, millihertz: u32) -> Self {
        // Video encoders subsample color in pairs of pixels, so an odd edge
        // loses its last row or column.
        let side = |pixels: i32| {
            u16::try_from(pixels & !1)
                .ok()
                .filter(|side| SIDES.contains(side))
        };
        Self {
            resolution: side(width).zip(side(height)),
            frame_rate: nominal_rate(millihertz),
        }
    }
}

/// Many modes run slightly slow, and Windows cuts off the fraction: a 59.94 Hz
/// mode is reported as 59. Offer the rate the panel is sold as.
fn nominal_rate(millihertz: u32) -> Option<u16> {
    const SOLD: [u16; 28] = [
        24, 30, 48, 50, 60, 72, 75, 85, 90, 100, 120, 144, 160, 165, 170, 175, 180, 200, 240, 260,
        270, 280, 300, 320, 360, 390, 400, 480,
    ];
    let rounded = u16::try_from((millihertz + 500) / 1000).ok()?;
    let rate = if !SOLD.contains(&rounded) && SOLD.contains(&(rounded + 1)) {
        rounded + 1
    } else {
        rounded
    };
    FRAME_RATES.contains(&rate).then_some(rate)
}

/// The display's own value first, then the common ones in order. The current
/// value is always present, wherever it came from.
fn offer<T: Copy + PartialEq, K: Ord>(
    display: Option<T>,
    common: &[T],
    current: T,
    order: impl Fn(&T) -> K,
) -> Vec<T> {
    let mut values = common.to_vec();
    if !values.contains(&current) {
        values.push(current);
    }
    values.sort_by_key(order);
    values.retain(|value| Some(*value) != display);
    display.into_iter().chain(values).collect()
}

fn mark_display(label: String, is_display: bool) -> String {
    if is_display {
        format!("{label} (this display)")
    } else {
        label
    }
}

pub(super) fn resolutions(
    current: Resolution,
    display: Option<Resolution>,
) -> Vec<Choice<Resolution>> {
    const COMMON: [Resolution; 11] = [
        (1280, 720),
        (1280, 800),
        (1920, 1080),
        (1920, 1200),
        (2560, 1080),
        (2560, 1440),
        (2560, 1600),
        (3440, 1440),
        (3840, 1600),
        (5120, 1440),
        (3840, 2160),
    ];
    let pixels = |size: &Resolution| (u32::from(size.0) * u32::from(size.1), size.0);
    offer(display, &COMMON, current, pixels)
        .into_iter()
        .map(|size| {
            let label = format!("{} × {}", size.0, size.1);
            Choice::new(size, mark_display(label, Some(size) == display))
        })
        .chain([Choice::custom()])
        .collect()
}

pub(super) fn frame_rates(current: u16, display: Option<u16>) -> Vec<Choice<u16>> {
    offer(
        display,
        &[30, 60, 90, 120, 144, 165, 240],
        current,
        |rate| *rate,
    )
    .into_iter()
    .map(|rate| {
        Choice::new(
            rate,
            mark_display(format!("{rate} FPS"), Some(rate) == display),
        )
    })
    .chain([Choice::custom()])
    .collect()
}

pub(super) fn bitrates(current: u16) -> Vec<Choice<u16>> {
    offer(
        None,
        &[
            5, 10, 15, 20, 25, 30, 40, 50, 60, 80, 100, 120, 150, 200, 300, 500,
        ],
        current,
        |rate| *rate,
    )
    .into_iter()
    .map(|rate| Choice::new(rate, format!("{rate} Mbps")))
    .chain([Choice::custom()])
    .collect()
}

pub(super) fn packet_sizes(current: u16) -> Vec<Choice<u16>> {
    // Zero stands for automatic and sorts first.
    offer(None, &[0, 1024, 1200, 1392, 1450], current, |bytes| *bytes)
        .into_iter()
        .map(|bytes| {
            let label = if bytes == 0 {
                "Auto".to_owned()
            } else {
                format!("{bytes} bytes")
            };
            Choice::new(bytes, label)
        })
        .collect()
}

pub(super) fn codecs() -> Vec<Choice<VideoCodec>> {
    [
        VideoCodec::Auto,
        VideoCodec::H264,
        VideoCodec::Hevc,
        VideoCodec::Av1,
    ]
    .into_iter()
    .filter(|codec| playable(*codec))
    .map(|codec| Choice::new(codec, codec.label()))
    .collect()
}

pub(super) fn updates() -> Vec<Choice<Updates>> {
    vec![
        Choice::new(Updates::Automatic, "Install automatically"),
        Choice::new(Updates::Notify, "Only tell me"),
        Choice::new(Updates::Off, "Off"),
    ]
}

fn audio_label(audio: AudioConfiguration) -> &'static str {
    match audio {
        AudioConfiguration::Stereo => "Stereo",
        AudioConfiguration::Surround51 => "5.1 surround",
        AudioConfiguration::Surround71 => "7.1 surround",
    }
}

pub(super) fn audio_formats() -> Vec<Choice<AudioConfiguration>> {
    [
        AudioConfiguration::Stereo,
        AudioConfiguration::Surround51,
        AudioConfiguration::Surround71,
    ]
    .into_iter()
    .map(|audio| Choice::new(audio, audio_label(audio)))
    .collect()
}

pub(super) fn sound_mixes() -> Vec<Choice<SoundMix>> {
    vec![
        Choice::new(SoundMix::All, "All streams"),
        Choice::new(SoundMix::Placed, "All, placed around you"),
        Choice::new(SoundMix::Selected, "Only the selected stream"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values<T: Copy>(choices: &[Choice<T>]) -> Vec<T> {
        choices
            .iter()
            .filter_map(|choice| match choice.pick {
                Pick::Value(value) => Some(value),
                Pick::Custom => None,
            })
            .collect()
    }

    fn labels<T>(choices: &[Choice<T>]) -> Vec<&str> {
        choices.iter().map(|choice| choice.label.as_ref()).collect()
    }

    #[test]
    fn every_menu_lists_the_current_value_exactly_once() {
        for current in [(1280, 720), (3840, 2160), (1366, 768), (2256, 1504)] {
            for display in [None, Some((1920, 1080)), Some(current)] {
                let offered = values(&resolutions(current, display));
                assert_eq!(offered.iter().filter(|v| **v == current).count(), 1);
                assert_eq!(
                    offered.len(),
                    offered
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                );
            }
        }
        for current in [30, 60, 75, 240, 480] {
            for display in [None, Some(60), Some(75), Some(current)] {
                let offered = values(&frame_rates(current, display));
                assert_eq!(offered.iter().filter(|v| **v == current).count(), 1);
            }
        }
        // Automatic bitrates rarely match a preset.
        for current in [7, 20, 28, 57, 113, 226, 500] {
            let offered = values(&bitrates(current));
            assert_eq!(offered.iter().filter(|v| **v == current).count(), 1);
            assert!(offered.is_sorted());
        }
        for current in [0, 1024, 1392] {
            let offered = values(&packet_sizes(current));
            assert_eq!(offered.iter().filter(|v| **v == current).count(), 1);
        }
    }

    #[test]
    fn this_display_leads_the_menu_and_the_rest_stays_in_order() {
        let offered = resolutions((1920, 1080), Some((2560, 1440)));
        assert_eq!(
            labels(&offered)[..4],
            [
                "2560 × 1440 (this display)",
                "1280 × 720",
                "1280 × 800",
                "1920 × 1080"
            ]
        );
        assert_eq!(labels(&offered).last(), Some(&"Custom…"));
        let rest = values(&offered)[1..].to_vec();
        assert!(rest.is_sorted_by_key(|(w, h)| u32::from(*w) * u32::from(*h)));

        let offered = frame_rates(60, Some(165));
        assert_eq!(
            labels(&offered),
            [
                "165 FPS (this display)",
                "30 FPS",
                "60 FPS",
                "90 FPS",
                "120 FPS",
                "144 FPS",
                "240 FPS",
                "Custom…"
            ]
        );
    }

    #[test]
    fn an_unknown_display_adds_nothing_to_the_menus() {
        assert_eq!(resolutions((1920, 1080), None).len(), 12);
        assert_eq!(frame_rates(60, None).len(), 8);
        assert!(
            labels(&resolutions((1920, 1080), None))
                .iter()
                .all(|label| !label.contains("display"))
        );
    }

    #[test]
    fn display_modes_become_values_an_encoder_accepts() {
        for ((width, height, refresh), resolution, frame_rate) in [
            ((2560, 1440, 164_900), Some((2560, 1440)), Some(165)),
            // Windows truncates to whole hertz.
            ((3440, 1440, 143_000), Some((3440, 1440)), Some(144)),
            ((3840, 2160, 59_000), Some((3840, 2160)), Some(60)),
            ((3840, 2160, 59_940), Some((3840, 2160)), Some(60)),
            ((1920, 1080, 239_760), Some((1920, 1080)), Some(240)),
            ((1280, 800, 90_000), Some((1280, 800)), Some(90)),
            ((1366, 768, 60_000), Some((1366, 768)), Some(60)),
            // 74.97, 99.95 and 279.96 Hz panels, as Windows reports them.
            ((1920, 1080, 74_000), Some((1920, 1080)), Some(75)),
            ((3440, 1440, 99_000), Some((3440, 1440)), Some(100)),
            ((1920, 1080, 279_000), Some((1920, 1080)), Some(280)),
            // These are sold as they are.
            ((1920, 1080, 24_000), Some((1920, 1080)), Some(24)),
            ((2560, 1440, 144_000), Some((2560, 1440)), Some(144)),
            ((1920, 1080, 73_000), Some((1920, 1080)), Some(73)),
            // Fractional scaling and virtual machines can produce odd sizes.
            ((1707, 961, 75_000), Some((1706, 960)), Some(75)),
            // Virtual displays may not report a rate.
            ((1280, 840, 0), Some((1280, 840)), None),
            ((0, 0, 60_000), None, Some(60)),
            ((9600, 2160, 540_000), None, None),
        ] {
            assert_eq!(
                Display::from_mode(width, height, refresh),
                Display {
                    resolution,
                    frame_rate
                },
                "{width}x{height} at {refresh}"
            );
        }
    }
}
