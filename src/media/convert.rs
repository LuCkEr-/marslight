//! One Y'CbCr to RGBA8 path for every decoder that ends up in memory.
//!
//! Rows are plain integer loops over slices so LLVM can vectorise them. The
//! same source is compiled a second time for AVX2, because baseline x86-64
//! has neither eight-lane integers nor a packed 32-bit clamp.

use std::sync::LazyLock;

use super::pool::fit;
use super::{
    VideoDecodeError,
    tone_map::{self, ToneRow},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

/// What the numbers in a picture mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorInfo {
    pub matrix: Matrix,
    pub full_range: bool,
    /// HDR10: SMPTE 2084 transfer with BT.2020 primaries. Such a picture is
    /// tone-mapped, because the player composites in sRGB.
    ///
    /// There is no such flag for BT.2020 without PQ. Sunshine sends that when
    /// HDR was requested and the desktop is in SDR, and it then only swaps
    /// the matrix. The RGB values are still those of the sRGB desktop.
    pub pq: bool,
}

impl ColorInfo {
    /// The host sends limited range because `StreamConfiguration` asks for it.
    /// `colorspace` is one of the COLORSPACE_REC_* values of common-c.
    pub fn negotiated(colorspace: u8, hdr: bool) -> Self {
        Self {
            matrix: match colorspace {
                0 => Matrix::Bt601,
                1 => Matrix::Bt709,
                _ => Matrix::Bt2020,
            },
            full_range: false,
            pq: hdr,
        }
    }

    /// Prefer what the bitstream says about itself, given as H.273 codes. The
    /// negotiated values lag a few frames behind when the host switches HDR.
    pub fn signalled(self, matrix: u8, transfer: u8, full_range: bool) -> Self {
        Self {
            matrix: match matrix {
                1 => Matrix::Bt709,
                4..=6 => Matrix::Bt601,
                9 | 10 => Matrix::Bt2020,
                _ => self.matrix,
            },
            full_range,
            pq: match transfer {
                0 | 2 | 3 => self.pq,
                transfer => transfer == 16,
            },
        }
    }
}

/// Rows of one component, possibly interleaved with another one.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a, T> {
    pub samples: &'a [T],
    /// Distance between rows, in samples.
    pub stride: usize,
    /// Distance between neighbours in a row: 1 for a planar picture, 2 for
    /// the shared chroma plane of NV12 and P010.
    pub step: usize,
}

impl<T> Plane<'_, T> {
    fn holds(&self, width: usize, height: usize) -> bool {
        let needed = (height - 1)
            .checked_mul(self.stride)
            .and_then(|start| (width - 1).checked_mul(self.step)?.checked_add(start));
        self.step > 0 && needed.is_some_and(|last| last < self.samples.len())
    }

    #[inline(always)]
    fn row(&self, y: usize) -> &[T] {
        &self.samples[y * self.stride..]
    }
}

/// A decoded picture that still belongs to its decoder.
#[derive(Debug, Clone, Copy)]
pub struct YuvImage<'a, T> {
    pub width: usize,
    pub height: usize,
    pub luma: Plane<'a, T>,
    pub cb: Plane<'a, T>,
    pub cr: Plane<'a, T>,
    /// Chroma is halved this many times across and down: (1, 1) for 4:2:0.
    pub subsampling: (u32, u32),
    /// 8 to 12 bits.
    pub bit_depth: u32,
    /// Unused low bits below each sample. P010 has 6.
    pub padding: u32,
}

pub trait Sample: Copy + Into<u16> + Sync {}
impl Sample for u8 {}
impl Sample for u16 {}

/// Fractional bits of the 16-bit sums below. The widest matrix can reach
/// about 550 steps of 8-bit output before clamping, so 5 bits always fit.
const FRACTION: u32 = 5;

/// The matrix and range as fixed-point factors for high-half 16-bit
/// multiplies, which even baseline x86-64 does eight at a time.
struct Factors {
    black: i16,
    neutral: i16,
    luma_scale: u32,
    luma: i16,
    red_cr: i16,
    green_cb: i16,
    green_cr: i16,
    blue_cb: i16,
}

impl Factors {
    fn new(color: ColorInfo, bit_depth: u32) -> Self {
        let (kr, kb) = match color.matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let step = f64::from(1_u32 << (bit_depth - 8));
        let (black, luma_range, chroma_range) = if color.full_range {
            let top = f64::from((1_u32 << bit_depth) - 1);
            (0.0, top, top)
        } else {
            (16.0 * step, 219.0 * step, 224.0 * step)
        };
        // Codes are first shifted up to use all of an i16: luma has 15 bits
        // above black and chroma has 16 around neutral.
        let one = 255.0 * f64::from(1_u32 << (FRACTION + bit_depth));
        let chroma = |factor: f64| (one / chroma_range * factor).round() as i16;
        Self {
            black: black as i16,
            neutral: (128.0 * step) as i16,
            luma_scale: 15 - bit_depth,
            luma: (2.0 * one / luma_range).round() as i16,
            red_cr: chroma(2.0 * (1.0 - kr)),
            green_cb: chroma(-2.0 * kb * (1.0 - kb) / kg),
            green_cr: chroma(-2.0 * kr * (1.0 - kr) / kg),
            blue_cb: chroma(2.0 * (1.0 - kb)),
        }
    }

    /// R'G'B' of one pixel with `255 << (FRACTION - shift)` as white.
    #[inline(always)]
    fn rgb(&self, luma: i16, cb: i16, cr: i16, shift: u32) -> [u16; 3] {
        let high = |a: i16, b: i16| ((i32::from(a) * i32::from(b)) >> 16) as i16;
        let top = 255 << (FRACTION - shift);
        let light = high(luma, self.luma).wrapping_add(1 << (shift - 1));
        let fit = |value: i16| (value >> shift).clamp(0, top) as u16;
        [
            fit(light.wrapping_add(high(cr, self.red_cr))),
            fit(light
                .wrapping_add(high(cb, self.green_cb))
                .wrapping_add(high(cr, self.green_cr))),
            fit(light.wrapping_add(high(cb, self.blue_cb))),
        ]
    }
}

/// Opaque RGBA8 pixels, ready for the renderer.
pub fn to_rgba<T: Sample>(
    image: &YuvImage<'_, T>,
    color: ColorInfo,
) -> Result<Vec<u8>, VideoDecodeError> {
    let mut rgba = Vec::new();
    write_rgba(image, color, &mut rgba)?;
    Ok(rgba)
}

/// The same into the memory of an earlier picture. If the length differs, it
/// is replaced.
pub fn write_rgba<T: Sample>(
    image: &YuvImage<'_, T>,
    color: ColorInfo,
    rgba: &mut Vec<u8>,
) -> Result<(), VideoDecodeError> {
    let (width, height) = (image.width, image.height);
    let (across, down) = image.subsampling;
    let valid = width > 0
        && height > 0
        && (8..=12).contains(&image.bit_depth)
        && image.padding <= 16 - image.bit_depth
        && across <= 1
        && down <= 1
        && image.luma.holds(width, height)
        && [image.cb, image.cr]
            .iter()
            .all(|plane| plane.holds(width.div_ceil(1 << across), height.div_ceil(1 << down)));
    let length = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|_| valid)
        .ok_or(VideoDecodeError::InvalidDimensions)?;
    fit(rgba, length);
    let factors = Factors::new(color, image.bit_depth);
    let rows = height.div_ceil(threads(width * height, color.pq));
    std::thread::scope(|scope| {
        let mut strips = rgba.as_chunks_mut::<4>().0.chunks_mut(rows * width);
        let own = strips.next();
        for (index, strip) in strips.enumerate() {
            let (factors, first) = (&factors, (index + 1) * rows);
            scope.spawn(move || convert_rows(image, factors, color.pq, first, strip));
        }
        if let Some(strip) = own {
            convert_rows(image, &factors, color.pq, 0, strip);
        }
    });
    Ok(())
}

/// A thread has to save more time than it costs to start. That is the case
/// from 1440p on, and four times earlier for the longer tone-mapping loop.
/// Beyond four threads memory is the limit and the decoder needs the cores.
fn threads(pixels: usize, pq: bool) -> usize {
    static LIMIT: LazyLock<usize> = LazyLock::new(|| {
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        (cores / 2).clamp(1, 4)
    });
    let share = if pq { 1 << 19 } else { 1 << 21 };
    pixels.div_ceil(share).min(*LIMIT)
}

fn convert_rows<T: Sample>(
    image: &YuvImage<'_, T>,
    factors: &Factors,
    pq: bool,
    first: usize,
    rgba: &mut [[u8; 4]],
) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: The processor has AVX2, which is all the function needs.
        return unsafe { convert_rows_avx2(image, factors, pq, first, rgba) };
    }
    convert_rows_portable(image, factors, pq, first, rgba);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn convert_rows_avx2<T: Sample>(
    image: &YuvImage<'_, T>,
    factors: &Factors,
    pq: bool,
    first: usize,
    rgba: &mut [[u8; 4]],
) {
    convert_rows_portable(image, factors, pq, first, rgba);
}

/// Everything from here on is inlined into the two callers above, so that
/// each of them compiles it for its own instruction set.
#[inline(always)]
fn convert_rows_portable<T: Sample>(
    image: &YuvImage<'_, T>,
    factors: &Factors,
    pq: bool,
    first: usize,
    rgba: &mut [[u8; 4]],
) {
    let width = image.width;
    let mut cb = vec![0; width];
    let mut cr = vec![0; width];
    let mut toned = pq.then(|| ToneRow::new(width));
    let mut chroma_row = None;
    for (index, pixels) in rgba.chunks_exact_mut(width).enumerate() {
        let y = first + index;
        let row = y >> image.subsampling.1;
        if chroma_row.replace(row) != Some(row) {
            let halved = image.subsampling.0 == 1;
            let scale = factors.luma_scale + 1;
            let fit = |chroma: T| centre(chroma, image.padding, factors.neutral, scale);
            widen(&image.cb, row, halved, fit, &mut cb);
            widen(&image.cr, row, halved, fit, &mut cr);
        }
        let from_luma = |luma: T| centre(luma, image.padding, factors.black, factors.luma_scale);
        let source = image.luma.row(y).iter().zip(&cb).zip(&cr);
        if let Some(toned) = &mut toned {
            let [red, green, blue] = &mut toned.codes;
            let codes = red.iter_mut().zip(green).zip(blue);
            for (((r, g), b), ((&luma, &cb), &cr)) in codes.zip(source) {
                let shift = FRACTION - tone_map::CODE_BITS;
                [*r, *g, *b] = factors.rgb(from_luma(luma), cb, cr, shift);
            }
            toned.write(pixels);
        } else {
            for (pixel, ((&luma, &cb), &cr)) in pixels.iter_mut().zip(source) {
                let [r, g, b] = factors.rgb(from_luma(luma), cb, cr, FRACTION);
                *pixel = [r as u8, g as u8, b as u8, u8::MAX];
            }
        }
    }
}

/// A sample without its padding, as a distance from black or neutral.
#[inline(always)]
fn centre<T: Sample>(sample: T, padding: u32, offset: i16, scale: u32) -> i16 {
    ((sample.into() >> padding) as i16).wrapping_sub(offset) << scale
}

/// Repeat each chroma sample over the pixels it covers.
#[inline(always)]
fn widen<T: Sample>(
    plane: &Plane<'_, T>,
    row: usize,
    halved: bool,
    fit: impl Fn(T) -> i16,
    out: &mut [i16],
) {
    let samples = plane.row(row);
    // Constant steps and pair sizes are what lets the loops vectorise.
    match (halved, plane.step) {
        (true, 1) => widen_pairs(samples.iter(), fit, out),
        (true, 2) => widen_pairs(samples.iter().step_by(2), fit, out),
        (true, step) => widen_pairs(samples.iter().step_by(step), fit, out),
        (false, step) => {
            for (out, &sample) in out.iter_mut().zip(samples.iter().step_by(step)) {
                *out = fit(sample);
            }
        }
    }
}

#[inline(always)]
fn widen_pairs<'a, T: Sample + 'a>(
    mut samples: impl Iterator<Item = &'a T>,
    fit: impl Fn(T) -> i16,
    out: &mut [i16],
) {
    let (pairs, last) = out.as_chunks_mut::<2>();
    for (pair, &sample) in pairs.iter_mut().zip(&mut samples) {
        *pair = [fit(sample); 2];
    }
    // An odd width ends on half a pair.
    if let ([last], Some(&sample)) = (last, samples.next()) {
        *last = fit(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MATRICES: [(Matrix, f64, f64); 3] = [
        (Matrix::Bt601, 0.299, 0.114),
        (Matrix::Bt709, 0.2126, 0.0722),
        (Matrix::Bt2020, 0.2627, 0.0593),
    ];

    /// Y'CbCr codes of an R'G'B' colour, straight from the H.273 equations.
    pub(in crate::media) fn encode(
        [r, g, b]: [f64; 3],
        (_, kr, kb): (Matrix, f64, f64),
        full_range: bool,
        bits: u32,
    ) -> [u16; 3] {
        let y = kr * r + (1.0 - kr - kb) * g + kb * b;
        let (cb, cr) = ((b - y) / (2.0 - 2.0 * kb), (r - y) / (2.0 - 2.0 * kr));
        let (step, top) = (f64::from(1 << (bits - 8)), f64::from((1_u32 << bits) - 1));
        let codes = if full_range {
            [y * top, cb * top + 128.0 * step, cr * top + 128.0 * step]
        } else {
            [
                (16.0 + 219.0 * y) * step,
                (128.0 + 224.0 * cb) * step,
                (128.0 + 224.0 * cr) * step,
            ]
        };
        codes.map(|code| code.round().clamp(0.0, top) as u16)
    }

    /// The same equations backwards, without any fixed-point shortcut.
    fn decode(
        [y, cb, cr]: [u16; 3],
        (_, kr, kb): (Matrix, f64, f64),
        full: bool,
        bits: u32,
    ) -> [f64; 3] {
        let (step, top) = (f64::from(1 << (bits - 8)), f64::from((1_u32 << bits) - 1));
        let chroma =
            |code: u16| (f64::from(code) - 128.0 * step) / if full { top } else { 224.0 * step };
        let y = if full {
            f64::from(y) / top
        } else {
            (f64::from(y) - 16.0 * step) / (219.0 * step)
        };
        let (r, b) = (
            y + (2.0 - 2.0 * kr) * chroma(cr),
            y + (2.0 - 2.0 * kb) * chroma(cb),
        );
        let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
        [r, g, b].map(|value| value.clamp(0.0, 1.0) * 255.0)
    }

    fn planar<'a>(
        planes: &'a [Vec<u16>; 3],
        (width, height): (usize, usize),
        subsampling: (u32, u32),
        bit_depth: u32,
    ) -> YuvImage<'a, u16> {
        let chroma = width.div_ceil(1 << subsampling.0);
        let plane = |index: usize, stride| Plane {
            samples: &planes[index],
            stride,
            step: 1,
        };
        YuvImage {
            width,
            height,
            luma: plane(0, width),
            cb: plane(1, chroma),
            cr: plane(2, chroma),
            subsampling,
            bit_depth,
            padding: 0,
        }
    }

    fn sdr(matrix: Matrix, full_range: bool) -> ColorInfo {
        ColorInfo {
            matrix,
            full_range,
            pq: false,
        }
    }

    /// Reproducible codes across the whole range, valid and out of range.
    fn noise(length: usize, bits: u32, seed: u32) -> Vec<u16> {
        let mut state = seed;
        (0..length)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> (32 - bits)) as u16
            })
            .collect()
    }

    #[test]
    fn every_matrix_range_depth_and_row_width_matches_the_exact_equations() {
        for (width, height) in (1..=33_usize).map(|width| (width, 1 + width % 4)) {
            for matrix in MATRICES {
                for (full, bits) in [(false, 8), (true, 8), (false, 10), (true, 10), (false, 12)] {
                    for subsampling in [(1, 1), (1, 0), (0, 0)] {
                        let columns = width.div_ceil(1 << subsampling.0);
                        let chroma = columns * height.div_ceil(1 << subsampling.1);
                        let planes = [
                            noise(width * height, bits, 1),
                            noise(chroma, bits, 2),
                            noise(chroma, bits, 3),
                        ];
                        let image = planar(&planes, (width, height), subsampling, bits);
                        let rgba = to_rgba(&image, sdr(matrix.0, full)).unwrap();
                        assert_eq!(rgba.len(), width * height * 4);
                        for (index, pixel) in rgba.as_chunks::<4>().0.iter().enumerate() {
                            let (x, y) = (index % width, index / width);
                            let c = (y >> subsampling.1) * columns + (x >> subsampling.0);
                            let codes = [planes[0][index], planes[1][c], planes[2][c]];
                            let exact = decode(codes, matrix, full, bits);
                            for (value, exact) in pixel.iter().zip(exact) {
                                assert!(
                                    (f64::from(*value) - exact).abs() <= 1.0,
                                    "{matrix:?} full={full} {bits} bits {codes:?}: {pixel:?}"
                                );
                            }
                            assert_eq!(pixel[3], 255);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn greys_stay_neutral_and_span_black_to_white() {
        for (matrix, ..) in MATRICES {
            for (full, bits) in [(false, 8), (true, 8), (false, 10), (true, 10)] {
                let top = (1_u16 << bits) - 1;
                let (black, white) = if full {
                    (0, top)
                } else {
                    (16 << (bits - 8), 235 << (bits - 8))
                };
                let luma = (0..=top).collect::<Vec<_>>();
                let neutral = vec![1_u16 << (bits - 1); luma.len()];
                let size = (luma.len(), 1);
                let planes = [luma, neutral.clone(), neutral];
                let image = planar(&planes, size, (0, 0), bits);
                let rgba = to_rgba(&image, sdr(matrix, full)).unwrap();
                let pixels = rgba.as_chunks::<4>().0;
                for (code, [r, g, b, _]) in pixels.iter().enumerate() {
                    assert!(r == g && g == b, "{matrix:?} {bits} bits, code {code}");
                    let share = (code as f64 - f64::from(black)) / f64::from(white - black);
                    let exact = (share.clamp(0.0, 1.0) * 255.0).round();
                    assert!((f64::from(*r) - exact).abs() <= 1.0);
                }
                assert_eq!(pixels[usize::from(black)][0], 0);
                assert_eq!(pixels[usize::from(white)][0], 255);
            }
        }
    }

    /// The host encodes an SDR desktop with the matrix it announces. BT.2020
    /// is what it uses when HDR was requested and the desktop is not in HDR.
    #[test]
    fn desktop_colours_survive_the_matrix_the_host_announces() {
        let colors = [
            [1, 0, 0],
            [0, 1, 0],
            [0, 0, 1],
            [1, 1, 0],
            [0, 1, 1],
            [1, 0, 1],
        ];
        for (colorspace, matrix) in (0..).zip(MATRICES) {
            for bits in [8, 10] {
                for color in colors {
                    // A saturated and a muted colour, which would expose a
                    // gamut conversion the host has not asked for.
                    for (low, high) in [(0.0, 1.0), (0.4, 0.8)] {
                        let wanted = color.map(|on| if on == 1 { high } else { low });
                        let [y, cb, cr] = encode(wanted, matrix, false, bits);
                        let planes = [vec![y; 4], vec![cb], vec![cr]];
                        let image = planar(&planes, (2, 2), (1, 1), bits);
                        let info = ColorInfo::negotiated(colorspace, false);
                        let rgba = to_rgba(&image, info).unwrap();
                        for (value, wanted) in rgba.iter().zip(wanted) {
                            let error = f64::from(*value) - wanted * 255.0;
                            assert!(error.abs() <= 2.0, "{matrix:?} {wanted:?} {rgba:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn colours_come_from_the_bitstream_before_the_negotiated_values() {
        let agreed = ColorInfo::negotiated(0, false);
        assert_eq!(agreed, sdr(Matrix::Bt601, false));
        // H.273: 0 and 2 leave the value open.
        assert_eq!(agreed.signalled(2, 2, true), sdr(Matrix::Bt601, true));
        assert_eq!(agreed.signalled(1, 1, false), sdr(Matrix::Bt709, false));
        assert_eq!(agreed.signalled(6, 6, false), agreed);
        assert_eq!(agreed.signalled(9, 14, false), sdr(Matrix::Bt2020, false));
        let hdr = ColorInfo {
            pq: true,
            ..sdr(Matrix::Bt2020, false)
        };
        assert_eq!(agreed.signalled(9, 16, false), hdr);
        // The host left HDR, but the event has not caught up yet.
        let agreed = ColorInfo::negotiated(2, true);
        assert_eq!(agreed.signalled(0, 0, false), hdr);
        assert_eq!(agreed.signalled(9, 14, false), sdr(Matrix::Bt2020, false));
    }

    #[test]
    fn padded_and_interleaved_layouts_match_the_planar_one() {
        let size = (31, 7);
        let planes = [
            noise(31 * 7, 10, 4),
            noise(16 * 4, 10, 5),
            noise(16 * 4, 10, 6),
        ];
        for pq in [false, true] {
            let color = ColorInfo::negotiated(2, pq);
            let expected = to_rgba(&planar(&planes, size, (1, 1), 10), color).unwrap();
            // P010: samples in the high bits, one CbCr plane, wider rows.
            let luma = (0..7)
                .flat_map(|y| (0..40).map(move |x| (x < 31).then_some(y * 31 + x)))
                .map(|index| index.map_or(u16::MAX, |index| planes[0][index] << 6))
                .collect::<Vec<_>>();
            let chroma = (0..4)
                .flat_map(|y| (0..40).map(move |x| (x < 32).then_some((y * 16 + x / 2, x % 2))))
                .map(|at| at.map_or(u16::MAX, |(index, plane)| planes[1 + plane][index] << 6))
                .collect::<Vec<_>>();
            let shared = |offset: usize| Plane {
                samples: &chroma[offset..],
                stride: 40,
                step: 2,
            };
            let p010 = YuvImage {
                luma: Plane {
                    samples: &luma,
                    stride: 40,
                    step: 1,
                },
                cb: shared(0),
                cr: shared(1),
                padding: 6,
                ..planar(&planes, size, (1, 1), 10)
            };
            assert_eq!(to_rgba(&p010, color).unwrap(), expected);
        }
    }

    #[test]
    fn strips_from_several_threads_join_without_a_seam() {
        assert_eq!(threads(1920 * 1080, false), 1);
        let (width, height) = (1922, 1083);
        let chroma = 961 * 542;
        let planes = [
            noise(width * height, 10, 7),
            noise(chroma, 10, 8),
            noise(chroma, 10, 9),
        ];
        let image = planar(&planes, (width, height), (1, 1), 10);
        let color = ColorInfo::negotiated(2, true);
        let mut single = vec![[0; 4]; width * height];
        convert_rows_portable(&image, &Factors::new(color, 10), true, 0, &mut single);
        assert!(to_rgba(&image, color).unwrap() == single.as_flattened());
    }

    #[test]
    fn nothing_of_an_earlier_picture_shines_through() {
        let mut reused = Vec::new();
        let sizes = (1..=33_usize).map(|width| (width, 1 + width % 4));
        for size @ (width, height) in sizes.chain([(1922, 1083)]) {
            let chroma = width.div_ceil(2) * height.div_ceil(2);
            for bits in [8, 10] {
                let planes = [
                    noise(width * height, bits, 1),
                    noise(chroma, bits, 2),
                    noise(chroma, bits, 3),
                ];
                let image = planar(&planes, size, (1, 1), bits);
                for color in [
                    sdr(Matrix::Bt709, false),
                    ColorInfo::negotiated(2, bits == 10),
                ] {
                    reused.fill(0xa5);
                    write_rgba(&image, color, &mut reused).unwrap();
                    assert!(reused == to_rgba(&image, color).unwrap(), "{size:?}");
                }
            }
        }
    }

    #[test]
    fn pictures_that_do_not_fit_their_planes_are_rejected() {
        let planes = [vec![0; 16], vec![0; 4], vec![0; 4]];
        let image = planar(&planes, (4, 4), (1, 1), 8);
        let color = sdr(Matrix::Bt601, false);
        assert!(to_rgba(&image, color).is_ok());
        for broken in [
            YuvImage { width: 0, ..image },
            YuvImage { height: 5, ..image },
            YuvImage {
                width: usize::MAX,
                ..image
            },
            YuvImage {
                subsampling: (0, 0),
                ..image
            },
            YuvImage {
                bit_depth: 16,
                ..image
            },
            YuvImage {
                padding: 9,
                ..image
            },
            YuvImage {
                cb: Plane {
                    step: 0,
                    ..image.cb
                },
                ..image
            },
        ] {
            assert!(matches!(
                to_rgba(&broken, color),
                Err(VideoDecodeError::InvalidDimensions)
            ));
        }
    }
}
