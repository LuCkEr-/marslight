use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
};

use cpal::{ErrorKind, FromSample, SizedSample};

use super::{
    AudioPosition,
    envelope::Envelope,
    latency::{Change, Latency, shortest_splice},
    priority,
    ring::Ring,
    spatial::SpatialRenderer,
    splice,
};

/// The most audio that may wait for the device. Only a burst after a stall
/// gets near it, and the latency controller works off what remains.
const MAX_QUEUED_MS: usize = 80;
/// Devices ask for 10 ms or 512 frames at a time. The limit grows with the
/// rest of a longer period, which would otherwise come out of the margin
/// that the network needs.
const USUAL_PERIOD_MS: usize = 11;
/// Room for a whole packet channel arriving at once, 32 packets of 10 ms,
/// on top. The callback then keeps the newest part.
const RING_MS: usize = MAX_QUEUED_MS + 320;

/// Cumulative counters at the device rate, except for the current queue
/// depth. One frame contains all output channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioPlaybackStats {
    /// Decoded frames consumed by the device, including muted and silent frames.
    pub rendered_frames: u64,
    /// Unmuted frames containing at least one sample above the 16-bit noise floor.
    pub audible_frames: u64,
    /// Frames padded with silence after playback began.
    pub underrun_frames: u64,
    /// Frames discarded because the queue held more than its limit.
    pub dropped_frames: u64,
    /// Frames removed or repeated to steer the delay, in short crossfades or
    /// while muted.
    pub spliced_frames: u64,
    /// Decoded frames waiting for the device right now. The device's own
    /// buffer is not included.
    pub queued_frames: u64,
    /// Driver underruns/overruns and stream failures.
    pub device_errors: u64,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Shared by the decoding worker, which only appends, and the device
/// callback, which decides what to play, skip or repeat.
pub(super) struct PlaybackBuffer {
    ring: Ring,
    sample_rate: u32,
    channels: u16,
    packet_frames: AtomicUsize,
    /// The ring overflowed, which takes a stopped device. Its contents are
    /// out of date by the time the callback runs again.
    stale: AtomicBool,
    muted: AtomicBool,
    volume: AtomicU8,
    position: AtomicU8,
    pub(super) alsa_order: bool,
    callbacks: AtomicU64,
    rendered: AtomicU64,
    audible: AtomicU64,
    underruns: AtomicU64,
    dropped: AtomicU64,
    spliced: AtomicU64,
    device_errors: AtomicU64,
    priority_denied: AtomicBool,
    failure: OnceLock<String>,
}

impl PlaybackBuffer {
    #[cfg(test)]
    pub(super) fn new(sample_rate: u32, channels: u16) -> Self {
        Self::new_ordered(sample_rate, channels, false)
    }

    pub(super) fn new_ordered(sample_rate: u32, channels: u16, alsa_order: bool) -> Self {
        Self {
            ring: Ring::new(sample_rate as usize * RING_MS / 1000 * usize::from(channels)),
            sample_rate,
            channels,
            // The device can open before the host announces the duration.
            packet_frames: AtomicUsize::new(sample_rate as usize / 200),
            stale: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume: AtomicU8::new(100),
            position: AtomicU8::new(AudioPosition::Direct.code()),
            alsa_order,
            callbacks: AtomicU64::default(),
            rendered: AtomicU64::default(),
            audible: AtomicU64::default(),
            underruns: AtomicU64::default(),
            dropped: AtomicU64::default(),
            spliced: AtomicU64::default(),
            device_errors: AtomicU64::default(),
            priority_denied: AtomicBool::new(false),
            failure: OnceLock::new(),
        }
    }

    /// Size the margins for the negotiated packet duration. Opus allows
    /// 120 ms, but no margin may reach the queue limit.
    pub(super) fn set_packet_frames(&self, frames: usize) {
        let longest = self.sample_rate as usize * MAX_QUEUED_MS / 1000 / 4;
        self.packet_frames
            .store(frames.min(longest).max(1), Ordering::Relaxed);
    }

    pub(super) fn set_position(&self, position: AudioPosition) {
        if self.position.load(Ordering::Relaxed) != position.code() {
            self.position.store(position.code(), Ordering::Relaxed);
        }
    }

    pub(super) fn set_volume(&self, percent: u8) {
        if self.volume.load(Ordering::Relaxed) != percent {
            self.volume.store(percent, Ordering::Relaxed);
        }
    }

    pub(super) fn set_muted(&self, muted: bool) {
        // The worker samples the command every packet. Avoid invalidating
        // the callback's cache line while the setting stays unchanged.
        if self.muted.load(Ordering::Relaxed) != muted {
            // Publish any position change before the callback resumes.
            self.muted.store(muted, Ordering::Release);
        }
    }

    pub(super) fn enqueue(&self, pcm: &[f32]) {
        debug_assert!(pcm.len().is_multiple_of(usize::from(self.channels)));
        if !self.ring.push(pcm) {
            self.stale.store(true, Ordering::Release);
            self.dropped.fetch_add(
                (pcm.len() / usize::from(self.channels)) as u64,
                Ordering::Relaxed,
            );
        }
    }

    pub(super) fn device_error(&self, error: cpal::Error) {
        match error.kind() {
            ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => return,
            ErrorKind::Xrun => {}
            _ => {
                self.failure.get_or_init(|| error.to_string());
            }
        }
        self.device_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn failure(&self) -> Option<&str> {
        self.failure.get().map(String::as_str)
    }

    /// True once if the callback could not raise its scheduling priority.
    pub(super) fn take_priority_warning(&self) -> bool {
        self.priority_denied.swap(false, Ordering::Relaxed)
    }

    /// How often the device has asked for audio, whether or not there was
    /// any.
    pub(super) fn callbacks(&self) -> u64 {
        self.callbacks.load(Ordering::Relaxed)
    }

    pub(super) fn stats(&self) -> AudioPlaybackStats {
        let audible_frames = self.audible.load(Ordering::Acquire);
        AudioPlaybackStats {
            rendered_frames: self.rendered.load(Ordering::Relaxed),
            audible_frames,
            underrun_frames: self.underruns.load(Ordering::Relaxed),
            dropped_frames: self.dropped.load(Ordering::Relaxed),
            spliced_frames: self.spliced.load(Ordering::Relaxed),
            queued_frames: (self.ring.len() / usize::from(self.channels)) as u64,
            device_errors: self.device_errors.load(Ordering::Relaxed),
            sample_rate: self.sample_rate,
            channels: self.channels,
        }
    }
}

/// Only used by the CPAL output callback. The producer pre-mixes device-order
/// PCM. Everything here works on preallocated buffers and atomics, so the
/// callback never waits, allocates or makes a system call after its first run.
pub(super) struct PlaybackRenderer {
    queue: Arc<PlaybackBuffer>,
    spatial: SpatialRenderer,
    envelope: Envelope,
    latency: Latency,
    scratch: Vec<f32>,
    started: bool,
    buffering: bool,
    prioritized: bool,
}

impl PlaybackRenderer {
    pub(super) fn new(queue: Arc<PlaybackBuffer>) -> Self {
        Self {
            scratch: vec![0.; queue.ring.capacity()],
            spatial: SpatialRenderer::new(queue.sample_rate, queue.channels, queue.alsa_order),
            envelope: Envelope::new(queue.sample_rate, usize::from(queue.channels)),
            latency: Latency::new(queue.sample_rate),
            queue,
            started: false,
            buffering: true,
            prioritized: false,
        }
    }

    fn queued(&self) -> usize {
        self.queue.ring.len() / usize::from(self.queue.channels)
    }

    fn skip(&self, frames: usize) {
        self.queue
            .ring
            .skip(frames * usize::from(self.queue.channels));
    }

    fn drop_oldest(&self, frames: usize) {
        self.skip(frames);
        self.queue
            .dropped
            .fetch_add(frames as u64, Ordering::Relaxed);
    }

    /// How much of the queue no stream may keep.
    fn over_limit(&self, requested: usize) -> usize {
        let frames = |ms| self.queue.sample_rate as usize * ms / 1000;
        let longer = requested.saturating_sub(frames(USUAL_PERIOD_MS));
        self.queued().saturating_sub(frames(MAX_QUEUED_MS) + longer)
    }

    /// Load frames into the scratch buffer and leave them queued.
    fn peek(&mut self, frames: usize) -> &mut [f32] {
        let pcm = &mut self.scratch[..frames * usize::from(self.queue.channels)];
        self.queue.ring.peek(pcm);
        pcm
    }

    fn ran_dry(&mut self, missing: usize) {
        if !std::mem::replace(&mut self.buffering, true) {
            self.latency.restart();
        }
        self.latency.starved(missing);
    }

    fn refilled(&mut self, requested: usize, packet: usize) {
        if std::mem::replace(&mut self.buffering, false) {
            self.latency.refilled(requested + packet);
        }
    }

    /// Consume at device speed without copying. A short muted sound must
    /// expire here, even if it is too short to start audible playback.
    /// Otherwise it can surface on unmute.
    fn drain(&mut self, requested: usize) -> usize {
        let packet = self.queue.packet_frames.load(Ordering::Relaxed);
        self.drop_oldest(self.over_limit(requested));
        if let Change::Shorten(excess) = self.latency.wanted() {
            // Nobody hears this cut, so any place will do.
            self.skip(excess);
            self.queue
                .spliced
                .fetch_add(excess as u64, Ordering::Relaxed);
            self.latency.shortened(excess);
        }
        let frames = requested.min(self.queued());
        self.skip(frames);
        if frames < requested {
            self.ran_dry(requested - frames);
        } else {
            self.refilled(requested, packet);
            self.latency.played(requested, self.queued(), packet);
        }
        frames
    }

    /// Move the next frames into the scratch buffer. Returns fewer than
    /// requested only when the queue has run out or is still filling.
    fn take(&mut self, requested: usize) -> usize {
        let packet = self.queue.packet_frames.load(Ordering::Relaxed);
        let queued = self.queued();
        let over = self.over_limit(requested);
        if self.buffering {
            // Nothing is playing, so this cut needs no crossfade.
            self.drop_oldest(over);
            // Leave one packet behind. The next one may only just miss the
            // following callback.
            if queued - over < (requested + packet).max(2 * packet) {
                self.ran_dry(requested);
                return 0;
            }
            self.refilled(requested, packet);
        } else if queued < requested {
            self.ran_dry(requested - queued);
            self.peek(queued);
            self.skip(queued);
            return queued;
        } else if over > 0 {
            self.shorten(requested, over);
            self.queue.dropped.fetch_add(over as u64, Ordering::Relaxed);
            self.latency.restart();
            return requested;
        }
        let spliced = match self.latency.wanted() {
            Change::None => None,
            Change::Shorten(excess) => self.trim(requested, excess + packet),
            Change::Lengthen => self.extend(requested),
        };
        if let Some(frames) = spliced {
            self.queue
                .spliced
                .fetch_add(frames as u64, Ordering::Relaxed);
        } else {
            self.peek(requested);
            self.skip(requested);
        }
        self.latency.played(requested, self.queued(), packet);
        requested
    }

    fn fade(&self, requested: usize) -> usize {
        // Four milliseconds, with room left in the period for the splice.
        (self.queue.sample_rate as usize / 250)
            .min(requested / 3)
            .max(1)
    }

    fn shorten(&mut self, requested: usize, lag: usize) {
        let channels = usize::from(self.queue.channels);
        let fade = self.fade(requested);
        splice::shorten(self.peek(requested + lag), channels, lag, fade);
        self.skip(requested + lag);
    }

    /// Play one period and drop up to `most` frames. Returns how many, or
    /// None without touching the queue if there is no good place for a cut.
    fn trim(&mut self, requested: usize, most: usize) -> Option<usize> {
        let channels = usize::from(self.queue.channels);
        let rate = self.queue.sample_rate as usize;
        let fade = self.fade(requested);
        // Up to ten milliseconds, which holds a full period of a 100 Hz tone.
        let lags = shortest_splice(rate)
            ..=most
                .min(rate / 100)
                .min(self.queued().saturating_sub(requested));
        if lags.is_empty() {
            return None;
        }
        let pcm = self.peek(requested + lags.end());
        let (lag, mut mismatch) = splice::best_lag(pcm, channels, fade, lags);
        if splice::swallows_a_sound(&pcm[..(requested + lag) * channels], channels, lag) {
            // As bad as the worst join. Wait for the sound to pass.
            mismatch = 2.;
        }
        if !self.latency.accepts(mismatch) {
            return None;
        }
        self.shorten(requested, lag);
        self.latency.shortened(lag);
        Some(lag)
    }

    /// Fill one period from fewer queued frames by repeating a few. This is
    /// urgent, so it takes the best match there is. Returns how many, or
    /// None without touching the queue.
    fn extend(&mut self, requested: usize) -> Option<usize> {
        let channels = usize::from(self.queue.channels);
        let rate = self.queue.sample_rate as usize;
        let fade = self.fade(requested);
        let longest = (rate / 100).min(requested - fade);
        if longest == 0 {
            // A single frame has nothing to repeat.
            return None;
        }
        let lags = shortest_splice(rate).min(longest)..=longest;
        let pcm = self.peek(requested);
        let (lag, _) = splice::best_lag(pcm, channels, fade, lags);
        splice::lengthen(pcm, channels, lag, fade);
        self.skip(requested - lag);
        self.latency.lengthened();
        Some(lag)
    }

    pub(super) fn render<T: SizedSample + FromSample<f32>>(&mut self, output: &mut [T]) {
        if !self.prioritized {
            self.prioritized = true;
            if !priority::raise_callback() {
                self.queue.priority_denied.store(true, Ordering::Relaxed);
            }
        }
        self.queue.callbacks.fetch_add(1, Ordering::Relaxed);
        let channels = usize::from(self.queue.channels);
        let requested = output.len() / channels;
        if requested == 0 {
            output.fill(T::EQUILIBRIUM);
            return;
        }
        if self.queue.stale.swap(false, Ordering::AcqRel) {
            self.drop_oldest(self.queued());
            self.ran_dry(0);
        }
        let muted = self.queue.muted.load(Ordering::Acquire);
        let mut audible = 0;
        let frames = if muted && self.envelope.silent() {
            output.fill(T::EQUILIBRIUM);
            self.drain(requested)
        } else {
            // No sane device asks for 200 ms at once.
            let room = requested.min(self.scratch.len() / channels / 2);
            let frames = self.take(room);
            let played = frames * channels;
            // Route only the frames about to play. A position change also
            // applies to queued audio, without draining the queue or
            // restarting CPAL.
            if frames > 0 {
                let position =
                    AudioPosition::from_code(self.queue.position.load(Ordering::Relaxed));
                self.spatial.apply(&mut self.scratch[..played], position);
            }
            let level = if muted {
                0.
            } else {
                gain(self.queue.volume.load(Ordering::Relaxed))
            };
            if frames > 0 && !self.started {
                // The first sound of a stream follows silence, and it can
                // be short. Do not fade into it.
                self.envelope.begin(level);
            }
            let pcm = &mut self.scratch[..room * channels];
            self.envelope.apply(pcm, played, level);
            for (i, (frame, pcm)) in output
                .chunks_exact_mut(channels)
                .zip(pcm.chunks_exact(channels))
                .enumerate()
            {
                let mut active = false;
                for (dst, &sample) in frame.iter_mut().zip(pcm) {
                    *dst = T::from_sample(sample);
                    active |= sample.abs() >= 1.0 / 32768.0;
                }
                audible += u64::from(active && i < frames);
            }
            output[room * channels..].fill(T::EQUILIBRIUM);
            frames
        };
        // A real gap breaks the fade. Otherwise the next audible packet
        // briefly plays on the pre-mute speaker, even after a long pause.
        if frames < requested || muted && self.envelope.silent() {
            self.spatial.reset();
        }
        if frames > 0 {
            self.started = true;
            self.queue
                .rendered
                .fetch_add(frames as u64, Ordering::Relaxed);
            self.queue.audible.fetch_add(audible, Ordering::Release);
        }
        if self.started && requested > frames {
            self.queue
                .underruns
                .fetch_add((requested - frames) as u64, Ordering::Relaxed);
        }
    }
}

/// Loudness follows roughly the square of the slider, so half way sounds
/// about half as loud. 100 is exactly 1 and leaves the samples untouched.
fn gain(percent: u8) -> f32 {
    let level = f32::from(percent.min(100)) / 100.;
    level * level
}
