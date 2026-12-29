use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

/// HEVC and AV1 encoders stop at 8192 pixels a side.
pub const SIDES: RangeInclusive<u16> = 256..=8192;
pub const FRAME_RATES: RangeInclusive<u16> = 1..=480;
/// In megabits per second. Automatic bitrates stop at the same ceiling.
pub const BITRATES: RangeInclusive<u16> = 1..=500;

/// Why a stream cannot be asked for with a typed value.
#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum OutOfRange {
    #[error("Each side can be from {} to {} pixels.", SIDES.start(), SIDES.end())]
    Side,
    #[error("Use even numbers. Video cannot be an odd number of pixels wide or tall.")]
    OddSide,
    #[error("The frame rate can be from {} to {} FPS.", FRAME_RATES.start(), FRAME_RATES.end())]
    FrameRate,
    #[error("The bitrate can be from {} to {} Mbps.", BITRATES.start(), BITRATES.end())]
    Bitrate,
}

pub fn check_resolution(width: u32, height: u32) -> Result<(u16, u16), OutOfRange> {
    let side = |pixels| within(&SIDES, pixels).ok_or(OutOfRange::Side);
    let (width, height) = (side(width)?, side(height)?);
    if width % 2 != 0 || height % 2 != 0 {
        return Err(OutOfRange::OddSide);
    }
    Ok((width, height))
}

pub fn check_frame_rate(fps: u32) -> Result<u16, OutOfRange> {
    within(&FRAME_RATES, fps).ok_or(OutOfRange::FrameRate)
}

pub fn check_bitrate(mbps: u32) -> Result<u16, OutOfRange> {
    within(&BITRATES, mbps).ok_or(OutOfRange::Bitrate)
}

fn within(range: &RangeInclusive<u16>, value: u32) -> Option<u16> {
    u16::try_from(value)
        .ok()
        .filter(|value| range.contains(value))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamSettings {
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub bitrate_mbps: u16,
    /// Maximum UDP payload size used by the native transport. Zero selects
    /// a size that fits the route to the host.
    #[serde(default = "default_packet_size")]
    pub packet_size: u16,
    /// Recalculate the default bitrate when resolution or frame rate changes.
    #[serde(default = "default_true")]
    pub auto_adjust_bitrate: bool,
    /// Request host-side game optimizations such as disabling desktop effects.
    #[serde(default = "default_true")]
    pub game_optimizations: bool,
    #[serde(default)]
    pub hdr: bool,
    /// Request YUV 4:4:4 profiles when the host advertises one.
    #[serde(default)]
    pub enable_yuv444: bool,
    #[serde(default)]
    pub codec: VideoCodec,
    /// Attempt hardware decoding first on builds with a native adapter.
    #[serde(default = "default_true")]
    pub hardware_acceleration: bool,
    #[serde(default)]
    pub audio: AudioConfiguration,
    #[serde(default = "default_true")]
    pub enable_gamepad: bool,
    #[serde(default = "default_true")]
    pub enable_keyboard: bool,
    /// Capture operating-system shortcuts such as Alt+Tab and Windows+Tab
    /// while a native stream is active.
    #[serde(default = "default_true")]
    pub system_shortcuts: bool,
    /// Keep F11 for the full screen of the client instead of sending it.
    #[serde(default = "default_true")]
    pub f11_fullscreen: bool,
    /// Keep the host's own speakers playing during a stream. Off by default,
    /// as in other Moonlight clients. Sunshine then captures a virtual output
    /// with the requested channel layout instead of the host's real device.
    #[serde(default, alias = "local_audio")]
    pub play_audio_on_host: bool,
    #[serde(default)]
    pub persist_gamepads: bool,
    /// Reverse vertical and horizontal scroll before sending it to the host.
    #[serde(default)]
    pub reverse_scroll: bool,
    /// Show the native stream performance overlay when available.
    #[serde(default)]
    pub show_stats: bool,
    /// Send absolute mouse positions instead of relative motion deltas.
    #[serde(default)]
    pub absolute_mouse_mode: bool,
    /// Capture the mouse while a stream fills the screen.
    #[serde(default)]
    pub capture_in_fullscreen: bool,
    /// Swap the host's left and right mouse buttons.
    #[serde(default)]
    pub swap_mouse_buttons: bool,
    /// Use Nintendo-style face-button ordering for gamepads.
    #[serde(default)]
    pub swap_face_buttons: bool,
    /// Allow holding the gamepad Start button to control the mouse.
    #[serde(default = "default_true")]
    pub gamepad_mouse: bool,
    /// Allow more than one physical gamepad to connect to the host.
    #[serde(default = "default_true")]
    pub multi_controller: bool,
    /// Allow background gamepad input when only one stream is open.
    #[serde(default)]
    pub background_gamepad: bool,
    /// Open each stream in its own player window instead of the shared view.
    #[serde(default)]
    pub separate_windows: bool,
    /// What is heard while several streams are open.
    #[serde(default, alias = "spatial_audio", deserialize_with = "sound_mix")]
    pub sound_mix: SoundMix,
    /// Exit Marslight when its last stream ends.
    #[serde(default, alias = "quit_after_stream")]
    pub exit_after_stream: bool,
    /// Quit the app on the host once the user has left its stream.
    #[serde(default)]
    pub quit_host_app: bool,
    /// Enter full screen when a stream starts, and leave it when it ends.
    #[serde(default)]
    pub start_fullscreen: bool,
    /// Prevent the local display from entering idle sleep during a stream.
    #[serde(default = "default_true")]
    pub keep_awake: bool,
}

/// Settings whose name in the profile has changed, with the one from before.
/// The field needs an alias as well.
pub(crate) const RENAMED: [(&str, &str); 3] = [
    ("local_audio", "play_audio_on_host"),
    ("spatial_audio", "sound_mix"),
    ("quit_after_stream", "exit_after_stream"),
];

fn default_true() -> bool {
    true
}

fn default_packet_size() -> u16 {
    // Automatic. `ffi` picks 1392 or 1024 bytes from the route to the host.
    0
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum VideoCodec {
    #[default]
    Auto,
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum AudioConfiguration {
    #[default]
    Stereo,
    Surround51,
    Surround71,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum SoundMix {
    /// Every stream on all speakers.
    #[default]
    All,
    /// Every stream on the speakers that match its place on the screen.
    Placed,
    /// Only the stream that has the input.
    Selected,
}

/// Earlier profiles had a switch between the first two.
fn sound_mix<'de, D: serde::Deserializer<'de>>(profile: D) -> Result<SoundMix, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Spatial(bool),
        Mix(SoundMix),
    }
    Ok(match Saved::deserialize(profile)? {
        Saved::Spatial(true) => SoundMix::Placed,
        Saved::Spatial(false) => SoundMix::All,
        Saved::Mix(mix) => mix,
    })
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_mbps: default_bitrate_mbps(1920, 1080, 60),
            packet_size: default_packet_size(),
            auto_adjust_bitrate: true,
            game_optimizations: true,
            hdr: false,
            enable_yuv444: false,
            codec: VideoCodec::Auto,
            hardware_acceleration: true,
            audio: AudioConfiguration::Stereo,
            enable_gamepad: true,
            enable_keyboard: true,
            system_shortcuts: true,
            f11_fullscreen: true,
            play_audio_on_host: false,
            persist_gamepads: false,
            reverse_scroll: false,
            show_stats: false,
            absolute_mouse_mode: false,
            capture_in_fullscreen: false,
            swap_mouse_buttons: false,
            swap_face_buttons: false,
            gamepad_mouse: true,
            multi_controller: true,
            background_gamepad: false,
            separate_windows: false,
            sound_mix: SoundMix::All,
            exit_after_stream: false,
            quit_host_app: false,
            start_fullscreen: false,
            keep_awake: true,
        }
    }
}

/// Returns Moonlight's resolution and frame-rate based default bitrate.
pub fn default_bitrate_mbps(width: u16, height: u16, fps: u16) -> u16 {
    default_bitrate_mbps_for_profile(width, height, fps, false)
}

/// The bitrate to ask the host for. An automatic bitrate was calculated for
/// the requested colour, so take back the 4:4:4 share if there is no 4:4:4.
pub fn negotiated_bitrate_mbps(settings: StreamSettings, yuv444: bool) -> u16 {
    let default = |yuv444| {
        default_bitrate_mbps_for_profile(settings.width, settings.height, settings.fps, yuv444)
    };
    if settings.auto_adjust_bitrate && !yuv444 && settings.bitrate_mbps == default(true) {
        default(false)
    } else {
        settings.bitrate_mbps
    }
}

/// Returns the default bitrate for a stream profile, including the extra
/// chroma bandwidth required by YUV 4:4:4.
pub fn default_bitrate_mbps_for_profile(width: u16, height: u16, fps: u16, yuv444: bool) -> u16 {
    let frame_rate_factor = if fps <= 60 {
        f32::from(fps)
    } else {
        (f32::from(fps) / 60.0).sqrt() * 60.0
    } / 30.0;
    let pixels = u32::from(width) * u32::from(height);
    let resolution_factor = [
        (640_u32 * 360, 1.0_f32),
        (854 * 480, 2.0),
        (1280 * 720, 5.0),
        (1920 * 1080, 10.0),
        (2560 * 1440, 20.0),
        (3840 * 2160, 40.0),
    ]
    .windows(2)
    .find_map(|entries| {
        let [(lower_pixels, lower_factor), (upper_pixels, upper_factor)] = entries else {
            unreachable!("resolution table windows always contain two entries");
        };
        (pixels <= *upper_pixels).then(|| {
            if pixels <= *lower_pixels {
                *lower_factor
            } else {
                let fraction =
                    (pixels - *lower_pixels) as f32 / (*upper_pixels - *lower_pixels) as f32;
                lower_factor + fraction * (upper_factor - lower_factor)
            }
        })
    })
    .unwrap_or(40.0);
    let chroma_factor = if yuv444 { 2.0 } else { 1.0 };
    (resolution_factor * frame_rate_factor * chroma_factor)
        .round()
        .clamp(f32::from(*BITRATES.start()), f32::from(*BITRATES.end())) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stream_is_heard_until_a_profile_says_otherwise() {
        let profile = "width = 1280\nheight = 720\nfps = 30\nbitrate_mbps = 8\n";
        let load = |extra: &str| toml::from_str::<StreamSettings>(&format!("{profile}{extra}\n"));
        assert_eq!(StreamSettings::default().sound_mix, SoundMix::All);
        assert_eq!(load("").unwrap().sound_mix, SoundMix::All);
        // Profiles with the earlier switch keep the choice they stored.
        for (saved, mix) in [
            ("spatial_audio = false", SoundMix::All),
            ("spatial_audio = true", SoundMix::Placed),
            ("sound_mix = \"Selected\"", SoundMix::Selected),
        ] {
            let settings = load(saved).unwrap();
            assert_eq!(settings.sound_mix, mix, "{saved}");
            let saved = toml::to_string(&settings).unwrap();
            assert!(saved.contains("sound_mix = ") && !saved.contains("spatial_audio"));
            assert_eq!(toml::from_str::<StreamSettings>(&saved).unwrap(), settings);
        }
        assert!(load("sound_mix = \"Loudest\"").is_err());
    }

    #[test]
    fn a_stream_is_asked_for_within_its_limits_and_the_answer_names_them() {
        assert_eq!(check_resolution(256, 8192), Ok((256, 8192)));
        for (width, height, error) in [
            (254, 720, "256 to 8192"),
            (1280, 8194, "256 to 8192"),
            (1280, 70_000, "256 to 8192"),
            (1367, 768, "even"),
            (1366, 769, "even"),
        ] {
            let refused = check_resolution(width, height).unwrap_err().to_string();
            assert!(refused.contains(error), "{width}x{height}: {refused}");
        }
        for (check, last, limits) in [
            (check_frame_rate as fn(u32) -> _, 480, "1 to 480 FPS"),
            (check_bitrate, 500, "1 to 500 Mbps"),
        ] {
            for value in [1, last] {
                assert_eq!(check(value).map(u32::from), Ok(value));
            }
            for value in [0, last + 1, 65_537] {
                let refused = check(value).unwrap_err().to_string();
                assert!(refused.contains(limits), "{value}: {refused}");
            }
        }
    }

    #[test]
    fn new_and_existing_profiles_use_one_window_unless_explicitly_configured() {
        assert!(!StreamSettings::default().separate_windows);
        let legacy = "width = 1280\nheight = 720\nfps = 30\nbitrate_mbps = 8\n";
        let settings: StreamSettings = toml::from_str(legacy).unwrap();
        assert!(!settings.separate_windows);
        let separate: StreamSettings =
            toml::from_str(&format!("{legacy}separate_windows = true\n")).unwrap();
        assert_eq!(
            separate,
            StreamSettings {
                separate_windows: true,
                ..settings
            }
        );
        for profile in [settings, separate] {
            let saved = toml::to_string(&profile).unwrap();
            assert_eq!(toml::from_str::<StreamSettings>(&saved).unwrap(), profile);
        }
    }

    #[test]
    fn the_host_stays_quiet_unless_a_profile_asks_for_its_speakers() {
        let profile = "width = 1280\nheight = 720\nfps = 30\nbitrate_mbps = 8\n";
        let load = |extra: &str| -> StreamSettings {
            toml::from_str(&format!("{profile}{extra}\n")).unwrap()
        };
        assert!(!StreamSettings::default().play_audio_on_host);
        assert!(!load("").play_audio_on_host);
        // Profiles saved before the rename keep the choice they stored.
        assert!(load("local_audio = true").play_audio_on_host);
        assert!(!load("local_audio = false").play_audio_on_host);
        let saved = toml::to_string(&load("local_audio = true")).unwrap();
        assert!(saved.contains("play_audio_on_host = true") && !saved.contains("local_audio"));
    }

    #[test]
    fn only_an_automatic_bitrate_shrinks_when_444_is_not_available() {
        for (automatic, stored, yuv444, expected) in [
            (true, 40, true, 40),
            (true, 40, false, 20),
            (true, 20, false, 20),
            // Someone picked these. 4:4:4 needing 40 as well is a coincidence.
            (false, 40, false, 40),
            (true, 35, false, 35),
        ] {
            let settings = StreamSettings {
                enable_yuv444: true,
                auto_adjust_bitrate: automatic,
                bitrate_mbps: stored,
                ..StreamSettings::default()
            };
            assert_eq!(
                negotiated_bitrate_mbps(settings, yuv444),
                expected,
                "{stored} Mbps, automatic {automatic}, 4:4:4 {yuv444}"
            );
        }
    }

    #[test]
    fn default_bitrate_scales_resolution_and_frame_rate() {
        assert_eq!(StreamSettings::default().bitrate_mbps, 20);
        assert_eq!(default_bitrate_mbps(1920, 1080, 60), 20);
        assert_eq!(default_bitrate_mbps_for_profile(1920, 1080, 60, true), 40);
        assert!(default_bitrate_mbps(3840, 2160, 60) > default_bitrate_mbps(1920, 1080, 60));
        assert!(default_bitrate_mbps(1920, 1080, 120) > default_bitrate_mbps(1920, 1080, 60));
    }
}
