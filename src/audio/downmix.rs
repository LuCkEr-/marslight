//! Fit the decoded channels to the speakers there are.

use std::f32::consts::FRAC_1_SQRT_2;

// common-c, CPAL PulseAudio and WASAPI use FL FR C LFE RL RR SL SR. ALSA PCMs use
// FL FR RL RR C LFE SL SR. Mix in float and limit the level afterwards.
pub(super) fn mix_frame(source: &[f32], output: &mut [f32], alsa: bool) {
    output.fill(0.);
    if source.len() >= 6 && output.len() == 4 {
        // Quad has no dedicated center or LFE. Preserve rear direction
        // while sharing dialog equally between the two front speakers.
        for side in 0..2 {
            output[side] = source[side] + FRAC_1_SQRT_2 * source[2];
            output[2 + side] = if source.len() == 8 {
                FRAC_1_SQRT_2 * (source[4 + side] + source[6 + side])
            } else {
                source[4 + side]
            };
        }
        return;
    }
    if source.len() >= 6 && output.len() >= 6 {
        let (rear, center) = if alsa { (2, 4) } else { (4, 2) };
        output[..2].copy_from_slice(&source[..2]);
        output[center..center + 2].copy_from_slice(&source[2..4]);
        output[rear..rear + 2].copy_from_slice(&source[4..6]);
        if source.len() == 8 {
            if output.len() >= 8 {
                output[6..8].copy_from_slice(&source[6..8]);
            } else {
                for side in 0..2 {
                    output[rear + side] = FRAC_1_SQRT_2 * (source[4 + side] + source[6 + side]);
                }
            }
        }
        return;
    }
    let front = |index: usize| match source.len() {
        1 => source[0],
        2 => source[index],
        // Fold the center and surround channels into their corresponding
        // fronts. LFE is deliberately omitted from a stereo downmix.
        _ => {
            source[index]
                + FRAC_1_SQRT_2
                    * (source[2]
                        + source[4 + index]
                        + source.get(6 + index).copied().unwrap_or_default())
        }
    };
    if output.len() == 1 {
        output[0] = 0.5 * (front(0) + front(1));
    } else {
        output[0] = front(0);
        output[1] = front(1);
    }
}

/// Keep folded surround within full scale. Up to four channels add up to
/// ten decibels too much when an explosion fills all of them. Lowering the
/// whole mix by that much would bury the dialogue, so take three decibels
/// off and turn down the rare peaks above that, all channels together.
pub(super) struct Limiter {
    gain: f32,
    release: f32,
}

impl Limiter {
    pub(super) fn new(rate: u32) -> Self {
        Self {
            gain: 1.,
            // Recover over roughly 80 ms, too slow to be heard as pumping.
            release: 1. / (rate as f32 * 0.08).max(1.),
        }
    }

    pub(super) fn apply(&mut self, frame: &mut [f32]) {
        let peak = frame.iter().fold(0f32, |peak, v| peak.max(v.abs())) * FRAC_1_SQRT_2;
        self.gain += (1. - self.gain) * self.release;
        // The gain follows a rising peak sample by sample, so it bends the
        // waveform at the limit without a step.
        if peak * self.gain > 1. {
            self.gain = peak.recip();
        }
        for sample in frame {
            *sample = (*sample * FRAC_1_SQRT_2 * self.gain).clamp(-1., 1.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn full_scale_surround_never_overloads_fewer_speakers() {
        for source in [6, 8] {
            for speakers in [1, 2, 4, 6] {
                if speakers >= source {
                    continue;
                }
                for level in [1., -1.] {
                    let mut limiter = Limiter::new(48_000);
                    let mut previous = 0f32;
                    for i in 0..48_000 {
                        // Loud, fully correlated and swelling through the limit.
                        let value = level * (TAU * i as f32 / 480.).sin();
                        let mut out = [0.; 6];
                        mix_frame(&[value; 8][..source], &mut out[..speakers], false);
                        limiter.apply(&mut out[..speakers]);
                        assert!(out.iter().all(|v| v.abs() <= 1.));
                        assert!((out[0] - previous).abs() < 0.05, "a step at {i}");
                        previous = out[0];
                    }
                }
            }
        }
    }

    #[test]
    fn ordinary_levels_only_drop_by_three_decibels_and_recover_after_a_peak() {
        let mut limiter = Limiter::new(48_000);
        let quiet = [0.5, 0., 0., 0., 0., 0.];
        let render = |limiter: &mut Limiter, source: &[f32]| {
            let mut out = [0.; 2];
            mix_frame(source, &mut out, false);
            limiter.apply(&mut out);
            out
        };
        assert_eq!(render(&mut limiter, &quiet), [0.5 * FRAC_1_SQRT_2, 0.]);
        assert_eq!(
            render(&mut limiter, &[1., 0., 0., 0., 0., 0.]),
            [FRAC_1_SQRT_2, 0.]
        );
        render(&mut limiter, &[1.; 6]);
        assert!(render(&mut limiter, &quiet)[0] < 0.25);
        for _ in 0..24_000 {
            render(&mut limiter, &quiet);
        }
        assert!((render(&mut limiter, &quiet)[0] - 0.5 * FRAC_1_SQRT_2).abs() < 0.002);
    }
}
