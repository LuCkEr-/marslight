//! Choose the device layout once, so tiles can move between speakers without
//! restarting playback. These checks happen on the device-opening worker.

#[cfg(any(test, windows))]
use super::AudioOutputError;
#[cfg(any(test, target_os = "linux"))]
use cpal::BufferSize;
use cpal::StreamConfig;

#[cfg(any(test, windows))]
pub(super) const WASAPI_ENDPOINT: &str = "MARSLIGHT_WASAPI_ENDPOINT";

/// Only an absent override opts into default-device routing. MMDevice IDs
/// are opaque, so do not strip a prefix, trim, or try a display-name match.
#[cfg(any(test, windows))]
pub(super) fn select_wasapi_device<T>(
    requested: Option<&std::ffi::OsStr>,
    default: Option<T>,
    find: impl FnOnce(&str) -> Result<Option<T>, AudioOutputError>,
) -> Result<T, AudioOutputError> {
    let Some(value) = requested else {
        return default.ok_or(AudioOutputError::NoDevice);
    };
    let id = value
        .to_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            AudioOutputError::DeviceConfig(format!(
                "{WASAPI_ENDPOINT} requires a Windows audio endpoint ID"
            ))
        })?;
    find(id)?.ok_or_else(|| {
        AudioOutputError::NoEndpoint(format!(
            "No active output matches {WASAPI_ENDPOINT}. Check the endpoint ID or reconnect the device."
        ))
    })
}

/// WASAPI uses ascending speaker-mask bit order. CPAL returns only a
/// channel count, which cannot distinguish e.g. quad from 3.1. Shared
/// mode has AUTOCONVERTPCM, so request stereo for every unknown order.
#[cfg(any(test, windows))]
fn wasapi_config(config: StreamConfig, probe: impl FnOnce() -> Option<(u16, u32)>) -> StreamConfig {
    const REAR_QUAD: u32 = 0x33; // FL FR RL RR
    const SIDE_QUAD: u32 = 0x603; // FL FR SL SR
    const REAR_51: u32 = 0x3f; // FL FR FC LFE RL RR
    const SIDE_51: u32 = 0x60f; // FL FR FC LFE SL SR
    const SURROUND_71: u32 = 0x63f; // FL FR FC LFE RL RR SL SR
    if config.channels <= 2 {
        return config;
    }
    if config.channels <= 8
        && let Some((channels, mask)) = probe()
        && channels == config.channels
        && matches!(
            (channels, mask),
            (4, REAR_QUAD | SIDE_QUAD) | (6, REAR_51 | SIDE_51) | (8, SURROUND_71)
        )
    {
        return config;
    }
    StreamConfig {
        channels: 2,
        ..config
    }
}

/// Shared mode converts from any rate, and Windows filters better than a
/// low-latency client should. So send the stream's own rate instead of the
/// mix rate. CPAL sends no speaker positions, though, and nothing shows that
/// the converter keeps the order of surround channels without them. Those
/// keep the mix rate and use our own resampler.
#[cfg(any(test, windows))]
pub(super) fn converted_rate(config: StreamConfig, sample_rate: u32) -> StreamConfig {
    if config.channels <= 2 {
        StreamConfig {
            sample_rate,
            ..config
        }
    } else {
        config
    }
}

/// CPAL activates the default client before it registers for default-device
/// changes. Only publish the new stream if the endpoint we probed is still
/// current after registration. No samples have been enqueued at this point.
#[cfg(any(test, windows))]
pub(super) fn open_wasapi<Id: Eq, T>(
    config: StreamConfig,
    probe: impl FnOnce() -> Option<(Id, u16, u32)>,
    open: impl FnOnce(StreamConfig) -> Result<T, AudioOutputError>,
    current_id: impl FnOnce() -> Option<Id>,
) -> Result<T, AudioOutputError> {
    let mut expected = None;
    let selected = wasapi_config(config, || {
        let (id, channels, mask) = probe()?;
        expected = Some(id);
        Some((channels, mask))
    });
    let playback = open(selected)?;
    if expected.is_some() && current_id() != expected {
        return Err(AudioOutputError::Stream(
            "The Windows default audio output changed while opening playback.".into(),
        ));
    }
    Ok(playback)
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn pulse_config(rate: u32, source: u16, sink: Option<u16>) -> StreamConfig {
    // CPAL's Pulse backend uses FL FR [FC LFE] RL RR [SL SR]. Pulse maps
    // these named positions onto the sink's native order. For an unusual
    // sink, retain the original server-managed stream layout.
    StreamConfig {
        sample_rate: rate,
        channels: match sink {
            Some(count @ (1 | 2 | 4 | 6 | 8)) => count,
            _ => source,
        },
        buffer_size: BufferSize::Fixed(super::pulse_period(rate)),
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AlsaLayout {
    Unspecified,
    Fixed(u16, bool),
    StereoOnly,
    Unsupported,
}

#[cfg(target_os = "linux")]
impl AlsaLayout {
    pub(super) fn preferred(
        self,
        source: u16,
        alsa_order: bool,
    ) -> Result<(u16, bool), super::AudioOutputError> {
        match self {
            Self::Unspecified => Ok((source, alsa_order)),
            Self::Fixed(channels, order) => Ok((channels, order)),
            Self::StereoOnly => Ok((2, true)),
            Self::Unsupported => Err(super::AudioOutputError::DeviceConfig(
                "Unsupported ALSA speaker layout. Select a stereo or standard surround output."
                    .into(),
            )),
        }
    }

    pub(super) fn fallback(self, config: StreamConfig) -> StreamConfig {
        // CPAL reports a channel count without the speaker order. A retry
        // at the device rate or format must respect the same map as before.
        let channels = match self {
            Self::StereoOnly => 2,
            Self::Fixed(count, _) if config.channels > 2 => count,
            _ => config.channels,
        };
        StreamConfig { channels, ..config }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn alsa_map(map: &alsa::pcm::Chmap) -> AlsaLayout {
    use AlsaLayout::{Fixed, StereoOnly, Unsupported};
    use std::fmt::Write;
    // alsa 0.11's Vec<ChmapPosition> conversion unwraps vendor-specific
    // positions. snd_pcm_chmap_print instead returns the standard ALSA
    // position identifiers and lets us reject unknown or flagged speakers.
    let mut names = String::new();
    if write!(names, "{map}").is_err() {
        return Unsupported;
    }
    match names.trim() {
        "MONO" | "FC" => Fixed(1, true),
        "FL FR" => Fixed(2, true),
        "FL FR RL RR" | "FL FR SL SR" => Fixed(4, true),
        "FL FR RL RR FC LFE" | "FL FR SL SR FC LFE" => Fixed(6, true),
        "FL FR FC LFE RL RR" | "FL FR FC LFE SL SR" => Fixed(6, false),
        "FL FR RL RR FC LFE SL SR" => Fixed(8, true),
        "FL FR FC LFE RL RR SL SR" => Fixed(8, false),
        other if other.starts_with("FL FR ") => StereoOnly,
        _ => Unsupported,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn alsa_layout(device: &cpal::Device) -> Option<AlsaLayout> {
    use alsa::{Direction, PCM, pcm::ChmapType};
    use cpal::traits::DeviceTrait;
    let id = device.id().ok()?;
    if id.host() != cpal::HostId::Alsa || id.id() == "pulse" {
        return None;
    }
    // CPAL synthesizes a default from all supported formats, normally
    // preferring stereo. Instead ask for fixed maps once, nonblocking,
    // and close this handle before CPAL opens the actual stream. Multiple
    // possible layouts (e.g. HDMI) do not identify the attached speakers.
    let pcm = PCM::new(id.id(), Direction::Playback, true).ok()?;
    let mut maps = pcm.query_chmaps();
    let (ChmapType::Fixed, map) = maps.next()? else {
        return None;
    };
    if maps.next().is_some() {
        return None;
    }
    Some(alsa_map(&map))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn wasapi_unset_override_keeps_the_dynamic_default_without_enumerating() {
        let never = |_: &str| -> Result<Option<u8>, AudioOutputError> {
            panic!("unexpected endpoint search")
        };
        assert_eq!(select_wasapi_device(None, Some(7), never).unwrap(), 7);
        assert!(matches!(
            select_wasapi_device(None, None, never),
            Err(AudioOutputError::NoDevice)
        ));
    }

    #[test]
    fn wasapi_endpoint_override_retries_the_exact_output_without_default_fallback() {
        const ENDPOINT: &str = "{0.0.0.00000000}.{12345678-9abc-def0-1234-56789abcdef0}";
        for requested in [ENDPOINT, "Speakers", "wasapi:{bad}", "", "   ", "missing"] {
            for connected in [false, true] {
                let result = select_wasapi_device(Some(OsStr::new(requested)), Some(7), |id| {
                    Ok((connected && id == ENDPOINT).then_some(8))
                });
                if requested == ENDPOINT && connected {
                    assert_eq!(result.unwrap(), 8);
                } else {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("MARSLIGHT_WASAPI_ENDPOINT")
                    );
                }
            }
        }
        let pinned = select_wasapi_device(Some(OsStr::new(ENDPOINT)), None, |_| Ok(Some(8)));
        assert_eq!(pinned.unwrap(), 8);
    }

    #[cfg(windows)]
    #[test]
    fn wasapi_invalid_utf16_override_never_uses_default() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        let bad = OsString::from_wide(&[0xd800]);
        let result = select_wasapi_device(Some(&bad), Some(7), |_| panic!("unexpected lookup"));
        assert!(matches!(result, Err(AudioOutputError::DeviceConfig(_))));
    }

    fn config(channels: u16) -> StreamConfig {
        StreamConfig {
            channels,
            sample_rate: 44_100,
            buffer_size: BufferSize::Fixed(441),
        }
    }

    #[test]
    fn wasapi_resamples_mono_and_stereo_but_leaves_surround_at_the_mix_rate() {
        for (channels, rate) in [(1, 48_000), (2, 48_000), (4, 44_100), (8, 44_100)] {
            let chosen = converted_rate(config(channels), 48_000);
            assert_eq!(chosen.sample_rate, rate);
            assert_eq!(chosen.channels, channels);
            assert_eq!(chosen.buffer_size, config(channels).buffer_size);
        }
    }

    #[test]
    fn a_disconnected_wasapi_endpoint_counts_as_a_missing_device() {
        let missing = select_wasapi_device(Some(OsStr::new("gone")), Some(7), |_| Ok(None));
        assert_eq!(
            missing.unwrap_err().fault(),
            super::super::AudioFault::NoDevice
        );
    }

    #[test]
    fn wasapi_preserves_quad_rear_or_side_51_and_surround_71() {
        for (channels, mask) in [(4, 0x33), (4, 0x603), (6, 0x3f), (6, 0x60f), (8, 0x63f)] {
            let selected = wasapi_config(config(channels), || Some((channels, mask)));
            assert_eq!(selected, config(channels));
        }
    }

    #[test]
    fn wasapi_drops_a_newly_opened_stream_if_the_endpoint_changed_during_activation() {
        use std::{cell::Cell, rc::Rc};
        for current in [Some("quad"), None, Some("3.1")] {
            let opened = Cell::new(false);
            let stream = Rc::new(());
            // Both the original and replacement have four channels. Only
            // the endpoint identity distinguishes them after activation.
            let result = open_wasapi(
                config(4),
                || Some(("quad", 4, 0x33)),
                |selected| {
                    assert_eq!(selected, config(4));
                    opened.set(true);
                    Ok(stream.clone())
                },
                || {
                    assert!(opened.get(), "CPAL must have installed its monitor");
                    current
                },
            );
            if current == Some("quad") {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(AudioOutputError::Stream(_))));
                assert_eq!(Rc::strong_count(&stream), 1);
            }
        }
    }

    #[test]
    fn wasapi_does_not_read_endpoint_ids_for_stereo_or_failed_opens() {
        let unexpected_id = || -> Option<u32> { panic!("unexpected endpoint ID check") };
        let stereo = open_wasapi(
            config(2),
            || panic!("unexpected layout query"),
            Ok,
            unexpected_id,
        );
        assert_eq!(stereo.unwrap(), config(2));
        let unknown = open_wasapi(config(8), || None, Ok, unexpected_id);
        assert_eq!(unknown.unwrap(), config(2));
        let failed = open_wasapi(
            config(6),
            || Some((1, 6, 0x3f)),
            |_| Err::<(), _>(AudioOutputError::NoDevice),
            unexpected_id,
        );
        assert!(matches!(failed, Err(AudioOutputError::NoDevice)));
    }

    #[test]
    fn wasapi_never_assumes_rear_speakers_from_channel_count() {
        for (channels, mask) in [
            (3, 0x07),
            (4, 0x0f),  // 3.1, with center and LFE where quad has its rears
            (4, 0x107), // surround with a single back center
            (5, 0x37),
            (6, 0x00), // DIRECTOUT has no speaker assignments
            (6, 0xcf), // left/right of center instead of surrounds
            (7, 0x70f),
            (8, 0xff), // 7.1 wide
            (8, 0x63f | 0x800),
        ] {
            let selected = wasapi_config(config(channels), || Some((channels, mask)));
            assert_eq!(selected, config(2), "mask {mask:#x}");
        }
        for mix in [None, Some((4, 0x33)), Some((6, 0x63f)), Some((8, 0x3f))] {
            assert_eq!(wasapi_config(config(6), || mix), config(2));
        }
    }

    #[test]
    fn wasapi_does_not_probe_mono_stereo_or_oversized_endpoints() {
        for (channels, expected) in [(1, 1), (2, 2), (10, 2), (16, 2)] {
            assert_eq!(
                wasapi_config(config(channels), || panic!("unexpected endpoint probe")),
                config(expected)
            );
        }
    }
}
