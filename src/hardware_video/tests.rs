use super::*;
use crate::{media::DecodedVideoFrame, protocol::VideoCodec};

fn stamp(frame_number: i32) -> Stamp {
    Stamp {
        frame_number,
        presentation_time_us: 0,
        hdr: false,
        colorspace: 1,
    }
}

#[test]
fn pictures_find_their_packet_through_reordering_and_repeated_timestamps() {
    let mut stamps = Stamps::default();
    let tokens: Vec<_> = (0..4).map(|number| stamps.record(stamp(number))).collect();
    for index in [2, 0, 3, 1] {
        let found = stamps.resolve(tokens[index], "test").unwrap();
        assert_eq!(found.frame_number, index as i32);
    }
    // A token from before the kept history must not match a newer packet.
    for number in 0..HISTORY as i32 {
        stamps.record(stamp(100 + number));
    }
    assert!(stamps.resolve(tokens[0], "test").is_err());
    assert!(stamps.resolve(-1, "test").is_err());
}

#[test]
fn a_silent_device_is_given_up_after_a_short_priming_window() {
    let mut stamps = Stamps::default();
    let token = stamps.record(stamp(1));
    for _ in 1..MAX_EMPTY_PACKETS {
        assert!(stamps.missed("test").is_ok());
    }
    stamps.resolve(token, "test").unwrap();
    for _ in 1..MAX_EMPTY_PACKETS {
        assert!(stamps.missed("test").is_ok());
    }
    assert!(matches!(stamps.missed("test"), Err(DecodeError::Device(_))));
}

#[test]
fn a_damaged_interframe_gets_one_hardware_retry_but_device_or_keyframe_errors_do_not() {
    let packet = DecodeError::Packet("damaged packet".into());
    assert!(packet.request_keyframe(false, false));
    assert!(!packet.request_keyframe(false, true));
    assert!(!packet.request_keyframe(true, false));
    let device = DecodeError::Device("failed device".into());
    assert!(!device.request_keyframe(false, false));
}

#[test]
fn the_decoder_requires_a_negotiated_codec_and_can_move_to_the_worker() {
    fn assert_send<T: Send>() {}
    assert_send::<HardwareDecoder>();
    assert!(HardwareDecoder::new(VideoCodec::Auto).is_err());
}

fn decode_red_keyframe(codec: VideoCodec, data: &[u8]) -> DecodedVideoFrame {
    let mut decoder = HardwareDecoder::new(codec).unwrap();
    let frame = decoder
        .decode(data, 17, 26_000, false)
        .unwrap()
        .expect("one low-delay keyframe should produce one GPU frame");
    eprintln!(
        "{} decoded {codec:?} {}x{}",
        decoder.label(),
        frame.width,
        frame.height
    );
    assert!(matches!(decoder.label(), "NVDEC" | "VA-API" | "D3D11"));
    assert_eq!(
        (frame.frame_number, frame.presentation_time_us),
        (17, 26_000)
    );
    assert!(!frame.hdr);
    let rgba = frame.pixels.clone().into_rgba().unwrap();
    assert_eq!(rgba.len(), (frame.width * frame.height * 4) as usize);
    for pixel in rgba.as_chunks::<4>().0 {
        assert!(
            pixel[0] > 200 && pixel[1] < 60 && pixel[2] < 60 && pixel[3] == 255,
            "expected opaque red RGBA, got {pixel:?}"
        );
    }
    frame
}

#[test]
#[cfg(feature = "software-video")]
#[ignore = "requires an accessible H.264 hardware decoder"]
fn hardware_h264_decodes_red_idr() {
    use openh264::{
        encoder::Encoder,
        formats::{RgbSliceU8, YUVBuffer},
    };
    let red = [255, 0, 0].repeat(640 * 360);
    let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&red, (640, 360)));
    let idr = Encoder::new().unwrap().encode(&yuv).unwrap().to_vec();
    let frame = decode_red_keyframe(VideoCodec::H264, &idr);
    assert_eq!((frame.width, frame.height), (640, 360));
}

#[test]
#[cfg(feature = "software-video")]
#[ignore = "requires an accessible H.264 hardware decoder"]
fn hardware_h264_keeps_up_with_every_frame_and_reconfigures_on_resize() {
    use openh264::{
        encoder::Encoder,
        formats::{RgbSliceU8, YUVBuffer},
    };
    let mut decoder = HardwareDecoder::new(VideoCodec::H264).unwrap();
    std::thread::spawn(move || {
        assert!(decoder.decode(&[], 0, 0, false).is_err());
        let mut number = 0;
        for (width, height) in [(640, 360), (1280, 720)] {
            let mut encoder = Encoder::new().unwrap();
            for channel in [0, 2, 0, 2] {
                let mut rgb = [0u8; 3];
                rgb[channel] = 255;
                let pixels = rgb.repeat(width * height);
                let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&pixels, (width, height)));
                let data = encoder.encode(&yuv).unwrap().to_vec();
                number += 1;
                let frame = decoder.decode(&data, number, 0, false).unwrap().unwrap();
                assert_eq!(
                    (frame.width as usize, frame.height as usize),
                    (width, height)
                );
                assert_eq!(
                    (frame.frame_number, frame.presentation_time_us),
                    (number, 0)
                );
                let rgba = frame.pixels.into_rgba().unwrap();
                assert!(rgba[channel] > 190 && rgba[2 - channel] < 60);
            }
        }
    })
    .join()
    .unwrap();
}

#[test]
#[ignore = "requires an accessible GPU and one red, low-delay Annex B or raw OBU keyframe"]
fn hardware_decodes_fixture() {
    let path = std::env::var("MARSLIGHT_HW_FIXTURE").expect("path to .h264, .hevc or .av1");
    let codec = match path.rsplit('.').next().unwrap() {
        "h264" => VideoCodec::H264,
        "hevc" | "h265" => VideoCodec::Hevc,
        "av1" | "obu" => VideoCodec::Av1,
        _ => panic!("expected .h264, .hevc or .av1"),
    };
    decode_red_keyframe(codec, &std::fs::read(path).unwrap());
}

// Red, green, blue and grey bars, 64 pixels each, encoded by libx265 and
// libaom. Each stream names its own colours.
#[cfg(feature = "software-hevc")]
const BARS_BT709_HEVC: &str = concat!(
    "AAAAAUABDAH//wFgAAADAJAAAAMAAAMAPJKAkAAAAAFCAQEBYAAAAwCQAAADAAADADygCAgEBZZK",
    "kkyvAWoCAgIIAAADAAgAAAMAyEAAAAABRAHBcaMSAAABKAGvCchtyh4jjz/9gNv/pftD7rFX3+/k",
    "Szj7PR/+BLf/wmo0scKTP/5kogPnNo77hp3Ab8r/6WrL+7CsRFYWI6P23eOpPRABQhZwlKhuWfkA",
    "DbiMl4EQAP6A"
);
#[cfg(feature = "software-hevc")]
const BARS_HDR10_HEVC: &str = concat!(
    "AAAAAUABDAH//wIgAAADAJAAAAMAAAMAPJKAkAAAAAFCAQECIAAAAwCQAAADAAADADygCAgEBNlk",
    "qSTK8BahIgEggAAAAwCAAAAMhAAAAAFEAcFxoxIAAAEoAa8JyG4KHiOPP/zcU/+1c0PusVff7+RL",
    "OPlrL/0m3/8LWNLHCkz/+XqID5txe++TdwG/K/+nqy/uzmD/UmO/KKP23eOpPRABQhZwlKhuWfkA",
    "DbiMl4EQAP6A"
);
#[cfg(feature = "software-av1")]
const BARS_HDR10_AV1: &str = concat!(
    "EgAKDgAAAAO///m18qEiASCAMr8BEACCwAIIIIgAALRVVOcq4pUoCqzcmawewTwPhfatESoXYHmT",
    "jjoY21l6ZiwKMMzHJW0aLx7FxvwFhxpwqzX/s0hosU/7tmfYBWBG2nhRrxOhUlYKh87X3XA8exZt",
    "+bQOGlXLUkfABFgk+yA5VVW/3QMBZEoKdZLsA2q2ipaQW8RZ9U7+o0fZGNWWouBuyfAMb1xx1jgp",
    "R2MLAUc9UbMk8t06VPmWQrxVTRg85TVuHRrW6RYhoGCUyz4O8dRkkSA="
);

fn base64(text: &str) -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.decode(text).unwrap()
}

#[cfg(any(feature = "software-hevc", feature = "software-av1"))]
fn assert_same_colors(codec: VideoCodec, data: &[u8], software: &DecodedVideoFrame) {
    let hardware = HardwareDecoder::new(codec)
        .unwrap()
        .decode(data, 1, 0, false)
        .unwrap()
        .unwrap();
    assert_eq!(hardware.hdr, software.hdr);
    let size = (software.width, software.height);
    assert_eq!((hardware.width, hardware.height), size);
    let software = software.pixels.as_rgba().unwrap();
    let hardware = hardware.pixels.into_rgba().unwrap();
    for bar in 0..4 {
        let at = (128 * 256 + 64 * bar + 32) * 4;
        let (hardware, software) = (&hardware[at..at + 4], &software[at..at + 4]);
        let same = hardware
            .iter()
            .zip(software)
            .all(|(a, b)| a.abs_diff(*b) <= 2);
        assert!(same, "bar {bar}: {hardware:?} instead of {software:?}");
    }
}

/// What the host announced is wrong on purpose. A stream can move from one
/// decoder to the other at any time, and nobody should see that.
#[cfg(any(feature = "software-hevc", feature = "software-av1"))]
const SDR_BT601: crate::media::UnitInfo = crate::media::UnitInfo {
    frame_number: 1,
    presentation_time_us: 0,
    color: crate::media::ColorInfo {
        matrix: crate::media::Matrix::Bt601,
        full_range: false,
        pq: false,
    },
};

#[test]
#[cfg(feature = "software-hevc")]
#[ignore = "requires an accessible HEVC Main 10 hardware decoder"]
fn hardware_hevc_has_the_colors_of_the_stream_and_of_the_software_decoder() {
    for (stream, hdr) in [(BARS_BT709_HEVC, false), (BARS_HDR10_HEVC, true)] {
        let data = base64(stream);
        let software = crate::media::HevcDecoder::new()
            .decode(&data, SDR_BT601)
            .unwrap();
        assert_eq!(software[0].hdr, hdr);
        assert_same_colors(VideoCodec::Hevc, &data, &software[0]);
    }
}

#[test]
#[cfg(feature = "software-av1")]
#[ignore = "requires an accessible AV1 hardware decoder"]
fn hardware_av1_has_the_colors_of_the_stream_and_of_the_software_decoder() {
    let data = base64(BARS_HDR10_AV1);
    let software = crate::media::Av1Decoder::new()
        .unwrap()
        .decode(&data, SDR_BT601)
        .unwrap();
    assert!(software[0].hdr);
    assert_same_colors(VideoCodec::Av1, &data, &software[0]);
}

/// Only a decoder that passes this may continue after a loss.
#[test]
#[cfg(all(feature = "software-hevc", feature = "software-av1"))]
#[ignore = "requires an accessible HEVC and AV1 hardware decoder"]
fn hardware_does_not_miss_a_lost_picture_that_nothing_refers_to() {
    use crate::media::loss_clips::{AV1, HEVC};
    for (codec, clip) in [(VideoCodec::Hevc, HEVC), (VideoCodec::Av1, AV1)] {
        clip.check(|| {
            let mut decoder = HardwareDecoder::new(codec).unwrap();
            println!("{codec:?} on {}", decoder.label());
            move |data, number| decoder.decode(data, number, 0, false).ok()?
        });
    }
}

/// Windows returned about one picture in a hundred of this clip too late.
#[test]
#[ignore = "requires an accessible AV1 hardware decoder"]
fn hardware_av1_returns_every_picture_with_its_own_unit() {
    // A keyframe and three frames that each refer to the one before: a blue
    // square moving right over red in steps of 32, encoded by libaom.
    let units = [
        concat!(
            "EgAKCwAAAAO///m18gCAMloQAIrACiiiiQQQtIPqLoTTQk73DRnfAE7mPOPNaVwWHlRv",
            "jfmlIfDhatMMgcUw9gXrprOyeS1OthrMDVyxHw3jx7ILY266bMECqnLDJyg/eYLkOHVU",
            "TNAarVA="
        ),
        "EgAyHjADgID9+AaZAEEEEAsNIoAAl725nPF1bVuUt7JsgA==",
        concat!(
            "EgAyRDAEAQV9+AaZAEEEEAsNIIAAqKHUYPdxMnNZYEPlRWqvULrvzF9TAYtxV30k6U6O",
            "pZbJjYvhHTSwn7Yw3+CkIn2LYGWA"
        ),
        concat!(
            "EgAyNzAGAgn9+AaZAEEEEAsNIIAAsJzwnrbR2QRUbD6B0WREvur5moEICkGzDQEX0rX5",
            "Q7MSqLG/FC0="
        ),
    ]
    .map(base64);
    let mut decoder = HardwareDecoder::new(VideoCodec::Av1).unwrap();
    for number in 0..3000 {
        let step = number % units.len();
        let frame = decoder
            .decode(&units[step], number as i32, 0, false)
            .unwrap()
            .unwrap_or_else(|| panic!("no picture for unit {number}"));
        assert_eq!(frame.frame_number, number as i32);
        let rgba = frame.pixels.into_rgba().unwrap();
        for column in 0..8 {
            let at = (96 * 256 + 32 * column + 16) * 4;
            let blue = (step + 1..step + 3).contains(&column);
            assert_eq!(rgba[at + 2] > 180, blue, "unit {number}, column {column}");
            assert_eq!(rgba[at] > 180, !blue, "unit {number}, column {column}");
        }
    }
}

#[test]
#[cfg(all(marslight_ffmpeg, feature = "software-video"))]
#[ignore = "requires an accessible H.264 hardware decoder"]
fn an_unwanted_picture_stays_on_the_gpu_and_remains_a_reference() {
    use openh264::{
        encoder::Encoder,
        formats::{RgbSliceU8, YUVBuffer},
    };
    let mut encoder = Encoder::new().unwrap();
    // The later units only describe what changed since the ones before.
    let units: Vec<_> = (0..4)
        .map(|step| {
            let shade = |x: usize| if x < 160 * (step + 1) { 230 } else { 20 };
            let pixels: Vec<u8> = (0..640 * 360).flat_map(|i| [shade(i % 640); 3]).collect();
            let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&pixels, (640, 360)));
            encoder.encode(&yuv).unwrap().to_vec()
        })
        .collect();
    let decode = |skipped: std::ops::Range<usize>| {
        let mut decoder = HardwareDecoder::new(VideoCodec::H264).unwrap();
        let mut last = None;
        for (index, data) in units.iter().enumerate() {
            let wanted = !skipped.contains(&index);
            let batch = decoder.decode_with_colorspace(data, index as i32, 0, false, 0, wanted);
            let batch = batch.unwrap().unwrap();
            assert_eq!(batch.latest.is_some(), wanted, "unit {index}");
            assert_eq!(batch.replaced, u64::from(!wanted), "unit {index}");
            last = batch.latest;
        }
        last.unwrap()
    };
    assert_eq!(decode(0..3), decode(0..0));
}
