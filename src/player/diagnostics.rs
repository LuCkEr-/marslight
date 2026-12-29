//! Per-stream samples. Only totals cross the worker/UI boundary.

mod panel;

use marslight::{
    native_runtime::PlaybackStats, session::NativeStats, streaming::NetworkQualitySample,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub at: Instant,
    pub playback: PlaybackStats,
    pub transport: Option<NativeStats>,
    pub painted: u64,
    pub draws: u64,
    pub visible: bool,
    pub local_preview: bool,
    pub poor: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Issue {
    Loss,
    Latency,
    Codec,
    Decode,
    Host,
    Gaps,
    Delivery,
    Display,
    Audio,
}

struct Interval {
    at: Instant,
    rtt_ms: Option<u32>,
    variation_ms: Option<u32>,
    repaired: Option<u32>,
    unrecovered: Option<u32>,
    mbps: f64,
    missing: u64,
    overflows: u64,
    decode_errors: u64,
    host_ms: Option<f64>,
    /// First packet to decoder, decoder to pixels, pixels to window content.
    queue_ms: Option<f64>,
    decode_ms: Option<f64>,
    draw_ms: Option<f64>,
    incoming: f64,
    decoded: f64,
    /// Decoded for later pictures only, because the decoder was late.
    skipped: f64,
    /// Share of the time that the decoder was at work.
    decode_load: f64,
    drawn: Option<f64>,
    replaced: u64,
    audio_gap_ms: Option<f64>,
    audio_drop_ms: Option<f64>,
    audio_lost: Option<u32>,
    audio_rejected: Option<u32>,
    poor: bool,
    network: Option<NetworkQualitySample>,
}

impl Interval {
    fn between(prev: Snapshot, now: Snapshot) -> Option<Self> {
        let secs = now.at.saturating_duration_since(prev.at).as_secs_f64();
        if secs == 0. || secs > 3. {
            return None;
        }
        let (a, b) = (prev.playback.video, now.playback.video);
        let rate = |old: u64, new: u64| new.saturating_sub(old) as f64 / secs;
        let mean_ms =
            |time: u64, count: u64| (count != 0).then(|| time as f64 / count as f64 / 1000.);
        let rtt_ms = now.transport.and_then(|s| s.estimated_rtt_ms);
        let variation_ms = now.transport.and_then(|s| s.estimated_rtt_variance_ms);
        let pair = prev.transport.zip(now.transport);
        let network = pair.map(|(old, new)| NetworkQualitySample {
            status_poor: now.poor,
            rtt_ms,
            rtt_variance_ms: variation_ms,
            video_packets: new.video.packets.wrapping_sub(old.video.packets),
            video_invalid_packets: new.video.invalid.wrapping_sub(old.video.invalid),
            video_fec_failed: new.video.fec_failed.wrapping_sub(old.video.fec_failed),
            audio_packets: new.audio.packets.wrapping_sub(old.audio.packets),
            audio_invalid_packets: new.audio.invalid.wrapping_sub(old.audio.invalid),
            audio_fec_failed: new.audio.fec_failed.wrapping_sub(old.audio.fec_failed),
        });
        #[cfg(feature = "audio-output")]
        let audio = prev
            .playback
            .audio
            .zip(now.playback.audio)
            .filter(|(old, new)| new.sample_rate > 0 && old.sample_rate == new.sample_rate)
            .and_then(|(old, new)| {
                let ms = 1000. / f64::from(new.sample_rate);
                Some((
                    new.underrun_frames.checked_sub(old.underrun_frames)? as f64 * ms,
                    new.dropped_frames.checked_sub(old.dropped_frames)? as f64 * ms,
                ))
            });
        #[cfg(not(feature = "audio-output"))]
        let audio: Option<(f64, f64)> = None;
        // A minimized window may get no draw callbacks. A callback that
        // repeats the same video image is a valid zero-FPS observation.
        let draws = prev.visible && now.visible && now.draws != prev.draws;
        // A hidden stream takes its pictures too, but nobody misses them.
        let undrawn = now
            .playback
            .undrawn_frames
            .saturating_sub(prev.playback.undrawn_frames);
        Some(Self {
            at: now.at,
            rtt_ms,
            variation_ms,
            network,
            repaired: pair.map(|(old, new)| {
                new.video
                    .fec_recovered
                    .wrapping_sub(old.video.fec_recovered)
            }),
            unrecovered: network.map(|s| s.video_fec_failed),
            mbps: rate(a.encoded_bytes, b.encoded_bytes) * 8. / 1_000_000.,
            missing: b.missing_frames.saturating_sub(a.missing_frames),
            overflows: b.overflows.saturating_sub(a.overflows),
            decode_errors: b.decode_errors.saturating_sub(a.decode_errors),
            queue_ms: mean_ms(
                b.queue_us.saturating_sub(a.queue_us),
                b.decode_calls.saturating_sub(a.decode_calls),
            ),
            decode_ms: mean_ms(
                b.decode_us.saturating_sub(a.decode_us),
                b.decode_calls.saturating_sub(a.decode_calls),
            ),
            draw_ms: mean_ms(
                now.playback.draw_us.saturating_sub(prev.playback.draw_us),
                now.playback
                    .drawn_frames
                    .saturating_sub(prev.playback.drawn_frames),
            ),
            host_ms: mean_ms(
                b.host_latency_us.saturating_sub(a.host_latency_us),
                b.host_latency_samples
                    .saturating_sub(a.host_latency_samples),
            ),
            incoming: rate(a.received_frames, b.received_frames),
            decoded: rate(prev.playback.decoded_frames, now.playback.decoded_frames),
            skipped: rate(a.skipped_frames, b.skipped_frames),
            decode_load: rate(a.decode_us, b.decode_us) / 1_000_000.,
            drawn: draws.then(|| rate(prev.painted, now.painted)),
            replaced: b.replaced_frames.saturating_sub(a.replaced_frames)
                + if draws { undrawn } else { 0 },
            audio_gap_ms: audio.map(|a| a.0),
            audio_drop_ms: audio.map(|a| a.1),
            audio_lost: pair
                .map(|(old, new)| new.audio_packets_lost.wrapping_sub(old.audio_packets_lost)),
            audio_rejected: pair.map(|(old, new)| {
                new.audio_packets_rejected
                    .wrapping_sub(old.audio_packets_rejected)
            }),
            poor: now.poor,
        })
    }

    /// Skipping pixels keeps a decoder that is too slow just within its
    /// budget. An idle one that skips only works off a burst from the network.
    fn decoder_is_late(&self, budget: f64) -> bool {
        self.overflows > 0
            || self.decode_ms.is_some_and(|ms| ms > budget)
            || (self.skipped > 3. && self.decode_load > 0.9)
    }

    /// The window never got the skipped pictures, so it cannot miss them.
    fn drawing_is_late(&self) -> bool {
        self.drawn.is_some_and(|drawn| {
            self.decoded - self.skipped - drawn > (self.decoded * 0.15).max(3.)
        })
    }

    fn issue(&self, fps: u16) -> Option<Issue> {
        let budget = 1000. / f64::from(fps.max(1));
        if self.unrecovered > Some(0) || self.audio_lost > Some(0) {
            Some(Issue::Loss)
        } else if self.decode_errors > 0 {
            Some(Issue::Codec)
        } else if self.rtt_ms >= Some(100) || self.variation_ms >= Some(30) {
            Some(Issue::Latency)
        } else if self.decoder_is_late(budget) {
            Some(Issue::Decode)
        } else if self.host_ms.is_some_and(|ms| ms > budget) {
            Some(Issue::Host)
        } else if self.missing > 0 {
            Some(Issue::Gaps)
        } else if self.drawing_is_late() {
            Some(Issue::Display)
        } else if self.audio_gap_ms >= Some(5.)
            || self.audio_drop_ms >= Some(5.)
            || self.audio_rejected > Some(0)
        {
            Some(Issue::Audio)
        } else if self.poor {
            Some(Issue::Delivery)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(super) struct Diagnostics {
    previous: Option<Snapshot>,
    history: VecDeque<Interval>,
    panels: [std::cell::OnceCell<panel::Panel>; 2],
}

impl Diagnostics {
    pub fn due(&self, now: Instant) -> bool {
        self.previous
            .is_none_or(|s| now.saturating_duration_since(s.at) >= Duration::from_secs(1))
    }

    pub fn record(&mut self, now: Snapshot) -> Option<NetworkQualitySample> {
        self.panels.iter_mut().for_each(|panel| {
            panel.take();
        });
        self.history
            .retain(|s| now.at.saturating_duration_since(s.at) < Duration::from_secs(60));
        let sample = Interval::between(self.previous.replace(now)?, now)?;
        let network = sample.network;
        self.history.push_back(sample);
        network
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline(now: Instant) -> Snapshot {
        Snapshot {
            at: now,
            playback: PlaybackStats::default(),
            transport: Some(NativeStats::default()),
            painted: 0,
            draws: 0,
            visible: true,
            local_preview: false,
            poor: false,
        }
    }

    #[test]
    fn interval_uses_elapsed_time_and_distinguishes_decode_from_drawing() {
        let start = baseline(Instant::now());
        let mut end = start;
        end.at += Duration::from_secs(2);
        end.playback.video.received_frames = 120;
        end.playback.video.encoded_bytes = 3_000_000;
        end.playback.video.decode_calls = 120;
        end.playback.video.decode_us = 360_000;
        end.playback.video.host_latency_samples = 2;
        end.playback.video.host_latency_us = 900;
        end.playback.video.queue_us = 252_000;
        end.playback.decoded_frames = 110;
        end.playback.draw_us = 520_000;
        end.playback.drawn_frames = 104;
        end.playback.video.replaced_frames = 4;
        end.playback.undrawn_frames = 2;
        end.painted = 104;
        end.draws = 128;
        let sample = Interval::between(start, end).unwrap();
        assert_eq!(
            (sample.incoming, sample.decoded, sample.drawn),
            (60., 55., Some(52.))
        );
        assert_eq!(sample.replaced, 6);
        assert_eq!(sample.mbps, 12.);
        assert_eq!(sample.decode_ms, Some(3.));
        assert_eq!(sample.host_ms, Some(0.45));
        assert_eq!((sample.queue_ms, sample.draw_ms), (Some(2.1), Some(5.)));
    }

    #[test]
    fn latency_averages_cover_only_the_latest_interval() {
        let mut start = baseline(Instant::now());
        // A slow start must not weigh on the averages of a healthy stream.
        start.playback.video.decode_calls = 10;
        start.playback.video.queue_us = 9_000_000;
        start.playback.video.decode_us = 9_000_000;
        start.playback.draw_us = 9_000_000;
        start.playback.drawn_frames = 10;
        let mut end = start;
        end.at += Duration::from_secs(1);
        end.playback.video.decode_calls += 2;
        end.playback.video.queue_us += 3_000;
        end.playback.video.decode_us += 4_000;
        let sample = Interval::between(start, end).unwrap();
        assert_eq!(
            (sample.queue_ms, sample.decode_ms, sample.draw_ms),
            // Nothing was drawn, which is not the same as drawn at once.
            (Some(1.5), Some(2.), None)
        );
        end.playback.video.overflows += 1;
        let sample = Interval::between(start, end).unwrap();
        assert_eq!(sample.issue(60), Some(Issue::Decode));
    }

    #[test]
    fn missing_measurements_and_hidden_player_are_not_zero_latency_or_slow_rendering() {
        let mut start = baseline(Instant::now());
        start.visible = false;
        let mut end = start;
        end.visible = true;
        end.transport = None;
        end.at += Duration::from_secs(1);
        end.playback.decoded_frames = 60;
        end.playback.undrawn_frames = 60;
        let sample = Interval::between(start, end).unwrap();
        assert_eq!(sample.replaced, 0);
        assert_eq!(
            (
                sample.drawn,
                sample.rtt_ms,
                sample.decode_ms,
                sample.host_ms
            ),
            (None, None, None, None)
        );
        assert_eq!(sample.issue(60), None);
        assert!(Interval::between(end, end).is_none());
    }

    #[test]
    fn suspended_window_does_not_accuse_display_of_dropping_every_frame() {
        let start = baseline(Instant::now());
        let mut end = start;
        end.at += Duration::from_secs(1);
        end.playback.decoded_frames = 60;
        let sample = Interval::between(start, end).unwrap();
        assert_eq!(sample.drawn, None);
        assert_eq!(sample.issue(60), None);
        end.draws = 20;
        assert_eq!(
            Interval::between(start, end).unwrap().issue(60),
            Some(Issue::Display)
        );
    }

    #[test]
    fn a_decoder_that_skips_pictures_to_keep_up_is_not_blamed_on_the_display() {
        let start = baseline(Instant::now());
        let mut end = start;
        end.at += Duration::from_secs(1);
        // Skipping has pulled the average just below the budget of 8.33 ms.
        end.playback.decoded_frames = 120;
        end.playback.video.decode_calls = 120;
        end.playback.video.decode_us = 120 * 8_020;
        end.playback.video.skipped_frames = 60;
        end.painted = 60;
        end.draws = 60;
        let issue = |end| Interval::between(start, end).unwrap().issue(120);
        assert_eq!(issue(end), Some(Issue::Decode));
        // A fast decoder had to work off a burst, and nothing here is slow.
        end.playback.video.decode_us = 120 * 2_000;
        assert_eq!(issue(end), None);
        // The window got 60 pictures and still drew only half of them.
        end.painted = 30;
        assert_eq!(issue(end), Some(Issue::Display));
    }

    #[test]
    fn packet_counters_wrap_and_historical_failures_do_not_keep_triggering_warnings() {
        let mut start = baseline(Instant::now());
        start.transport.as_mut().unwrap().video.fec_failed = u32::MAX;
        let mut end = start;
        end.at += Duration::from_secs(1);
        end.transport.as_mut().unwrap().video.fec_failed = 1;
        let sample = Interval::between(start, end).unwrap();
        assert_eq!(sample.unrecovered, Some(2));
        assert_eq!(sample.issue(60), Some(Issue::Loss));
        let mut recovered = end;
        recovered.at += Duration::from_secs(1);
        recovered.playback.video.received_frames = 60;
        assert_eq!(Interval::between(end, recovered).unwrap().issue(60), None);
    }

    #[test]
    fn lost_audio_is_a_network_problem_and_rejected_audio_a_local_one() {
        let start = baseline(Instant::now());
        for (lost, rejected, issue) in [
            (0, 0, None),
            (1, 0, Some(Issue::Loss)),
            (0, 1, Some(Issue::Audio)),
            (2, 2, Some(Issue::Loss)),
        ] {
            let mut end = start;
            end.at += Duration::from_secs(1);
            let transport = end.transport.as_mut().unwrap();
            transport.audio_packets_lost = lost;
            transport.audio_packets_rejected = rejected;
            assert_eq!(Interval::between(start, end).unwrap().issue(60), issue);
        }
    }

    #[test]
    fn detect_different_bottlenecks_without_mistaking_an_idle_desktop_for_bad_network() {
        let start = baseline(Instant::now());
        let mut end = start;
        end.at += Duration::from_secs(1);
        end.playback.video.received_frames = 1;
        let mut sample = Interval::between(start, end).unwrap();
        assert_eq!(sample.issue(60), None);
        sample.decode_ms = Some(12.);
        assert_eq!(sample.issue(60), None);
        assert_eq!(sample.issue(120), Some(Issue::Decode));
        // A slow client also produces a poor connection callback. It alone
        // is not evidence that video packets were lost on the network.
        sample.poor = true;
        assert_eq!(sample.issue(120), Some(Issue::Decode));
        assert_ne!(sample.issue(60), Some(Issue::Loss));
        sample.poor = false;
        sample.decode_ms = Some(4.);
        sample.host_ms = Some(22.);
        assert_eq!(sample.issue(60), Some(Issue::Host));
        sample.rtt_ms = Some(155);
        assert_eq!(sample.issue(60), Some(Issue::Latency));
        sample.rtt_ms = Some(1);
        sample.decode_errors = 3;
        assert_eq!(sample.issue(60), Some(Issue::Codec));
        sample.decode_errors = 0;
        sample.host_ms = None;
        sample.decoded = 58.;
        sample.drawn = Some(30.);
        assert_eq!(sample.issue(60), Some(Issue::Display));
    }

    #[test]
    fn history_expires_and_does_not_bridge_stale_samples() {
        let mut metrics = Diagnostics::default();
        let mut snap = baseline(Instant::now());
        metrics.record(snap);
        assert!(metrics.history.is_empty());
        for _ in 0..65 {
            snap.at += Duration::from_secs(1);
            metrics.record(snap);
        }
        assert_eq!(metrics.history.len(), 60);
        snap.at += Duration::from_secs(63);
        metrics.record(snap);
        assert!(metrics.history.is_empty());
    }
}
