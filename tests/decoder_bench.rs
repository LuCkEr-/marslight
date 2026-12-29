//! cargo test --release --test decoder_bench -- --ignored --nocapture --test-threads=1
//! Set MARSLIGHT_BENCH_4K=1 to also measure 3840x2160.
#![cfg(feature = "software-video")]

use marslight::media::{
    ColorInfo, DecodedVideoFrame, H264Decoder, Plane, UnitInfo, YuvImage, to_rgba,
};
#[cfg(all(target_os = "linux", feature = "native-core", hardware_decoder))]
use marslight::{hardware_video::HardwareDecoder, protocol::VideoCodec};
use openh264::{
    OpenH264API,
    encoder::{Encoder, EncoderConfig, FrameType, RateControlMode},
    formats::YUVBuffer,
};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

const GOP: usize = 16;
const BATCHES: usize = 8;

// One self-contained IDR + P sequence. Move a red stripe across a black
// background so a decoder returning a stale buffer fails the pixel check.
fn encode(width: usize, height: usize) -> Vec<Vec<u8>> {
    let config = EncoderConfig::new()
        .num_threads(1)
        .rate_control_mode(RateControlMode::Off)
        .skip_frames(false)
        .scene_change_detect(false);
    let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config).unwrap();
    let pixels = width * height;
    let mut packets = Vec::with_capacity(GOP);
    for i in 0..GOP {
        let mut data = vec![128; pixels * 3 / 2];
        let (y, uv) = data.split_at_mut(pixels);
        let (u, v) = uv.split_at_mut(pixels / 4);
        y.fill(16);
        for (plane, stride, value) in [(y, width, 82), (u, width / 2, 90), (v, width / 2, 240)] {
            for row in plane.chunks_exact_mut(stride) {
                row[i * stride / GOP..(i + 1) * stride / GOP].fill(value);
            }
        }
        let image = YUVBuffer::from_vec(data, width, height);
        let packet = encoder.encode(&image).unwrap();
        assert_eq!(
            packet.frame_type(),
            if i == 0 { FrameType::IDR } else { FrameType::P }
        );
        packets.push(packet.to_vec());
    }
    packets
}

fn percentiles(mut samples: Vec<Duration>) -> String {
    samples.sort_unstable();
    let ms = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1].as_secs_f64() * 1e3;
    format!("p50={:.3}ms p95={:.3}ms", ms(50), ms(95))
}

fn measure(
    width: usize,
    height: usize,
    packets: &[Vec<u8>],
    mut decode: impl FnMut(&[u8], i32, u64) -> DecodedVideoFrame,
) -> String {
    let mut decoded = Vec::with_capacity(GOP * BATCHES);
    for batch in 0..=BATCHES {
        for (i, packet) in packets.iter().enumerate() {
            let n = (batch * GOP + i + 1) as i32;
            let pts = n as u64 * 1_000_000 / 60;
            let start = Instant::now();
            let frame = black_box(decode(packet, n, pts));
            let decode_time = start.elapsed();

            assert_eq!(
                (frame.width as usize, frame.height as usize),
                (width, height)
            );
            assert_eq!((frame.frame_number, frame.presentation_time_us), (n, pts));
            let rgba = frame.pixels.as_rgba().expect("pixels in memory");
            assert_eq!(rgba.len(), width * height * 4);
            let x = (2 * i + 1) * width / (2 * GOP);
            let offset = (height / 2 * width + x) * 4;
            let [r, g, b, a]: [u8; 4] = rgba[offset..offset + 4].try_into().unwrap();
            assert!(
                r > 200 && g < 60 && b < 60 && a == 255,
                "frame {n}: expected red"
            );

            // The first round only warms up.
            if batch != 0 {
                decoded.push(decode_time);
            }
        }
    }
    format!(
        "{width}x{height} H.264 ({} frames) decode to RGBA: {}",
        decoded.len(),
        percentiles(decoded),
    )
}

fn sizes() -> impl Iterator<Item = (usize, usize)> {
    let uhd = std::env::var("MARSLIGHT_BENCH_4K").as_deref() == Ok("1");
    [(1920, 1080)]
        .into_iter()
        .chain(uhd.then_some((3840, 2160)))
}

#[test]
#[ignore = "benchmark"]
fn h264_software_decode() {
    for (width, height) in sizes() {
        let packets = encode(width, height);
        let mut decoder = H264Decoder::new().unwrap();
        let result = measure(width, height, &packets, |data, frame_number, pts| {
            let unit = UnitInfo {
                frame_number,
                presentation_time_us: pts,
                color: ColorInfo::negotiated(0, false),
            };
            decoder.decode(data, unit).unwrap().unwrap()
        });
        println!("OpenH264 {result}");
    }
}

/// The conversion shared by all software decoders, on noise that leaves no
/// table or branch in a cache by accident.
#[test]
#[ignore = "benchmark"]
fn yuv_to_rgba() {
    for (width, height) in sizes() {
        for (name, bit_depth, color) in [
            ("8-bit SDR", 8, ColorInfo::negotiated(0, false)),
            ("10-bit SDR", 10, ColorInfo::negotiated(2, false)),
            ("HDR10 to sRGB", 10, ColorInfo::negotiated(2, true)),
        ] {
            let mut seed = 1_u32;
            let mut noise = |samples: usize| {
                let sample = || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    ((64 + (seed >> 16) % 876) >> (10 - bit_depth)) as u16
                };
                std::iter::repeat_with(sample)
                    .take(samples)
                    .collect::<Vec<_>>()
            };
            let (luma, chroma) = (noise(width * height), noise(width * height / 2));
            let (cb, cr) = chroma.split_at(width * height / 4);
            let plane = |samples, stride| Plane {
                samples,
                stride,
                step: 1,
            };
            let image = YuvImage {
                width,
                height,
                luma: plane(&luma, width),
                cb: plane(cb, width / 2),
                cr: plane(cr, width / 2),
                subsampling: (1, 1),
                bit_depth,
                padding: 0,
            };
            let mut samples = Vec::with_capacity(64);
            for _ in 0..64 {
                let start = Instant::now();
                black_box(to_rgba(&image, color).unwrap());
                samples.push(start.elapsed());
            }
            println!("{width}x{height} {name}: {}", percentiles(samples));
        }
    }
}

#[test]
#[cfg(all(target_os = "linux", feature = "native-core", hardware_decoder))]
#[ignore = "requires Linux FFmpeg and a working NVDEC or VA-API H.264 decoder"]
fn h264_hardware_decode_and_bgra() {
    for (width, height) in sizes() {
        let packets = encode(width, height);
        let mut hardware = HardwareDecoder::new(VideoCodec::H264).unwrap();
        let result = measure(width, height, &packets, |data, n, pts| {
            hardware.decode(data, n, pts, false).unwrap().unwrap()
        });
        // The first packet can change the selected hardware backend.
        println!("{} (includes download) {result}", hardware.label());
    }
}
