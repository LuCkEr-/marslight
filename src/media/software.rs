//! The CPU decoders. Each one returns the pictures of a unit before it takes
//! the next, so nothing waits in a decoder for the following frame.
//!
//! Decoding and converting are separate steps: a stream that has fallen
//! behind still has to decode every unit, but it can skip the pixels.

use super::{
    ColorInfo, DecodedVideoFrame, PicturePool, Plane, PooledPixels, UnitInfo, VideoDecodeError,
    YuvImage, write_rgba,
};

use super::DecodedBatch;

fn decode_error(error: impl std::fmt::Display) -> VideoDecodeError {
    VideoDecodeError::Decode(error.to_string())
}

/// The transport hands over complete pictures only.
#[cfg(any(feature = "software-video", feature = "software-av1"))]
const NO_PICTURE: &str = "the unit gave no picture";

fn software_frame(
    unit: UnitInfo,
    color: ColorInfo,
    (width, height): (usize, usize),
    pixels: PooledPixels,
) -> Result<DecodedVideoFrame, VideoDecodeError> {
    let side = |side| u32::try_from(side).map_err(|_| VideoDecodeError::InvalidDimensions);
    Ok(DecodedVideoFrame {
        frame_number: unit.frame_number,
        presentation_time_us: unit.presentation_time_us,
        hdr: color.pq,
        width: side(width)?,
        height: side(height)?,
        pixels: super::FramePixels::Pooled(pixels.into()),
    })
}

#[cfg(feature = "software-video")]
pub struct H264Decoder {
    decoder: openh264::decoder::Decoder,
    /// The previous unit gave no picture.
    damaged: bool,
    pool: PicturePool,
}

#[cfg(feature = "software-video")]
impl H264Decoder {
    pub fn new() -> Result<Self, VideoDecodeError> {
        Ok(Self {
            decoder: open_h264()?,
            damaged: false,
            pool: PicturePool::default(),
        })
    }

    pub fn decode(
        &mut self,
        encoded: &[u8],
        unit: UnitInfo,
    ) -> Result<Option<DecodedVideoFrame>, VideoDecodeError> {
        let batch = self.decode_latest(encoded, unit, true)?;
        Ok(batch.and_then(|batch| batch.latest))
    }

    pub(crate) fn decode_latest(
        &mut self,
        encoded: &[u8],
        unit: UnitInfo,
        wanted: bool,
    ) -> Result<Option<DecodedBatch>, VideoDecodeError> {
        // OpenH264 keeps what is left of a damaged unit. It reports that again
        // at the first slice of the next one and skips the slices behind it,
        // so without a new decoder every later keyframe would fail as well.
        if std::mem::replace(&mut self.damaged, true) {
            self.decoder = open_h264()?;
        }
        let picture = self.decoder.decode(encoded).map_err(decode_error)?;
        // It also drops damaged units without an error.
        let picture = picture.ok_or_else(|| decode_error(NO_PICTURE))?;
        self.damaged = false;
        let convert = wanted.then_some(|picture| convert_h264(&picture, unit, &self.pool));
        DecodedBatch::convert_latest([picture], convert)
    }
}

#[cfg(feature = "software-video")]
fn open_h264() -> Result<openh264::decoder::Decoder, VideoDecodeError> {
    openh264::decoder::Decoder::new().map_err(|error| VideoDecodeError::Create(error.to_string()))
}

#[cfg(feature = "software-video")]
fn convert_h264(
    picture: &openh264::decoder::DecodedYUV<'_>,
    unit: UnitInfo,
    pool: &PicturePool,
) -> Result<DecodedVideoFrame, VideoDecodeError> {
    use openh264::formats::YUVSource;
    let size @ (width, height) = picture.dimensions();
    // H.264 streams are 8-bit, so they are never HDR.
    let color = ColorInfo {
        pq: false,
        ..unit.color
    };
    let pixels = if color == ColorInfo::negotiated(0, false) {
        // OpenH264 ships a converter for limited BT.601, which is what SDR
        // asks for. As a dependency it is also optimised in debug builds.
        pool.fill(|rgba| {
            super::pool::fit(rgba, width * height * 4);
            picture.write_rgba8(rgba);
            Ok::<_, VideoDecodeError>(())
        })?
    } else {
        let (luma, cb, cr) = picture.strides();
        let plane = |samples, stride| Plane {
            samples,
            stride,
            step: 1,
        };
        let image = YuvImage {
            width,
            height,
            luma: plane(picture.y(), luma),
            cb: plane(picture.u(), cb),
            cr: plane(picture.v(), cr),
            subsampling: (1, 1),
            bit_depth: 8,
            padding: 0,
        };
        pool.fill(|rgba| write_rgba(&image, color, rgba))?
    };
    software_frame(unit, color, size, pixels)
}

/// A slice that announces a new picture and ends there. The decoder completes
/// a picture when the next one begins, which would hold every frame back by
/// one. It stores the current picture as soon as it reads that announcement
/// and then rejects the rest without any other effect.
#[cfg(feature = "software-hevc")]
const NEXT_PICTURE: [u8; 3] = [0x00, 0x01, 0x80];

#[cfg(feature = "software-hevc")]
pub struct HevcDecoder {
    decoder: rusty_h265::Decoder,
    /// Matrix, transfer and range from the last sequence parameter set.
    signalled: (u8, u8, bool),
    pool: PicturePool,
}

#[cfg(feature = "software-hevc")]
impl HevcDecoder {
    pub fn new() -> Self {
        Self {
            decoder: rusty_h265::Decoder::new(),
            signalled: (0, 0, false),
            pool: PicturePool::default(),
        }
    }

    pub fn decode(
        &mut self,
        encoded: &[u8],
        unit: UnitInfo,
    ) -> Result<Vec<DecodedVideoFrame>, VideoDecodeError> {
        let pictures = self.pictures(encoded)?;
        let color = self.color(unit);
        pictures
            .iter()
            .map(|picture| convert_hevc(picture, unit, color, &self.pool))
            .collect()
    }

    pub(crate) fn decode_latest(
        &mut self,
        encoded: &[u8],
        unit: UnitInfo,
        wanted: bool,
    ) -> Result<Option<DecodedBatch>, VideoDecodeError> {
        let pictures = self.pictures(encoded)?;
        let color = self.color(unit);
        let convert = wanted.then_some(|picture| convert_hevc(&picture, unit, color, &self.pool));
        DecodedBatch::convert_latest(pictures, convert)
    }

    fn color(&self, unit: UnitInfo) -> ColorInfo {
        let (matrix, transfer, full_range) = self.signalled;
        unit.color.signalled(matrix, transfer, full_range)
    }

    fn pictures(&mut self, encoded: &[u8]) -> Result<Vec<rusty_h265::Frame>, VideoDecodeError> {
        let invented = self.decoder.stats.generated_refs;
        let mut failure = None;
        for nal in rusty_h265::nal::split_annex_b(encoded) {
            if let Some(color) = sequence_color(nal) {
                self.signalled = color;
            }
            if let Err(error) = self.decoder.push_nal(nal, None) {
                failure.get_or_insert_with(|| hevc_error(error));
            }
        }
        let _ = self.decoder.push_nal(&NEXT_PICTURE, None);
        let pictures = std::iter::from_fn(|| self.decoder.next_frame().ok()).collect();
        // A picture with a damaged slice or a grey stand-in for a missing
        // reference comes out like any other. Drop it with its unit.
        if self.decoder.stats.generated_refs != invented {
            failure.get_or_insert_with(|| decode_error("a reference picture is missing"));
        }
        failure.map_or(Ok(pictures), Err)
    }
}

/// Matrix, transfer and range if this NAL unit is a sequence parameter set.
/// The codes are zero where the set leaves them open.
#[cfg(feature = "software-hevc")]
fn sequence_color(nal: &[u8]) -> Option<(u8, u8, bool)> {
    use rusty_h265::{nal, ps::parse_sps};
    if nal::NalHeader::parse(nal)?.nal_type != nal::NalType::Sps {
        return None;
    }
    let sps = parse_sps(&nal::unescape(&nal[2..]).data).ok()?;
    Some(sps.vui.as_ref().map_or((0, 0, false), |vui| {
        (
            vui.matrix_coeffs,
            vui.transfer_characteristics,
            vui.video_full_range_flag,
        )
    }))
}

/// The H.273 matrix code of the sequence that starts with this unit, for a
/// system decoder that does not report it.
#[cfg(all(windows, hardware_decoder, feature = "software-hevc"))]
pub(crate) fn hevc_matrix_code(encoded: &[u8]) -> Option<u8> {
    // Parameter sets are short and come first. Most units have none, and
    // their slices are too long to search for every picture.
    let start = &encoded[..encoded.len().min(1024)];
    rusty_h265::nal::split_annex_b(start)
        .into_iter()
        .find_map(sequence_color)
        .map(|(matrix, ..)| matrix)
}

#[cfg(feature = "software-hevc")]
fn hevc_error(error: rusty_h265::Error) -> VideoDecodeError {
    match error {
        rusty_h265::Error::Unsupported(reason) => VideoDecodeError::Unsupported(reason),
        error => decode_error(error),
    }
}

#[cfg(feature = "software-hevc")]
impl Default for HevcDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "software-hevc")]
fn convert_hevc(
    frame: &rusty_h265::Frame,
    unit: UnitInfo,
    color: ColorInfo,
    pool: &PicturePool,
) -> Result<DecodedVideoFrame, VideoDecodeError> {
    let picture = &frame.picture;
    let (left, top, width, height) = picture.crop;
    let subsampling = match picture.chroma_format_idc {
        1 => (1, 1),
        2 => (1, 0),
        3 => (0, 0),
        _ => return Err(VideoDecodeError::InvalidDimensions),
    };
    if picture.bit_depth_luma != picture.bit_depth_chroma {
        return Err(decode_error("luma and chroma have different bit depths"));
    }
    let plane = |index: usize, (across, down): (u32, u32)| {
        let plane = &picture.planes[index];
        let start = (top >> down) * plane.stride + (left >> across);
        Plane {
            samples: plane.data.get(start..).unwrap_or_default(),
            stride: plane.stride,
            step: 1,
        }
    };
    let image = YuvImage {
        width,
        height,
        luma: plane(0, (0, 0)),
        cb: plane(1, subsampling),
        cr: plane(2, subsampling),
        subsampling,
        bit_depth: u32::from(picture.bit_depth_luma),
        padding: 0,
    };
    let pixels = pool.fill(|rgba| write_rgba(&image, color, rgba))?;
    software_frame(unit, color, (width, height), pixels)
}

#[cfg(feature = "software-av1")]
type Av1Pictures = Result<Vec<filmcraft_av1::Picture>, filmcraft_av1::Error>;

/// Decodes on a thread of its own. If one of the crate's frame workers panics
/// on a damaged unit, waiting for its picture never ends. The stream must be
/// able to walk away from that and start over with a new decoder.
#[cfg(feature = "software-av1")]
pub struct Av1Decoder {
    units: std::sync::mpsc::Sender<Vec<u8>>,
    pictures: std::sync::mpsc::Receiver<Av1Pictures>,
    patience: std::time::Duration,
    pool: PicturePool,
}

#[cfg(feature = "software-av1")]
impl Av1Decoder {
    /// Tiles the host should split a picture into, so that threads can share
    /// it. Without them only the loop filters run in parallel.
    pub fn preferred_tiles() -> u8 {
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        if cores >= 4 { 4 } else { 1 }
    }

    pub fn new() -> Result<Self, VideoDecodeError> {
        let (units, jobs) = std::sync::mpsc::channel::<Vec<u8>>();
        let (results, pictures) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("marslight-av1".into())
            .spawn(move || {
                let mut decoder = filmcraft_av1::Decoder::new();
                for unit in jobs {
                    if results.send(decode_av1(&mut decoder, &unit)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| VideoDecodeError::Create(error.to_string()))?;
        Ok(Self {
            units,
            pictures,
            patience: std::time::Duration::from_secs(3),
            pool: PicturePool::default(),
        })
    }

    pub fn decode(
        &mut self,
        encoded: &[u8],
        unit: UnitInfo,
    ) -> Result<Vec<DecodedVideoFrame>, VideoDecodeError> {
        self.pictures(encoded)?
            .iter()
            .map(|picture| convert_av1(picture, unit, &self.pool))
            .collect()
    }

    pub(crate) fn decode_latest(
        &mut self,
        encoded: &[u8],
        unit: UnitInfo,
        wanted: bool,
    ) -> Result<Option<DecodedBatch>, VideoDecodeError> {
        let pictures = self.pictures(encoded)?;
        let convert = wanted.then_some(|picture| convert_av1(&picture, unit, &self.pool));
        DecodedBatch::convert_latest(pictures, convert)
    }

    fn pictures(
        &mut self,
        encoded: &[u8],
    ) -> Result<Vec<filmcraft_av1::Picture>, VideoDecodeError> {
        self.units
            .send(encoded.to_vec())
            .map_err(|_| VideoDecodeError::Stopped)?;
        let pictures = self
            .pictures
            .recv_timeout(self.patience)
            .map_err(|_| VideoDecodeError::Stopped)?
            .map_err(decode_error)?;
        // The pictures after it would refer to an older one without an error.
        if pictures.is_empty() {
            return Err(decode_error(NO_PICTURE));
        }
        Ok(pictures)
    }
}

/// Every picture of one unit. The frame threads would otherwise hand them out
/// several calls later, and pictures from before an error after it.
#[cfg(feature = "software-av1")]
fn decode_av1(decoder: &mut filmcraft_av1::Decoder, unit: &[u8]) -> Av1Pictures {
    let ready = decoder.decode_pts(unit, 0);
    let rest = decoder.flush_result();
    let mut pictures = ready?;
    pictures.append(&mut rest?);
    Ok(pictures)
}

#[cfg(feature = "software-av1")]
fn convert_av1(
    picture: &filmcraft_av1::Picture,
    unit: UnitInfo,
    pool: &PicturePool,
) -> Result<DecodedVideoFrame, VideoDecodeError> {
    let color = unit.color.signalled(
        picture.matrix_coefficients,
        picture.transfer_characteristics,
        picture.full_range,
    );
    let plane = |index: usize| Plane {
        samples: picture.planes[index].as_slice(),
        stride: picture.plane_width(index) as usize,
        step: 1,
    };
    let size @ (width, height) = (picture.width as usize, picture.height as usize);
    let image = YuvImage {
        width,
        height,
        luma: plane(0),
        cb: plane(1),
        cr: plane(2),
        subsampling: (
            u32::from(picture.subsampling_x),
            u32::from(picture.subsampling_y),
        ),
        bit_depth: u32::from(picture.bit_depth),
        padding: 0,
    };
    let pixels = pool.fill(|rgba| write_rgba(&image, color, rgba))?;
    software_frame(unit, color, size, pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(frame_number: i32) -> UnitInfo {
        UnitInfo {
            frame_number,
            presentation_time_us: 16_667 * frame_number as u64,
            color: ColorInfo::negotiated(0, false),
        }
    }

    #[cfg(any(feature = "software-hevc", feature = "software-av1"))]
    fn base64(text: &str) -> Vec<u8> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        STANDARD.decode(text).unwrap()
    }

    fn assert_color(frame: &DecodedVideoFrame, expected: [u8; 3]) {
        let middle = (frame.height / 2 * frame.width + frame.width / 2) as usize * 4;
        let pixel = &frame.pixels.as_rgba().unwrap()[middle..middle + 4];
        assert!(
            pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 6) && pixel[3] == 255,
            "{pixel:?} instead of {expected:?}"
        );
    }

    #[test]
    #[cfg(feature = "software-video")]
    fn h264_decodes_an_encoded_idr_with_frame_timing_and_pixel_channels() {
        use openh264::{
            encoder::Encoder,
            formats::{RgbSliceU8, YUVBuffer},
        };
        let red = [255, 0, 0].repeat(128 * 128);
        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&red, (128, 128)));
        let mut encoder = Encoder::new().unwrap();
        let idr = encoder.encode(&yuv).unwrap().to_vec();
        let frame = H264Decoder::new()
            .unwrap()
            .decode(&idr, unit(17))
            .unwrap()
            .unwrap();
        assert_eq!((frame.width, frame.height), (128, 128));
        assert_eq!(
            (frame.frame_number, frame.presentation_time_us),
            (17, 17 * 16_667)
        );
        assert_eq!(frame.pixels.as_rgba().unwrap().len(), 128 * 128 * 4);
        assert_color(&frame, [255, 0, 0]);
    }

    /// Both H.264 paths have to agree where they overlap, and the matrix has
    /// to follow what was negotiated where only one of them applies.
    #[test]
    #[cfg(feature = "software-video")]
    fn h264_follows_the_negotiated_matrix() {
        use openh264::{encoder::Encoder, formats::YUVBuffer};
        let mut planes = vec![145; 128 * 128];
        planes.extend(vec![54; 64 * 64]);
        planes.extend(vec![34; 64 * 64]);
        let mut encoder = Encoder::new().unwrap();
        let idr = encoder
            .encode(&YUVBuffer::from_vec(planes, 128, 128))
            .unwrap()
            .to_vec();
        let decode = |color| {
            let info = UnitInfo { color, ..unit(1) };
            let frame = H264Decoder::new().unwrap().decode(&idr, info).unwrap();
            frame.unwrap()
        };
        // Limited BT.601 green, by OpenH264's converter and by the shared one.
        let crate_path = decode(ColorInfo::negotiated(0, false));
        assert_color(&crate_path, [0, 255, 0]);
        let full = ColorInfo {
            full_range: true,
            ..ColorInfo::negotiated(0, false)
        };
        assert_color(&decode(full), [13, 238, 14]);
        assert_color(&decode(ColorInfo::negotiated(1, false)), [0, 217, 0]);
        // An 8-bit stream cannot be HDR10, whatever the host's display does.
        let hdr = decode(ColorInfo::negotiated(0, true));
        assert_eq!(hdr, crate_path);
    }

    /// A stream with four slices per picture and no access unit delimiters, as
    /// common-c delivers it. Every fourth picture is a keyframe.
    #[cfg(feature = "software-video")]
    fn sliced_h264() -> Vec<Vec<u8>> {
        use openh264::{
            OpenH264API,
            encoder::{Encoder, EncoderConfig, RateControlMode},
            formats::YUVBuffer,
        };
        let config = EncoderConfig::new()
            .skip_frames(false)
            .rate_control_mode(RateControlMode::Off)
            .max_slice_len(4000);
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config).unwrap();
        (0..12_usize)
            .map(|number| {
                if number.is_multiple_of(4) {
                    encoder.force_intra_frame();
                }
                let luma = (0..256 * 144_usize).map(|at| (at * at / 97 + number * 40) as u8);
                let planes = luma.chain([128; 128 * 144]).collect();
                let picture = YUVBuffer::from_vec(planes, 256, 144);
                encoder.encode(&picture).unwrap().to_vec()
            })
            .collect()
    }

    #[test]
    #[cfg(feature = "software-video")]
    fn h264_recovers_at_the_first_keyframe_after_a_damaged_unit() {
        let units = sliced_h264();
        let slices = |unit: &[u8]| unit.windows(4).filter(|at| at[..3] == [0, 0, 1]).count();
        assert!(slices(&units[2]) >= 3, "{} slices", slices(&units[2]));
        let cut = units[2][..units[2].len() / 2].to_vec();
        // OpenH264 skips a unit type that it does not know without an error.
        let mut unknown = units[2].clone();
        unknown[4] ^= 0x10;
        for (what, damaged) in [("cut", cut), ("unknown", unknown)] {
            for latest in [false, true] {
                let mut decoder = H264Decoder::new().unwrap();
                let mut shows = |data: &[u8], number| {
                    if latest {
                        decoder
                            .decode_latest(data, unit(number), false)
                            .map(|batch| batch.is_some())
                    } else {
                        decoder
                            .decode(data, unit(number))
                            .map(|frame| frame.is_some())
                    }
                };
                for (number, data) in (0..).zip(&units[..2]) {
                    assert!(shows(data, number).unwrap());
                }
                assert!(shows(&damaged, 2).is_err(), "{what}");
                for (number, data) in (4..).zip(&units[4..]) {
                    let shown = shows(data, number);
                    assert!(
                        matches!(shown, Ok(true)),
                        "{what}, unit {number}: {shown:?}"
                    );
                }
            }
        }
    }

    // An IDR frame and two frames that each refer to the one before: a blue
    // square moving right over red, encoded by libx265 without B-frames.
    #[cfg(feature = "software-hevc")]
    fn moving_square() -> [Vec<u8>; 3] {
        let stream = base64(concat!(
            "AAAAAUABDAH//wFgAAADAJAAAAMAAAMAHroCQAAAAAFCAQEBYAAAAwCQAAADAAAD",
            "AB6gIIEFlukpMLwFoCAAAAMAIAAAB4EAAAABRAHAcYESAAABKAGsLYCqcf1oHUgF",
            "tjBWHJbqCYOgovP/XoHr+kxe7qvM8qCNCPHG/0Puq426vZUP7D8w4UCj3TJfqe1C",
            "1lVl+Yl6CholUbT5k9iO7n04YmvpoRj9cvPvjTsJ1Dam1/jG7iSWyfgKtEVLrb66",
            "8uukmJsCduKflq1T2hNAJUKS0Gls76ufG3IgG2CvrJ481Tk/r4ra4nMbwAAAAAEC",
            "AdAJeIHMFl77yeK/jiAI/XQCoVDQ8K58jrh2hh875avvwiZ/lcr3M1bwt5EHBnOm",
            "v013No3UmGijgCu0N+8CgRglmpZOnO/ffpvYWT50NmNPF8L/LnmF6uMVp3+rQyj9",
            "i9O2iOZPXbBVHwqAK/6d/Q9Kt9tu0lszKAAAAAECAdAR/iBxz0K1yZJo/n8BUKho",
            "eFc+R1w7Qw+d8tX34RM/yuV7mXZQv1n18bekODN7vfsX3zGIDM0RSfPpALTtrga4"
        ));
        let (first, rest) = stream.split_at(235);
        let (second, third) = rest.split_at(126);
        [first.into(), second.into(), third.into()]
    }

    /// One frame at the PQ code for 203 nits, announced as HDR10. The units
    /// below still carry SDR, as they do while the host switches.
    #[cfg(feature = "software-hevc")]
    const HDR10_HEVC: &str = concat!(
        "AAAAAUABDAH//wIgAAADAJAAAAMAAAMAHroCQAAAAAFCAQECIAAAAwCQAAADAAAD",
        "AB6gIIEE2W6SkwuahIgEggAAAwACAAADAHgQAAAAAUQBwHGBEgAAASgBreDRFm6V",
        "m3CzKuA="
    );

    #[test]
    #[cfg(feature = "software-hevc")]
    fn hevc_returns_each_picture_with_its_own_unit() {
        let mut decoder = HevcDecoder::new();
        for (index, data) in (0..).zip(moving_square()) {
            // No unit ends its sequence, just like in a running stream.
            let frames = decoder.decode(&data, unit(index)).unwrap();
            let [frame] = frames.as_slice() else {
                panic!("unit {index} returned {} pictures", frames.len());
            };
            assert_eq!(frame.frame_number, index);
            assert!(!frame.hdr);
            // The left edge of the square is at 24, 40 and 56.
            let left = 24 + 16 * index as usize;
            for (x, blue) in [(left - 8, false), (left + 5, true)] {
                let pixel = &frame.pixels.as_rgba().unwrap()[(32 * 64 + x) * 4..][..3];
                assert_eq!(pixel[2] > 180, blue, "unit {index}, x {x}: {pixel:?}");
                assert_eq!(pixel[0] > 180, !blue, "unit {index}, x {x}: {pixel:?}");
            }
        }
    }

    #[test]
    #[cfg(feature = "software-hevc")]
    fn hevc_never_shows_a_damaged_picture_and_recovers_at_a_keyframe() {
        let [key, second, third] = moving_square();
        let mut decoder = HevcDecoder::new();
        assert_eq!(decoder.decode(&key, unit(0)).unwrap().len(), 1);
        // The slice stops in the middle of its picture.
        assert!(decoder.decode(&second[..40], unit(1)).is_err());
        let frames = decoder.decode(&key, unit(2)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].frame_number, 2);
        // A frame went missing, so the next one has nothing to refer to.
        assert!(decoder.decode(&third, unit(4)).is_err());
        assert_eq!(decoder.decode(&key, unit(5)).unwrap().len(), 1);
        assert_eq!(decoder.decode(&second, unit(6)).unwrap().len(), 1);
    }

    /// The keyframe of a GPU that failed during a 4:4:4 stream.
    #[test]
    #[cfg(feature = "software-hevc")]
    fn hevc_444_is_not_mistaken_for_a_damaged_picture() {
        let full_chroma = base64(concat!(
            "AAAAAUABDAH//wQIAAADAJ4IAAADAAA/moCQAAAAAUIBAQQIAAADAJ4IAAADAAA/",
            "kAEBAICyzVJI214C0BAAAAMAEAAAAwPAgAAAAAFEAcFyhgxiJAAAASgBr3jrANH/",
            "+Ixf/LnsPpcc/rf22vgoKjI0ADHA8xFAAAADAAADAAADAA1o"
        ));
        let mut decoder = HevcDecoder::new();
        assert!(matches!(
            decoder.decode(&full_chroma, unit(1)),
            Err(VideoDecodeError::Unsupported(_))
        ));
        // Damage is a reason to ask for a keyframe and not to give up.
        let [key, second, _] = moving_square();
        assert_eq!(decoder.decode(&key, unit(2)).unwrap().len(), 1);
        assert!(matches!(
            decoder.decode(&second[..40], unit(3)),
            Err(VideoDecodeError::Decode(_))
        ));
    }

    #[test]
    #[cfg(feature = "software-hevc")]
    fn hevc_takes_its_colours_from_the_stream() {
        let mut decoder = HevcDecoder::new();
        let frames = decoder.decode(&base64(HDR10_HEVC), unit(1)).unwrap();
        assert!(frames[0].hdr);
        assert_color(&frames[0], [240; 3]);
        // The next sequence says nothing, so the negotiated values are back.
        let [key, ..] = moving_square();
        assert!(!decoder.decode(&key, unit(2)).unwrap()[0].hdr);
    }

    #[test]
    #[cfg(all(windows, hardware_decoder, feature = "software-hevc"))]
    fn hevc_matrix_is_read_from_units_that_start_a_sequence() {
        assert_eq!(hevc_matrix_code(&base64(HDR10_HEVC)), Some(9));
        let [key, second, _] = moving_square();
        // The set is there and leaves the matrix open.
        assert_eq!(hevc_matrix_code(&key), Some(0));
        assert_eq!(hevc_matrix_code(&second), None);
        assert_eq!(hevc_matrix_code(&key[..60]), None);
        assert_eq!(hevc_matrix_code(&[]), None);
    }

    // One 64x64 frame each, red and blue, encoded by libaom-av1.
    #[cfg(feature = "software-av1")]
    const RED_AV1: &str = "EgAKCgAAAAKv/5tfMAgyFBAAwAAAAoAAAAoFeVJuQ9k6RgIo";
    #[cfg(feature = "software-av1")]
    const BLUE_AV1: &str = "EgAKCgAAAAKv/5tfMAgyFBAAwAAAAoAAAAoFdqTWLx/6HjzY";
    /// The AV1 twin of `HDR10_HEVC`.
    #[cfg(feature = "software-av1")]
    const HDR10_AV1: &str = "EgAKDQAAAAKv/5tfKhIgEggyEhAAk4AYYYYgAADDLmDNY2XKwA==";

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_returns_each_picture_with_its_own_unit() {
        let mut decoder = Av1Decoder::new().unwrap();
        let units = [(RED_AV1, [254, 0, 0]), (BLUE_AV1, [0, 0, 254])];
        for (index, (data, color)) in (0..).zip(units.into_iter().cycle().take(12)) {
            let frames = decoder.decode(&base64(data), unit(index)).unwrap();
            assert_eq!(frames.len(), 1, "unit {index}");
            assert_eq!(frames[0].frame_number, index);
            assert_color(&frames[0], color);
        }
    }

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_error_does_not_leak_into_the_next_unit() {
        let mut decoder = Av1Decoder::new().unwrap();
        // The first picture is fine and the bytes behind it are not.
        let damaged = [base64(RED_AV1), vec![0xff; 8]].concat();
        assert!(matches!(
            decoder.decode(&damaged, unit(1)),
            Err(VideoDecodeError::Decode(_))
        ));
        let frames = decoder.decode(&base64(BLUE_AV1), unit(2)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_color(&frames[0], [0, 0, 254]);
    }

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_reports_a_unit_without_a_picture() {
        let mut decoder = Av1Decoder::new().unwrap();
        assert_eq!(decoder.decode(&base64(RED_AV1), unit(1)).unwrap().len(), 1);
        // A frame header that turned into a unit type nobody uses.
        let mut unknown = base64(BLUE_AV1);
        let frame = unknown.iter().position(|&byte| byte == 0x32).unwrap();
        unknown[frame] = 0x4a;
        for damaged in [unknown, vec![0x12, 0]] {
            assert!(matches!(
                decoder.decode(&damaged, unit(2)),
                Err(VideoDecodeError::Decode(_))
            ));
        }
        let frames = decoder.decode(&base64(BLUE_AV1), unit(3)).unwrap();
        assert_color(&frames[0], [0, 0, 254]);
    }

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_takes_its_colours_from_the_stream() {
        let mut decoder = Av1Decoder::new().unwrap();
        let frames = decoder.decode(&base64(HDR10_AV1), unit(1)).unwrap();
        assert!(frames[0].hdr);
        assert_color(&frames[0], [240; 3]);
    }

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_reports_a_dead_or_stuck_decoder_instead_of_waiting_for_it() {
        for stuck in [false, true] {
            let (units, jobs) = std::sync::mpsc::channel();
            let (results, pictures) = std::sync::mpsc::channel();
            let mut decoder = Av1Decoder {
                units,
                pictures,
                patience: std::time::Duration::from_millis(5),
                pool: PicturePool::default(),
            };
            let silent = stuck.then_some((jobs, results));
            assert!(matches!(
                decoder.decode(&[0x12, 0], unit(1)),
                Err(VideoDecodeError::Stopped)
            ));
            drop(silent);
        }
    }

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_streaming_matches_the_last_public_output() {
        let both = [base64(RED_AV1), base64(BLUE_AV1)].concat();
        let mut decoder = Av1Decoder::new().unwrap();
        let all = decoder.decode(&both, unit(7)).unwrap();
        assert_eq!(all.len(), 2);
        assert!(
            all[0].pixels.as_rgba().unwrap()[0] > 180 && all[1].pixels.as_rgba().unwrap()[2] > 180
        );
        let batch = decoder
            .decode_latest(&both, unit(7), true)
            .unwrap()
            .unwrap();
        assert_eq!(batch.replaced, 1);
        assert_eq!(batch.latest.as_ref(), all.last());
    }

    /// Without this a host that repairs a loss could not leave out a keyframe.
    #[test]
    #[cfg(feature = "software-hevc")]
    fn hevc_does_not_miss_a_lost_picture_that_nothing_refers_to() {
        crate::media::loss_clips::HEVC.check(|| {
            let mut decoder = HevcDecoder::new();
            move |data, number| decoder.decode(data, unit(number)).ok()?.pop()
        });
    }

    #[test]
    #[cfg(feature = "software-av1")]
    fn av1_does_not_miss_a_lost_picture_that_nothing_refers_to() {
        crate::media::loss_clips::AV1.check(|| {
            let mut decoder = Av1Decoder::new().unwrap();
            move |data, number| decoder.decode(data, unit(number)).ok()?.pop()
        });
    }

    /// A stream that catches up still needs every unit as a reference.
    #[test]
    #[cfg(feature = "software-hevc")]
    fn unwanted_pixels_are_not_converted_but_the_picture_stays_a_reference() {
        let units = moving_square();
        let mut decoder = HevcDecoder::new();
        for (index, data) in (0..).zip(&units[..2]) {
            let batch = decoder.decode_latest(data, unit(index), false);
            let batch = batch.unwrap().unwrap();
            assert!(batch.latest.is_none());
            assert_eq!(batch.replaced, 1);
        }
        let last = decoder.decode_latest(&units[2], unit(2), true);
        let mut complete = HevcDecoder::new();
        let expected = units.map(|data| complete.decode(&data, unit(2)).unwrap());
        assert_eq!(last.unwrap().unwrap().latest.as_ref(), expected[2].last());
    }
}
