//! HDR10 to sRGB, for a window that composites in sRGB.

use std::sync::LazyLock;

/// The matrix step keeps this many more bits than its 8-bit output has, and
/// the result is an index into `LIGHT`.
pub(super) const CODE_BITS: u32 = 4;
const TOP_CODE: usize = 255 << CODE_BITS;

/// ITU-R BT.2408 reference white: the level SDR content has in HDR video.
const REFERENCE_WHITE: f64 = 203.0;
/// Light below this share of reference white keeps its level. The rest of the
/// range, up to a 1000 nit highlight, is squeezed in above it.
const KNEE: f32 = 0.75;
const PEAK: f32 = 1000.0 / REFERENCE_WHITE as f32;

/// Linear light by PQ code, in units of reference white.
static LIGHT: LazyLock<Box<[f32; 1 << 12]>> = LazyLock::new(|| {
    let mut table = Box::new([0.0; 1 << 12]);
    for (code, light) in table.iter_mut().enumerate() {
        let signal = code.min(TOP_CODE) as f64 / TOP_CODE as f64;
        *light = (pq_nits(signal) / REFERENCE_WHITE) as f32;
    }
    table
});

/// SMPTE ST 2084 decoding: nits for a signal from 0 to 1.
fn pq_nits(signal: f64) -> f64 {
    let power = signal.powf(32.0 / 2523.0);
    let ratio = (power - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * power);
    10_000.0 * ratio.powf(8192.0 / 1305.0)
}

/// One row between its two passes. The table lookup does not vectorise, so it
/// runs on its own and leaves the arithmetic around it in tight loops.
pub(super) struct ToneRow {
    pub(super) codes: [Vec<u16>; 3],
    light: [Vec<f32>; 3],
}

impl ToneRow {
    pub(super) fn new(width: usize) -> Self {
        Self {
            codes: std::array::from_fn(|_| vec![0; width]),
            light: std::array::from_fn(|_| vec![0.0; width]),
        }
    }

    #[inline(always)]
    pub(super) fn write(&mut self, pixels: &mut [[u8; 4]]) {
        let table: &[f32; 1 << 12] = &LIGHT;
        for (light, codes) in self.light.iter_mut().zip(&self.codes) {
            for (light, &code) in light.iter_mut().zip(codes) {
                // The mask replaces a bounds check. Codes end at TOP_CODE.
                *light = table[usize::from(code & 0xfff)];
            }
        }
        let [red, green, blue] = &self.light;
        for (((pixel, &r), &g), &b) in pixels.iter_mut().zip(red).zip(green).zip(blue) {
            *pixel = srgb_pixel(r, g, b).to_le_bytes();
        }
    }
}

/// sRGB bytes, packed as opaque little-endian RGBA, for BT.2020 light.
#[inline(always)]
fn srgb_pixel(r: f32, g: f32, b: f32) -> u32 {
    // BT.2020 to BT.709 primaries. Written with differences so that a neutral
    // colour stays exactly neutral.
    let red = (r - 0.587641 * (g - r) - 0.072850 * (b - r)).max(0.0);
    let green = (g - 0.124550 * (r - g) - 0.008349 * (b - g)).max(0.0);
    let blue = (b - 0.018151 * (r - b) - 0.100579 * (g - b)).max(0.0);
    // Scale all channels by the brightest one, which keeps the hue.
    let brightest = red.max(green).max(blue);
    let gain = roll_off(brightest) / brightest.max(f32::MIN_POSITIVE);
    let byte = |light: f32| {
        // Adding 2^23 rounds and leaves the integer in the low mantissa bits.
        (srgb_signal(light * gain) * 255.0 + 8_388_608.0).to_bits() & 0xff
    };
    byte(red) | byte(green) << 8 | byte(blue) << 16 | 0xff << 24
}

/// Extended Reinhard above the knee, reaching 1.0 at `PEAK`.
#[inline(always)]
fn roll_off(light: f32) -> f32 {
    const RANGE: f32 = 1.0 - KNEE;
    const LIMIT: f32 = (PEAK - KNEE) / RANGE;
    const CURVE: f32 = 1.0 / (LIMIT * LIMIT);
    let over = (light.min(PEAK) - KNEE).max(0.0) / RANGE;
    light.min(KNEE) + RANGE * over * (1.0 + over * CURVE) / (1.0 + over)
}

/// The sRGB transfer curve, within a third of an 8-bit step. Square roots
/// vectorise and `powf` does not.
#[inline(always)]
fn srgb_signal(light: f32) -> f32 {
    let root = light.sqrt();
    let curve = 0.819037 * root + 0.310776 * root.sqrt() - 0.050390 * light - 0.079780;
    if light <= 0.0031308 {
        light * 12.92
    } else {
        curve
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The curve and gamut conversion written out with exact functions.
    fn exact(nits: [f64; 3]) -> [f64; 3] {
        let [r, g, b] = nits.map(|nits| nits / REFERENCE_WHITE);
        let light = [
            1.660491 * r - 0.587641 * g - 0.072850 * b,
            -0.124550 * r + 1.132900 * g - 0.008349 * b,
            -0.018151 * r - 0.100579 * g + 1.118730 * b,
        ]
        .map(|light| light.max(0.0));
        let brightest = light.into_iter().fold(0.0, f64::max);
        let (knee, peak) = (0.75, 1000.0 / 203.0);
        let gain = if brightest <= knee {
            1.0
        } else {
            let over = (brightest.min(peak) - knee) / (1.0 - knee);
            let limit = (peak - knee) / (1.0 - knee);
            (knee + (1.0 - knee) * over * (1.0 + over / (limit * limit)) / (1.0 + over)) / brightest
        };
        light.map(|light| {
            let light = light * gain;
            255.0
                * if light <= 0.0031308 {
                    12.92 * light
                } else {
                    1.055 * light.powf(1.0 / 2.4) - 0.055
                }
        })
    }

    /// Tone-mapped pixel for equal or different PQ codes per channel.
    fn shown(codes: [u16; 3]) -> [u8; 4] {
        let mut row = ToneRow::new(1);
        row.codes = codes.map(|code| vec![code]);
        let mut pixel = [[0; 4]];
        row.write(&mut pixel);
        pixel[0]
    }

    fn code(nits: f64) -> u16 {
        (0..=TOP_CODE as u16)
            .min_by(|a, b| {
                let distance =
                    |code: u16| (pq_nits(f64::from(code) / TOP_CODE as f64) - nits).abs();
                distance(*a).total_cmp(&distance(*b))
            })
            .unwrap()
    }

    #[test]
    fn pq_decoding_hits_the_published_reference_levels() {
        // ITU-R BT.2408 table 1 and the ends of the SMPTE ST 2084 curve.
        for (signal, nits) in [
            (0.0, 0.0),
            (0.38, 26.0),
            (0.58, 203.0),
            (0.7518, 1000.0),
            (1.0, 10_000.0),
        ] {
            let decoded = pq_nits(signal);
            assert!((decoded - nits).abs() <= nits * 0.02, "{signal}: {decoded}");
        }
    }

    #[test]
    fn tone_mapping_matches_the_exact_curve_for_any_colour() {
        let levels = (0..=TOP_CODE as u16).step_by(255);
        for r in levels.clone() {
            for g in levels.clone() {
                for b in levels.clone() {
                    let nits = [r, g, b].map(|code| pq_nits(f64::from(code) / TOP_CODE as f64));
                    let pixel = shown([r, g, b]);
                    for (value, exact) in pixel.iter().zip(exact(nits)) {
                        assert!(
                            (f64::from(*value) - exact).abs() <= 1.0,
                            "{:?}: {pixel:?}",
                            [r, g, b]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn greys_stay_neutral_and_never_get_darker_with_more_light() {
        let mut previous = 0;
        for code in 0..=TOP_CODE as u16 {
            let [r, g, b, a] = shown([code; 3]);
            assert!(r == g && g == b && a == 255, "code {code}");
            assert!(r >= previous, "code {code}");
            previous = r;
        }
        assert_eq!(previous, 255);
    }

    #[test]
    fn desktop_white_stays_bright_and_highlights_keep_detail() {
        let level = |nits| shown([code(nits); 3])[0];
        assert_eq!(level(0.0), 0);
        // Dark and middle tones are untouched: 20% light is sRGB 124.
        assert!(level(203.0 * 0.2).abs_diff(124) <= 1);
        assert!((235..=245).contains(&level(203.0)));
        let highlights = [203.0, 300.0, 450.0, 700.0].map(level);
        assert!(highlights.is_sorted_by(|a, b| a < b), "{highlights:?}");
        assert!(level(1000.0) >= 254);
    }
}
