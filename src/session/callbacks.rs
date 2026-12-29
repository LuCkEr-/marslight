//! What common-c calls from its own threads. Everything is copied into the
//! queues of the stream before a callback returns, and none may block.

use std::{
    ffi::{c_char, c_int, c_ushort, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{PoisonError, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use super::{
    NativeEvent, is_critical_event,
    slots::{audio_packet_lost, audio_packet_rejected, event_channels, log_core_message},
};
use crate::ffi;

pub(super) const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;
const MAX_BUFFER_ENTRIES: usize = 4096;

pub(super) struct Callbacks {
    pub(super) listener: ffi::ConnectionListenerCallbacks,
    pub(super) decoder: ffi::DecoderRendererCallbacks,
    pub(super) audio: ffi::AudioRendererCallbacks,
}

impl Callbacks {
    pub(super) fn new<const SLOT: usize>() -> Self {
        Self {
            listener: ffi::ConnectionListenerCallbacks {
                stage_starting: Some(stage_starting::<SLOT>),
                stage_complete: Some(stage_complete::<SLOT>),
                stage_failed: Some(stage_failed::<SLOT>),
                connection_started: Some(connection_started::<SLOT>),
                connection_terminated: Some(connection_terminated::<SLOT>),
                // SAFETY: The lease means no worker of this slot is running
                // while the shim stores the sink.
                log_message: unsafe {
                    ffi::marslight_log_callback(SLOT as c_int, log_core_message)
                },
                rumble: Some(rumble::<SLOT>),
                connection_status_update: Some(status_update::<SLOT>),
                set_hdr_mode: Some(set_hdr_mode::<SLOT>),
                rumble_triggers: Some(rumble_triggers::<SLOT>),
                set_motion_event_state: Some(set_motion_event_state::<SLOT>),
                set_controller_led: Some(set_controller_led::<SLOT>),
                set_adaptive_triggers: Some(set_adaptive_triggers::<SLOT>),
            },
            decoder: ffi::DecoderRendererCallbacks {
                setup: None,
                start: None,
                stop: None,
                cleanup: None,
                submit_decode_unit: Some(submit_decode_unit::<SLOT>),
                capabilities: ffi::CAPABILITY_DIRECT_SUBMIT,
            },
            audio: ffi::AudioRendererCallbacks {
                init: Some(init_audio_renderer::<SLOT>),
                start: None,
                stop: None,
                cleanup: None,
                decode_and_play_sample: Some(decode_audio_sample::<SLOT>),
                // Support both coupled and independent Opus streams so
                // common-c can negotiate high-quality surround and 5 ms audio.
                capabilities: ffi::CAPABILITY_SUPPORTS_ARBITRARY_AUDIO_DURATION,
            },
        }
    }
}

pub(super) fn publish<const SLOT: usize>(event: NativeEvent) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        let channels = event_channels::<SLOT>()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(channels) = channels.as_ref() else {
            return false;
        };
        let sender = if is_critical_event(&event) {
            &channels.critical
        } else if matches!(event, NativeEvent::VideoFrame { .. }) {
            &channels.video
        } else if matches!(
            event,
            NativeEvent::AudioConfig { .. } | NativeEvent::AudioSamples(_)
        ) {
            // The decoder consumes the layout and packets in FIFO order.
            &channels.audio
        } else {
            &channels.control
        };
        match sender.try_send(event) {
            Ok(()) => {
                let _ = channels.wake.try_send(());
                true
            }
            // LiStopConnection stops input and audio before video. Once the
            // decoder exits, acknowledge late frames so common-c doesn't
            // repeatedly ask the host for a keyframe while disconnecting.
            Err(mpsc::TrySendError::Disconnected(NativeEvent::VideoFrame { .. })) => true,
            // A full queue during playback really does break the reference
            // chain. Keep DR_NEED_IDR for that case.
            Err(mpsc::TrySendError::Full(NativeEvent::VideoFrame { .. })) => {
                channels.video_overflows.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(_) => false,
        }
    }))
    .unwrap_or(false)
}

pub(super) unsafe extern "C" fn stage_starting<const SLOT: usize>(stage: c_int) {
    publish::<SLOT>(NativeEvent::StageStarting(stage));
}

pub(super) unsafe extern "C" fn stage_complete<const SLOT: usize>(stage: c_int) {
    publish::<SLOT>(NativeEvent::StageComplete(stage));
}

pub(super) unsafe extern "C" fn stage_failed<const SLOT: usize>(stage: c_int, error: c_int) {
    publish::<SLOT>(NativeEvent::StageFailed { stage, error });
}

pub(super) unsafe extern "C" fn connection_started<const SLOT: usize>() {
    publish::<SLOT>(NativeEvent::ConnectionStarted);
}

pub(super) unsafe extern "C" fn connection_terminated<const SLOT: usize>(error: c_int) {
    publish::<SLOT>(NativeEvent::ConnectionTerminated(error));
}

pub(super) unsafe extern "C" fn status_update<const SLOT: usize>(status: c_int) {
    publish::<SLOT>(NativeEvent::Status(status));
}

pub(super) unsafe extern "C" fn set_hdr_mode<const SLOT: usize>(enabled: bool) {
    publish::<SLOT>(NativeEvent::HdrMode(enabled));
}

pub(super) unsafe extern "C" fn rumble<const SLOT: usize>(
    controller_number: c_ushort,
    low_frequency: c_ushort,
    high_frequency: c_ushort,
) {
    publish::<SLOT>(NativeEvent::Rumble {
        controller_number,
        low_frequency,
        high_frequency,
    });
}

pub(super) unsafe extern "C" fn rumble_triggers<const SLOT: usize>(
    controller_number: c_ushort,
    left: c_ushort,
    right: c_ushort,
) {
    publish::<SLOT>(NativeEvent::TriggerRumble {
        controller_number,
        left,
        right,
    });
}

pub(super) unsafe extern "C" fn set_motion_event_state<const SLOT: usize>(
    controller_number: c_ushort,
    motion_type: u8,
    report_rate_hz: c_ushort,
) {
    publish::<SLOT>(NativeEvent::MotionEventState {
        controller_number,
        motion_type,
        report_rate_hz,
    });
}

pub(super) unsafe extern "C" fn set_controller_led<const SLOT: usize>(
    controller_number: c_ushort,
    red: u8,
    green: u8,
    blue: u8,
) {
    publish::<SLOT>(NativeEvent::ControllerLed {
        controller_number,
        red,
        green,
        blue,
    });
}

pub(super) unsafe extern "C" fn set_adaptive_triggers<const SLOT: usize>(
    controller_number: c_ushort,
    event_flags: u8,
    type_left: u8,
    type_right: u8,
    left: *mut u8,
    right: *mut u8,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut left_payload = [0_u8; 10];
        let mut right_payload = [0_u8; 10];
        if !left.is_null() {
            // SAFETY: common-c passes ten bytes that live until this returns.
            left_payload.copy_from_slice(unsafe { std::slice::from_raw_parts(left, 10) });
        }
        if !right.is_null() {
            // SAFETY: as above.
            right_payload.copy_from_slice(unsafe { std::slice::from_raw_parts(right, 10) });
        }
        publish::<SLOT>(NativeEvent::AdaptiveTriggers {
            controller_number,
            event_flags,
            type_left,
            type_right,
            left: left_payload,
            right: right_payload,
        });
    }));
    let _ = result;
}

/// common-c stamps a unit with its own clock right before the callback. The
/// distance between the two stamps is the time that has already passed.
pub(super) fn received_at(now: Instant, unit: &ffi::DecodeUnit) -> Instant {
    let waited = unit.enqueue_time_us.saturating_sub(unit.receive_time_us);
    now.checked_sub(Duration::from_micros(waited))
        .unwrap_or(now)
}

pub(super) fn copy_decode_unit(unit: *const ffi::DecodeUnit) -> Option<NativeEvent> {
    if unit.is_null() {
        return None;
    }

    // SAFETY: common-c owns the unit and its buffers, and frees them only after
    // the callback that called this has returned.
    let unit_ref = unsafe { &*unit };
    let expected_length = usize::try_from(unit_ref.full_length).ok()?;
    if expected_length > MAX_FRAME_BYTES {
        return None;
    }
    let mut data = Vec::with_capacity(expected_length);
    let mut entry = unit_ref.buffer_list;
    let mut entry_count = 0;
    while !entry.is_null() {
        entry_count += 1;
        if entry_count > MAX_BUFFER_ENTRIES {
            return None;
        }

        // SAFETY: a non-null link of the unit's list, valid as long as the unit.
        let entry_ref = unsafe { &*entry };
        let length = usize::try_from(entry_ref.length).ok()?;
        if length == 0 || entry_ref.data.is_null() {
            return None;
        }
        if data.len().checked_add(length)? > MAX_FRAME_BYTES {
            return None;
        }
        // SAFETY: the entry owns `length` initialized bytes at `data`.
        let bytes = unsafe { std::slice::from_raw_parts(entry_ref.data.cast::<u8>(), length) };
        data.extend_from_slice(bytes);
        entry = entry_ref.next;
    }

    if data.len() != expected_length {
        return None;
    }

    Some(NativeEvent::VideoFrame {
        frame_number: unit_ref.frame_number,
        frame_type: unit_ref.frame_type,
        frame_host_processing_latency: unit_ref.frame_host_processing_latency,
        received_at: received_at(Instant::now(), unit_ref),
        rtp_timestamp: unit_ref.rtp_timestamp,
        presentation_time_us: unit_ref.presentation_time_us,
        hdr: unit_ref.hdr_active,
        colorspace: unit_ref.colorspace,
        data,
    })
}

/// Receives a decode unit directly from common-c's depacketizer thread.
///
/// Direct submission avoids the extra native pull queue and worker thread used
/// by the fallback renderer. The bounded event queue still owns a Rust copy of
/// the encoded unit, so the C-owned buffers are released as soon as this
/// callback returns. A future hardware adapter can replace the copy in this
/// one callback without changing transport setup or UI event handling.
pub(super) unsafe extern "C" fn submit_decode_unit<const SLOT: usize>(
    unit: *mut ffi::DecodeUnit,
) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        copy_decode_unit(unit)
            .map(|event| {
                if publish::<SLOT>(event) {
                    ffi::DR_OK
                } else {
                    ffi::DR_NEED_IDR
                }
            })
            .unwrap_or(ffi::DR_NEED_IDR)
    }))
    .unwrap_or(ffi::DR_NEED_IDR)
}

pub(super) unsafe extern "C" fn decode_audio_sample<const SLOT: usize>(
    data: *mut c_char,
    length: c_int,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() && length == 0 {
            // common-c signals missing packets with (NULL, 0). An empty
            // packet requests concealment from the Opus decoder.
            audio_packet_lost::<SLOT>();
            publish_audio::<SLOT>(&[]);
        } else if !data.is_null() && length > 0 && (length as usize) <= MAX_FRAME_BYTES {
            // SAFETY: common-c lends `length` bytes until this callback returns.
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length as usize) };
            publish_audio::<SLOT>(bytes);
        }
    }));
}

fn publish_audio<const SLOT: usize>(packet: &[u8]) {
    if !publish::<SLOT>(NativeEvent::AudioSamples(packet.to_vec())) {
        audio_packet_rejected::<SLOT>();
    }
}

pub(super) unsafe extern "C" fn init_audio_renderer<const SLOT: usize>(
    audio_configuration: c_int,
    opus_config: *const ffi::OpusMultistreamConfiguration,
    _context: *mut c_void,
    _audio_flags: c_int,
) -> c_int {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if opus_config.is_null() {
            return -1;
        }
        // SAFETY: not null, and common-c keeps it until this callback returns.
        let config = unsafe { &*opus_config };
        let mut mapping = [0_u8; 8];
        mapping.copy_from_slice(&config.mapping);
        let configured = publish::<SLOT>(NativeEvent::AudioConfig {
            audio_configuration,
            sample_rate: config.sample_rate,
            channel_count: config.channel_count,
            streams: config.streams,
            coupled_streams: config.coupled_streams,
            samples_per_frame: config.samples_per_frame,
            mapping,
        });
        // A successful init obliges the renderer to consume subsequent
        // packets. Without the negotiated layout decoding cannot start.
        if configured { 0 } else { -1 }
    }));
    result.unwrap_or(-1)
}
