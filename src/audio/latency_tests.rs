//! Play a steady tone from a simulated host on a simulated device. Time is
//! counted in device frames, so an hour takes about a second.
use super::*;

#[derive(Clone, Copy, Debug)]
struct Setup {
    rate: u32,
    packet: usize,
    callback: usize,
    /// How much faster than the device the host's sound clock runs.
    host_ppm: f64,
    seconds: usize,
}

const LAN: Setup = Setup {
    rate: 48_000,
    packet: 240,
    callback: 480,
    host_ppm: 0.,
    seconds: 15,
};

#[derive(Default)]
struct Outcome {
    stats: AudioPlaybackStats,
    /// Seconds at which the device ran dry.
    gaps: Vec<f64>,
    /// Milliseconds left in the queue after each callback.
    margins: Vec<f64>,
    largest_step: f32,
}

impl Outcome {
    fn margin_after(&self, setup: Setup, seconds: usize) -> f64 {
        self.margins[seconds * setup.rate as usize / setup.callback..]
            .iter()
            .fold(0., |most, margin| margin.max(most))
    }
}

/// `delay` tells how many milliseconds the network adds to packet `n`, sent
/// after so many seconds. Packets still arrive in order.
fn play(setup: Setup, delay: impl Fn(usize, f64) -> f64) -> Outcome {
    let rate = f64::from(setup.rate);
    let queue = Arc::new(PlaybackBuffer::new(setup.rate, 1));
    queue.set_packet_frames(setup.packet);
    let mut device = PlaybackRenderer::new(queue.clone());
    let spacing = setup.packet as f64 / (1. + setup.host_ppm / 1e6);
    let mut packet = vec![0f32; setup.packet];
    let mut output = vec![0f32; setup.callback];
    let mut outcome = Outcome::default();
    let (mut sent, mut arrival, mut previous) = (0, 0f64, None);
    let mut dry = false;
    for callback in 0..setup.seconds * setup.rate as usize / setup.callback {
        // Keep arrivals and callbacks from coinciding exactly.
        let now = (callback * setup.callback) as f64 + 0.37 * setup.packet as f64;
        loop {
            let at = sent as f64 * spacing;
            arrival = arrival.max(at + delay(sent, at / rate) * rate / 1000.);
            if arrival > now {
                break;
            }
            for (i, sample) in packet.iter_mut().enumerate() {
                *sample = tone(sent * setup.packet + i);
            }
            queue.enqueue(&packet);
            sent += 1;
        }
        let before = queue.stats().underrun_frames;
        device.render(&mut output);
        outcome.stats = queue.stats();
        let gap = outcome.stats.underrun_frames > before;
        if gap && !dry {
            outcome.gaps.push(now / rate);
        }
        dry = gap;
        outcome
            .margins
            .push(outcome.stats.queued_frames as f64 * 1000. / rate);
        for &sample in &output {
            if let Some(previous) = previous {
                outcome.largest_step = outcome.largest_step.max(f32::abs(sample - previous));
            }
            // The first sound of a stream may start anywhere.
            if outcome.stats.rendered_frames > 0 {
                previous = Some(sample);
            }
        }
    }
    outcome
}

fn tone(frame: usize) -> f32 {
    ((frame % 1200) as f32 / 1200. * 11. * std::f32::consts::TAU).sin() * 0.25
}
/// The steepest slope of the tone above, plus room for a crossfade.
const SMOOTH: f32 = 0.25 * 11. / 1200. * std::f32::consts::TAU * 1.2;

/// A repeatable delay between 0 and `most` milliseconds.
fn jitter(packet: usize, most: f64) -> f64 {
    let hash = (packet as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .rotate_left(29)
        .wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (hash >> 11) as f64 / (1u64 << 53) as f64 * most
}

/// Nothing gets through from `start` on for `length` milliseconds.
fn stall(seconds: f64, start: f64, length: f64) -> f64 {
    let into = (seconds - start) * 1000.;
    if (0.0..length).contains(&into) {
        length - into
    } else {
        0.
    }
}

fn setups() -> impl Iterator<Item = Setup> {
    [240, 480].into_iter().flat_map(|packet| {
        [240, 480, 512, 1024].map(|callback| Setup {
            packet,
            callback,
            ..LAN
        })
    })
}

#[test]
fn punctual_audio_reaches_the_device_unchanged() {
    for packet in [240, 480] {
        let queue = Arc::new(PlaybackBuffer::new(48_000, 1));
        queue.set_packet_frames(packet);
        let mut device = PlaybackRenderer::new(queue.clone());
        let mut frame = 0;
        let mut send = || {
            let pcm: Vec<f32> = (frame..frame + packet).map(tone).collect();
            queue.enqueue(&pcm);
            frame += packet;
        };
        send();
        let mut output = [0f32; 480];
        for period in 0..1_000 {
            for _ in 0..480 / packet {
                send();
            }
            device.render(&mut output);
            for (i, sample) in output.iter().enumerate() {
                assert_eq!(*sample, tone(period * 480 + i));
            }
        }
        assert_eq!(queue.stats().spliced_frames, 0);
    }
}

#[test]
fn an_hour_of_clock_drift_causes_no_gap_no_cut_and_no_growing_delay() {
    std::thread::scope(|scope| {
        for host_ppm in [-100., -20., 0., 20., 100.] {
            scope.spawn(move || {
                // A low rate, because only the proportions matter here.
                let setup = Setup {
                    rate: 4_000,
                    packet: 20,
                    callback: 40,
                    host_ppm,
                    seconds: 3_600,
                };
                let outcome = play(setup, |n, _| jitter(n, 2.));
                let stats = outcome.stats;
                assert_eq!(stats.underrun_frames, 0, "{host_ppm} ppm");
                assert_eq!(stats.dropped_frames, 0, "{host_ppm} ppm");
                let most = outcome.margin_after(setup, 0);
                assert!(most <= 20., "{host_ppm} ppm reached {most} ms");
                // 0.1 ppm of an hour is 1.4 frames.
                let drift = (host_ppm * 14.4).abs() as u64;
                let spliced = stats.spliced_frames;
                assert!(
                    spliced.abs_diff(drift) <= 80,
                    "{host_ppm} ppm needs {drift} frames, not {spliced}"
                );
            });
        }
    });
}

#[test]
fn steady_jitter_is_learned_once_and_then_left_alone() {
    for setup in setups() {
        for most in [3., 8.] {
            let run = |seconds| play(Setup { seconds, ..setup }, |n, _| jitter(n, most));
            let (early, late) = (run(10), run(60));
            assert!(late.gaps.len() <= 1, "{setup:?}, {:?}", late.gaps);
            assert_eq!(
                late.stats.spliced_frames, early.stats.spliced_frames,
                "{setup:?} with {most} ms"
            );
            assert_eq!(late.stats.dropped_frames, 0);
            assert!(late.largest_step < SMOOTH);
        }
    }
}

#[test]
fn delay_from_a_stall_is_gone_a_few_seconds_later() {
    for setup in setups() {
        for length in [60., 100.] {
            let outcome = play(setup, |_, seconds| stall(seconds, 5., length));
            assert_eq!(outcome.gaps.len(), 1, "{setup:?}");
            let backlog = outcome.margin_after(setup, 5);
            let settled = outcome.margin_after(setup, 11);
            assert!(backlog > 35., "{setup:?} kept {backlog} ms");
            let packet_ms = setup.packet as f64 / 48.;
            assert!(settled <= 3. * packet_ms, "{setup:?} kept {settled} ms");
            assert!(outcome.largest_step < SMOOTH, "{setup:?} clicked");
        }
    }
}

#[test]
fn a_network_that_has_calmed_down_is_trusted_again() {
    for packet in [240, 480] {
        let setup = Setup {
            packet,
            seconds: 120,
            ..LAN
        };
        // The hiccup shows that trimming after the first stall went too far.
        let outcome = play(setup, |_, seconds| {
            stall(seconds, 5., 100.) + stall(seconds, 20., 7.) + stall(seconds, 110., 100.)
        });
        assert_eq!(outcome.gaps.len(), 2, "{setup:?}, {:?}", outcome.gaps);
        let settled = outcome.margin_after(setup, 116);
        let packet_ms = setup.packet as f64 / 48.;
        assert!(settled <= 3. * packet_ms, "{setup:?} kept {settled} ms");
    }
}

#[test]
fn frequent_hiccups_keep_only_the_depth_they_need_after_a_stall() {
    for (packet, length) in [(240, 7.), (240, 12.), (480, 20.)] {
        let setup = Setup {
            packet,
            seconds: 380,
            ..LAN
        };
        let outcome = play(setup, |_, seconds| {
            let hiccup = stall(seconds % 23., 0., length);
            hiccup.max(stall(seconds, 100., 100.) + stall(seconds, 370., 100.))
        });
        let late = outcome.gaps.iter().filter(|at| **at > 171.).count();
        assert_eq!(late, 1, "{setup:?}, {:?}", outcome.gaps);
        let settled = outcome.margin_after(setup, 376);
        assert!(settled <= 45., "{setup:?} kept {settled} ms");
    }
}

#[test]
fn a_device_with_long_periods_leaves_the_network_as_much_margin_as_any_other() {
    // An access point that holds packets back and sends them all at once.
    for (callback, batch) in [(480, 60.), (1024, 60.), (2048, 40.), (4096, 40.)] {
        let setup = Setup {
            callback,
            seconds: 60,
            ..LAN
        };
        let outcome = play(setup, |_, seconds| {
            let ms = seconds * 1000.;
            (ms / batch).ceil() * batch - ms
        });
        assert_eq!(outcome.gaps, [0.; 0], "{setup:?}");
        let changed = outcome.stats.dropped_frames + outcome.stats.spliced_frames;
        assert!(changed < 48 * 150, "{setup:?} changed {changed} frames");
    }
}

#[test]
fn a_recurring_stall_interrupts_the_sound_only_until_it_is_expected() {
    for packet in [240, 480] {
        for callback in [480, 1024] {
            for (every, seconds) in [(5., 60), (30., 150)] {
                let setup = Setup {
                    packet,
                    callback,
                    seconds,
                    ..LAN
                };
                let outcome = play(setup, |_, at| {
                    let start = (at / every).floor() * every;
                    if start > 0. {
                        stall(at, start, 40.)
                    } else {
                        0.
                    }
                });
                assert!(outcome.gaps.len() <= 2, "{setup:?}, {:?}", outcome.gaps);
            }
        }
    }
}

#[test]
fn packets_that_wait_for_error_correction_soon_stop_causing_gaps() {
    for setup in setups() {
        let setup = Setup {
            seconds: 60,
            ..setup
        };
        // Repairing the first packet of a block takes the whole block.
        let block = setup.packet as f64 / 48. * 3.;
        let outcome = play(setup, |n, _| if n % 600 == 599 { block } else { 0. });
        // The later ones show that trimming the learned margin was wrong.
        let gaps = &outcome.gaps;
        assert!(gaps.len() <= 3, "{setup:?}, {gaps:?}");
        assert!(gaps.iter().all(|at| *at < 20.), "{setup:?}, {gaps:?}");
    }
}
