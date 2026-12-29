//! Worker-thread ownership for a running native streaming connection.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, OnceLock, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

// Enough room for every start/complete stage plus audio and status callbacks.
// The latest presentation frame has a separate single slot.
const RUNTIME_EVENT_QUEUE_CAPACITY: usize = 32;

#[cfg(feature = "audio-output")]
mod audio_worker;
mod commands;
#[cfg(feature = "gamepad-input")]
mod gamepad;
#[cfg(feature = "gamepad-input")]
mod gamepad_focus;
#[cfg(any(video_player, feature = "gamepad-input", feature = "audio-output"))]
mod restarts;
#[cfg(video_player)]
mod video;
use commands::*;
pub use commands::{PlaybackStats, VideoCounters};
#[cfg(feature = "gamepad-input")]
pub(crate) use gamepad::count_gamepads;
#[cfg(feature = "gamepad-input")]
use gamepad::*;
#[cfg(feature = "gamepad-input")]
pub use gamepad::{NavKey, navigation_keys};
#[cfg(feature = "gamepad-input")]
use gamepad_focus::{GamepadFocus, GamepadSender};
#[cfg(any(video_player, feature = "gamepad-input", feature = "audio-output"))]
use restarts::Restarts;
#[cfg(video_player)]
use video::*;
#[cfg(all(test, feature = "audio-output"))]
use {crate::audio::AudioFault, audio_worker::AudioRetry};

use crate::session::{
    NativeEvent, NativeSession, NativeSessionError, NativeSessionParameters, NativeStats,
};

/// Shown when a panic ended a stream. The log says where it was.
#[cfg(video_player)]
const INTERNAL_ERROR: &str = "The stream ended because of an error in Marslight. \
    Connect again. If this repeats, report it with the log.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeRuntimeEvent {
    Core(NativeEvent),
    StartFailed(String),
    InputFailed(String),
    /// The host requested a controller capability that the portable gilrs
    /// backend cannot apply on the current platform.
    ControllerCapabilityUnavailable {
        controller_number: u16,
        capability: ControllerCapability,
    },
    /// The rest of a text was not typed, because the stream lost the focus or
    /// too much input was waiting.
    TextDropped,
    /// A button combination on the controller that acts on this computer.
    ControllerShortcut(ControllerShortcut),
    #[cfg(video_player)]
    DecodedFrame(crate::media::DecodedVideoFrame),
    /// HDR was requested, but the host or this build has no 10-bit codec.
    #[cfg(video_player)]
    HdrUnavailable,
    /// Video has not decoded for a while. The stream goes on and asks the
    /// host for a new picture.
    #[cfg(video_player)]
    MediaFailed(String),
    #[cfg(video_player)]
    MediaRecovered,
    /// The stream has ended, because no decoder is left that could continue
    /// or because a part of it stopped working.
    #[cfg(video_player)]
    VideoStopped(String),
    #[cfg(feature = "audio-output")]
    AudioFailed(AudioFailure),
    #[cfg(feature = "audio-output")]
    AudioRecovered,
}

#[cfg(feature = "audio-output")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFailure {
    pub fault: crate::audio::AudioFault,
    /// Driver or decoder text for the log.
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerShortcut {
    /// Start, Select, L1 and R1 together.
    Disconnect,
    /// Select, L1, R1 and X together.
    ToggleStatistics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerCapability {
    Motion,
    Led,
    AdaptiveTriggers,
}

impl ControllerCapability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Motion => "motion sensors",
            Self::Led => "controller LEDs",
            Self::AdaptiveTriggers => "adaptive triggers",
        }
    }
}

pub struct NativeStreamRuntime {
    commands: Arc<RuntimeCommandQueue>,
    events: Option<mpsc::Receiver<NativeRuntimeEvent>>,
    worker: Option<thread::JoinHandle<()>>,
    runtime_id: u64,
    loopback: bool,
    #[cfg(feature = "gamepad-input")]
    gamepad: Option<GamepadCapture>,
}

/// Prepared on the background executor before the launch/resume request.
/// Dropping this value cancels the device handoff on any failed request.
pub struct StreamPreparation {
    settings: crate::protocol::StreamSettings,
    output: LocalOutput,
}

struct LocalOutput {
    loopback: bool,
    #[cfg(feature = "audio-output")]
    playback: Option<crate::audio::PendingPlayback>,
}

impl LocalOutput {
    fn prepare(host: &str, _settings: crate::protocol::StreamSettings) -> Self {
        let loopback = crate::streaming::is_loopback_host(host);
        Self {
            loopback,
            #[cfg(feature = "audio-output")]
            playback: if loopback {
                None
            } else {
                crate::audio::AudioOutput::prepare(_settings.audio)
            },
        }
    }
}

impl StreamPreparation {
    /// Windowed clients opt into input when their first focus update arrives.
    pub fn start(
        self,
        launch: &crate::backend::LaunchResult,
    ) -> Result<NativeStreamRuntime, NativeSessionError> {
        self.start_with_input(launch, InputStart::Window)
    }

    fn start_with_input(
        self,
        launch: &crate::backend::LaunchResult,
        input: InputStart,
    ) -> Result<NativeStreamRuntime, NativeSessionError> {
        let app_version = launch
            .server_info
            .app_version
            .as_deref()
            .ok_or(NativeSessionError::MissingServerInfo("app version"))?;
        let gfe_version = launch.server_info.gfe_version.as_deref().unwrap_or("");
        NativeStreamRuntime::start_prepared(
            NativeSessionParameters {
                host: &launch.host,
                app_version,
                gfe_version,
                rtsp_session_url: &launch.session_url,
                settings: self.settings,
                server_codecs: launch.server_info.codec_support,
                remote_input_key: launch.secrets.key,
                remote_input_iv: launch.secrets.iv,
            },
            self.output,
            input,
        )
    }
}

impl NativeStreamRuntime {
    pub fn prepare(
        host: &str,
        settings: crate::protocol::StreamSettings,
    ) -> Result<StreamPreparation, NativeSessionError> {
        let address = host
            .parse::<crate::backend::HostAddress>()
            .map_err(|_| NativeSessionError::InvalidHostAddress(host.to_owned()))?;
        Ok(StreamPreparation {
            settings,
            output: LocalOutput::prepare(address.host(), settings),
        })
    }

    pub fn start_from_launch(
        host: &str,
        settings: crate::protocol::StreamSettings,
        launch: &crate::backend::LaunchResult,
    ) -> Result<Self, NativeSessionError> {
        Self::prepare(host, settings)?.start_with_input(launch, InputStart::Direct)
    }

    fn start_prepared(
        parameters: NativeSessionParameters<'_>,
        output: LocalOutput,
        input: InputStart,
    ) -> Result<Self, NativeSessionError> {
        let runtime_id = crate::session::next_connection_id();
        let owned = OwnedParameters::from_borrowed(parameters, runtime_id, output);
        let loopback = owned.loopback;
        #[cfg(feature = "gamepad-input")]
        let gamepad = owned.settings;
        let command_queue = RuntimeCommandQueue::for_stream(
            input,
            owned.settings.background_gamepad && crate::input::BACKGROUND_GAMEPAD_AVAILABLE,
        );
        let worker_queue = Arc::clone(&command_queue);
        let (event_sender, event_receiver) = mpsc::sync_channel(RUNTIME_EVENT_QUEUE_CAPACITY);
        let worker = thread::Builder::new()
            .name("marslight-native-stream".into())
            .spawn(move || run(owned, worker_queue, event_sender))
            .map_err(|_| NativeSessionError::NotStarted)?;
        Ok(Self {
            commands: command_queue.clone(),
            events: Some(event_receiver),
            worker: Some(worker),
            runtime_id,
            loopback,
            #[cfg(feature = "gamepad-input")]
            gamepad: (gamepad.enable_gamepad && !loopback)
                .then(|| GamepadCapture::start(runtime_id, command_queue, gamepad.into())),
        })
    }

    /// A coalesced signal for the player event loop. There is only one
    /// consumer of frame events. A signal never owns a frame or a runtime.
    pub fn frame_notifications(&self) -> smol::channel::Receiver<()> {
        self.commands.frame_ready.1.clone()
    }

    /// Names this stream in the log.
    pub fn id(&self) -> u64 {
        self.runtime_id
    }

    pub fn try_recv(&self) -> Option<NativeRuntimeEvent> {
        if let Ok(event) = self.events.as_ref()?.try_recv() {
            return Some(event);
        }
        #[cfg(feature = "gamepad-input")]
        if let Some(shortcut) = self.commands.take_shortcut() {
            return Some(NativeRuntimeEvent::ControllerShortcut(shortcut));
        }
        #[cfg(feature = "gamepad-input")]
        if self.commands.controllers_lost.swap(false, Ordering::AcqRel) {
            return Some(NativeRuntimeEvent::InputFailed(
                "the controller reader keeps stopping".into(),
            ));
        }
        if self.commands.text_dropped.swap(false, Ordering::AcqRel) {
            return Some(NativeRuntimeEvent::TextDropped);
        }
        #[cfg(feature = "audio-output")]
        if let Some(notice) = self.commands.take_audio_notice() {
            return Some(notice);
        }
        #[cfg(video_player)]
        if let Some(notice) = self
            .commands
            .video_notice
            .try_lock()
            .ok()
            .and_then(|mut notice| notice.take())
        {
            return Some(notice);
        }
        #[cfg(video_player)]
        match self.commands.latest_frame.try_lock() {
            Ok(mut slot) => {
                let (frame, finished) = slot.take()?;
                drop(slot);
                let mut taken = self.commands.taken_frame.lock().expect("taken frame");
                if taken.replace(finished).is_some() {
                    let mut playback = self.commands.playback.lock().expect("playback counters");
                    playback.undrawn_frames += 1;
                }
                return Some(NativeRuntimeEvent::DecodedFrame(frame));
            }
            // A replacement may occupy the slot while we consume its only
            // wake. Retry on the next executor turn without blocking GPUI.
            Err(std::sync::TryLockError::WouldBlock) => self.commands.notify_frame_ready(),
            Err(std::sync::TryLockError::Poisoned(_)) => {}
        }
        None
    }

    /// The picture taken last is now part of the window content.
    #[cfg(video_player)]
    pub fn frame_drawn(&self) {
        let finished = self
            .commands
            .taken_frame
            .lock()
            .expect("taken frame")
            .take();
        if let Some(finished) = finished {
            let mut playback = self.commands.playback.lock().expect("playback counters");
            playback.draw_us += micros(finished.elapsed());
            playback.drawn_frames += 1;
        }
    }

    /// Local previews must never feed input or audio back into the same PC.
    pub fn is_loopback(&self) -> bool {
        self.loopback
    }

    pub fn send_input(&self, event: crate::input::InputEvent) -> Result<(), NativeSessionError> {
        if self.loopback || !self.commands.window_active.load(Ordering::Acquire) {
            return Ok(());
        }
        self.commands
            .push_input(event)
            .then_some(())
            .ok_or(NativeSessionError::NotStarted)
    }

    /// Types a text on the host after these releases. The rest of a long text
    /// is dropped with other waiting input when the stream loses the focus.
    pub fn type_text(
        &self,
        releases: Vec<crate::input::InputEvent>,
        text: String,
    ) -> Result<(), NativeSessionError> {
        if self.loopback || !self.commands.window_active.load(Ordering::Acquire) {
            return Ok(());
        }
        self.commands
            .push_text(releases, text)
            .then_some(())
            .ok_or(NativeSessionError::NotStarted)
    }

    /// Whether a text is still on its way to the host.
    pub fn is_typing(&self) -> bool {
        self.commands.is_typing()
    }

    /// Leaves out the rest of a text. Returns whether there was any.
    pub fn stop_typing(&self) -> bool {
        self.commands.stop_typing()
    }

    /// A sender for a device reader on its own thread. It accepts input only
    /// while this stream has the focus, and never from a local preview.
    pub fn input_sender(&self) -> impl Fn(crate::input::InputEvent) + Send + use<> {
        let commands = (!self.loopback).then(|| Arc::clone(&self.commands));
        move |event| {
            if let Some(commands) = &commands {
                commands.push_window_input(event);
            }
        }
    }

    /// Release any already sent keys and buttons. Pending ones are cancelled,
    /// unless they wait for the end of a text.
    pub fn release_input(&self) {
        if !self.loopback {
            self.commands.release_input();
        }
    }

    fn release_devices(&self, include_controllers: bool) {
        if !self.loopback {
            let mut queue = self
                .commands
                .commands
                .lock()
                .expect("runtime command queue lock");
            self.commands
                .release_input_locked(&mut queue, include_controllers);
        }
    }

    pub fn set_window_active(&self, active: bool) {
        #[cfg(feature = "gamepad-input")]
        let mut focus = self.commands.gamepad_focus.lock().expect("gamepad focus");
        if self.commands.window_active.swap(active, Ordering::AcqRel) == active {
            return;
        }
        #[cfg(feature = "gamepad-input")]
        let release_controllers = focus.update(active, None);
        #[cfg(not(feature = "gamepad-input"))]
        let release_controllers = false;
        if !active {
            self.release_devices(release_controllers);
        }
    }

    /// Grant background capture only to the sole eligible player. This can
    /// restrict the user's preference, never override a disabled preference.
    pub fn set_gamepad_background_allowed(&self, _allowed: bool) {
        #[cfg(feature = "gamepad-input")]
        {
            let mut focus = self.commands.gamepad_focus.lock().expect("gamepad focus");
            let active = self.commands.window_active.load(Ordering::Acquire);
            if focus.update(active, Some(_allowed)) {
                self.release_devices(true);
            }
        }
    }

    /// Last worker sample, collected once a second during playback. Never
    /// waits on transport calls or the command queue from a rendering thread.
    pub fn cached_stats(&self) -> Option<NativeStats> {
        *self.commands.latest_stats.try_lock().ok()?
    }

    #[cfg(feature = "audio-output")]
    pub fn set_audio_muted(&self, muted: bool) {
        self.commands.audio_muted.store(muted, Ordering::Relaxed);
    }

    /// Move this player independently of host negotiation or output recovery.
    #[cfg(feature = "audio-output")]
    pub fn set_audio_position(&self, position: crate::audio::AudioPosition) {
        self.commands
            .audio_position
            .store(position.code(), Ordering::Relaxed);
    }

    /// Set this player's loudness in percent. 100 leaves the sound as sent.
    #[cfg(feature = "audio-output")]
    pub fn set_audio_volume(&self, percent: u8) {
        self.commands
            .audio_volume
            .store(percent.min(100), Ordering::Relaxed);
    }

    pub fn playback_stats(&self) -> PlaybackStats {
        *self.commands.playback.lock().expect("playback counters")
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for NativeStreamRuntime {
    fn drop(&mut self) {
        #[cfg(feature = "gamepad-input")]
        self.gamepad.take();
        let _ = self.commands.push(NativeRuntimeCommand::Stop);
        self.events.take();
        if let Some(worker) = self.worker.take() {
            // LiStartConnection() clears common-c's interrupt flag when it
            // begins. Keep issuing the asynchronous interrupt until the
            // worker exits so a stop racing the beginning of startup cannot
            // leave the caller blocked in a connection attempt.
            while !worker.is_finished() {
                NativeSession::interrupt_start(self.runtime_id);
                thread::sleep(Duration::from_millis(1));
            }
            let _ = worker.join();
        }
    }
}

struct OwnedParameters {
    #[cfg(feature = "audio-output")]
    playback: Option<crate::audio::PendingPlayback>,
    host: String,
    loopback: bool,
    app_version: String,
    gfe_version: String,
    rtsp_session_url: String,
    settings: crate::protocol::StreamSettings,
    server_codecs: u32,
    remote_input_key: [u8; 16],
    remote_input_iv: [u8; 16],
    runtime_id: u64,
}

fn unsupported_controller_capability(event: &NativeEvent) -> Option<(u16, ControllerCapability)> {
    match event {
        NativeEvent::MotionEventState {
            controller_number, ..
        } => Some((*controller_number, ControllerCapability::Motion)),
        NativeEvent::ControllerLed {
            controller_number, ..
        } => Some((*controller_number, ControllerCapability::Led)),
        NativeEvent::AdaptiveTriggers {
            controller_number, ..
        } => Some((*controller_number, ControllerCapability::AdaptiveTriggers)),
        _ => None,
    }
}

impl OwnedParameters {
    fn from_borrowed(
        parameters: NativeSessionParameters<'_>,
        runtime_id: u64,
        output: LocalOutput,
    ) -> Self {
        Self {
            #[cfg(feature = "audio-output")]
            playback: output.playback,
            host: parameters.host.to_owned(),
            loopback: output.loopback,
            app_version: parameters.app_version.to_owned(),
            gfe_version: parameters.gfe_version.to_owned(),
            rtsp_session_url: parameters.rtsp_session_url.to_owned(),
            settings: parameters.settings,
            server_codecs: parameters.server_codecs,
            remote_input_key: parameters.remote_input_key,
            remote_input_iv: parameters.remote_input_iv,
            runtime_id,
        }
    }
}

fn is_critical_runtime_event(event: &NativeRuntimeEvent) -> bool {
    #[cfg(video_player)]
    if matches!(event, NativeRuntimeEvent::VideoStopped(_)) {
        return true;
    }
    matches!(event, NativeRuntimeEvent::StartFailed(_))
        || matches!(event, NativeRuntimeEvent::Core(core) if crate::session::is_critical_event(core))
}

fn emit_runtime_event(
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
    event: NativeRuntimeEvent,
) -> bool {
    if is_critical_runtime_event(&event) {
        events.send(event).is_ok()
    } else {
        events.try_send(event).is_ok()
    }
}

/// Raw media payloads are consumed by the worker itself. Forwarding an
/// encoded video packet or Opus packet through the public runtime queue would
/// retain a second copy of every packet while the UI ignores it. Control
/// callbacks and audio configuration remain visible to callers.
fn should_forward_core_event(event: &NativeEvent) -> bool {
    !matches!(
        event,
        NativeEvent::VideoFrame { .. } | NativeEvent::AudioSamples(_)
    )
}

fn decoder_unavailable_reason() -> Option<&'static str> {
    if cfg!(video_player) {
        None
    } else {
        Some("no video decoder is enabled for this build")
    }
}

fn run(
    parameters: OwnedParameters,
    commands: Arc<RuntimeCommandQueue>,
    events: mpsc::SyncSender<NativeRuntimeEvent>,
) {
    crate::logging::set_thread_stream(parameters.runtime_id);
    let _queue_guard = RuntimeCommandQueueGuard(Arc::clone(&commands));
    report_panic(&commands, &events, || {
        if let Err(error) = run_session(parameters, &commands, &events) {
            let _ = emit_runtime_event(&events, NativeRuntimeEvent::StartFailed(error));
        }
    });
}

/// A panic would leave the last picture on screen for good and tell nobody.
/// Unwinding has stopped the connection by the time this reports it.
fn report_panic(
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
    work: impl FnOnce(),
) {
    if catch_unwind(AssertUnwindSafe(work)).is_ok() {
        return;
    }
    commands.request_stop();
    #[cfg(video_player)]
    if commands.waker.get().is_some() {
        let _ = emit_runtime_event(
            events,
            NativeRuntimeEvent::VideoStopped(INTERNAL_ERROR.into()),
        );
        return;
    }
    let error = "An error in Marslight interrupted it. Try again.";
    let _ = emit_runtime_event(events, NativeRuntimeEvent::StartFailed(error.into()));
}

/// Connects and stays until the stream is over. Returns why it did not start.
fn run_session(
    parameters: OwnedParameters,
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
) -> Result<(), String> {
    if let Some(reason) = decoder_unavailable_reason() {
        return Err(reason.to_owned());
    }
    #[cfg(video_player)]
    let decoder = choose_decoder(&parameters, commands, events)?;
    let session_parameters = NativeSessionParameters {
        host: &parameters.host,
        app_version: &parameters.app_version,
        gfe_version: &parameters.gfe_version,
        rtsp_session_url: &parameters.rtsp_session_url,
        settings: parameters.settings,
        server_codecs: parameters.server_codecs,
        remote_input_key: parameters.remote_input_key,
        remote_input_iv: parameters.remote_input_iv,
    };
    let mut session = NativeSession::new(session_parameters, parameters.runtime_id)
        .map_err(|error| error.to_string())?;
    #[cfg(video_player)]
    let traits = decoder.traits();
    #[cfg(not(video_player))]
    let traits = crate::session::DecoderTraits {
        slices_per_frame: 1,
        continues_after_loss: false,
    };
    let waker = session.start(traits).map_err(|error| error.to_string())?;
    commands.waker.set(waker).expect("one worker per runtime");
    let native_events = session
        .take_events()
        .ok_or("native session did not expose an event receiver")?;
    // The transport loop owns the session. On all exits, including unwind,
    // its Drop stops common-c and closes the video channel before scope joins.
    thread::scope(|_scope| {
        #[cfg(video_player)]
        let native_events = {
            let mut receiver = native_events;
            let video = receiver.take_video();
            thread::Builder::new()
                .name("marslight-video".into())
                .spawn_scoped(_scope, || {
                    crate::logging::set_thread_stream(parameters.runtime_id);
                    decode_video(decoder, video, commands, events)
                })
                .map_err(|error| error.to_string())?;
            receiver
        };
        #[cfg(feature = "audio-output")]
        let native_events = {
            let mut receiver = native_events;
            if !parameters.loopback {
                let audio = receiver.take_audio();
                if let Err(error) = thread::Builder::new()
                    .name("marslight-audio".into())
                    .spawn_scoped(_scope, || {
                        crate::logging::set_thread_stream(parameters.runtime_id);
                        audio_worker::run(audio, commands, events, parameters.playback)
                    })
                {
                    commands.set_audio_error(Some(AudioFailure {
                        fault: crate::audio::AudioFault::Device,
                        error: error.to_string(),
                    }));
                }
            }
            receiver
        };
        commands.discard_early_input();
        let sunshine = crate::backend::ServerInfo::is_sunshine_version(&parameters.app_version);
        commands.whole_text.store(!sunshine, Ordering::Relaxed);
        pump_connection(session, native_events, commands, events);
        Ok(())
    })
}

/// Settles the format with the host's codecs and opens a decoder for it.
#[cfg(video_player)]
fn choose_decoder(
    parameters: &OwnedParameters,
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
) -> Result<VideoDecoder, String> {
    let settings = parameters.settings;
    let media = crate::streaming::negotiate_native_media(settings, parameters.server_codecs)
        .map_err(|error| error.to_string())?;
    if settings.hdr && !media.hdr {
        let _ = emit_runtime_event(events, NativeRuntimeEvent::HdrUnavailable);
    }
    commands
        .playback
        .lock()
        .expect("playback counters")
        .bitrate_mbps = Some(crate::protocol::negotiated_bitrate_mbps(
        settings,
        media.yuv444,
    ));
    VideoDecoder::preferred(Some(media.video_format), settings.hardware_acceleration)
}

#[cfg(feature = "audio-output")]
fn clear_audio_output(
    commands: &RuntimeCommandQueue,
    output: &mut Option<crate::audio::AudioOutput>,
) {
    // Invalidate the snapshot before shutting down the CPAL stream. Device
    // teardown can block and must run after releasing the stats lock.
    commands.playback.lock().expect("playback counters").audio = None;
    *output = None;
}

/// Return true when the transport must stop. Critical delivery can block
/// until the client drains its queue, so stop media before forwarding it.
fn forward_core_event(
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
    event: NativeEvent,
) -> bool {
    let terminated = matches!(event, NativeEvent::ConnectionTerminated(_));
    if terminated {
        commands.request_stop();
    }
    #[cfg(feature = "gamepad-input")]
    if commands.record_rumble(&event) {
        return false;
    }
    if let Some((controller_number, capability)) = unsupported_controller_capability(&event) {
        // A game can animate a light bar on every frame. Report each kind of
        // request once so they cannot crowd out events the player needs.
        if commands.first_unsupported(controller_number, capability) {
            let _ = emit_runtime_event(
                events,
                NativeRuntimeEvent::ControllerCapabilityUnavailable {
                    controller_number,
                    capability,
                },
            );
        }
        return false;
    }
    if should_forward_core_event(&event) {
        let _ = emit_runtime_event(events, NativeRuntimeEvent::Core(event));
    }
    terminated
}

fn pump_connection(
    session: NativeSession,
    native_events: crate::session::NativeEventReceiver,
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
) {
    let mut next_stats = Instant::now();
    let mut pace = TypingPace::default();

    loop {
        if commands.stop_requested() {
            return;
        }
        if commands.idr_requested.swap(false, Ordering::AcqRel) {
            let _ = session.request_idr();
        }
        if Instant::now() >= next_stats {
            let sample = session.stats().ok();
            *commands.latest_stats.lock().expect("stats lock") = sample;
            next_stats = Instant::now() + Duration::from_secs(1);
        }
        let pause = commands.pause_before_text(&pace, Instant::now());
        if !pause.is_zero() {
            // Waiting for an event is too coarse for this on Windows.
            thread::sleep(pause);
        }
        for command in commands.drain_batch(128) {
            pace.sent(&command, Instant::now());
            match command {
                NativeRuntimeCommand::ReleaseInput {
                    include_controllers,
                } => {
                    if let Err(error) = session.release_inputs(include_controllers) {
                        let _ = emit_runtime_event(
                            events,
                            NativeRuntimeEvent::InputFailed(error.to_string()),
                        );
                    }
                }
                NativeRuntimeCommand::Input(input) => {
                    if let Err(error) = session.send_input(&input) {
                        let _ = emit_runtime_event(
                            events,
                            NativeRuntimeEvent::InputFailed(error.to_string()),
                        );
                    } else {
                        commands
                            .playback
                            .lock()
                            .expect("playback counters")
                            .input_events += 1;
                    }
                }
                NativeRuntimeCommand::Stop => return,
            }
        }
        if commands.stop_requested() {
            return;
        }
        match native_events.recv_for_worker(Duration::from_millis(20)) {
            Ok(Some(event)) => {
                if forward_core_event(commands, events, event) {
                    return;
                }
            }
            Ok(None) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                commands.request_stop();
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;
