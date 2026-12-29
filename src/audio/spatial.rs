//! Screen-relative routing of interleaved, device-order PCM.
//! Route changes crossfade gains on the current frame, never queued audio.

use std::f32::consts::FRAC_1_SQRT_2;

/// Location of a stream relative to the other visible players.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AudioPosition {
    #[default]
    Direct,
    Left,
    Right,
    Front,
    Rear,
    FrontLeft,
    FrontRight,
    RearLeft,
    RearRight,
}

impl AudioPosition {
    pub(crate) const fn code(self) -> u8 {
        self as u8
    }

    pub(crate) const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Front,
            4 => Self::Rear,
            5 => Self::FrontLeft,
            6 => Self::FrontRight,
            7 => Self::RearLeft,
            8 => Self::RearRight,
            _ => Self::Direct,
        }
    }

    /// Resolve a visual location to the same speaker assignment used by playback.
    pub fn for_output(self, channels: u16) -> Self {
        match channels {
            0 | 1 => Self::Direct,
            4 | 6 | 8 => self,
            _ => self.stereo(),
        }
    }

    fn stereo(self) -> Self {
        match self {
            Self::Left | Self::FrontLeft | Self::RearLeft => Self::Left,
            Self::Right | Self::FrontRight | Self::RearRight => Self::Right,
            Self::Direct | Self::Front | Self::Rear => Self::Direct,
        }
    }
}

// Each coefficient corresponds to an AudioPosition discriminant. Retaining
// the whole blend lets a second move start at the actual in-flight mix.
type Gains = [f32; 9];

pub(super) struct SpatialRenderer {
    channels: usize,
    surround: Option<Surround>,
    position: Option<AudioPosition>,
    fade_frames: u32,
    remaining: u32,
    from: Gains,
    gains: Gains,
}

impl SpatialRenderer {
    pub(super) fn new(rate: u32, channels: u16, alsa_order: bool) -> Self {
        let surround = match channels {
            4 => Some(Surround {
                rear: 2,
                center: None,
            }),
            6 | 8 if alsa_order => Some(Surround {
                rear: 2,
                center: Some(4),
            }),
            6 | 8 => Some(Surround {
                rear: 4,
                center: Some(2),
            }),
            // Only the front pair has known positions on unusual devices.
            _ => None,
        };
        Self {
            channels: usize::from(channels),
            surround,
            position: None,
            fade_frames: rate.div_ceil(200).max(1),
            remaining: 0,
            from: [0.; 9],
            gains: [0.; 9],
        }
    }

    pub(super) fn apply(&mut self, pcm: &mut [f32], position: AudioPosition) {
        if self.channels < 2 || pcm.len() < self.channels {
            return;
        }
        let position = position.for_output(self.channels as u16);
        if self.position != Some(position) {
            self.from = self.gains;
            self.remaining = if self.position.is_some() {
                self.fade_frames
            } else {
                1
            };
            self.position = Some(position);
        }

        for frame in pcm.chunks_exact_mut(self.channels) {
            if self.remaining > 0 {
                self.remaining -= 1;
                let old = self.remaining as f32 / self.fade_frames as f32;
                self.gains = self.from.map(|gain| gain * old);
                self.gains[usize::from(position.code())] += 1. - old;
            }
            if self.remaining == 0 && position == AudioPosition::Direct {
                return;
            }
            if let Some(layout) = &self.surround {
                layout.mix(frame, self.gains);
            } else {
                let [dry, left, right, ..] = self.gains;
                let mono = (frame[0] + frame[1]) * 0.5;
                frame[0] = (dry * frame[0] + left * mono).clamp(-1., 1.);
                frame[1] = (dry * frame[1] + right * mono).clamp(-1., 1.);
            }
        }
    }

    /// There is no preceding audible frame to crossfade from after a gap.
    pub(super) fn reset(&mut self) {
        self.position = None;
    }
}

struct Surround {
    rear: usize,
    center: Option<usize>,
}

impl Surround {
    fn mix(&self, frame: &mut [f32], gains: Gains) {
        let [dry, left, right, front, rear, fl, fr, rl, rr] = gains;
        let center = self.center.map_or(0., |i| frame[i]);
        let f = [frame[0], frame[1]];
        let r = [frame[self.rear], frame[self.rear + 1]];
        let s = if frame.len() == 8 {
            [frame[6], frame[7]]
        } else {
            [0.; 2]
        };

        // Front/rear retain left and right. Left/right retain depth. A
        // corner uses a mono sum including dialog and both surround pairs.
        let fold = |i: usize| f[i] + FRAC_1_SQRT_2 * (r[i] + s[i] + center);
        let stereo = [fold(0), fold(1)];
        let mono = limit((stereo[0] + stereo[1]) * 0.5);
        let front_mono = limit((f[0] + f[1]) * 0.5 + center * FRAC_1_SQRT_2);
        let rear_mono = (r[0] + r[1]) * 0.5;
        let side_mono = (s[0] + s[1]) * 0.5;
        for i in 0..2 {
            let pan = [left, right][i];
            let ear = limit(stereo[i]);
            frame[i] =
                (dry * f[i] + pan * front_mono + front * ear + [fl, fr][i] * mono).clamp(-1., 1.);
            frame[self.rear + i] =
                (dry * r[i] + pan * rear_mono + rear * ear + [rl, rr][i] * mono).clamp(-1., 1.);
            if frame.len() == 8 {
                frame[6 + i] = (dry * s[i] + pan * side_mono).clamp(-1., 1.);
            }
        }
        // Leave the dedicated subwoofer channel untouched in every layout.
        if let Some(center) = self.center {
            frame[center] *= dry;
        }
    }
}

// A smooth knee avoids clipping correlated full-scale sums without lowering
// the level of normal stereo sources sent to a surround device.
fn limit(sample: f32) -> f32 {
    const KNEE: f32 = 0.9;
    let excess = sample.abs() - KNEE;
    if excess <= 0. {
        sample
    } else {
        (KNEE + (1. - KNEE) * excess / (1. - KNEE + excess)).copysign(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::{AudioPosition::*, *};

    fn render(samples: &mut [f32], alsa: bool, position: AudioPosition) {
        SpatialRenderer::new(48_000, samples.len() as u16, alsa).apply(samples, position);
    }

    #[test]
    fn positions_round_trip_and_invalid_commands_remain_direct() {
        for (code, position) in [
            Direct, Left, Right, Front, Rear, FrontLeft, FrontRight, RearLeft, RearRight,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(position.code(), code as u8);
            assert_eq!(AudioPosition::from_code(code as u8), position);
        }
        assert_eq!(AudioPosition::default(), Direct);
        assert_eq!(AudioPosition::from_code(9), Direct);
        assert_eq!(AudioPosition::from_code(u8::MAX), Direct);
    }

    #[test]
    fn direct_is_bit_exact_and_stereo_front_and_rear_preserve_both_ears() {
        for channels in [1, 2, 4, 6, 8, 12] {
            let mut pcm = [1., -0., -1., 0.9, 0.1, 0.7, 0.3, -0.5, 0.1, 0.2, 0.3, -0.7];
            let original = pcm;
            render(&mut pcm[..channels], true, Direct);
            assert_eq!(pcm.map(f32::to_bits), original.map(f32::to_bits));
        }
        for position in [Front, Rear] {
            let mut stereo = [1., -0.25];
            render(&mut stereo, false, position);
            assert_eq!(stereo, [1., -0.25]);
        }
    }

    #[test]
    fn first_nonempty_callback_hard_pans_both_input_sides() {
        for (position, ear) in [
            (Left, 0),
            (FrontLeft, 0),
            (RearLeft, 0),
            (Right, 1),
            (FrontRight, 1),
            (RearRight, 1),
        ] {
            let mut renderer = SpatialRenderer::new(48_000, 2, false);
            renderer.apply(&mut [], Direct);
            let mut pcm = [0.25, 0., 0., 0.75, -1., -1.];
            renderer.apply(&mut pcm, position);
            for (frame, expected) in pcm.as_chunks::<2>().0.iter().zip([0.125, 0.375, -1.]) {
                assert_eq!(frame[ear], expected);
                assert_eq!(frame[1 - ear], 0.);
            }
        }
    }

    // Number of device channels, ALSA ordering, rear pair index and center index.
    const LAYOUTS: [(usize, bool, usize, Option<usize>); 5] = [
        (4, false, 2, None),
        (6, false, 4, Some(2)),
        (6, true, 2, Some(4)),
        (8, false, 4, Some(2)),
        (8, true, 2, Some(4)),
    ];

    #[test]
    fn every_regular_channel_reaches_each_corner_without_moving_lfe() {
        for (channels, alsa, rear, center) in LAYOUTS {
            let lfe = center.map(|index| index + 1);
            for (position, speaker) in [
                (FrontLeft, 0),
                (FrontRight, 1),
                (RearLeft, rear),
                (RearRight, rear + 1),
            ] {
                for input in 0..channels {
                    let mut frame = [0.; 8];
                    frame[input] = 0.75;
                    render(&mut frame[..channels], alsa, position);
                    if Some(input) == lfe {
                        assert_eq!(frame[input], 0.75);
                    } else {
                        assert!(frame[speaker] > 0.1);
                    }
                    assert_eq!(frame.iter().filter(|&&s| s != 0.).count(), 1);
                }
                let mut stereo = [0.5, 0.5, 0., 0., 0., 0., 0., 0.];
                render(&mut stereo[..channels], alsa, position);
                assert_eq!(stereo[speaker], 0.5);
            }
        }
    }

    #[test]
    fn horizontal_preserves_depth_and_vertical_preserves_left_and_right() {
        for (channels, alsa, rear, center) in LAYOUTS {
            let pairs = [0, rear, 6].into_iter().filter(|&pair| pair < channels);
            for pair in pairs {
                for side in 0..2 {
                    for (position, speaker) in [
                        (Left, pair),
                        (Right, pair + 1),
                        (Front, side),
                        (Rear, rear + side),
                    ] {
                        let mut frame = [0.; 8];
                        frame[pair + side] = 0.5;
                        render(&mut frame[..channels], alsa, position);
                        assert!(frame[speaker] > 0.);
                        assert_eq!(frame.iter().filter(|&&s| s != 0.).count(), 1);
                    }
                }
            }
            if let Some(center) = center {
                for (position, pair) in [(Front, 0), (Rear, rear)] {
                    let mut dialog = [0.; 8];
                    dialog[center] = 0.5;
                    render(&mut dialog[..channels], alsa, position);
                    assert!(dialog[pair] > 0.);
                    assert_eq!(dialog[pair], dialog[pair + 1]);
                    assert_eq!(dialog[center], 0.);
                }
            }
        }
    }

    #[test]
    fn correlated_full_scale_channels_and_repeated_moves_stay_bounded() {
        for (channels, alsa, _, center) in LAYOUTS {
            let mut renderer = SpatialRenderer::new(44_100, channels as u16, alsa);
            for value in [1., -1.] {
                for position in [Front, RearLeft, Direct, Right, RearRight, FrontLeft, Rear] {
                    for _ in 0..250 {
                        let mut frame = [value; 8];
                        renderer.apply(&mut frame[..channels], position);
                        assert!(frame.iter().all(|&s| (-1.0..=1.0).contains(&s)));
                        if let Some(center) = center {
                            assert_eq!(frame[center + 1], value);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn five_ms_moves_survive_packet_boundaries_and_mid_fade_retargeting() {
        let mut renderer = SpatialRenderer::new(48_000, 2, false);
        let mut pcm = [1.; 2];
        renderer.apply(&mut pcm, Left);
        assert_eq!(pcm, [1., 0.]);
        let mut expected = [1., 0.];
        for (position, frames) in [(Right, 90), (Left, 30), (Right, 240), (Direct, 240)] {
            for _ in 0..frames {
                pcm = [1.; 2];
                renderer.apply(&mut pcm, position);
                for i in 0..2 {
                    assert!((expected[i] - pcm[i]).abs() < 0.005);
                }
                expected = pcm;
            }
            if frames == 240 {
                assert_eq!(
                    pcm,
                    if position == Right {
                        [0., 1.]
                    } else {
                        [1., 1.]
                    }
                );
            }
        }
    }

    #[test]
    fn atypical_devices_only_pan_the_known_front_pair_and_skip_partial_frames() {
        let mut mono = [0.75];
        render(&mut mono, true, RearRight);
        assert_eq!(mono, [0.75]);
        let mut pcm = [0.5, 0.25, 0.75, 0.8];
        SpatialRenderer::new(48_000, 3, false).apply(&mut pcm, RearRight);
        assert_eq!(pcm, [0., 0.375, 0.75, 0.8]);
    }
}
