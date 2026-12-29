//! Which stream settings this build can play.

use marslight::protocol::{StreamSettings, VideoCodec, default_bitrate_mbps_for_profile};

pub(super) fn playable(codec: VideoCodec) -> bool {
    match codec {
        VideoCodec::Auto => true,
        VideoCodec::H264 => cfg!(feature = "software-video"),
        VideoCodec::Hevc => cfg!(feature = "software-hevc"),
        VideoCodec::Av1 => cfg!(feature = "software-av1"),
    }
}

pub(super) fn advanced_color_available(codec: VideoCodec) -> bool {
    match codec {
        VideoCodec::H264 => false,
        VideoCodec::Auto => playable(VideoCodec::Hevc) || playable(VideoCodec::Av1),
        _ => playable(codec),
    }
}

/// The software decoder for AV1 reads 4:4:4 pictures, the one for HEVC does
/// not. Whether this GPU can is known once a stream starts.
pub(super) fn full_chroma_available(settings: &StreamSettings) -> bool {
    match settings.codec {
        VideoCodec::Auto => playable(VideoCodec::Av1) || hevc_full_chroma(settings),
        VideoCodec::Hevc => hevc_full_chroma(settings),
        codec => codec == VideoCodec::Av1 && playable(codec),
    }
}

pub(super) fn hevc_full_chroma(settings: &StreamSettings) -> bool {
    cfg!(marslight_ffmpeg) && settings.hardware_acceleration && playable(VideoCodec::Hevc)
}

/// Settings from a file or the command line can name a codec that this build
/// does not have.
pub(super) fn supported_settings(mut settings: StreamSettings) -> StreamSettings {
    if !playable(settings.codec) {
        settings.codec = VideoCodec::Auto;
    }
    compatible_settings(settings)
}

/// Drop color options that the chosen codec cannot carry here. Apply this at
/// load and on codec changes, before the profile's automatic bitrate is
/// calculated or persisted.
pub(super) fn compatible_settings(mut settings: StreamSettings) -> StreamSettings {
    settings.hdr &= advanced_color_available(settings.codec);
    if settings.enable_yuv444 && !full_chroma_available(&settings) {
        settings.enable_yuv444 = false;
        if settings.auto_adjust_bitrate {
            settings.bitrate_mbps = default_bitrate_mbps_for_profile(
                settings.width,
                settings.height,
                settings.fps,
                false,
            );
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_never_requests_an_unplayable_colour_profile() {
        let profile = StreamSettings {
            codec: VideoCodec::H264,
            hdr: true,
            enable_yuv444: true,
            enable_keyboard: false,
            ..StreamSettings::default()
        };
        let compatible = compatible_settings(profile);
        assert_eq!(
            compatible,
            StreamSettings {
                hdr: false,
                enable_yuv444: false,
                ..profile
            }
        );
        assert!(!advanced_color_available(compatible.codec));
        if playable(VideoCodec::Av1) {
            let auto = StreamSettings {
                codec: VideoCodec::Auto,
                ..profile
            };
            assert_eq!(compatible_settings(auto), auto);
        }
    }

    #[test]
    fn hevc_offers_444_only_where_a_gpu_can_decode_it() {
        let profile = StreamSettings {
            codec: VideoCodec::Hevc,
            hdr: true,
            enable_yuv444: true,
            auto_adjust_bitrate: true,
            bitrate_mbps: 40,
            ..StreamSettings::default()
        };
        for hardware_acceleration in [true, false] {
            let compatible = compatible_settings(StreamSettings {
                hardware_acceleration,
                ..profile
            });
            let offered =
                hardware_acceleration && cfg!(marslight_ffmpeg) && playable(VideoCodec::Hevc);
            assert_eq!(compatible.hdr, playable(VideoCodec::Hevc));
            assert_eq!(compatible.enable_yuv444, offered);
            assert_eq!(compatible.bitrate_mbps, if offered { 40 } else { 20 });
        }
    }

    #[test]
    fn changing_to_h264_recalculates_automatic_but_preserves_manual_bitrate() {
        let profile = StreamSettings {
            codec: VideoCodec::H264,
            enable_yuv444: true,
            auto_adjust_bitrate: true,
            bitrate_mbps: 40,
            ..StreamSettings::default()
        };
        assert_eq!(compatible_settings(profile).bitrate_mbps, 20);
        let manual = StreamSettings {
            auto_adjust_bitrate: false,
            ..profile
        };
        assert_eq!(compatible_settings(manual).bitrate_mbps, 40);
    }
}
