//! The Display tab: picture, bitrate and color.

use super::{custom::CustomField, rows::section, switches::Toggle};
use crate::{
    library::Library,
    supported::{advanced_color_available, full_chroma_available, hevc_full_chroma, playable},
};
use gpui::{Context, Div, Window, prelude::*};
use marslight::protocol::{StreamSettings, VideoCodec};

fn codec_hint(settings: &StreamSettings) -> &'static str {
    let codec = settings.codec;
    // Hardware H.264 encoders, which nearly every host uses, reject more.
    let too_large = settings.width.max(settings.height) > 4096;
    if too_large && codec == VideoCodec::H264 {
        return "H.264 stops at 4096 pixels. Choose HEVC or AV1 for this resolution.";
    }
    match codec {
        VideoCodec::H264 => "H.264 uses standard color and 4:2:0 sampling.",
        VideoCodec::Hevc | VideoCodec::Av1 => "Software decoding can increase CPU usage.",
        VideoCodec::Auto if cfg!(hardware_decoder) && settings.hardware_acceleration => {
            "Auto uses HEVC or AV1 if the GPU decodes them, and otherwise favors H.264."
        }
        VideoCodec::Auto if playable(VideoCodec::H264) => "Auto favors H.264 for standard video.",
        VideoCodec::Auto => "Use a format supported by both computers.",
    }
}

fn hdr_hint(codec: VideoCodec) -> &'static str {
    if advanced_color_available(codec) {
        "Stream 10-bit HDR. Marslight converts it to standard brightness and color on this computer."
    } else {
        "H.264 cannot carry HDR. Choose Auto, HEVC or AV1."
    }
}

fn chroma_hint(settings: &StreamSettings) -> &'static str {
    if full_chroma_available(settings) {
        return "Sharper colored text at about twice the bitrate. Used only when both computers support it in the chosen codec.";
    }
    match (hevc_full_chroma(settings), playable(VideoCodec::Av1)) {
        (true, true) => "Full color sampling needs HEVC or AV1. Choose one of them or Auto.",
        (true, false) => "Full color sampling needs HEVC. Choose Auto or HEVC.",
        (false, true) => "Full color sampling needs AV1. Choose Auto or AV1.",
        (false, false) => "Full color sampling is not available in this build.",
    }
}

impl Library {
    pub(super) fn display_preferences(
        &self,
        content: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use Toggle::*;
        let menus = &self.preferences.menus;
        let picture = [
            Some(self.choice("Resolution", "", &menus.resolution, true)),
            self.custom_row(CustomField::Resolution, cx),
            Some(self.choice("Frame rate", "", &menus.frame_rate, true)),
            self.custom_row(CustomField::FrameRate, cx),
            Some(self.choice(
                "Video codec",
                codec_hint(&self.settings),
                &menus.codec,
                true,
            )),
            #[cfg(hardware_decoder)]
            Some(self.switch_row(
                Hardware,
                "Hardware decoding",
                "Use the GPU when supported. Stream diagnostics show the active decoder.",
                window,
                cx,
            )),
        ];
        let bandwidth = [
            Some(self.switch_row(
                AutoBitrate,
                "Automatic bitrate",
                "Match bitrate to resolution, frame rate and color.",
                window,
                cx,
            )),
            Some(self.choice(
                "Bitrate",
                if self.settings.auto_adjust_bitrate {
                    "Turn off automatic bitrate to set a limit."
                } else {
                    ""
                },
                &menus.bitrate,
                !self.settings.auto_adjust_bitrate,
            )),
            self.custom_row(CustomField::Bitrate, cx),
        ];
        content
            .child(section("Picture", picture.into_iter().flatten()))
            .child(section("Bandwidth", bandwidth.into_iter().flatten()))
            .child(section(
                "Advanced color",
                [
                    self.switch_row(
                        Hdr,
                        "Request HDR",
                        hdr_hint(self.settings.codec),
                        window,
                        cx,
                    ),
                    self.switch_row(
                        FullChroma,
                        "Prefer YUV 4:4:4",
                        chroma_hint(&self.settings),
                        window,
                        cx,
                    ),
                ],
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_444_switch_and_its_hint_agree_with_what_can_be_decoded() {
        for hardware_acceleration in [true, false] {
            for codec in [
                VideoCodec::Auto,
                VideoCodec::H264,
                VideoCodec::Hevc,
                VideoCodec::Av1,
            ] {
                let settings = StreamSettings {
                    codec,
                    hardware_acceleration,
                    ..StreamSettings::default()
                };
                let offered = full_chroma_available(&settings);
                assert_eq!(Toggle::FullChroma.enabled(settings, 0), offered);
                assert_eq!(chroma_hint(&settings).starts_with("Sharper"), offered);
            }
        }
    }

    #[test]
    fn hints_name_the_setting_that_limits_the_choice() {
        let wide = StreamSettings {
            width: 5120,
            height: 1440,
            ..StreamSettings::default()
        };
        // Auto avoids H.264 there by itself.
        for (codec, limited) in [
            (VideoCodec::H264, true),
            (VideoCodec::Hevc, false),
            (VideoCodec::Auto, false),
        ] {
            let settings = StreamSettings { codec, ..wide };
            assert_eq!(codec_hint(&settings).contains("4096"), limited);
        }
        let automatic = StreamSettings::default();
        let software = StreamSettings {
            hardware_acceleration: false,
            ..automatic
        };
        assert_eq!(
            codec_hint(&automatic).contains("GPU"),
            cfg!(hardware_decoder)
        );
        assert!(!codec_hint(&software).contains("GPU"));
        assert!(hdr_hint(VideoCodec::H264).contains("H.264"));
        let h264 = StreamSettings {
            codec: VideoCodec::H264,
            ..automatic
        };
        assert!(chroma_hint(&h264).contains("Full color sampling"));
        if playable(VideoCodec::Hevc) || playable(VideoCodec::Av1) {
            assert!(hdr_hint(VideoCodec::Auto).contains("standard"));
        }
    }
}
