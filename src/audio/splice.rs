//! Make a stretch of audio a few milliseconds shorter or longer. The cut
//! joins two places where the waveform repeats itself and crossfades over
//! the join, so pitch and level stay as they were.

use std::ops::RangeInclusive;

/// Crossfade from the start of `pcm` to the audio `lag` frames later. The
/// buffer holds `frames + lag` frames. The first `frames` are the result.
pub(super) fn shorten(pcm: &mut [f32], channels: usize, lag: usize, fade: usize) {
    let shift = lag * channels;
    let frames = pcm.len() / channels - lag;
    for frame in 0..fade {
        let into = weight(frame, fade);
        for i in frame * channels..(frame + 1) * channels {
            pcm[i] += (pcm[i + shift] - pcm[i]) * into;
        }
    }
    pcm.copy_within(
        fade * channels + shift..(frames + lag) * channels,
        fade * channels,
    );
}

/// Play the first `lag` frames of `pcm` twice, crossfading into the repeat.
/// The buffer keeps its length, so its last `lag` frames are pushed out and
/// belong to the next period.
pub(super) fn lengthen(pcm: &mut [f32], channels: usize, lag: usize, fade: usize) {
    let shift = lag * channels;
    let kept = pcm.len() - shift;
    pcm.copy_within(fade * channels..kept, fade * channels + shift);
    // Backwards, because a fade longer than the lag reads frames that it
    // also replaces.
    for frame in (0..fade).rev() {
        let into = weight(frame, fade);
        for i in frame * channels..(frame + 1) * channels {
            pcm[i + shift] += (pcm[i] - pcm[i + shift]) * into;
        }
    }
}

// The two sides are nearly equal at a good lag, so the weights add up to
// one. An equal-power fade would bulge by 3 dB in the middle.
fn weight(frame: usize, fade: usize) -> f32 {
    (frame + 1) as f32 / (fade + 1) as f32
}

/// Find the lag at which the audio best matches its own start, and how badly
/// it matches there. 0 is a perfect repeat (or silence), 1 is unrelated and
/// 2 is an inverted copy. Longer lags win ties.
pub(super) fn best_lag(
    pcm: &[f32],
    channels: usize,
    fade: usize,
    lags: RangeInclusive<usize>,
) -> (usize, f32) {
    // A coarse pass over a quarter of the lags and samples, then an exact
    // one around the winner. The device callback can afford a few
    // microseconds for this, but not the full search on eight channels.
    const COARSE: usize = 4;
    let (first, last) = lags.into_inner();
    let search = |lags: &mut dyn Iterator<Item = usize>, step: usize| {
        lags.map(|lag| (lag, mismatch(pcm, channels, fade, lag, step)))
            .fold((last, f32::INFINITY), |best, next| {
                if next.1 <= best.1 { next } else { best }
            })
    };
    let (near, _) = search(&mut (first..=last).step_by(COARSE), COARSE);
    let mut fine = near.saturating_sub(COARSE - 1).max(first)..=(near + COARSE - 1).min(last);
    search(&mut fine, 1)
}

/// Whether dropping the first `lag` frames would lose a sound that nothing
/// in the rest of `pcm` makes up for. The best join can hide exactly that.
/// A click between two silences leaves no trace on either side of it.
pub(super) fn swallows_a_sound(pcm: &[f32], channels: usize, lag: usize) -> bool {
    let power = |pcm: &[f32]| pcm.iter().map(|v| v * v).sum::<f32>() / pcm.len() as f32;
    let (dropped, kept) = pcm.split_at(lag * channels);
    // Six decibels are within the ordinary ups and downs of music.
    power(dropped) > 4. * power(kept) + FLOOR
}

/// Below about -80 dBFS a mismatch is inaudible, whatever its shape.
const FLOOR: f32 = 1e-8;

fn mismatch(pcm: &[f32], channels: usize, fade: usize, lag: usize, step: usize) -> f32 {
    let (mut difference, mut energy) = (0., 0.);
    for frame in (0..fade).step_by(step) {
        let now = &pcm[frame * channels..][..channels];
        let later = &pcm[(frame + lag) * channels..][..channels];
        for (a, b) in now.iter().zip(later) {
            difference += (a - b) * (a - b);
            energy += a * a + b * b;
        }
    }
    let floor = FLOOR * (fade * channels) as f32;
    if energy <= floor {
        0.
    } else {
        difference / energy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: f32 = 48_000.;

    fn tone(frequency: f32, frames: usize, channels: usize) -> Vec<f32> {
        (0..frames * channels)
            .map(|i| {
                // Give every channel its own phase, as a real stereo mix has.
                let time = (i / channels) as f32 / RATE;
                (TAU * frequency * time + (i % channels) as f32).sin() * 0.5
            })
            .collect()
    }

    fn largest_step(pcm: &[f32], channels: usize) -> f32 {
        pcm.iter()
            .zip(&pcm[channels..])
            .map(|(a, b)| (a - b).abs())
            .fold(0., f32::max)
    }

    #[test]
    fn a_splice_keeps_a_steady_tone_steady_in_either_direction() {
        for frequency in [220., 997., 5_000.] {
            for channels in [1, 2, 6] {
                let source = tone(frequency, 960, channels);
                let natural = largest_step(&source, channels);
                let (lag, error) = best_lag(&source, channels, 160, 96..=320);
                assert!(error < 0.02, "{frequency} Hz, error {error}");

                let mut short = source[..(480 + lag) * channels].to_vec();
                shorten(&mut short, channels, lag, 160);
                assert!(largest_step(&short[..480 * channels], channels) < natural * 1.05);
                assert_eq!(
                    short[160 * channels..480 * channels],
                    source[(160 + lag) * channels..(480 + lag) * channels],
                );

                let mut long = source[..480 * channels].to_vec();
                lengthen(&mut long, channels, lag, 160);
                assert!(largest_step(&long, channels) < natural * 1.05);
                assert_eq!(long[..lag * channels], source[..lag * channels]);
                assert_eq!(
                    long[(lag + 160) * channels..],
                    source[160 * channels..(480 - lag) * channels],
                );
            }
        }
    }

    #[test]
    fn unrelated_audio_is_still_joined_without_a_step() {
        // Opposite constants are the worst case for a join.
        let mut pcm = [vec![0.5; 200], vec![-0.5; 400]].concat();
        shorten(&mut pcm, 1, 200, 100);
        assert!(largest_step(&pcm[..400], 1) <= 1. / 100.);
        let mut pcm = [vec![0.5; 200], vec![-0.5; 200]].concat();
        lengthen(&mut pcm, 1, 200, 100);
        assert!(largest_step(&pcm[200..], 1) <= 1. / 100.);
    }

    #[test]
    fn a_fade_longer_than_the_lag_still_repeats_the_original_samples() {
        let source: Vec<f32> = (0..64).map(|i| i as f32).collect();
        let mut pcm = source.clone();
        lengthen(&mut pcm, 1, 8, 32);
        for frame in 0..32 {
            let (from, to) = (source[8 + frame], source[frame]);
            let expected = from + (to - from) * (frame + 1) as f32 / 33.;
            assert!((pcm[8 + frame] - expected).abs() < 1e-4);
        }
        assert_eq!(pcm[40..], source[32..56]);
    }

    #[test]
    fn a_dropped_sound_is_noticed_unless_what_follows_is_as_loud() {
        // A click of three milliseconds between two silences.
        let mut pcm = vec![0.; 2 * 960];
        pcm[2 * 200..2 * 344].fill(0.5);
        assert_eq!(best_lag(&pcm, 2, 160, 96..=480), (480, 0.));
        assert!(swallows_a_sound(&pcm, 2, 480));
        assert!(!swallows_a_sound(&pcm, 2, 180), "the click stays");
        assert!(!swallows_a_sound(&tone(100., 960, 2), 2, 480));
        assert!(!swallows_a_sound(&[0.; 1920], 2, 480));
    }

    #[test]
    fn silence_matches_everywhere_and_is_cut_as_long_as_allowed() {
        assert_eq!(best_lag(&[0.; 1024], 2, 100, 50..=211), (211, 0.));
        let (_, error) = best_lag(&[[1.; 128], [-1.; 128]].concat(), 1, 100, 128..=128);
        assert_eq!(error, 2.);
    }
}
