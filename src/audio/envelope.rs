//! Gain changes and gaps without clicks. Volume, mute, unmute and resuming
//! all move one gain. Only a gap has no audio left to fade, so there the
//! last frame decays to zero instead. A change over the full range takes
//! five milliseconds.

pub(super) struct Envelope {
    level: f32,
    step: f32,
    /// The last frame sent to the device, one sample per channel.
    last: Vec<f32>,
    /// What the last gap interrupted, and how much of it still sounds.
    tail: Vec<f32>,
    tail_level: f32,
}

impl Envelope {
    pub(super) fn new(rate: u32, channels: usize) -> Self {
        Self {
            level: 0.,
            step: 1. / rate.div_ceil(200).max(1) as f32,
            last: vec![0.; channels],
            tail: vec![0.; channels],
            tail_level: 0.,
        }
    }

    pub(super) fn silent(&self) -> bool {
        self.level == 0. && self.tail_level == 0.
    }

    /// Start at a level, for audio that nothing precedes.
    pub(super) fn begin(&mut self, level: f32) {
        self.level = level;
    }

    /// Shape one callback. The first `played` samples are audio and the
    /// rest is a gap. At a settled full level the audio is not touched.
    pub(super) fn apply(&mut self, pcm: &mut [f32], played: usize, target: f32) {
        let channels = self.last.len();
        if pcm.is_empty() {
            return;
        }
        if self.tail_level > 0. || self.level != target || target != 1. {
            for frame in pcm[..played].chunks_exact_mut(channels) {
                self.level = approach(self.level, target, self.step);
                self.tail_level = approach(self.tail_level, 0., self.step);
                for (sample, tail) in frame.iter_mut().zip(&self.tail) {
                    *sample = *sample * self.level + tail * self.tail_level;
                }
            }
        }
        if played > 0 {
            self.last.copy_from_slice(&pcm[played - channels..played]);
        }
        if played < pcm.len() {
            if self.level > 0. {
                self.tail.copy_from_slice(&self.last);
                self.tail_level = 1.;
                self.level = 0.;
            }
            for frame in pcm[played..].chunks_exact_mut(channels) {
                self.tail_level = approach(self.tail_level, 0., self.step);
                for (sample, tail) in frame.iter_mut().zip(&self.tail) {
                    *sample = tail * self.tail_level;
                }
            }
            self.last.copy_from_slice(&pcm[pcm.len() - channels..]);
        }
    }
}

// Lands exactly on the target despite rounding, so that a settled level
// compares equal to it.
fn approach(from: f32, to: f32, step: f32) -> f32 {
    if (to - from).abs() <= step * 1.5 {
        to
    } else {
        from + step.copysign(to - from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Five frames per change of the full range.
    fn stereo() -> Envelope {
        Envelope::new(1_000, 2)
    }

    #[test]
    fn full_level_leaves_every_sample_bit_exact() {
        let mut envelope = stereo();
        envelope.begin(1.);
        let source: Vec<f32> = (0..64).map(|i| (i as f32 * 0.37).sin()).collect();
        let mut pcm = source.clone();
        envelope.apply(&mut pcm, 64, 1.);
        assert_eq!(pcm, source);
    }

    #[test]
    fn volume_mute_and_unmute_move_in_small_steps_on_all_channels_together() {
        let mut envelope = stereo();
        envelope.begin(1.);
        let mut previous = 1.;
        for target in [0.25, 0., 1., 0.5] {
            let mut pcm = [1., -1.].repeat(10);
            envelope.apply(&mut pcm, 20, target);
            for frame in pcm.as_chunks::<2>().0 {
                assert_eq!(frame[0], -frame[1]);
                assert!((frame[0] - previous).abs() <= 0.31);
                previous = frame[0];
            }
            assert_eq!(previous, target);
        }
        envelope.apply(&mut [1., -1.].repeat(10), 20, 0.);
        assert!(envelope.silent());
    }

    #[test]
    fn a_gap_decays_from_the_last_frame_and_new_audio_fades_in_over_the_rest() {
        let mut envelope = stereo();
        envelope.begin(1.);
        let mut pcm = [0.5, -0.5].repeat(8);
        envelope.apply(&mut pcm, 8, 1.);
        let left = |pcm: &[f32]| pcm.iter().copied().step_by(2).collect::<Vec<_>>();
        let expected = [0.5, 0.5, 0.5, 0.5, 0.4, 0.3, 0.2, 0.1];
        for (sample, expected) in left(&pcm).iter().zip(expected) {
            assert!((sample - expected).abs() < 1e-6);
        }
        // The new audio has the opposite sign, which is the worst case.
        let mut pcm = [-0.5, 0.5].repeat(8);
        envelope.apply(&mut pcm, 16, 1.);
        let resumed = left(&pcm);
        assert!((resumed[0] + 0.1).abs() < 1e-6);
        assert!(
            resumed
                .windows(2)
                .all(|w| w[0] - w[1] <= 0.2 && w[1] <= w[0])
        );
        assert_eq!(resumed[4..], [-0.5; 4]);
    }

    #[test]
    fn a_long_gap_is_exact_silence() {
        let mut envelope = stereo();
        envelope.begin(1.);
        envelope.apply(&mut [0.5; 8], 8, 1.);
        let mut pcm = [1.; 20];
        envelope.apply(&mut pcm, 0, 1.);
        assert_eq!(pcm[8..], [0.; 12]);
        assert!(envelope.silent());
    }
}
