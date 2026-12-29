use crate::protocol::{AudioConfiguration, StreamSettings, VideoCodec};

#[cfg(hardware_decoder)]
mod probes;

/// Avoid feeding captured input and sound back into the same PC. Call with
/// the hostname returned by HostAddress so nonstandard ports also work.
/// In native builds this enumerates local interfaces once at launch since
/// mDNS usually reports a LAN or VPN address instead of 127.0.0.1.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let Ok(ip) = host.parse::<std::net::IpAddr>() else {
        return false;
    };
    let ip = ip.to_canonical();
    #[cfg(feature = "native-core")]
    if !ip.is_loopback()
        && let Ok(interfaces) = if_addrs::get_if_addrs()
    {
        return interfaces
            .iter()
            .any(|iface| iface.ip().to_canonical() == ip);
    }
    ip.is_loopback()
}

/// What a host can encode, in the bits of its `ServerCodecModeSupport`. The
/// formats that a client asks for have other bits, which are in `ffi`.
pub(crate) const SERVER_CODEC_H264: u32 = 0x0001;
pub(crate) const SERVER_CODEC_H265: u32 = 0x0100;
const SERVER_CODEC_H265_MAIN10: u32 = 0x0200;
const SERVER_CODEC_AV1_MAIN8: u32 = 0x0001_0000;
const SERVER_CODEC_AV1_MAIN10: u32 = 0x0002_0000;
const SERVER_CODEC_H264_HIGH8_444: u32 = 0x0004_0000;
const SERVER_CODEC_H265_REXT8_444: u32 = 0x0008_0000;
const SERVER_CODEC_H265_REXT10_444: u32 = 0x0010_0000;
const SERVER_CODEC_AV1_HIGH8_444: u32 = 0x0020_0000;
const SERVER_CODEC_AV1_HIGH10_444: u32 = 0x0040_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaNegotiation {
    pub video_format: VideoCodec,
    pub audio: AudioConfiguration,
    pub hdr: bool,
    pub yuv444: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MediaNegotiationError {
    #[error("The computer offers no video format that fits these settings. Choose the Auto codec.")]
    NoCompatibleVideoCodec,
    #[error("This build of Marslight cannot play {} video. Choose another codec.", .0.label())]
    DecoderUnavailable(VideoCodec),
    #[error(
        "H.264 cannot carry more than 4096 pixels per side. \
         Choose a lower resolution, or HEVC or AV1 if the host offers them."
    )]
    TooLargeForH264,
}

/// Profiles that only a GPU decodes here. The software decoder reads 4:2:0.
const HEVC_444: u32 = SERVER_CODEC_H265_REXT8_444 | SERVER_CODEC_H265_REXT10_444;
/// HDR in 4:2:0. A GPU can decode a codec in 8 bits and not in 10.
const MAIN_10BIT: u32 = SERVER_CODEC_H265_MAIN10 | SERVER_CODEC_AV1_MAIN10;

/// Intersect the actual decoders with the host's profiles before requesting
/// a launch. The launch request, the worker and the common-c configuration
/// must use the same result, including when only some decoders are compiled in.
///
/// The first call can take a moment to open the GPU. Keep it off the UI thread.
pub fn negotiate_native_media(
    settings: StreamSettings,
    server_codecs: u32,
) -> Result<MediaNegotiation, MediaNegotiationError> {
    let accelerated = accelerated_formats(gpu_dependent_formats(settings) & server_codecs);
    negotiate_decodable_media(settings, server_codecs, accelerated)
}

/// The formats for which the result depends on what the GPU decodes.
fn gpu_dependent_formats(settings: StreamSettings) -> u32 {
    let automatic = settings.codec == VideoCodec::Auto;
    let mut formats = 0;
    if settings.hardware_acceleration && automatic {
        formats |= SERVER_CODEC_H264 | SERVER_CODEC_H265 | SERVER_CODEC_AV1_MAIN8;
        if settings.hdr {
            formats |= MAIN_10BIT;
        }
    }
    if settings.hardware_acceleration
        && settings.enable_yuv444
        && (automatic || settings.codec == VideoCodec::Hevc)
    {
        formats |= HEVC_444;
    }
    formats
}

/// Those of the wanted formats that really decode on the GPU of this computer.
/// Opening a device says little about its codecs, so each one has to return a
/// picture. The answers are kept, because a later one must not differ.
#[cfg(hardware_decoder)]
fn accelerated_formats(wanted: u32) -> u32 {
    use crate::hardware_video::HardwareDecoder;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use probes::PROBES;
    use std::sync::OnceLock;

    static ANSWERS: [OnceLock<bool>; PROBES.len()] = [const { OnceLock::new() }; PROBES.len()];

    let decodes = |codec, keyframe| {
        let keyframe = STANDARD.decode(keyframe).expect("valid keyframe");
        HardwareDecoder::new(codec)
            .and_then(|mut decoder| decoder.decode(&keyframe, 1, 0, false))
            .is_ok_and(|picture| picture.is_some())
    };
    std::thread::scope(|scope| {
        let probes: Vec<_> = PROBES
            .iter()
            .zip(&ANSWERS)
            .filter(|((format, ..), _)| wanted & format != 0)
            .map(|(&(format, codec, keyframe), answer)| {
                let probe = move || *answer.get_or_init(|| decodes(codec, keyframe));
                (format, scope.spawn(probe))
            })
            .collect();
        probes
            .into_iter()
            .filter_map(|(format, probe)| probe.join().unwrap_or(false).then_some(format))
            .fold(0, |formats, format| formats | format)
    })
}

#[cfg(not(hardware_decoder))]
fn accelerated_formats(_wanted: u32) -> u32 {
    0
}

/// `accelerated` holds what the GPU of this computer decodes, in the same
/// bits as `server_codecs`.
pub fn negotiate_decodable_media(
    settings: StreamSettings,
    server_codecs: u32,
    accelerated: u32,
) -> Result<MediaNegotiation, MediaNegotiationError> {
    // A GPU can lose its device, so a format should have a software decoder
    // too. OpenH264 reads only 8-bit 4:2:0. HEVC 4:4:4 is the one exception:
    // it plays on the GPU or not at all.
    let mut available = 0;
    if cfg!(feature = "software-video") {
        available |= SERVER_CODEC_H264;
    }
    if cfg!(feature = "software-hevc") {
        available |= SERVER_CODEC_H265 | SERVER_CODEC_H265_MAIN10 | accelerated & HEVC_444;
    }
    if cfg!(feature = "software-av1") {
        available |= SERVER_CODEC_AV1_MAIN8
            | SERVER_CODEC_AV1_MAIN10
            | SERVER_CODEC_AV1_HIGH8_444
            | SERVER_CODEC_AV1_HIGH10_444;
    }
    if settings.codec != VideoCodec::Auto && !supports_codec(settings.codec, available) {
        return Err(MediaNegotiationError::DecoderUnavailable(settings.codec));
    }
    let media = negotiate(settings, available & server_codecs, |hdr| {
        if settings.codec == VideoCodec::Auto {
            automatic_order(settings, accelerated, hdr)
        } else {
            vec![settings.codec]
        }
    })?;
    if media.video_format == VideoCodec::H264 && !fits_h264(settings) {
        return Err(MediaNegotiationError::TooLargeForH264);
    }
    Ok(media)
}

/// The widest picture of H.264 level 5.2, and of every GPU encoder.
const H264_SIDE: u16 = 4096;
/// Table A-1 of the H.264 specification, level 5.2.
const H264_MACROBLOCKS: u32 = 36_864;
const H264_MACROBLOCKS_PER_SECOND: u32 = 2_073_600;

fn fits_h264(settings: StreamSettings) -> bool {
    settings.width.max(settings.height) <= H264_SIDE
}

fn exceeds_h264_level(settings: StreamSettings) -> bool {
    let blocks = |side: u16| u32::from(side).div_ceil(16);
    let picture = blocks(settings.width) * blocks(settings.height);
    picture > H264_MACROBLOCKS
        || picture.saturating_mul(settings.fps.into()) > H264_MACROBLOCKS_PER_SECOND
}

/// A GPU decodes every codec for free, so the efficient ones come first. On
/// the CPU they cost more the newer they are, and a host that offers AV1 says
/// nothing about this computer. Encoders and GPUs go beyond the levels of
/// H.264. Only the CPU has to avoid it there. An HDR stream has 10 bits, so
/// only what the GPU decodes in 10 bits counts for it.
fn automatic_order(settings: StreamSettings, accelerated: u32, hdr: bool) -> Vec<VideoCodec> {
    use VideoCodec::{Av1, H264, Hevc};
    let on_cpu = if fits_h264(settings) && !exceeds_h264_level(settings) {
        [H264, Hevc, Av1]
    } else {
        [Hevc, Av1, H264]
    };
    [Hevc, Av1, H264]
        .into_iter()
        .filter(|codec| match hdr {
            true => supports_10bit(*codec, accelerated),
            false => supports_codec(*codec, accelerated & !MAIN_10BIT),
        })
        .filter(|codec| *codec != H264 || fits_h264(settings))
        .chain(on_cpu)
        .collect()
}

/// Selects the best format of the host for the requested profile. Keep the
/// order of the candidates, while giving a requested HDR or YUV
/// 4:4:4 profile precedence over a preferred codec without it. A host that
/// cannot deliver these extras still streams without them. The order can
/// depend on whether the stream will be HDR.
fn negotiate(
    settings: StreamSettings,
    server_codecs: u32,
    candidates: impl Fn(bool) -> Vec<VideoCodec>,
) -> Result<MediaNegotiation, MediaNegotiationError> {
    let (hdr, yuv444) = (settings.hdr, settings.enable_yuv444);
    [(hdr, yuv444), (hdr, false), (false, yuv444), (false, false)]
        .into_iter()
        .find_map(|(hdr, yuv444)| {
            let video_format = candidates(hdr).into_iter().find(|codec| {
                supports_codec(*codec, server_codecs)
                    && (!hdr || supports_10bit(*codec, server_codecs))
                    && (!yuv444 || supports_yuv444(*codec, server_codecs, hdr))
            })?;
            Some(MediaNegotiation {
                video_format,
                audio: settings.audio,
                hdr,
                yuv444,
            })
        })
        .ok_or(MediaNegotiationError::NoCompatibleVideoCodec)
}

fn supports_codec(codec: VideoCodec, server_codecs: u32) -> bool {
    let mask = match codec {
        VideoCodec::Av1 => {
            SERVER_CODEC_AV1_MAIN8
                | SERVER_CODEC_AV1_MAIN10
                | SERVER_CODEC_AV1_HIGH8_444
                | SERVER_CODEC_AV1_HIGH10_444
        }
        VideoCodec::Hevc => {
            SERVER_CODEC_H265
                | SERVER_CODEC_H265_MAIN10
                | SERVER_CODEC_H265_REXT8_444
                | SERVER_CODEC_H265_REXT10_444
        }
        VideoCodec::H264 => SERVER_CODEC_H264 | SERVER_CODEC_H264_HIGH8_444,
        VideoCodec::Auto => 0,
    };
    server_codecs & mask != 0
}

fn supports_10bit(codec: VideoCodec, server_codecs: u32) -> bool {
    let mask = match codec {
        VideoCodec::Hevc => SERVER_CODEC_H265_MAIN10 | SERVER_CODEC_H265_REXT10_444,
        VideoCodec::Av1 => SERVER_CODEC_AV1_MAIN10 | SERVER_CODEC_AV1_HIGH10_444,
        VideoCodec::H264 | VideoCodec::Auto => 0,
    };
    server_codecs & mask != 0
}

fn supports_yuv444(codec: VideoCodec, server_codecs: u32, hdr: bool) -> bool {
    let mask = match (codec, hdr) {
        (VideoCodec::H264, false) => SERVER_CODEC_H264_HIGH8_444,
        (VideoCodec::Hevc, false) => SERVER_CODEC_H265_REXT8_444,
        (VideoCodec::Hevc, true) => SERVER_CODEC_H265_REXT10_444,
        (VideoCodec::Av1, false) => SERVER_CODEC_AV1_HIGH8_444,
        (VideoCodec::Av1, true) => SERVER_CODEC_AV1_HIGH10_444,
        (VideoCodec::H264, true) | (VideoCodec::Auto, _) => 0,
    };
    server_codecs & mask != 0
}

/// A snapshot of transport health used to decide whether the configured
/// bitrate is too aggressive for the current network path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetworkQualitySample {
    pub status_poor: bool,
    pub rtt_ms: Option<u32>,
    pub rtt_variance_ms: Option<u32>,
    pub video_packets: u32,
    pub video_invalid_packets: u32,
    pub video_fec_failed: u32,
    pub audio_packets: u32,
    pub audio_invalid_packets: u32,
    pub audio_fec_failed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkQualityLevel {
    Good,
    Degraded,
    Poor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitrateRecommendation {
    pub level: NetworkQualityLevel,
    pub configured_mbps: u16,
    pub recommended_mbps: u16,
}

/// Returns a lower bitrate recommendation when transport health indicates
/// congestion. Manual bitrate settings are preserved by returning no advice
/// when automatic bitrate adjustment is disabled.
pub fn recommend_bitrate(
    settings: StreamSettings,
    sample: NetworkQualitySample,
) -> Option<BitrateRecommendation> {
    if !settings.auto_adjust_bitrate {
        return None;
    }

    let video_loss = packet_loss_per_mille(
        sample.video_packets,
        sample.video_invalid_packets,
        sample.video_fec_failed,
    );
    let audio_loss = packet_loss_per_mille(
        sample.audio_packets,
        sample.audio_invalid_packets,
        sample.audio_fec_failed,
    );
    let loss = video_loss.max(audio_loss);
    let rtt = sample.rtt_ms.unwrap_or_default();
    let variance = sample.rtt_variance_ms.unwrap_or_default();
    let level = if sample.status_poor || rtt >= 300 || loss >= 50 {
        NetworkQualityLevel::Poor
    } else if rtt >= 150 || variance >= 75 || loss >= 10 {
        NetworkQualityLevel::Degraded
    } else {
        NetworkQualityLevel::Good
    };
    let reduction_percent = match level {
        NetworkQualityLevel::Good => 100,
        NetworkQualityLevel::Degraded => 75,
        NetworkQualityLevel::Poor => 50,
    };
    let recommended_mbps =
        u16::try_from((u32::from(settings.bitrate_mbps) * reduction_percent / 100).max(1))
            .unwrap_or(1);
    Some(BitrateRecommendation {
        level,
        configured_mbps: settings.bitrate_mbps,
        recommended_mbps,
    })
}

fn packet_loss_per_mille(packets: u32, invalid: u32, fec_failed: u32) -> u32 {
    if packets == 0 {
        return 0;
    }
    let lost = u64::from(invalid).saturating_add(u64::from(fec_failed));
    let scaled = lost.saturating_mul(1_000) / u64::from(packets);
    u32::try_from(scaled).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_recognizes_localhost_and_both_address_families() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "[::1]",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "localhost.lan",
            "127.0.0.1.example.org",
            "192.0.2.254",
            "2001:db8::2",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    #[cfg(feature = "native-core")]
    fn addresses_discovered_on_this_pc_are_local_previews() {
        for interface in if_addrs::get_if_addrs().unwrap() {
            assert!(is_loopback_host(&interface.ip().to_string()));
        }
    }

    #[test]
    #[cfg(feature = "software-video")]
    fn native_auto_uses_the_low_latency_sdr_decoder_on_modern_hosts() {
        let host = SERVER_CODEC_H264 | SERVER_CODEC_H265 | SERVER_CODEC_AV1_MAIN8;
        let media = negotiate_decodable_media(StreamSettings::default(), host, 0).unwrap();
        assert_eq!(media.video_format, VideoCodec::H264);
    }

    #[test]
    #[cfg(all(
        feature = "software-video",
        feature = "software-hevc",
        feature = "software-av1"
    ))]
    fn automatic_codec_follows_the_gpu_and_the_limits_of_h264() {
        use VideoCodec::{Av1, H264, Hevc};
        let (h264, hevc, av1) = (SERVER_CODEC_H264, SERVER_CODEC_H265, SERVER_CODEC_AV1_MAIN8);
        let modern = h264 | hevc | av1;
        let (hd, uhd) = ((1920, 1080, 60), (3840, 2160, 60));
        for (size, host, accelerated, expected) in [
            (hd, modern, 0, H264),
            (uhd, modern, 0, H264),
            (hd, modern, h264, H264),
            (hd, modern, hevc, Hevc),
            (hd, modern, av1, Av1),
            (hd, modern, modern, Hevc),
            (hd, h264 | av1, hevc, H264),
            (hd, h264, hevc | av1, H264),
            // Too wide, too many macroblocks per second, too many per picture.
            ((5120, 1440, 60), modern, 0, Hevc),
            ((3840, 2160, 120), modern, 0, Hevc),
            ((4096, 4096, 30), modern, 0, Hevc),
            ((3840, 2160, 120), h264 | av1, 0, Av1),
            // The rate is only a preference. Encoders do go beyond it.
            ((3840, 2160, 120), h264, 0, H264),
            ((2560, 1440, 144), modern, 0, H264),
            ((2560, 1440, 165), modern, 0, Hevc),
            // So do GPUs, and nothing on the CPU could keep up instead.
            ((2560, 1440, 165), modern, h264, H264),
            ((3440, 1440, 175), modern, h264, H264),
            ((1440, 2560, 165), modern, h264, H264),
            ((3840, 2160, 120), modern, h264, H264),
            ((3840, 2160, 120), modern, modern, Hevc),
            ((3840, 2160, 120), modern, h264 | av1, Av1),
            // The width is a limit of the GPU too.
            ((5120, 1440, 60), modern, h264, Hevc),
            ((1440, 5120, 60), h264 | av1, h264, Av1),
        ] {
            let (width, height, fps) = size;
            let settings = StreamSettings {
                width,
                height,
                fps,
                ..Default::default()
            };
            let media = negotiate_decodable_media(settings, host, accelerated).unwrap();
            assert_eq!(
                media.video_format, expected,
                "{size:?} from {host:#x} with {accelerated:#x} on the GPU"
            );
        }
    }

    #[test]
    #[cfg(all(feature = "software-hevc", feature = "software-av1"))]
    fn automatic_hdr_uses_the_codec_that_the_gpu_decodes_in_ten_bits() {
        use VideoCodec::{Av1, Hevc};
        let (hevc, hevc10) = (SERVER_CODEC_H265, SERVER_CODEC_H265_MAIN10);
        let (av1, av1_10) = (SERVER_CODEC_AV1_MAIN8, SERVER_CODEC_AV1_MAIN10);
        let sdr_host = SERVER_CODEC_H264 | hevc | av1;
        let host = sdr_host | MAIN_10BIT;
        for (host, accelerated, expected) in [
            (host, hevc | hevc10 | av1 | av1_10, (Hevc, true)),
            (host, hevc | hevc10, (Hevc, true)),
            (host, av1 | av1_10, (Av1, true)),
            // HEVC in 8 bits only, which says nothing about this stream.
            (host, hevc | av1 | av1_10, (Av1, true)),
            // HDR stays even if only the CPU can decode it, in its own order.
            (host, 0, (Hevc, true)),
            (host, av1, (Hevc, true)),
            (host, hevc | av1, (Hevc, true)),
            // The codec that the GPU prefers has no 10 bits on this host.
            (sdr_host | hevc10, hevc | av1 | av1_10, (Hevc, true)),
            (sdr_host | av1_10, hevc | hevc10 | av1, (Av1, true)),
            // Without any, the answers for 8 bits count again.
            (sdr_host, av1 | hevc10, (Av1, false)),
        ] {
            let settings = StreamSettings {
                hdr: true,
                ..Default::default()
            };
            let media = negotiate_decodable_media(settings, host, accelerated).unwrap();
            assert_eq!(
                (media.video_format, media.hdr),
                expected,
                "{host:#x} with {accelerated:#x} on the GPU"
            );
        }
    }

    #[test]
    #[cfg(all(hardware_decoder, feature = "software-hevc", feature = "software-av1"))]
    fn the_keyframes_for_the_gpu_have_the_right_depth_and_no_reason_to_wait() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        for &(format, codec, keyframe) in probes::PROBES {
            let unit = STANDARD.decode(keyframe).unwrap();
            let depth = match codec {
                VideoCodec::Hevc => {
                    // 33 is the sequence parameter set.
                    let units = rusty_h265::nal::split_annex_b(&unit);
                    let set = units.iter().find(|nal| nal[0] >> 1 == 33).unwrap();
                    let set = rusty_h265::nal::unescape(&set[2..]).data;
                    let set = rusty_h265::ps::parse_sps(&set).unwrap();
                    // A decoder would hold the only picture back for others
                    // that belong before it, as if it could not decode it.
                    assert_eq!(set.ordering[0].max_num_reorder_pics, 0, "{format:#x}");
                    set.bit_depth_luma
                }
                VideoCodec::Av1 => {
                    let mut decoder = filmcraft_av1::Decoder::new();
                    let mut pictures = decoder.decode_pts(&unit, 0).unwrap();
                    pictures.append(&mut decoder.flush_result().unwrap());
                    assert_eq!(pictures.len(), 1);
                    pictures[0].bit_depth
                }
                _ => 8,
            };
            let ten = format & (MAIN_10BIT | SERVER_CODEC_H265_REXT10_444) != 0;
            assert_eq!(depth, if ten { 10 } else { 8 }, "{format:#x}");
        }
    }

    #[test]
    fn the_gpu_is_only_asked_where_its_answer_matters() {
        let automatic = SERVER_CODEC_H264 | SERVER_CODEC_H265 | SERVER_CODEC_AV1_MAIN8;
        for (codec, hdr, enable_yuv444, expected) in [
            (VideoCodec::Auto, false, false, automatic),
            (VideoCodec::Auto, false, true, automatic | HEVC_444),
            (VideoCodec::Auto, true, false, automatic | MAIN_10BIT),
            (VideoCodec::Hevc, true, true, HEVC_444),
            (VideoCodec::Hevc, true, false, 0),
            (VideoCodec::Av1, true, true, 0),
        ] {
            let settings = StreamSettings {
                codec,
                hdr,
                enable_yuv444,
                ..Default::default()
            };
            assert_eq!(gpu_dependent_formats(settings), expected, "{codec:?}");
            let software = StreamSettings {
                hardware_acceleration: false,
                ..settings
            };
            assert_eq!(gpu_dependent_formats(software), 0, "{codec:?}");
        }
        assert_eq!(accelerated_formats(0), 0);
    }

    #[test]
    #[cfg(hardware_decoder)]
    #[ignore = "requires a GPU that decodes H.264"]
    fn formats_that_returned_a_picture_are_offered_and_remembered() {
        let wanted =
            SERVER_CODEC_H264 | SERVER_CODEC_H265 | SERVER_CODEC_AV1_MAIN8 | MAIN_10BIT | HEVC_444;
        let started = std::time::Instant::now();
        let first = accelerated_formats(wanted);
        println!("decoded on the GPU: {first:#x} in {:?}", started.elapsed());
        assert_ne!(first & SERVER_CODEC_H264, 0);
        let started = std::time::Instant::now();
        assert_eq!(accelerated_formats(wanted), first);
        assert!(started.elapsed() < std::time::Duration::from_millis(20));
        assert_eq!(accelerated_formats(SERVER_CODEC_H264), SERVER_CODEC_H264);
        assert_eq!(accelerated_formats(MAIN_10BIT), first & MAIN_10BIT);
    }

    #[test]
    #[cfg(feature = "software-video")]
    fn h264_is_refused_only_where_no_encoder_supports_it() {
        for (width, codec, expected) in [
            (4096, VideoCodec::H264, None),
            (
                5120,
                VideoCodec::H264,
                Some(MediaNegotiationError::TooLargeForH264),
            ),
            (
                5120,
                VideoCodec::Auto,
                Some(MediaNegotiationError::TooLargeForH264),
            ),
        ] {
            let settings = StreamSettings {
                width,
                height: 1440,
                codec,
                ..Default::default()
            };
            let media = negotiate_decodable_media(settings, SERVER_CODEC_H264, 0);
            assert_eq!(media.err(), expected, "{width} with {codec:?}");
        }
    }

    #[test]
    #[cfg(feature = "software-hevc")]
    fn hevc_444_is_requested_only_if_the_gpu_decodes_it() {
        let (eight, ten) = (SERVER_CODEC_H265_REXT8_444, SERVER_CODEC_H265_REXT10_444);
        let host = SERVER_CODEC_H265 | SERVER_CODEC_H265_MAIN10 | eight | ten;
        for (hdr, accelerated, expected) in [
            (false, 0, false),
            (true, 0, false),
            (false, SERVER_CODEC_H265, false),
            (false, eight | ten, true),
            (true, eight | ten, true),
            // Some GPUs return 8-bit pictures only. HDR is worth more.
            (false, eight, true),
            (true, eight, false),
        ] {
            let settings = StreamSettings {
                codec: VideoCodec::Hevc,
                enable_yuv444: true,
                hdr,
                ..Default::default()
            };
            let media = negotiate_decodable_media(settings, host, accelerated).unwrap();
            assert_eq!(
                (media.hdr, media.yuv444),
                (hdr, expected),
                "HDR {hdr} with {accelerated:#x} on the GPU"
            );
            let plain = SERVER_CODEC_H265 | SERVER_CODEC_H265_MAIN10;
            let media = negotiate_decodable_media(settings, plain, accelerated).unwrap();
            assert_eq!((media.hdr, media.yuv444), (hdr, false));
        }
        // A host with nothing else to offer cannot be used at all.
        assert_eq!(
            negotiate_decodable_media(StreamSettings::default(), eight, 0),
            Err(MediaNegotiationError::NoCompatibleVideoCodec)
        );
    }

    #[test]
    #[cfg(feature = "software-video")]
    fn native_openh264_never_requests_unsupported_444() {
        let settings = StreamSettings {
            codec: VideoCodec::H264,
            enable_yuv444: true,
            ..Default::default()
        };
        let host = SERVER_CODEC_H264 | SERVER_CODEC_H264_HIGH8_444;
        let media = negotiate_decodable_media(settings, host, 0).unwrap();
        assert!(!media.yuv444);
    }

    #[test]
    fn native_negotiation_requires_both_decoder_and_host_support() {
        for (codec, bit, enabled) in [
            (
                VideoCodec::H264,
                SERVER_CODEC_H264,
                cfg!(feature = "software-video"),
            ),
            (
                VideoCodec::Av1,
                SERVER_CODEC_AV1_MAIN8,
                cfg!(feature = "software-av1"),
            ),
            (
                VideoCodec::Hevc,
                SERVER_CODEC_H265,
                cfg!(feature = "software-hevc"),
            ),
        ] {
            let settings = StreamSettings {
                codec,
                ..Default::default()
            };
            let accepts = |host| negotiate_decodable_media(settings, host, 0).is_ok();
            assert_eq!(accepts(bit), enabled);
            assert!(!accepts(0));
        }
    }

    #[test]
    #[cfg(any(feature = "software-video", feature = "software-hevc"))]
    fn native_auto_preserves_hdr_when_choosing_an_available_decoder() {
        let host = SERVER_CODEC_H264 | SERVER_CODEC_H265 | SERVER_CODEC_H265_MAIN10;
        let settings = StreamSettings {
            hdr: true,
            ..Default::default()
        };
        let media = negotiate_decodable_media(settings, host, 0).unwrap();
        let decodes_hdr = cfg!(feature = "software-hevc");
        assert_eq!(media.hdr, decodes_hdr);
        assert_eq!(media.video_format == VideoCodec::Hevc, decodes_hdr);
    }

    #[test]
    #[cfg(all(feature = "software-video", feature = "software-hevc"))]
    fn hosts_without_a_ten_bit_codec_stream_sdr_instead_of_refusing() {
        for (codec, host, expected) in [
            (VideoCodec::Auto, SERVER_CODEC_H264, VideoCodec::H264),
            (VideoCodec::Hevc, SERVER_CODEC_H265, VideoCodec::Hevc),
        ] {
            let settings = StreamSettings {
                codec,
                hdr: true,
                ..StreamSettings::default()
            };
            let media = negotiate_decodable_media(settings, host, 0).unwrap();
            assert_eq!((media.video_format, media.hdr), (expected, false));
        }
    }

    #[test]
    #[cfg(all(feature = "software-hevc", feature = "software-av1"))]
    fn a_wanted_profile_counts_more_than_the_preferred_codec() {
        use VideoCodec::{Av1, Hevc};
        let (hevc, hevc10) = (SERVER_CODEC_H265, SERVER_CODEC_H265_MAIN10);
        let (av1, av1_10) = (SERVER_CODEC_AV1_MAIN8, SERVER_CODEC_AV1_MAIN10);
        let (av1_444, av1_10_444) = (SERVER_CODEC_AV1_HIGH8_444, SERVER_CODEC_AV1_HIGH10_444);
        let gpu = hevc | hevc10;
        for (hdr, host, expected) in [
            (false, hevc | av1, (Hevc, false, false)),
            (false, hevc | av1 | av1_444, (Av1, false, true)),
            (true, gpu | av1_10 | av1_10_444, (Av1, true, true)),
            // HDR is worth more than 4:4:4.
            (true, gpu | av1 | av1_444, (Hevc, true, false)),
            (true, hevc | av1 | av1_444, (Av1, false, true)),
        ] {
            let settings = StreamSettings {
                hdr,
                enable_yuv444: true,
                ..StreamSettings::default()
            };
            let media = negotiate_decodable_media(settings, host, gpu).unwrap();
            assert_eq!(
                (media.video_format, media.hdr, media.yuv444),
                expected,
                "HDR {hdr} from {host:#x}"
            );
        }
    }

    #[test]
    fn network_quality_recommends_lower_bitrate_for_loss_and_latency() {
        let recommendation = recommend_bitrate(
            StreamSettings::default(),
            NetworkQualitySample {
                rtt_ms: Some(180),
                video_packets: 1_000,
                video_invalid_packets: 12,
                ..NetworkQualitySample::default()
            },
        )
        .expect("automatic bitrate settings should produce advice");
        assert_eq!(recommendation.level, NetworkQualityLevel::Degraded);
        assert_eq!(recommendation.configured_mbps, 20);
        assert_eq!(recommendation.recommended_mbps, 15);
    }

    #[test]
    fn network_quality_marks_a_poor_path_and_preserves_manual_bitrate() {
        let recommendation = recommend_bitrate(
            StreamSettings::default(),
            NetworkQualitySample {
                status_poor: true,
                rtt_ms: Some(400),
                video_packets: 100,
                video_invalid_packets: 20,
                ..NetworkQualitySample::default()
            },
        )
        .expect("automatic bitrate settings should produce advice");
        assert_eq!(recommendation.level, NetworkQualityLevel::Poor);
        assert_eq!(recommendation.recommended_mbps, 10);

        let manual = StreamSettings {
            auto_adjust_bitrate: false,
            bitrate_mbps: 80,
            ..StreamSettings::default()
        };
        assert_eq!(
            recommend_bitrate(
                manual,
                NetworkQualitySample {
                    status_poor: true,
                    ..NetworkQualitySample::default()
                }
            ),
            None
        );
    }

    #[test]
    fn healthy_network_keeps_the_configured_bitrate() {
        let recommendation = recommend_bitrate(
            StreamSettings::default(),
            NetworkQualitySample {
                rtt_ms: Some(20),
                rtt_variance_ms: Some(3),
                video_packets: 10_000,
                audio_packets: 10_000,
                ..NetworkQualitySample::default()
            },
        )
        .expect("automatic bitrate settings should produce advice");
        assert_eq!(recommendation.level, NetworkQualityLevel::Good);
        assert_eq!(recommendation.recommended_mbps, 20);
    }

    #[test]
    fn packet_loss_calculation_saturates_large_counters() {
        assert_eq!(packet_loss_per_mille(1, u32::MAX, u32::MAX), u32::MAX);
    }
}
