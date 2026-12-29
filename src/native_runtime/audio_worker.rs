//! Device discovery, Opus decoding and teardown can block. Keep them off
//! the network command loop and keep consuming the bounded audio queue
//! while waiting for an unavailable output device.
use super::{
    AudioFailure, NativeEvent, NativeRuntimeEvent, Restarts, RuntimeCommandQueue,
    clear_audio_output, emit_runtime_event,
};
use crate::audio::{AudioConfig, AudioFault, AudioOutput, AudioOutputError};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{atomic::Ordering, mpsc},
    task::Poll,
    time::{Duration, Instant},
};

/// Unplugging a headset or changing the default output ends one stream and
/// makes room for the next. Report only what is still broken after this.
const SWITCH_GRACE: Duration = Duration::from_secs(1);
/// Windows can change its mind about the default output a few times while a
/// device connects. A device that keeps failing this soon is broken.
const HASTY_SWITCHES: u8 = 3;
/// Opening a device takes well under a second. A driver that needs longer
/// than this is stuck and may never return.
const OPEN_LIMIT: Duration = Duration::from_secs(3);
const CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// Checks without a single callback, three seconds of them. A working device
/// asks for audio every few milliseconds, even while nothing plays.
const SILENT_CHECKS: u8 = 12;
/// A single damaged packet is one short gap. This many in a row, at least
/// 100 ms, are a stream that does not decode.
const UNDECODABLE_PACKETS: u8 = 20;

impl From<AudioOutputError> for AudioFailure {
    fn from(error: AudioOutputError) -> Self {
        Self {
            fault: error.fault(),
            error: error.to_string(),
        }
    }
}

/// Audio availability is a state, so coalesce changes independently of the
/// bounded event queue. A missed recovery would leave an error on screen.
#[derive(Default)]
pub(super) struct AudioNotice {
    current: Option<AudioFailure>,
    delivered: Option<AudioFailure>,
}

impl RuntimeCommandQueue {
    pub(super) fn set_audio_error(&self, failure: Option<AudioFailure>) {
        self.audio_notice.lock().expect("audio notice").current = failure;
    }

    pub(super) fn take_audio_notice(&self) -> Option<NativeRuntimeEvent> {
        let mut notice = self.audio_notice.try_lock().ok()?;
        if notice.current == notice.delivered {
            return None;
        }
        notice.delivered = notice.current.clone();
        Some(match &notice.current {
            Some(failure) => NativeRuntimeEvent::AudioFailed(failure.clone()),
            None => NativeRuntimeEvent::AudioRecovered,
        })
    }
}

#[derive(Default)]
enum Recovery {
    #[default]
    Healthy,
    AwaitingPacket,
    AwaitingRender(u64),
}

#[derive(Default)]
pub(super) struct AudioRetry {
    deadline: Option<Instant>,
    attempts: u8,
    recovery: Recovery,
    undecodable: u8,
    /// Devices in a row that failed soon after they had begun to play.
    hasty: u8,
    /// Kept from the user until this time, unless sound returns first.
    withheld: Option<(Instant, AudioFailure)>,
}

impl AudioRetry {
    pub(super) fn ready(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|time| now >= time)
    }

    pub(super) fn failed(&mut self, now: Instant, fault: AudioFault) {
        // A device that keeps failing deserves some rest. One that is not
        // there costs little to look for, and the user has just plugged it
        // in when they expect sound.
        let longest = if fault == AudioFault::NoDevice {
            1000
        } else {
            5000
        };
        let delay = (250u64 << self.attempts.min(5)).min(longest);
        self.deadline = Some(now + Duration::from_millis(delay));
        self.attempts = self.attempts.saturating_add(1);
    }

    /// The open device failed after it had `played` this much. If that is
    /// anything at all, the likely reason is a switch, so look for the next
    /// device right away and say nothing yet.
    fn lost(
        &mut self,
        now: Instant,
        played: Duration,
        failure: AudioFailure,
        commands: &RuntimeCommandQueue,
    ) {
        if played >= Duration::from_secs(1) {
            self.hasty = 0;
        } else if played.is_zero() || self.hasty == HASTY_SWITCHES {
            self.failed(now, failure.fault);
            self.report(failure, commands);
            return;
        } else {
            self.hasty += 1;
        }
        *self = Self {
            deadline: Some(now),
            withheld: Some((now + SWITCH_GRACE, failure)),
            hasty: self.hasty,
            ..Self::default()
        };
    }

    fn report(&mut self, failure: AudioFailure, commands: &RuntimeCommandQueue) {
        match &mut self.withheld {
            Some((_, withheld)) => *withheld = failure,
            None => commands.set_audio_error(Some(failure)),
        }
    }

    fn end_grace(&mut self, now: Instant, commands: &RuntimeCommandQueue) {
        if let Some((_, failure)) = self.withheld.take_if(|(until, _)| now >= *until) {
            commands.set_audio_error(Some(failure));
        }
    }

    fn opening(&mut self, now: Instant, commands: &RuntimeCommandQueue) {
        if self
            .deadline
            .is_some_and(|since| now.saturating_duration_since(since) >= OPEN_LIMIT)
        {
            let stuck = AudioOutputError::Stream("the audio device does not respond".into());
            self.report(stuck.into(), commands);
        }
    }

    pub(super) fn recovered(&mut self) {
        *self = Self {
            hasty: self.hasty,
            ..Self::default()
        };
    }

    // Opening a device doesn't mean its callback is working. Cancel the
    // pending retry, but keep the delay if the driver fails immediately.
    fn opened(&mut self) {
        self.deadline = None;
        self.recovery = Recovery::AwaitingRender(0);
    }

    fn decode_failed(&mut self, failure: AudioFailure, commands: &RuntimeCommandQueue) {
        self.undecodable = self.undecodable.saturating_add(1);
        if self.undecodable >= UNDECODABLE_PACKETS {
            self.recovery = Recovery::AwaitingPacket;
            self.report(failure, commands);
        }
    }

    fn submitted(&mut self, baseline: u64) {
        self.recovery = Recovery::AwaitingRender(baseline);
    }

    fn observe_rendered(&mut self, frames: u64, commands: &RuntimeCommandQueue) {
        if let Recovery::AwaitingRender(baseline) = self.recovery
            && frames > baseline
        {
            self.recovered();
            commands.set_audio_error(None);
        }
    }
}

/// Notices a device that stops working without an error. CPAL waits for the
/// next WASAPI buffer without a limit, so a driver that no longer announces
/// one would leave the stream silent for good.
#[derive(Default)]
struct Watchdog {
    callbacks: u64,
    silent_checks: u8,
}

impl Watchdog {
    /// Count checks and not time. After the computer slept, the device gets
    /// the same chance to go on as this thread.
    fn expired(&mut self, callbacks: u64) -> bool {
        if callbacks != self.callbacks {
            *self = Self {
                callbacks,
                silent_checks: 0,
            };
        } else {
            self.silent_checks = self.silent_checks.saturating_add(1);
        }
        self.silent_checks >= SILENT_CHECKS
    }
}

pub(super) fn run(
    receiver: mpsc::Receiver<NativeEvent>,
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
    mut pending: Option<crate::audio::PendingPlayback>,
) {
    if !crate::audio::raise_worker() {
        crate::log!("Audio decoding runs at normal priority");
    }
    let mut layout = None;
    keep_playing(commands, || {
        let mut opener = crate::audio::StreamOpener::new(pending.take());
        run_with_opener(&receiver, &mut layout, commands, events, |config| {
            opener.poll(config)
        });
    });
}

/// A damaged packet can make a decoder panic. Video and input work without
/// this thread, so nobody would learn why the stream went silent. Start over
/// with a new decoder and device, and report the sound once that is no help.
fn keep_playing(commands: &RuntimeCommandQueue, mut play: impl FnMut()) {
    let mut restarts = Restarts::default();
    while catch_unwind(AssertUnwindSafe(&mut play)).is_err() {
        // The output went with the panic.
        clear_audio_output(commands, &mut None);
        if !restarts.allowed(Instant::now()) {
            commands.set_audio_error(Some(AudioFailure {
                fault: AudioFault::Decoder,
                error: "the audio worker keeps stopping".into(),
            }));
            return;
        }
        crate::log!("The audio worker stopped. Starting it again.");
    }
}

/// `config` is the last layout of the host, which announces it only once.
fn run_with_opener(
    receiver: &mpsc::Receiver<NativeEvent>,
    config: &mut Option<AudioConfig>,
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
    mut open: impl FnMut(AudioConfig) -> Poll<Result<AudioOutput, AudioOutputError>>,
) {
    let mut playback = Playback::new(commands, config);
    while !commands.stop_requested() {
        // Wait for input even during device discovery. A packet wakes us
        // immediately, while a quiet host still allows retries and shutdown.
        let event = receiver.recv_timeout(Duration::from_millis(50));
        if commands.stop_requested() {
            break;
        }
        let packet = match event {
            Ok(
                event @ NativeEvent::AudioConfig {
                    audio_configuration,
                    sample_rate,
                    channel_count,
                    streams,
                    coupled_streams,
                    samples_per_frame,
                    mapping,
                },
            ) => {
                playback.configure(AudioConfig {
                    audio_configuration,
                    sample_rate,
                    channel_count,
                    streams,
                    coupled_streams,
                    samples_per_frame,
                    mapping,
                });
                emit_runtime_event(events, NativeRuntimeEvent::Core(event));
                None
            }
            Ok(NativeEvent::AudioSamples(packet)) => Some(packet),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Ok(_) => unreachable!("only audio callbacks are routed to this worker"),
        };
        let now = Instant::now();
        playback.retry.end_grace(now, commands);
        playback.check_device(now);
        playback.open_device(now, &mut open);
        // Apply the current stream setting before a newly opened device's
        // first packet and on idle ticks while queued audio is draining.
        playback.apply_settings();
        // Without a device the packet is lost. Never replay a backlog from
        // the time the output was unavailable.
        if let Some(packet) = packet {
            playback.play(&packet);
        }
    }
    playback.close_device();
}

/// Keeps one stream audible while devices come and go.
struct Playback<'a> {
    commands: &'a RuntimeCommandQueue,
    /// What the host sends, unless it cannot be played.
    config: &'a mut Option<AudioConfig>,
    output: Option<AudioOutput>,
    /// Has a deadline only while there is no output.
    retry: AudioRetry,
    watchdog: Watchdog,
    next_check: Instant,
}

impl<'a> Playback<'a> {
    fn new(commands: &'a RuntimeCommandQueue, config: &'a mut Option<AudioConfig>) -> Self {
        Self {
            commands,
            config,
            output: None,
            retry: AudioRetry {
                deadline: Some(Instant::now()),
                ..Default::default()
            },
            watchdog: Watchdog::default(),
            next_check: Instant::now(),
        }
    }

    fn configure(&mut self, config: AudioConfig) {
        self.close_device();
        *self.config = Some(config);
        self.retry.deadline = Some(Instant::now());
    }

    fn close_device(&mut self) {
        clear_audio_output(self.commands, &mut self.output);
    }

    fn device_lost(&mut self, failure: AudioFailure) {
        let played = self.output.as_ref().map_or(Duration::ZERO, played);
        self.close_device();
        self.retry
            .lost(Instant::now(), played, failure, self.commands);
    }

    /// Looks for a device that failed or went silent and publishes what the
    /// others have played.
    fn check_device(&mut self, now: Instant) {
        if now < self.next_check {
            return;
        }
        self.next_check = now + CHECK_INTERVAL;
        let Some(device) = &self.output else {
            return;
        };
        let silent = self.watchdog.expired(device.callbacks());
        let error = device
            .failure()
            .or(silent.then_some("the audio device stopped asking for sound"));
        if let Some(error) = error {
            let failure = AudioOutputError::Stream(error.to_owned()).into();
            self.device_lost(failure);
            return;
        }
        if device.take_priority_warning() {
            crate::log!("Audio playback runs at normal priority");
        }
        let stats = device.stats();
        self.retry
            .observe_rendered(stats.rendered_frames, self.commands);
        self.commands
            .playback
            .lock()
            .expect("playback counters")
            .audio = Some(stats);
    }

    fn open_device(
        &mut self,
        now: Instant,
        open: &mut impl FnMut(AudioConfig) -> Poll<Result<AudioOutput, AudioOutputError>>,
    ) {
        let Some(config) = self.config.filter(|_| self.retry.ready(now)) else {
            return;
        };
        let result = open(config);
        // Opening a device can outlive the session. Don't submit audio
        // or post an error once disconnect was requested.
        if self.commands.stop_requested() {
            return;
        }
        match result {
            Poll::Pending => self.retry.opening(now, self.commands),
            Poll::Ready(Ok(device)) => {
                self.output = Some(device);
                self.retry.opened();
                self.watchdog = Watchdog::default();
                self.next_check = now;
            }
            Poll::Ready(Err(error)) => {
                let failure = AudioFailure::from(error);
                match failure.fault {
                    // The host has to announce another layout first.
                    AudioFault::Format | AudioFault::Decoder => *self.config = None,
                    fault => self.retry.failed(Instant::now(), fault),
                }
                self.retry.report(failure, self.commands);
            }
        }
    }

    fn apply_settings(&self) {
        let Some(device) = &self.output else {
            return;
        };
        let muted = self.commands.audio_muted.load(Ordering::Relaxed);
        device.set_position(crate::audio::AudioPosition::from_code(
            self.commands.audio_position.load(Ordering::Relaxed),
        ));
        device.set_volume(self.commands.audio_volume.load(Ordering::Relaxed));
        device.set_muted(muted);
    }

    fn play(&mut self, packet: &[u8]) {
        let Some(device) = &mut self.output else {
            return;
        };
        // Older queued PCM and packet-loss concealment do not establish
        // decoder recovery. Sample the count before a successful submit
        // so a callback running during submit is also observed.
        let baseline = (matches!(self.retry.recovery, Recovery::AwaitingPacket)
            && !packet.is_empty())
        .then(|| device.stats().rendered_frames);
        if let Err(error) = device.submit(packet) {
            let failure = AudioFailure::from(error);
            if failure.fault == AudioFault::Device {
                self.device_lost(failure);
            } else {
                self.retry.decode_failed(failure, self.commands);
            }
            return;
        }
        if !packet.is_empty() {
            self.retry.undecodable = 0;
        }
        if let Some(rendered) = baseline {
            self.retry.submitted(rendered);
        }
    }
}

fn played(device: &AudioOutput) -> Duration {
    let stats = device.stats();
    Duration::from_secs_f64(stats.rendered_frames as f64 / f64::from(stats.sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo() -> NativeEvent {
        NativeEvent::AudioConfig {
            audio_configuration: 0,
            sample_rate: 48_000,
            channel_count: 2,
            streams: 1,
            coupled_streams: 1,
            samples_per_frame: 240,
            mapping: [0, 1, 0, 0, 0, 0, 0, 0],
        }
    }

    #[test]
    fn pending_open_drains_packets_once_each_and_exits_on_disconnect() {
        let commands = RuntimeCommandQueue::new();
        let (packet_tx, packet_rx) = mpsc::sync_channel(4);
        let (events, rx) = mpsc::sync_channel(1);
        packet_tx.try_send(stereo()).unwrap();
        for n in 1..=3 {
            packet_tx
                .try_send(NativeEvent::AudioSamples(vec![n]))
                .unwrap();
        }
        drop(packet_tx);
        let mut polls = 0;
        run_with_opener(&packet_rx, &mut None, &commands, &events, |config| {
            polls += 1;
            assert!(polls <= 4, "busy loop during device discovery");
            assert_eq!(config.channel_count, 2);
            Poll::Pending
        });
        assert_eq!(polls, 4, "check readiness before discarding each packet");
        assert_eq!(rx.try_recv(), Ok(NativeRuntimeEvent::Core(stereo())));
        assert!(commands.take_audio_notice().is_none());
    }

    #[test]
    fn idle_pending_open_waits_between_polls_and_obeys_stop() {
        let commands = RuntimeCommandQueue::new();
        let (packet_tx, packet_rx) = mpsc::sync_channel(1);
        let (events, _rx) = mpsc::sync_channel(1);
        packet_tx.try_send(stereo()).unwrap();
        let mut first = None;
        run_with_opener(&packet_rx, &mut None, &commands, &events, |_| {
            if let Some(started) = first {
                assert!(Instant::now().duration_since(started) >= Duration::from_millis(10));
                assert!(commands.request_stop());
            } else {
                first = Some(Instant::now());
            }
            Poll::Pending
        });
        assert!(commands.stop_requested());
        assert!(commands.take_audio_notice().is_none());
    }

    #[test]
    fn a_pending_open_failure_does_not_retry_for_every_queued_packet() {
        let commands = RuntimeCommandQueue::new();
        let (packet_tx, packet_rx) = mpsc::sync_channel(4);
        let (events, _rx) = mpsc::sync_channel(1);
        packet_tx.try_send(stereo()).unwrap();
        for n in 1..=3 {
            packet_tx
                .try_send(NativeEvent::AudioSamples(vec![n]))
                .unwrap();
        }
        drop(packet_tx);
        let mut polls = 0;
        run_with_opener(&packet_rx, &mut None, &commands, &events, |_| {
            polls += 1;
            match polls {
                1 => Poll::Pending,
                2 => Poll::Ready(Err(AudioOutputError::NoDevice)),
                _ => panic!("missing backoff"),
            }
        });
        assert_eq!(polls, 2);
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(
                AudioOutputError::NoDevice.into()
            ))
        );
        assert!(commands.take_audio_notice().is_none());
    }

    #[test]
    fn a_panic_starts_the_worker_again_with_the_layout_it_had() {
        let commands = RuntimeCommandQueue::new();
        // The host announces its layout only once.
        let (packets, packet_rx) = mpsc::sync_channel(1);
        let (events, rx) = mpsc::sync_channel(1);
        packets.try_send(stereo()).unwrap();
        let mut layout = None;
        let mut opened = Vec::new();
        keep_playing(&commands, || {
            run_with_opener(&packet_rx, &mut layout, &commands, &events, |config| {
                opened.push(config);
                assert!(opened.len() > 1, "a damaged packet");
                commands.request_stop();
                Poll::Pending
            });
        });
        assert_eq!(rx.try_iter().count(), 1);
        assert_eq!(opened.len(), 2);
        assert_eq!(opened[0], opened[1]);
        assert!(
            commands.take_audio_notice().is_none(),
            "a gap needs no message"
        );
    }

    #[test]
    fn sound_that_keeps_panicking_is_reported_and_left_alone() {
        let commands = RuntimeCommandQueue::new();
        let mut attempts = 0;
        keep_playing(&commands, || {
            attempts += 1;
            panic!("a damaged stream");
        });
        assert_eq!(attempts, 3);
        assert!(matches!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(AudioFailure {
                fault: AudioFault::Decoder,
                ..
            }))
        ));
        assert!(!commands.stop_requested(), "the picture goes on");
    }

    #[test]
    fn the_worker_of_a_stream_survives_a_panic_and_reports_the_third() {
        for (panics, reported) in [(2, false), (3, true)] {
            let commands = RuntimeCommandQueue::new();
            let (packets, receiver) = mpsc::sync_channel(3);
            let (events, _rx) = mpsc::sync_channel(1);
            // Only sound belongs here, so the worker panics at anything else.
            for _ in 0..panics {
                packets.try_send(NativeEvent::Status(0)).unwrap();
            }
            drop(packets);
            // It changes the priority of its thread.
            let worker = || run(receiver, &commands, &events, None);
            std::thread::scope(|scope| scope.spawn(worker).join().unwrap());
            assert_eq!(commands.take_audio_notice().is_some(), reported);
        }
    }

    /// Long enough to show that a device works.
    const WELL: Duration = Duration::from_secs(5);

    fn failure(fault: AudioFault, error: &str) -> AudioFailure {
        AudioFailure {
            fault,
            error: error.into(),
        }
    }

    #[test]
    fn older_pcm_cannot_clear_a_decode_error_before_a_good_packet() {
        let commands = RuntimeCommandQueue::new();
        let mut retry = AudioRetry::default();
        let bad = failure(AudioFault::Decoder, "bad packet");
        retry.opened();
        for _ in 0..UNDECODABLE_PACKETS {
            assert!(commands.take_audio_notice().is_none());
            retry.decode_failed(bad.clone(), &commands);
        }
        retry.observe_rendered(240, &commands);
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(bad))
        );
        retry.submitted(240);
        retry.observe_rendered(240, &commands);
        assert!(commands.take_audio_notice().is_none());
        retry.observe_rendered(480, &commands);
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioRecovered)
        );
    }

    #[test]
    fn opening_without_rendering_preserves_the_failure_and_backoff() {
        let commands = RuntimeCommandQueue::new();
        let mut retry = AudioRetry::default();
        let now = Instant::now();
        let broken = failure(AudioFault::Device, "disconnected");
        for ms in [250, 500, 1000, 2000, 4000, 5000] {
            retry.lost(now, Duration::ZERO, broken.clone(), &commands);
            assert!(!retry.ready(now + Duration::from_millis(ms - 1)));
            assert!(retry.ready(now + Duration::from_millis(ms)));
            retry.opened();
            retry.observe_rendered(0, &commands);
            assert!(!retry.ready(now + Duration::from_secs(60)));
        }
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(broken.clone()))
        );
        retry.observe_rendered(1, &commands);
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioRecovered)
        );
        retry.failed(now, broken.fault);
        assert!(retry.ready(now + Duration::from_millis(250)));
    }

    #[test]
    fn switching_devices_reopens_at_once_and_warns_only_if_sound_stays_away() {
        let commands = RuntimeCommandQueue::new();
        let now = Instant::now();
        let unplugged = failure(AudioFault::Device, "unplugged");
        let missing = failure(AudioFault::NoDevice, "nothing connected");
        let mut retry = AudioRetry::default();
        retry.lost(now, WELL, unplugged.clone(), &commands);
        assert!(retry.ready(now));
        retry.opened();
        retry.end_grace(now + SWITCH_GRACE / 2, &commands);
        retry.observe_rendered(1, &commands);
        retry.end_grace(now + SWITCH_GRACE * 2, &commands);
        assert!(commands.take_audio_notice().is_none(), "a clean switch");

        retry.lost(now, WELL, unplugged, &commands);
        retry.failed(now, missing.fault);
        retry.report(missing.clone(), &commands);
        retry.end_grace(now + SWITCH_GRACE - Duration::from_millis(1), &commands);
        assert!(commands.take_audio_notice().is_none());
        retry.end_grace(now + SWITCH_GRACE, &commands);
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(missing)),
            "the latest reason counts"
        );
    }

    #[test]
    fn a_few_switches_in_quick_succession_stay_quiet_but_a_failing_device_does_not() {
        let commands = RuntimeCommandQueue::new();
        let changed = failure(AudioFault::Device, "default changed");
        let mut now = Instant::now();
        let mut retry = AudioRetry::default();
        for played in [WELL, SWITCH_GRACE / 2, SWITCH_GRACE / 4, SWITCH_GRACE / 4] {
            retry.lost(now, played, changed.clone(), &commands);
            assert!(retry.ready(now), "look for the next device at once");
            retry.opened();
            retry.observe_rendered(1, &commands);
            now += SWITCH_GRACE / 2;
            retry.end_grace(now, &commands);
            assert!(commands.take_audio_notice().is_none());
        }
        retry.lost(now, SWITCH_GRACE / 4, changed.clone(), &commands);
        assert!(!retry.ready(now));
        assert_eq!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(changed.clone()))
        );
        // A device that has worked for a while earns the benefit back.
        retry.lost(now, WELL, changed.clone(), &commands);
        retry.lost(now, SWITCH_GRACE / 2, changed, &commands);
        assert!(retry.ready(now));
    }

    #[test]
    fn a_device_that_never_asks_for_sound_is_reported_and_opened_again() {
        let commands = RuntimeCommandQueue::new();
        let (packets, packet_rx) = mpsc::sync_channel(1);
        let (events, _rx) = mpsc::sync_channel(1);
        packets.try_send(stereo()).unwrap();
        // Ends the worker if it never opens a second device.
        std::thread::spawn(move || {
            std::thread::sleep(OPEN_LIMIT * 3);
            drop(packets);
        });
        let started = Instant::now();
        let mut opens = 0;
        run_with_opener(&packet_rx, &mut None, &commands, &events, |config| {
            opens += 1;
            if opens == 2 {
                commands.request_stop();
            }
            Poll::Ready(Ok(AudioOutput::silent(config)))
        });
        assert_eq!(opens, 2);
        assert!(started.elapsed() >= CHECK_INTERVAL * u32::from(SILENT_CHECKS - 1));
        assert!(matches!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(AudioFailure {
                fault: AudioFault::Device,
                ..
            }))
        ));
    }

    #[test]
    fn a_device_counts_as_silent_only_after_checks_in_a_row_without_a_callback() {
        let mut watchdog = Watchdog::default();
        for check in 0..10 * u64::from(SILENT_CHECKS) {
            assert!(!watchdog.expired(1 + check / u64::from(SILENT_CHECKS)));
        }
        assert!(watchdog.expired(10));
    }

    #[test]
    fn a_driver_that_never_answers_is_reported_while_packets_keep_draining() {
        let commands = RuntimeCommandQueue::new();
        let now = Instant::now();
        let mut retry = AudioRetry {
            deadline: Some(now),
            ..Default::default()
        };
        retry.opening(now + OPEN_LIMIT - Duration::from_millis(1), &commands);
        assert!(commands.take_audio_notice().is_none());
        retry.opening(now + OPEN_LIMIT, &commands);
        assert!(matches!(
            commands.take_audio_notice(),
            Some(NativeRuntimeEvent::AudioFailed(AudioFailure {
                fault: AudioFault::Device,
                ..
            }))
        ));
        assert!(retry.ready(now + OPEN_LIMIT), "keep polling the same open");
    }

    #[test]
    fn stopping_during_an_open_discards_its_result_and_remaining_packets() {
        let commands = RuntimeCommandQueue::new();
        let (packet_tx, packet_rx) = mpsc::sync_channel(2);
        let (events, rx) = mpsc::sync_channel(2);
        packet_tx.try_send(stereo()).unwrap();
        packet_tx
            .try_send(NativeEvent::AudioSamples(vec![1]))
            .unwrap();
        run_with_opener(&packet_rx, &mut None, &commands, &events, |_| {
            commands.request_stop();
            Poll::Ready(Err(AudioOutputError::NoDevice))
        });
        assert!(matches!(
            rx.try_recv(),
            Ok(NativeRuntimeEvent::Core(NativeEvent::AudioConfig { .. }))
        ));
        assert!(rx.try_recv().is_err());
        assert!(commands.take_audio_notice().is_none());
    }
}
