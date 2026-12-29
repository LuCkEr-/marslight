//! Convert between the Opus rate and a device that cannot take it. The
//! output is a windowed-sinc low-pass filter evaluated at every output
//! instant. Only ALSA hardware and surround Windows devices away from
//! 48 kHz need this. Everything else plays the decoded samples as they are.

use std::f64::consts::PI;

/// Filter length at the lower of both rates. With the window below this
/// leaves about 3.8 kHz between full level and 80 dB down.
const TAPS: usize = 64;
/// Stored positions between two input frames. Interpolating between rows
/// this close adds an error below -100 dB and allows any pair of rates.
const PHASES: usize = 512;
/// Kaiser window shape for 80 dB of rejection.
const BETA: f64 = 7.9;

pub(super) struct Resampler {
    channels: usize,
    input_rate: u64,
    output_rate: u64,
    taps: usize,
    /// `PHASES + 1` rows of `taps` coefficients.
    filter: Box<[f32]>,
    /// The last `taps - 1` frames of earlier packets, then the current one.
    input: Vec<f32>,
    /// Time from the first buffered window to the next output frame, in
    /// units of one input frame divided by `output_rate`. Keeping it across
    /// packets matters. A 5 ms, 48 kHz packet spans 220.5 frames at
    /// 44.1 kHz, so rounding each packet would lose 100 frames per second.
    phase: u64,
    output: Vec<f32>,
}

impl Resampler {
    pub(super) fn new(input_rate: u32, output_rate: u32, channels: usize) -> Self {
        // Going down, the filter must also cut everything the output cannot
        // represent, so it stretches along with the longer output period.
        let ratio = f64::from(output_rate) / f64::from(input_rate);
        let taps = (TAPS as f64 / ratio.min(1.)).ceil() as usize;
        let taps = taps.next_multiple_of(2);
        Self {
            channels,
            input_rate: u64::from(input_rate),
            output_rate: u64::from(output_rate),
            taps,
            // Start the roll-off a little early. Opus carries nothing above
            // 20 kHz and the images of what remains stay inaudible.
            filter: design(taps, 0.95 * ratio.min(1.)),
            input: vec![0.; (taps - 1) * channels],
            phase: 0,
            output: Vec::new(),
        }
    }

    pub(super) fn process(&mut self, samples: &[f32]) -> &[f32] {
        let channels = self.channels;
        self.output.clear();
        self.input.extend_from_slice(samples);
        let windows = (self.input.len() / channels + 1).saturating_sub(self.taps) as u64;
        while self.phase < windows * self.output_rate {
            let start = (self.phase / self.output_rate) as usize;
            let within = (self.phase % self.output_rate) as f64 / self.output_rate as f64;
            let row = within * PHASES as f64;
            let blend = row.fract() as f32;
            let (near, far) =
                self.filter[row as usize * self.taps..][..2 * self.taps].split_at(self.taps);
            let out = self.output.len();
            self.output.resize(out + channels, 0.);
            let window = self.input[start * channels..].chunks_exact(channels);
            for ((near, far), frame) in near.iter().zip(far).zip(window) {
                let weight = near + (far - near) * blend;
                for (sum, sample) in self.output[out..].iter_mut().zip(frame) {
                    *sum += weight * sample;
                }
            }
            self.phase += self.input_rate;
        }
        self.input.drain(..windows as usize * channels);
        self.phase -= windows * self.output_rate;
        &self.output
    }
}

/// `cutoff` is relative to half the input rate.
fn design(taps: usize, cutoff: f64) -> Box<[f32]> {
    let half = taps as f64 / 2.;
    let mut filter = Vec::with_capacity((PHASES + 1) * taps);
    for phase in 0..=PHASES {
        let row = filter.len();
        let mut sum = 0.;
        for tap in 0..taps {
            // Distance of this input frame from the output instant.
            let x = tap as f64 - (half - 1.) - phase as f64 / PHASES as f64;
            let sinc = if x == 0. {
                1.
            } else {
                (PI * cutoff * x).sin() / (PI * cutoff * x)
            };
            let edge = (x / half).clamp(-1., 1.);
            let value = sinc * bessel(BETA * (1. - edge * edge).sqrt());
            sum += value;
            filter.push(value as f32);
        }
        // Unit gain in every row. Otherwise a steady level would ripple.
        for value in &mut filter[row..] {
            *value /= sum as f32;
        }
    }
    filter.into()
}

/// Modified Bessel function of the first kind, order zero.
fn bessel(x: f64) -> f64 {
    let (mut term, mut sum) = (1., 1.);
    for k in 1..32 {
        term *= (x / 2. / f64::from(k)).powi(2);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frequency: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (2. * PI * frequency * i as f64 / f64::from(rate)).sin() as f32)
            .collect()
    }

    /// Split a signal into the part at `frequency` and everything else.
    /// Returns both as levels relative to a full-scale tone, in dB.
    fn analyze(pcm: &[f32], frequency: f64, rate: u32) -> (f64, f64) {
        let angle = |i: usize| 2. * PI * frequency * i as f64 / f64::from(rate);
        let scale = 2. / pcm.len() as f64;
        let (mut sine, mut cosine) = (0., 0.);
        for (i, &v) in pcm.iter().enumerate() {
            sine += f64::from(v) * angle(i).sin() * scale;
            cosine += f64::from(v) * angle(i).cos() * scale;
        }
        let rest = pcm
            .iter()
            .enumerate()
            .map(|(i, &v)| (f64::from(v) - sine * angle(i).sin() - cosine * angle(i).cos()).powi(2))
            .sum::<f64>();
        (
            20. * sine.hypot(cosine).log10(),
            10. * (rest * scale).max(1e-20).log10(),
        )
    }

    #[test]
    fn audible_tones_keep_their_level_and_gain_no_false_ones() {
        for (from, to) in [
            (48_000, 44_100),
            (48_000, 96_000),
            (48_000, 192_000),
            (48_000, 88_200),
            (48_000, 47_999),
            (24_000, 48_000),
        ] {
            for frequency in [50., 1_000., 5_000., 10_000., 15_000., 18_000.] {
                if frequency > f64::from(from) * 0.4 {
                    continue;
                }
                let mut resampler = Resampler::new(from, to, 1);
                let output = resampler.process(&tone(frequency, from, from as usize / 2));
                // Whole periods of every tested tone, clear of the start.
                let window = &output[to as usize / 10..][..to as usize * 2 / 5];
                let (level, rest) = analyze(window, frequency, to);
                assert!(
                    level.abs() < 0.1 && rest < -80.,
                    "{from} to {to}, {frequency} Hz: level {level:.2} dB, rest {rest:.1} dB"
                );
            }
        }
    }

    #[test]
    fn content_the_output_cannot_carry_is_removed_instead_of_folded_down() {
        for (to, frequency) in [(44_100, 23_500.), (32_000, 19_000.), (16_000, 12_000.)] {
            let mut resampler = Resampler::new(48_000, to, 1);
            let output = resampler.process(&tone(frequency, 48_000, 24_000));
            let peak = output[to as usize / 10..]
                .iter()
                .fold(0f32, |peak, v| peak.max(v.abs()));
            assert!(peak < 1e-4, "{frequency} Hz leaves {peak} at {to} Hz");
        }
    }

    #[test]
    fn a_steady_level_stays_exact_on_every_channel() {
        let mut resampler = Resampler::new(48_000, 44_100, 2);
        let input = [0.5, -0.25].repeat(4_800);
        let output = resampler.process(&input);
        for frame in output[256..].as_chunks::<2>().0 {
            assert!((frame[0] - 0.5).abs() < 1e-5 && (frame[1] + 0.25).abs() < 1e-5);
        }
    }

    #[test]
    fn resampling_is_independent_of_packet_boundaries() {
        let input = tone(997., 48_000, 2_400);
        for rate in [44_100, 96_000] {
            let mut whole = Resampler::new(48_000, rate, 2);
            let expected = whole.process(&input).to_vec();
            for size in [2, 14, 480] {
                let mut chunked = Resampler::new(48_000, rate, 2);
                let mut actual = Vec::new();
                for packet in input.chunks(size) {
                    actual.extend_from_slice(chunked.process(packet));
                }
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn fractional_resampling_does_not_drift_over_short_packets() {
        let mut resampler = Resampler::new(48_000, 44_100, 2);
        let packet = [1.; 240 * 2];
        let frames: usize = (0..200).map(|_| resampler.process(&packet).len() / 2).sum();
        assert_eq!(frames, 44_100);
    }
}
