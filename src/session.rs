//! Safe ownership and callback boundary for the optional native streaming core.
//!
//! Each native session leases one independent copy of common-c until its
//! callbacks have stopped. Media is copied before returning from C callbacks
//! so Rust never retains borrowed C pointers.

use std::{
    ffi::{CStr, CString, c_char, c_int},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

mod callbacks;
mod connectivity;
mod failure;
mod held_inputs;
mod slots;
pub use connectivity::{ConnectivityTestError, ConnectivityTestResult, test_client_connectivity};
pub use failure::termination_message;
use held_inputs::HeldInputs;
use slots::{CoreLease, with_starting_core};

use crate::{
    ffi,
    input::{ButtonAction, InputEvent, MouseButton},
    route::Route,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeEvent {
    StageStarting(i32),
    StageComplete(i32),
    StageFailed {
        stage: i32,
        error: i32,
    },
    ConnectionStarted,
    ConnectionTerminated(i32),
    Status(i32),
    HdrMode(bool),
    Rumble {
        controller_number: u16,
        low_frequency: u16,
        high_frequency: u16,
    },
    /// Rumble for the motors behind the triggers of newer Xbox controllers.
    TriggerRumble {
        controller_number: u16,
        left: u16,
        right: u16,
    },
    /// Host request for motion sensor reports from a controller.
    MotionEventState {
        controller_number: u16,
        motion_type: u8,
        report_rate_hz: u16,
    },
    /// Host request to change a controller's RGB indicator.
    ControllerLed {
        controller_number: u16,
        red: u8,
        green: u8,
        blue: u8,
    },
    /// Host request to configure DualSense adaptive triggers.
    AdaptiveTriggers {
        controller_number: u16,
        event_flags: u8,
        type_left: u8,
        type_right: u8,
        left: [u8; 10],
        right: [u8; 10],
    },
    VideoFrame {
        frame_number: i32,
        frame_type: i32,
        frame_host_processing_latency: u16,
        /// Arrival of the first packet that belongs to this frame.
        received_at: Instant,
        rtp_timestamp: u32,
        presentation_time_us: u64,
        hdr: bool,
        colorspace: u8,
        data: Vec<u8>,
    },
    /// Encoded Opus payload copied from common-c's audio callback.
    AudioSamples(Vec<u8>),
    AudioConfig {
        audio_configuration: i32,
        sample_rate: i32,
        channel_count: i32,
        streams: i32,
        coupled_streams: i32,
        samples_per_frame: i32,
        mapping: [u8; 8],
    },
}

#[derive(Debug, thiserror::Error)]
pub enum NativeSessionError {
    #[error("invalid host or session URL string")]
    InvalidString,
    #[error("media negotiation failed: {0}")]
    Negotiation(#[from] crate::streaming::MediaNegotiationError),
    #[error("All four stream slots are in use. Disconnect a stream, then try again.")]
    AlreadyActive,
    #[error(
        "It could not be set up with the current settings. Change the resolution or sound in Preferences, then try again. (Error {0})"
    )]
    StartFailed(i32),
    #[error("{0}")]
    StageFailed(String),
    #[error("native streaming core input call returned error {0}")]
    InputFailed(i32),
    #[error("native streaming core is not running")]
    NotStarted,
    #[error("server information is missing {0}")]
    MissingServerInfo(&'static str),
    #[error("invalid native host address {0}")]
    InvalidHostAddress(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeRtpStats {
    pub packets: u32,
    pub fec_recovered: u32,
    pub fec_failed: u32,
    pub invalid: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeStats {
    pub estimated_rtt_ms: Option<u32>,
    pub estimated_rtt_variance_ms: Option<u32>,
    /// Audio packets the network lost beyond repair. The decoder conceals them.
    pub audio_packets_lost: u32,
    /// Audio packets discarded because the audio worker fell behind.
    pub audio_packets_rejected: u32,
    pub audio: NativeRtpStats,
    pub video: NativeRtpStats,
}

// Keep control events responsive while bounding encoded media memory. A
// single queue lets a burst of video frames hide termination and capability
// callbacks, so media and control paths use independent backpressure.
const CONTROL_QUEUE_CAPACITY: usize = 128;
const CRITICAL_QUEUE_CAPACITY: usize = 16;
// Moonlight keeps 15 units too: a quarter of a second at 60 FPS absorbs a
// late burst without a new keyframe. The decoder catches up on its own.
const VIDEO_QUEUE_CAPACITY: usize = 15;
const AUDIO_QUEUE_CAPACITY: usize = 32;

struct EventChannels {
    critical: mpsc::SyncSender<NativeEvent>,
    control: mpsc::SyncSender<NativeEvent>,
    video: mpsc::SyncSender<NativeEvent>,
    video_overflows: Arc<AtomicU64>,
    audio: mpsc::SyncSender<NativeEvent>,
    wake: mpsc::SyncSender<()>,
}

/// Encoded units on their way to the decoder.
#[cfg_attr(not(video_player), allow(dead_code))]
pub(crate) struct VideoQueue {
    pub(crate) units: mpsc::Receiver<NativeEvent>,
    /// Units that found the queue full. common-c then drops everything up to
    /// the keyframe that it requests by itself.
    pub(crate) overflows: Arc<AtomicU64>,
}

pub struct NativeEventReceiver {
    critical: mpsc::Receiver<NativeEvent>,
    control: mpsc::Receiver<NativeEvent>,
    video: Option<VideoQueue>,
    audio: Option<mpsc::Receiver<NativeEvent>>,
    wake: mpsc::Receiver<()>,
}

impl NativeEventReceiver {
    /// Give the decoder exclusive ownership of the original bounded queue.
    /// Direct users of NativeSession can still consume everything together.
    #[cfg(video_player)]
    pub(crate) fn take_video(&mut self) -> VideoQueue {
        self.video.take().expect("video receiver already taken")
    }

    #[cfg(feature = "audio-output")]
    pub(crate) fn take_audio(&mut self) -> mpsc::Receiver<NativeEvent> {
        self.audio.take().expect("audio receiver already taken")
    }

    fn pending_event(&self) -> Option<NativeEvent> {
        // Audio packets arrive every few milliseconds and are cheap to
        // decode. A continuously full video queue must never starve sound.
        self.critical
            .try_recv()
            .ok()
            .or_else(|| self.control.try_recv().ok())
            .or_else(|| self.audio.as_ref()?.try_recv().ok())
            .or_else(|| self.video.as_ref()?.units.try_recv().ok())
    }

    /// Input commands and callbacks share a coalescing wake channel. An
    /// empty wake returns to the command loop immediately.
    pub(crate) fn recv_for_worker(
        &self,
        timeout: Duration,
    ) -> Result<Option<NativeEvent>, mpsc::RecvTimeoutError> {
        if let Some(event) = self.pending_event() {
            return Ok(Some(event));
        }
        self.wake.recv_timeout(timeout)?;
        Ok(self.pending_event())
    }
}

// Use a fresh process-wide id for each worker, independent of which core
// happens to be available when that worker reaches native startup.
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_connection_id() -> u64 {
    NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed)
}

fn startup_error(
    api: &ffi::CoreApi,
    status: i32,
    critical: &mpsc::Receiver<NativeEvent>,
    port_offset: i32,
) -> NativeSessionError {
    critical
        .try_iter()
        .find_map(|event| match event {
            NativeEvent::StageFailed { stage, error } => {
                failure::stage_message(api, stage, error, port_offset)
            }
            _ => None,
        })
        .map_or(
            NativeSessionError::StartFailed(status),
            NativeSessionError::StageFailed,
        )
}

pub(crate) fn is_critical_event(event: &NativeEvent) -> bool {
    matches!(
        event,
        NativeEvent::ConnectionStarted
            | NativeEvent::StageFailed { .. }
            | NativeEvent::ConnectionTerminated(_)
    )
}

/// The high bit tells the host that the code names a position on a US
/// keyboard. Every Moonlight client sets it.
fn wire_key_code(code: u16) -> i16 {
    (code | 0x8000) as i16
}

pub struct NativeSession {
    server_info: ffi::ServerInformation,
    /// `server_info` points into this and the next three strings.
    rtsp_session_url: CString,
    _server_strings: [CString; 3],
    stream_config: ffi::StreamConfiguration,
    core: Option<CoreLease>,
    events: Option<NativeEventReceiver>,
    route: Route,
    held_inputs: std::cell::RefCell<HeldInputs>,
    connection_id: u64,
}

/// What the host may do because the decoder copes with it. This cannot change
/// while the stream runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DecoderTraits {
    /// How many decoder threads can share a picture. Every extra part costs
    /// some picture quality.
    pub(crate) slices_per_frame: u8,
    /// Whether it decodes a picture that refers only to older ones than those
    /// that got lost.
    pub(crate) continues_after_loss: bool,
}

pub struct NativeSessionParameters<'a> {
    pub host: &'a str,
    pub app_version: &'a str,
    pub gfe_version: &'a str,
    pub rtsp_session_url: &'a str,
    pub settings: crate::protocol::StreamSettings,
    pub server_codecs: u32,
    pub remote_input_key: [u8; 16],
    pub remote_input_iv: [u8; 16],
}

impl NativeSession {
    /// Interrupts a connection attempt that is still inside LiStartConnection.
    /// common-c documents this call as asynchronous and safe from another
    /// thread. Never wait for another core's startup or notify a successor
    /// that reused this worker's slot after a failed connection.
    pub fn interrupt_start(connection_id: u64) {
        with_starting_core(connection_id, |api| {
            // SAFETY: this core is inside LiStartConnection, which is when
            // common-c allows this call from any thread.
            unsafe { (api.LiInterruptConnection)() }
        });
    }

    pub(crate) fn new(
        parameters: NativeSessionParameters<'_>,
        connection_id: u64,
    ) -> Result<Self, NativeSessionError> {
        let server_address =
            CString::new(parameters.host).map_err(|_| NativeSessionError::InvalidString)?;
        let app_version =
            CString::new(parameters.app_version).map_err(|_| NativeSessionError::InvalidString)?;
        let gfe_version =
            CString::new(parameters.gfe_version).map_err(|_| NativeSessionError::InvalidString)?;
        let rtsp_session_url = CString::new(parameters.rtsp_session_url)
            .map_err(|_| NativeSessionError::InvalidString)?;
        let negotiated = crate::streaming::negotiate_native_media(
            parameters.settings,
            parameters.server_codecs,
        )?;
        let route = crate::route::to_host(parameters.host);
        let mut stream_config =
            ffi::StreamConfiguration::from_negotiated(parameters.settings, negotiated, route);
        for (target, source) in stream_config
            .remote_input_aes_key
            .iter_mut()
            .zip(parameters.remote_input_key)
        {
            *target = source as c_char;
        }
        for (target, source) in stream_config
            .remote_input_aes_iv
            .iter_mut()
            .zip(parameters.remote_input_iv)
        {
            *target = source as c_char;
        }
        let server_info = ffi::ServerInformation {
            address: server_address.as_ptr(),
            server_info_app_version: app_version.as_ptr(),
            server_info_gfe_version: gfe_version.as_ptr(),
            rtsp_session_url: rtsp_session_url.as_ptr(),
            server_codec_mode_support: parameters.server_codecs as c_int,
        };
        Ok(Self {
            server_info,
            rtsp_session_url,
            _server_strings: [server_address, app_version, gfe_version],
            stream_config,
            core: None,
            events: None,
            route,
            held_inputs: Default::default(),
            connection_id,
        })
    }

    /// What common-c announces to the host about the decoder.
    ///
    /// Sunshine repairs a loss only if the next picture is at most four frames
    /// after the first lost one with HEVC, or three with AV1. Otherwise it
    /// sends a keyframe, one frame later than if nobody had asked for a repair.
    /// A request over the internet often takes too long for that. With AV1 two
    /// lost frames in a row are too many already, and at high frame rates a
    /// short disturbance costs that many.
    ///
    /// The flags also lift the limit of one reference picture for the whole
    /// stream, even with a host that never repairs a loss.
    fn decoder_capabilities(&self, decoder: DecoderTraits) -> c_int {
        let mut capabilities = ffi::capability_slices_per_frame(decoder.slices_per_frame);
        if decoder.continues_after_loss && self.route == Route::Local {
            capabilities |= ffi::CAPABILITY_REFERENCE_FRAME_INVALIDATION_HEVC;
            if self.stream_config.fps <= 60 {
                capabilities |= ffi::CAPABILITY_REFERENCE_FRAME_INVALIDATION_AV1;
            }
        }
        capabilities
    }

    /// Connects, and returns what wakes `NativeEventReceiver::recv_for_worker`.
    pub(crate) fn start(
        &mut self,
        decoder: DecoderTraits,
    ) -> Result<mpsc::SyncSender<()>, NativeSessionError> {
        if self.core.is_some() {
            return Err(NativeSessionError::AlreadyActive);
        }
        let core = CoreLease::acquire().ok_or(NativeSessionError::AlreadyActive)?;
        let (wake_sender, receiver) = core.subscribe();
        let mut callbacks = core.callbacks();
        callbacks.decoder.capabilities |= self.decoder_capabilities(decoder);
        crate::logging::write(
            self.connection_id,
            format_args!("Connecting: {}", self.stream_config.summary()),
        );
        // SAFETY: The lease owns this core exclusively. Common-c copies the
        // callback tables before returning, while the session owns the C
        // strings and configuration throughout the connection.
        let status = core.start(self.connection_id, |api| unsafe {
            (api.LiStartConnection)(
                &mut self.server_info,
                &mut self.stream_config,
                &mut callbacks.listener,
                &mut callbacks.decoder,
                &mut callbacks.audio,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                0,
            )
        });
        if status != 0 {
            return Err(startup_error(
                core.api(),
                status,
                &receiver.critical,
                failure::port_offset(&self.rtsp_session_url),
            ));
        }
        self.core = Some(core);
        self.events = Some(receiver);
        Ok(wake_sender)
    }

    pub fn take_events(&mut self) -> Option<NativeEventReceiver> {
        self.events.take()
    }

    pub fn stop(&mut self) -> Result<(), NativeSessionError> {
        let Some(core) = &self.core else {
            return Ok(());
        };
        // common-c drains the input queue as part of LiStopConnection. This
        // can run because of a panic, and a second one that gets out of here
        // would end the whole program.
        let _ = catch_unwind(AssertUnwindSafe(|| self.release_inputs(true)));
        *self.held_inputs.get_mut() = HeldInputs::default();
        core.stop();
        self.events = None;
        self.core = None;
        Ok(())
    }

    fn api(&self) -> Result<&ffi::CoreApi, NativeSessionError> {
        self.core
            .as_ref()
            .map(CoreLease::api)
            .ok_or(NativeSessionError::NotStarted)
    }

    pub fn stats(&self) -> Result<NativeStats, NativeSessionError> {
        let api = self.api()?;
        let mut estimated_rtt = 0;
        let mut estimated_rtt_variance = 0;
        // SAFETY: both results are written during the call.
        let has_rtt =
            unsafe { (api.LiGetEstimatedRttInfo)(&mut estimated_rtt, &mut estimated_rtt_variance) };
        let mut audio = ffi::RtpAudioStats::default();
        let mut video = ffi::RtpVideoStats::default();
        // SAFETY: common-c fills both structures during the calls.
        unsafe {
            (api.LiGetRTPAudioStats)(&mut audio);
            (api.LiGetRTPVideoStats)(&mut video);
        }
        let (audio_packets_lost, audio_packets_rejected) =
            self.core.as_ref().map_or((0, 0), CoreLease::audio_delivery);
        Ok(NativeStats {
            estimated_rtt_ms: has_rtt.then_some(estimated_rtt),
            estimated_rtt_variance_ms: has_rtt.then_some(estimated_rtt_variance),
            audio_packets_lost,
            audio_packets_rejected,
            audio: NativeRtpStats {
                packets: audio.packet_count_audio,
                fec_recovered: audio.packet_count_fec_recovered,
                fec_failed: audio.packet_count_fec_failed,
                invalid: audio.packet_count_invalid,
            },
            video: NativeRtpStats {
                packets: video.packet_count_video,
                fec_recovered: video.packet_count_fec_recovered,
                fec_failed: video.packet_count_fec_failed,
                invalid: video.packet_count_invalid,
            },
        })
    }

    /// Ask the host for a keyframe after a decoder failure or for a new
    /// decoder. Nothing else is delivered until it arrives. If it gets lost on
    /// the way, common-c asks again.
    pub fn request_idr(&self) -> Result<(), NativeSessionError> {
        let api = self.api()?;
        // SAFETY: the connection exists for as long as `api` can be borrowed.
        // The function takes the lock that the receiving thread holds.
        unsafe { (api.requestDecoderRefresh)() };
        Ok(())
    }

    pub(crate) fn release_inputs(
        &self,
        include_controllers: bool,
    ) -> Result<(), NativeSessionError> {
        let releases = self.held_inputs.borrow().releases(include_controllers);
        let mut result = Ok(());
        for event in releases {
            if let Err(error) = self.send_input(&event) {
                result = Err(error);
            }
        }
        result
    }

    pub fn send_input(&self, event: &InputEvent) -> Result<(), NativeSessionError> {
        let api = self.api()?;
        // GPUI may emit key-up for a local shortcut or a press from before
        // reconnection. Never send that release to the new host session.
        if self.held_inputs.borrow().is_unmatched_release(event) {
            return Ok(());
        }
        // SAFETY: the connection exists for as long as `api` can be borrowed.
        // All arguments are plain values, except for a text that common-c
        // copies before it returns.
        let status = unsafe {
            match event {
                InputEvent::MouseMove { delta_x, delta_y } => {
                    (api.LiSendMouseMoveEvent)(*delta_x, *delta_y)
                }
                InputEvent::MousePosition {
                    x,
                    y,
                    reference_width,
                    reference_height,
                } => (api.LiSendMousePositionEvent)(*x, *y, *reference_width, *reference_height),
                InputEvent::MouseButton { button, action } => (api.LiSendMouseButtonEvent)(
                    if *action == ButtonAction::Press {
                        ffi::BUTTON_ACTION_PRESS
                    } else {
                        ffi::BUTTON_ACTION_RELEASE
                    },
                    match button {
                        MouseButton::Left => ffi::BUTTON_LEFT,
                        MouseButton::Middle => ffi::BUTTON_MIDDLE,
                        MouseButton::Right => ffi::BUTTON_RIGHT,
                        MouseButton::X1 => ffi::BUTTON_X1,
                        MouseButton::X2 => ffi::BUTTON_X2,
                    },
                ),
                InputEvent::Keyboard(key) => (api.LiSendKeyboardEvent)(
                    wire_key_code(key.key_code),
                    if key.action == ButtonAction::Press {
                        ffi::KEY_ACTION_DOWN
                    } else {
                        ffi::KEY_ACTION_UP
                    },
                    key.modifiers as c_char,
                ),
                InputEvent::KeyboardExtended { event, flags } => (api.LiSendKeyboardEvent2)(
                    wire_key_code(event.key_code),
                    if event.action == ButtonAction::Press {
                        ffi::KEY_ACTION_DOWN
                    } else {
                        ffi::KEY_ACTION_UP
                    },
                    event.modifiers as c_char,
                    *flags as c_char,
                ),
                InputEvent::Text(text) => {
                    let text = CString::new(text.as_str())
                        .map_err(|_| NativeSessionError::InvalidString)?;
                    (api.LiSendUtf8TextEvent)(text.as_ptr(), text.as_bytes().len() as u32)
                }
                InputEvent::HighResScroll { amount } => (api.LiSendHighResScrollEvent)(*amount),
                InputEvent::HighResHorizontalScroll { amount } => {
                    (api.LiSendHighResHScrollEvent)(*amount)
                }
                InputEvent::Controller(controller) => (api.LiSendMultiControllerEvent)(
                    controller.controller_number,
                    controller.active_gamepad_mask,
                    controller.button_flags,
                    controller.left_trigger,
                    controller.right_trigger,
                    controller.left_stick_x,
                    controller.left_stick_y,
                    controller.right_stick_x,
                    controller.right_stick_y,
                ),
                InputEvent::ControllerArrival(arrival) => (api.LiSendControllerArrivalEvent)(
                    arrival.controller_number,
                    arrival.active_gamepad_mask,
                    arrival.controller_type,
                    arrival.supported_button_flags,
                    arrival.capabilities,
                ),
                InputEvent::ControllerBattery(battery) => (api.LiSendControllerBatteryEvent)(
                    battery.controller_number,
                    battery.battery_state,
                    battery.battery_percentage,
                ),
            }
        };
        if input_was_sent(status)? {
            self.held_inputs.borrow_mut().record(event);
        }
        Ok(())
    }
}

/// Common-c refuses optional Sunshine features, such as controller battery
/// reports, on hosts without them. Nothing was sent, but nothing went wrong.
fn input_was_sent(status: c_int) -> Result<bool, NativeSessionError> {
    match status {
        0 => Ok(true),
        ffi::LI_ERR_UNSUPPORTED => Ok(false),
        status => Err(NativeSessionError::InputFailed(status)),
    }
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(all(test, video_player))]
mod loss_tests;

#[cfg(test)]
mod slot_tests;

#[cfg(test)]
mod tests;
