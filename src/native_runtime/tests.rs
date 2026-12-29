use super::{
    ControllerCapability, NativeRuntimeCommand, NativeRuntimeEvent, RuntimeCommandQueue,
    decoder_unavailable_reason, should_forward_core_event, unsupported_controller_capability,
};
use crate::{
    input::{ButtonAction, InputEvent, KeyboardEvent},
    session::NativeEvent,
};
use std::time::{Duration, Instant};

fn idle_runtime(loopback: bool) -> super::NativeStreamRuntime {
    super::NativeStreamRuntime {
        commands: RuntimeCommandQueue::new(),
        events: Some(std::sync::mpsc::sync_channel(1).1),
        worker: None,
        runtime_id: 0,
        loopback,
        #[cfg(feature = "gamepad-input")]
        gamepad: None,
    }
}

#[test]
fn loopback_suppresses_reinjected_input() {
    for loopback in [true, false] {
        let runtime = idle_runtime(loopback);
        runtime
            .send_input(InputEvent::MouseMove {
                delta_x: 1,
                delta_y: 1,
            })
            .unwrap();
        assert_eq!(runtime.commands.drain_batch(1).is_empty(), loopback);
        runtime.type_text(Vec::new(), "a".into()).unwrap();
        assert_eq!(runtime.commands.drain_batch(1).is_empty(), loopback);
    }
}

#[test]
fn prepared_players_start_inactive_but_direct_callers_keep_input() {
    for (start, active) in [
        (super::InputStart::Window, false),
        (super::InputStart::Direct, true),
    ] {
        let mut runtime = idle_runtime(false);
        runtime.commands = RuntimeCommandQueue::for_stream(start, true);
        let motion = || InputEvent::MouseMove {
            delta_x: 1,
            delta_y: 1,
        };
        runtime.send_input(motion()).unwrap();
        assert_eq!(runtime.commands.drain_batch(1).len(), usize::from(active));
        runtime.type_text(Vec::new(), "a".into()).unwrap();
        assert_eq!(runtime.commands.drain_batch(1).len(), usize::from(active));
        runtime.set_window_active(true);
        runtime.send_input(motion()).unwrap();
        assert_eq!(runtime.commands.drain_batch(1).len(), 1);
    }
}

#[cfg(feature = "gamepad-input")]
#[test]
fn granting_background_requires_user_preference_and_never_grants_keyboard_or_mouse() {
    for preference in [true, false] {
        let mut runtime = idle_runtime(false);
        runtime.commands = RuntimeCommandQueue::for_stream(super::InputStart::Window, preference);
        assert!(!runtime.commands.gamepad_sender().enabled());
        runtime.set_gamepad_background_allowed(true);
        assert_eq!(runtime.commands.gamepad_sender().enabled(), preference);
        runtime
            .send_input(InputEvent::MouseMove {
                delta_x: 2,
                delta_y: 1,
            })
            .unwrap();
        assert!(runtime.commands.drain_batch(1).is_empty());
        runtime.set_window_active(true);
        runtime.set_gamepad_background_allowed(false);
        assert!(runtime.commands.gamepad_sender().enabled());
        runtime.set_window_active(false);
        assert!(!runtime.commands.gamepad_sender().enabled());
    }
}

#[cfg(feature = "gamepad-input")]
#[test]
fn focus_revocation_cancels_queued_controller_input_and_rejects_late_gamepad_events() {
    let runtime = idle_runtime(false);
    let old = runtime.commands.gamepad_sender();
    announce_persistent_gamepad(&old, 1);
    runtime.set_window_active(false);
    runtime.release_input(); // a later pointer reset must not weaken controller release
    let stale = std::time::SystemTime::UNIX_EPOCH;
    runtime.set_window_active(true);
    let current = runtime.commands.gamepad_sender();
    assert!(!current.accepts(stale));
    assert!(current.accepts(std::time::SystemTime::now()));
    assert!(
        !old.send(NativeRuntimeCommand::Input(InputEvent::MouseMove {
            delta_x: 1,
            delta_y: 1
        }))
    );
    assert!(matches!(
        runtime.commands.drain_batch(128).as_slice(),
        [NativeRuntimeCommand::ReleaseInput {
            include_controllers: true
        }]
    ));
}

#[cfg(feature = "gamepad-input")]
#[test]
fn direct_background_controller_stays_live_until_revoked_then_releases_once() {
    let mut runtime = idle_runtime(false);
    runtime.commands = RuntimeCommandQueue::for_stream(super::InputStart::Direct, true);
    let sender = runtime.commands.gamepad_sender();
    runtime.set_window_active(false);
    assert!(runtime.commands.gamepad_sender().enabled());
    announce_persistent_gamepad(&sender, 1);
    assert_eq!(runtime.commands.drain_batch(16).len(), 4);
    runtime.set_gamepad_background_allowed(false);
    runtime.set_gamepad_background_allowed(false);
    announce_persistent_gamepad(&sender, 1);
    assert!(matches!(
        runtime.commands.drain_batch(16).as_slice(),
        [NativeRuntimeCommand::ReleaseInput {
            include_controllers: true
        }]
    ));
}

#[test]
fn focus_loss_cancels_stale_presses_and_releases_before_reactivation() {
    let stream = idle_runtime(false);
    let key = |key_code| {
        InputEvent::Keyboard(KeyboardEvent {
            key_code,
            action: ButtonAction::Press,
            modifiers: 0,
        })
    };
    stream.send_input(key(0x41)).unwrap();
    stream.set_window_active(false);
    stream.send_input(key(0x42)).unwrap();
    stream.set_window_active(false);
    stream.set_window_active(true);
    stream.send_input(key(0x43)).unwrap();
    let commands = stream.commands.drain_batch(128);
    assert!(matches!(
        commands.as_slice(),
        [
            NativeRuntimeCommand::ReleaseInput { .. },
            NativeRuntimeCommand::Input(InputEvent::Keyboard(KeyboardEvent { key_code: 0x43, .. }))
        ]
    ));
}

#[test]
fn input_from_before_the_stream_started_never_reaches_the_host() {
    use crate::input::{ControllerArrivalEvent, ControllerEvent, MouseButton};

    let queue = RuntimeCommandQueue::new();
    let controller = |controller_number, left_stick_x| {
        InputEvent::Controller(ControllerEvent {
            controller_number,
            active_gamepad_mask: 3,
            button_flags: 0,
            left_trigger: 0,
            right_trigger: 0,
            left_stick_x,
            left_stick_y: 0,
            right_stick_x: 0,
            right_stick_y: 0,
        })
    };
    let arrival = InputEvent::ControllerArrival(ControllerArrivalEvent {
        controller_number: 0,
        active_gamepad_mask: 1,
        controller_type: 1,
        supported_button_flags: 0,
        capabilities: 0,
    });
    for input in [
        arrival.clone(),
        controller(0, 100),
        InputEvent::Keyboard(KeyboardEvent {
            key_code: 0x0d,
            action: ButtonAction::Press,
            modifiers: 0,
        }),
        controller(1, 50),
        InputEvent::MouseButton {
            button: MouseButton::Left,
            action: ButtonAction::Press,
        },
        InputEvent::Text("hello".into()),
        controller(0, 0),
    ] {
        assert!(queue.push_input(input));
    }
    queue.discard_early_input();
    let commands = queue.drain_batch(128);
    let [
        NativeRuntimeCommand::ReleaseInput {
            include_controllers: false,
        },
        inputs @ ..,
    ] = commands.as_slice()
    else {
        panic!("the release has to come first");
    };
    let inputs: Vec<_> = inputs
        .iter()
        .map(|command| match command {
            NativeRuntimeCommand::Input(input) => input.clone(),
            _ => panic!("unexpected command"),
        })
        .collect();
    assert_eq!(inputs, [arrival, controller(1, 50), controller(0, 0)]);
}

#[test]
fn a_device_reader_cannot_send_after_the_window_gave_up_focus() {
    let stream = idle_runtime(false);
    let send = stream.input_sender();
    let press = || InputEvent::MouseButton {
        button: crate::input::MouseButton::Left,
        action: ButtonAction::Press,
    };
    send(press());
    stream.set_window_active(false);
    send(press());
    assert!(matches!(
        stream.commands.drain_batch(128).as_slice(),
        [NativeRuntimeCommand::ReleaseInput { .. }]
    ));
    stream.set_window_active(true);
    send(press());
    assert_eq!(stream.commands.drain_batch(128).len(), 1);

    let preview = idle_runtime(true);
    preview.input_sender()(press());
    assert!(preview.commands.drain_batch(128).is_empty());
}

// The reader keeps sending at full speed while the UI thread takes the focus
// away. Whatever the interleaving, the release is the last word.
#[test]
fn a_racing_device_reader_never_outlives_the_release() {
    let stream = idle_runtime(false);
    for _ in 0..200 {
        stream.set_window_active(true);
        let send = stream.input_sender();
        std::thread::scope(|scope| {
            let reader = scope.spawn(move || {
                for _ in 0..50 {
                    send(InputEvent::MouseButton {
                        button: crate::input::MouseButton::Left,
                        action: ButtonAction::Press,
                    });
                }
            });
            stream.set_window_active(false);
            reader.join().unwrap();
        });
        assert!(matches!(
            stream.commands.drain_batch(128).as_slice(),
            [NativeRuntimeCommand::ReleaseInput { .. }]
        ));
    }
}

#[test]
fn saturated_queue_never_loses_the_last_key_release() {
    let queue = RuntimeCommandQueue::new();
    let key = |action| {
        InputEvent::Keyboard(KeyboardEvent {
            key_code: 0x20,
            action,
            modifiers: 0,
        })
    };
    for _ in 0..super::INPUT_QUEUE_CAPACITY {
        assert!(queue.push_input(key(ButtonAction::Press)));
    }
    assert!(queue.push_input(key(ButtonAction::Release)));
    assert!(matches!(
        queue.drain_batch(128).as_slice(),
        [NativeRuntimeCommand::ReleaseInput {
            include_controllers: false
        }]
    ));
}

#[test]
fn input_and_stop_wake_the_transport_without_waiting_for_audio() {
    let queue = RuntimeCommandQueue::new();
    let (wake, receiver) = std::sync::mpsc::sync_channel(1);
    queue.waker.set(wake).unwrap();
    assert!(queue.push_input(InputEvent::MouseMove {
        delta_x: 1,
        delta_y: 1
    }));
    assert!(queue.push_input(InputEvent::MouseMove {
        delta_x: 1,
        delta_y: 1
    }));
    assert_eq!(receiver.try_recv(), Ok(()));
    assert!(receiver.try_recv().is_err());
    assert!(queue.request_stop());
    assert_eq!(receiver.try_recv(), Ok(()));
}

#[test]
#[cfg(feature = "audio-output")]
fn audio_status_survives_saturated_events_and_only_delivers_the_latest_change() {
    let mut runtime = idle_runtime(false);
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    runtime.events = Some(receiver);
    let busy = NativeRuntimeEvent::Core(NativeEvent::Status(1));
    sender.try_send(busy.clone()).unwrap();
    let failure = |fault, error: &str| super::AudioFailure {
        fault,
        error: error.into(),
    };
    let missing = failure(super::AudioFault::NoDevice, "missing device");
    runtime.commands.set_audio_error(Some(missing.clone()));
    assert_eq!(runtime.try_recv(), Some(busy.clone()));
    assert_eq!(
        runtime.try_recv(),
        Some(NativeRuntimeEvent::AudioFailed(missing))
    );
    sender.try_send(busy.clone()).unwrap();
    runtime
        .commands
        .set_audio_error(Some(failure(super::AudioFault::Device, "device in use")));
    runtime.commands.set_audio_error(None);
    assert_eq!(runtime.try_recv(), Some(busy));
    assert_eq!(runtime.try_recv(), Some(NativeRuntimeEvent::AudioRecovered));
    runtime.commands.set_audio_error(None);
    assert!(runtime.try_recv().is_none());
}

#[test]
fn remote_termination_stops_media_before_waiting_for_event_delivery() {
    let commands = RuntimeCommandQueue::new();
    let (wake, stopped) = std::sync::mpsc::sync_channel(1);
    commands.waker.set(wake).unwrap();
    let (events, receiver) = std::sync::mpsc::sync_channel(0);
    let worker_commands = commands.clone();
    let worker = std::thread::spawn(move || {
        super::forward_core_event(
            &worker_commands,
            &events,
            NativeEvent::ConnectionTerminated(-1),
        )
    });
    // The critical event cannot be delivered until we receive it.
    let signalled = stopped
        .recv_timeout(std::time::Duration::from_secs(2))
        .is_ok();
    let stopped_before_delivery = commands.stop_requested();
    let event = receiver.recv().unwrap();
    assert!(worker.join().unwrap());
    assert!(signalled && stopped_before_delivery);
    assert_eq!(
        event,
        NativeRuntimeEvent::Core(NativeEvent::ConnectionTerminated(-1))
    );
}

#[test]
#[cfg(feature = "audio-output")]
fn terminal_audio_failure_clears_only_audio_telemetry() {
    let runtime = idle_runtime(false);
    {
        let mut stats = runtime.commands.playback.lock().unwrap();
        stats.decoded_frames = 10;
        stats.audio = Some(crate::audio::AudioPlaybackStats {
            rendered_frames: 48_000,
            audible_frames: 41_000,
            ..Default::default()
        });
    }
    let mut output = None;
    super::clear_audio_output(&runtime.commands, &mut output);
    let stats = runtime.playback_stats();
    assert!(stats.audio.is_none());
    assert_eq!(stats.decoded_frames, 10);
}

#[test]
#[cfg(feature = "audio-output")]
fn audio_reopen_is_bounded_and_resets_after_recovery() {
    let now = std::time::Instant::now();
    let mut retry = super::AudioRetry::default();
    assert!(!retry.ready(now));
    for (fault, delays) in [
        (
            super::AudioFault::Device,
            [250, 500, 1000, 2000, 4000, 5000, 5000],
        ),
        // Notice a newly connected device within a second.
        (
            super::AudioFault::NoDevice,
            [250, 500, 1000, 1000, 1000, 1000, 1000],
        ),
    ] {
        for ms in delays {
            retry.failed(now, fault);
            assert!(!retry.ready(now + std::time::Duration::from_millis(ms - 1)));
            assert!(retry.ready(now + std::time::Duration::from_millis(ms)));
        }
        retry.recovered();
        assert!(!retry.ready(now + std::time::Duration::from_secs(60)));
    }
    retry.failed(now, super::AudioFault::Device);
    assert!(retry.ready(now + std::time::Duration::from_millis(250)));
}

#[test]
fn ui_stats_polling_never_waits_for_the_worker_or_enqueues_requests() {
    let runtime = idle_runtime(false);
    let stats = super::NativeStats {
        estimated_rtt_ms: Some(17),
        ..Default::default()
    };
    assert_eq!(runtime.cached_stats(), None);
    let mut cache = runtime.commands.latest_stats.lock().unwrap();
    *cache = Some(stats);
    assert_eq!(runtime.cached_stats(), None);
    drop(cache);
    assert_eq!(runtime.cached_stats(), Some(stats));
    assert!(runtime.commands.drain_batch(1).is_empty());
}

#[test]
#[cfg(video_player)]
fn received_video_counts_gaps_across_wraps_and_rebases_after_resets() {
    let mut counters = super::VideoCounters::default();
    // The wire sequence is 32-bit, but DECODE_UNIT exposes a signed int.
    // Neither the initial offset, a duplicate nor a reset is a gap.
    for sequence in [
        [i32::MAX - 1, i32::MIN + 1, i32::MIN + 2],
        [-2, 1, 1],
        [84, 1, 5],
    ] {
        let mut previous = None;
        for number in sequence {
            counters.receive(&mut previous, number, 4, 0);
        }
    }
    assert_eq!(counters.received_frames, 9);
    assert_eq!(counters.encoded_bytes, 36);
    assert_eq!(counters.missing_frames, 2 + 2 + 3);
    assert_eq!(counters.host_latency_samples, 0);
    assert_eq!(counters.host_latency_us, 0);
}

#[test]
#[cfg(feature = "software-video")]
fn frame_notifications_are_bounded_and_do_not_hold_a_stream_open() {
    let runtime = idle_runtime(false);
    let ready = runtime.frame_notifications();
    let other = idle_runtime(false);
    let other_ready = other.frame_notifications();
    assert!(ready.is_empty());
    for _ in 0..1024 {
        runtime.commands.notify_frame_ready();
    }
    assert!(other_ready.is_empty());
    assert_eq!(ready.len(), 1);
    assert_eq!(ready.try_recv(), Ok(()));
    runtime.commands.notify_frame_ready();
    assert_eq!(ready.try_recv(), Ok(()));
    drop(runtime);
    assert!(ready.is_closed());
}

#[test]
#[cfg(feature = "software-video")]
fn a_busy_frame_slot_rearms_the_consumed_wakeup() {
    let runtime = idle_runtime(false);
    let ready = runtime.frame_notifications();
    let frame = crate::media::DecodedVideoFrame {
        frame_number: 1,
        presentation_time_us: 0,
        hdr: false,
        width: 1,
        height: 1,
        pixels: crate::media::FramePixels::Rgba(vec![0; 4]),
    };
    runtime.commands.present(frame.into());
    assert_eq!(ready.try_recv(), Ok(()));
    // A producer is replacing this frame, so it will see an occupied
    // slot and won't send a second notification.
    let lock = runtime.commands.latest_frame.lock().unwrap();
    assert!(runtime.try_recv().is_none());
    drop(lock);
    assert_eq!(ready.try_recv(), Ok(()));
    assert!(matches!(
        runtime.try_recv(),
        Some(NativeRuntimeEvent::DecodedFrame(_))
    ));
    assert!(ready.is_empty());
}

#[test]
#[cfg(feature = "software-video")]
fn presentation_discards_superseded_frames_when_ui_is_busy() {
    let runtime = idle_runtime(false);
    let ready = runtime.frame_notifications();
    let make_frame = |frame_number| crate::media::DecodedVideoFrame {
        frame_number,
        presentation_time_us: 0,
        hdr: false,
        width: 1,
        height: 1,
        pixels: crate::media::FramePixels::Rgba(vec![0; 4]),
    };
    assert_eq!(runtime.commands.present(make_frame(1).into()), 0);
    assert_eq!(ready.try_recv(), Ok(()));
    // One frame in the slot plus six outputs in this batch are replaced.
    let batch = crate::media::DecodedBatch {
        latest: Some(make_frame(8)),
        replaced: 6,
    };
    assert_eq!(runtime.commands.present(batch), 7);
    assert!(ready.is_empty());
    let Some(NativeRuntimeEvent::DecodedFrame(frame)) = runtime.try_recv() else {
        panic!("missing frame")
    };
    assert_eq!(frame.frame_number, 8);
    assert!(runtime.try_recv().is_none());
    assert_eq!(runtime.commands.present(make_frame(9).into()), 0);
    assert_eq!(ready.try_recv(), Ok(()));
}

#[test]
#[cfg(feature = "software-hevc")]
fn hevc_worker_preserves_output_counts_and_keeps_the_last_picture_while_buffering() {
    use super::{VideoDecoder, decode_video};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::sync::mpsc;

    // Two 64x64 frames, red then blue, encoded with libx265 -tune
    // zerolatency.
    let annex_b = STANDARD
        .decode(concat!(
            "AAAAAUABDAH//wFgAAADAJAAAAMAAAMAHroCQAAAAAFCAQEBYAAAAwCQAAADAAAD",
            "AB6gIIEFlukpMLwFoCAAAAMAIAAAAwAhAAAAAUQBwHGBEgAAASgBreDHp/+Gq/+6",
            "4pd1sj7y/gAAAAECAdAJeIC3sR09W/Q3R5r/Ypz3j+cL4Dt7XR7PgAAAAUgBgA=="
        ))
        .unwrap();
    let info = crate::media::UnitInfo {
        frame_number: 1,
        presentation_time_us: 42_000,
        color: crate::media::ColorInfo::negotiated(0, false),
    };
    let all = crate::media::HevcDecoder::new()
        .decode(&annex_b, info)
        .unwrap();
    assert_eq!(all.len(), 2);
    let first = |index: usize| all[index].pixels.as_rgba().unwrap();
    assert!(first(0)[0] > 180 && first(1)[2] > 180);

    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::Hevc)).unwrap();
    let runtime = idle_runtime(false);
    let (video_tx, video_rx) = mpsc::sync_channel(2);
    let (events_tx, events_rx) = mpsc::sync_channel(1);
    // The following access unit delimiter has no picture of its own.
    for (frame_number, data) in [(1, annex_b), (2, vec![0, 0, 1, 0x46, 1, 0x10])] {
        video_tx
            .send(NativeEvent::VideoFrame {
                frame_number,
                frame_type: 1,
                frame_host_processing_latency: 0,
                received_at: Instant::now(),
                rtp_timestamp: 0,
                presentation_time_us: 42_000,
                hdr: false,
                colorspace: 0,
                data,
            })
            .unwrap();
    }
    drop(video_tx);
    decode_video(decoder, queue(video_rx), &runtime.commands, &events_tx);
    assert!(events_rx.try_recv().is_err());
    let stats = runtime.playback_stats();
    assert_eq!(stats.decoded_frames, 2);
    assert_eq!(stats.video.replaced_frames, 1);
    assert_eq!(stats.video.decode_calls, 2);
    assert_eq!(stats.video.decode_errors, 0);
    let Some(NativeRuntimeEvent::DecodedFrame(frame)) = runtime.try_recv() else {
        panic!("missing HEVC frame");
    };
    assert_eq!(frame, all[1]);
    assert!(runtime.try_recv().is_none());
}

#[test]
#[cfg(feature = "software-video")]
fn software_override_waits_for_a_real_frame_before_reporting_a_decoder() {
    use super::{VideoDecoder, decode_units};
    use crate::protocol::VideoCodec;
    let decoder = VideoDecoder::preferred(Some(VideoCodec::H264), false).unwrap();
    let runtime = idle_runtime(false);
    let units = stand_in_units([(1, true), (2, false), (3, false)]);
    let mut reported = Vec::new();
    decode_units(decoder, queue(units), &runtime.commands, |_, unit| {
        reported.push(runtime.playback_stats().decoder);
        // The first unit only fills the buffer of the decoder.
        Ok((unit.frame_number > 1).then(|| stand_in_picture(unit.frame_number, true)))
    })
    .unwrap();
    assert_eq!(reported, [None, None, Some("Software")]);
    let stats = runtime.playback_stats();
    assert_eq!(
        (stats.codec, stats.decoder),
        (Some("H.264"), Some("Software"))
    );
    assert_eq!((stats.video.decode_calls, stats.decoded_frames), (3, 2));
}

/// CI builds this once without FFmpeg's headers.
#[test]
#[cfg(all(target_os = "linux", not(hardware_decoder), feature = "software-video"))]
fn without_ffmpeg_headers_software_decoders_still_play() {
    use super::VideoDecoder;
    use crate::protocol::{StreamSettings, VideoCodec};
    use crate::streaming::{SERVER_CODEC_H264, SERVER_CODEC_H265, negotiate_native_media};
    let decoder = VideoDecoder::preferred(Some(VideoCodec::H264), true).unwrap();
    assert_eq!(decoder.label(), "Software");
    let host = SERVER_CODEC_H264 | SERVER_CODEC_H265;
    let media = negotiate_native_media(StreamSettings::default(), host).unwrap();
    assert_eq!(media.video_format, VideoCodec::H264);
}

#[test]
#[cfg(feature = "software-video")]
fn software_fallback_replays_keyframes_only() {
    use super::{VideoDecoder, VideoProblem, VideoUnit};
    use crate::protocol::VideoCodec;
    use openh264::{encoder::Encoder, formats::YUVBuffer};

    let frame = YUVBuffer::new(320, 240);
    let mut encoder = Encoder::new().unwrap();
    let idr = encoder.encode(&frame).unwrap().to_vec();
    let mut decoder = VideoDecoder::new(Some(VideoCodec::H264)).unwrap();
    let packet = VideoUnit {
        data: &idr,
        frame_number: 4,
        presentation_time_us: 50_000,
        hdr: false,
        colorspace: 0,
        keyframe: false,
        superseded: false,
    };
    // A decodable payload deliberately marked as a P-frame lets the
    // test detect a replay even on decoders that silently buffer input.
    assert!(matches!(
        decoder.retry_in_software(VideoCodec::H264, packet),
        Err(VideoProblem::RequestKeyframe)
    ));
    let batch = decoder
        .retry_in_software(
            VideoCodec::H264,
            VideoUnit {
                keyframe: true,
                ..packet
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(batch.replaced, 0);
    assert_eq!(batch.latest.unwrap().frame_number, 4);
    assert_eq!(decoder.label(), "Software");
}

#[test]
#[cfg(feature = "software-video")]
fn missing_references_wait_for_an_idr_and_retry_lost_requests_without_flooding() {
    use super::KeyframeRecovery;
    use std::sync::atomic::Ordering;
    let runtime = idle_runtime(false);
    let commands = &runtime.commands;
    let mut recovery = KeyframeRecovery::default();
    let now = Instant::now();
    assert!(recovery.accept(true, now, commands));
    assert!(recovery.accept(false, now, commands));
    recovery.request(now, commands);
    assert!(commands.idr_requested.swap(false, Ordering::AcqRel));
    assert!(!recovery.accept(false, now + Duration::from_millis(100), commands));
    assert!(!commands.idr_requested.load(Ordering::Acquire));
    assert!(!recovery.accept(false, now + Duration::from_secs(1), commands));
    assert!(commands.idr_requested.swap(false, Ordering::AcqRel));
    assert!(recovery.accept(true, now + Duration::from_secs(1), commands));
    recovery.decoded();
    assert!(recovery.accept(false, now + Duration::from_secs(1), commands));
    assert!(!commands.idr_requested.load(Ordering::Acquire));
    // common-c asks by itself after a full queue. Repeat only a lost request.
    recovery.expect(now);
    assert!(!recovery.accept(false, now + Duration::from_millis(100), commands));
    assert!(!commands.idr_requested.load(Ordering::Acquire));
    assert!(!recovery.accept(false, now + Duration::from_secs(1), commands));
    assert!(commands.idr_requested.load(Ordering::Acquire));
}

#[test]
#[cfg(feature = "software-video")]
fn failing_keyframes_are_requested_twice_a_second_and_a_new_loss_at_once() {
    use super::KeyframeRecovery;
    use std::sync::atomic::Ordering;
    let runtime = idle_runtime(false);
    let commands = &runtime.commands;
    let asked = || commands.idr_requested.swap(false, Ordering::AcqRel);
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut recovery = KeyframeRecovery::default();
    recovery.request(at(0), commands);
    assert!(asked());
    // Every keyframe fails. The pictures between them only pass the time.
    for ms in (50..500).step_by(50) {
        assert!(recovery.accept(true, at(ms), commands));
        recovery.request(at(ms), commands);
        assert!(!recovery.accept(false, at(ms + 10), commands));
        assert!(!asked(), "after {ms} ms");
    }
    assert!(!recovery.accept(false, at(500), commands));
    assert!(asked());
    assert!(recovery.accept(true, at(550), commands));
    recovery.request(at(550), commands);
    assert!(!asked());
    // This one works, and right after it a picture gets damaged.
    assert!(recovery.accept(true, at(600), commands));
    recovery.decoded();
    recovery.request(at(610), commands);
    assert!(asked());
}

#[test]
#[cfg(feature = "software-video")]
fn a_decoder_that_refuses_every_keyframe_does_not_flood_the_host() {
    use super::{VideoDecoder, VideoProblem, decode_units};
    use std::sync::atomic::Ordering;
    let runtime = idle_runtime(false);
    let commands = &runtime.commands;
    // Frames 2 and 32 are damaged. Of the keyframes only 1 and 31 are fine.
    let units = stand_in_units((1..=32).map(|number| (number, number != 2 && number != 32)));
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let started = Instant::now();
    let mut requests = Vec::new();
    decode_units(decoder, queue(units), commands, |_, unit| {
        if commands.idr_requested.swap(false, Ordering::AcqRel) {
            requests.push(unit.frame_number);
        }
        match unit.frame_number {
            1 | 31 => Ok(Some(stand_in_picture(unit.frame_number, true))),
            _ => Err(VideoProblem::Failed("damaged".into())),
        }
    })
    .unwrap();
    // The first request is out before the next unit. A slow computer may get
    // to repeat it.
    assert_eq!(requests[0], 3);
    let repeats = started.elapsed().as_millis() / 500;
    assert!(requests.len() as u128 <= 1 + repeats, "{requests:?}");
    assert!(commands.idr_requested.load(Ordering::Acquire));
    assert_eq!(runtime.playback_stats().video.decode_errors, 30);
}

#[cfg(any(feature = "software-video", feature = "software-hevc"))]
fn queue(units: std::sync::mpsc::Receiver<NativeEvent>) -> crate::session::VideoQueue {
    crate::session::VideoQueue {
        units,
        overflows: Default::default(),
    }
}

/// Frames for a worker whose decoder is a stand-in. Data must not be empty.
#[cfg(feature = "software-video")]
fn stand_in_units(
    frames: impl IntoIterator<Item = (i32, bool)>,
) -> std::sync::mpsc::Receiver<NativeEvent> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(32);
    for (frame_number, keyframe) in frames {
        sender
            .send(NativeEvent::VideoFrame {
                frame_number,
                frame_type: keyframe.into(),
                frame_host_processing_latency: 0,
                received_at: Instant::now(),
                rtp_timestamp: 0,
                presentation_time_us: 0,
                hdr: false,
                colorspace: 0,
                data: vec![1],
            })
            .unwrap();
    }
    receiver
}

#[cfg(feature = "software-video")]
fn stand_in_picture(frame_number: i32, wanted: bool) -> crate::media::DecodedBatch {
    crate::media::DecodedBatch {
        latest: wanted.then(|| crate::media::DecodedVideoFrame {
            frame_number,
            presentation_time_us: 0,
            hdr: false,
            width: 1,
            height: 1,
            pixels: crate::media::FramePixels::Rgba(vec![0; 4]),
        }),
        replaced: u64::from(!wanted),
    }
}

#[test]
#[cfg(all(feature = "software-video", feature = "software-av1"))]
fn only_the_parallel_av1_decoder_asks_for_divided_pictures() {
    use super::VideoDecoder;
    use crate::{media::Av1Decoder, protocol::VideoCodec};
    for (codec, slices) in [
        (VideoCodec::H264, 1),
        (VideoCodec::Av1, Av1Decoder::preferred_tiles()),
    ] {
        let decoder = VideoDecoder::new(Some(codec)).unwrap();
        assert_eq!(decoder.traits().slices_per_frame, slices, "{codec:?}");
    }
}

#[test]
#[cfg(feature = "software-video")]
fn only_a_decoder_that_copes_with_a_gap_is_fed_across_it() {
    use super::{VideoDecoder, decode_units};
    use crate::protocol::VideoCodec::{Av1, H264, Hevc};
    use std::sync::atomic::Ordering;
    for (codec, continues) in [(H264, false), (Hevc, true), (Av1, true)] {
        // A build without the crate for this codec.
        let Ok(decoder) = VideoDecoder::new(Some(codec)) else {
            continue;
        };
        assert_eq!(
            decoder.traits().continues_after_loss,
            continues,
            "{codec:?}"
        );
        let runtime = idle_runtime(false);
        // Frame 3 got lost, and 4 refers to 2. A keyframe needs no request.
        let units = stand_in_units([(1, true), (2, false), (4, false), (6, true), (7, false)]);
        let mut decoded = Vec::new();
        decode_units(decoder, queue(units), &runtime.commands, |_, unit| {
            decoded.push(unit.frame_number);
            Ok(Some(stand_in_picture(unit.frame_number, !unit.superseded)))
        })
        .unwrap();
        let expected: &[_] = if continues {
            &[1, 2, 4, 6, 7]
        } else {
            &[1, 2, 6, 7]
        };
        assert_eq!(decoded, expected, "{codec:?}");
        let requested = runtime.commands.idr_requested.load(Ordering::Acquire);
        assert_eq!(requested, !continues, "{codec:?}");
    }
}

#[test]
#[cfg(feature = "software-video")]
fn a_decoder_panic_restarts_decoding_at_the_next_keyframe() {
    use super::{VideoDecoder, decode_units};
    use std::sync::atomic::Ordering;
    let runtime = idle_runtime(false);
    let units = stand_in_units([(1, true), (2, false), (3, false), (4, true), (5, false)]);
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let mut decoded = Vec::new();
    decode_units(decoder, queue(units), &runtime.commands, |_, unit| {
        decoded.push(unit.frame_number);
        assert_ne!(unit.frame_number, 2, "a damaged picture");
        Ok(Some(stand_in_picture(unit.frame_number, !unit.superseded)))
    })
    .unwrap();
    // Frame 3 refers to a picture that the new decoder never saw.
    assert_eq!(decoded, [1, 2, 4, 5]);
    assert!(runtime.commands.idr_requested.load(Ordering::Acquire));
    let stats = runtime.playback_stats();
    assert_eq!((stats.decoded_frames, stats.video.decode_errors), (3, 1));
    let Some(NativeRuntimeEvent::DecodedFrame(frame)) = runtime.try_recv() else {
        panic!("a recovered glitch must not leave a message behind")
    };
    assert_eq!(frame.frame_number, 5);
}

#[test]
#[cfg(feature = "software-video")]
fn a_decoder_that_keeps_panicking_ends_the_stream_with_an_explanation() {
    use super::{VideoDecoder, decode_units};
    let runtime = idle_runtime(false);
    let units = stand_in_units((1..=9).map(|number| (number, true)));
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let mut attempts = 0;
    let reason = decode_units(decoder, queue(units), &runtime.commands, |_, _| {
        attempts += 1;
        panic!("a damaged picture")
    })
    .unwrap_err();
    assert_eq!(attempts, 3);
    assert!(reason.contains("another video codec"), "{reason}");
    assert!(super::is_critical_runtime_event(
        &NativeRuntimeEvent::VideoStopped(reason)
    ));
}

#[test]
#[cfg(feature = "software-video")]
fn an_overflow_discards_the_stale_queue_and_waits_for_the_keyframe() {
    use super::{VideoDecoder, decode_units};
    use std::sync::atomic::Ordering;
    let runtime = idle_runtime(false);
    // Frame 5 did not fit, and the host has already sent a new keyframe.
    let video = queue(stand_in_units([
        (1, true),
        (2, false),
        (3, false),
        (4, false),
        (9, true),
        (10, false),
    ]));
    let overflows = video.overflows.clone();
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let mut decoded = Vec::new();
    decode_units(decoder, video, &runtime.commands, |_, unit| {
        decoded.push(unit.frame_number);
        if unit.frame_number == 2 {
            overflows.store(1, Ordering::Relaxed);
        }
        Ok(Some(stand_in_picture(unit.frame_number, !unit.superseded)))
    })
    .unwrap();
    assert_eq!(decoded, [1, 2, 9, 10]);
    assert_eq!(runtime.playback_stats().video.overflows, 1);
    assert_eq!(runtime.playback_stats().video.decode_errors, 0);
    // A second request would only cost the host another large frame.
    assert!(!runtime.commands.idr_requested.load(Ordering::Acquire));
}

#[test]
#[cfg(feature = "software-video")]
fn catching_up_skips_pictures_but_still_shows_some_of_them() {
    use super::{CATCH_UP_REFRESH, VideoDecoder, decode_units};
    let runtime = idle_runtime(false);
    // All of them are waiting before the first one is decoded.
    let units = stand_in_units((1..=6).map(|number| (number, number == 1)));
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let mut wanted = Vec::new();
    decode_units(decoder, queue(units), &runtime.commands, |_, unit| {
        if !unit.superseded {
            wanted.push(unit.frame_number);
        }
        if unit.frame_number == 3 {
            // The last picture on screen is getting old.
            std::thread::sleep(CATCH_UP_REFRESH);
        }
        Ok(Some(stand_in_picture(unit.frame_number, !unit.superseded)))
    })
    .unwrap();
    // The first has nothing before it and the last has nothing behind it.
    assert_eq!(wanted, [1, 4, 6]);
    let stats = runtime.playback_stats();
    assert_eq!((stats.decoded_frames, stats.video.skipped_frames), (6, 3));
}

#[test]
#[cfg(feature = "software-video")]
fn a_stream_that_nothing_here_decodes_ends_with_advice_instead_of_waiting() {
    use super::{VideoDecoder, decode_units};
    use crate::media::VideoDecodeError;
    let runtime = idle_runtime(false);
    let units = stand_in_units((1..=9).map(|number| (number, true)));
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let mut attempts = 0;
    let reason = decode_units(decoder, queue(units), &runtime.commands, |_, _| {
        attempts += 1;
        Err(VideoDecodeError::Unsupported("4:4:4".into()).into())
    })
    .unwrap_err();
    assert_eq!(attempts, 1);
    assert!(reason.contains("Turn off YUV 4:4:4"), "{reason}");
}

#[test]
#[cfg(video_player)]
fn only_a_lasting_decode_failure_is_reported_and_its_end_clears_it() {
    use super::DecoderHealth;
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let failed = |reason: &str| Some(NativeRuntimeEvent::MediaFailed(reason.into()));

    let mut health = DecoderHealth::default();
    assert_eq!(health.notice(at(0), false), None);
    health.failed(at(0), "first".into());
    assert_eq!(health.notice(at(0), false), None);
    // The replacement keyframe arrived in time, so nobody hears about it.
    assert_eq!(health.notice(at(300), true), None);

    health.failed(at(1000), "second".into());
    health.failed(at(1900), "third".into());
    assert_eq!(health.notice(at(1999), false), None);
    assert_eq!(health.notice(at(2000), false), failed("third"));
    assert_eq!(health.notice(at(9000), false), None);
    assert_eq!(
        health.notice(at(9016), true),
        Some(NativeRuntimeEvent::MediaRecovered)
    );
    assert_eq!(health.notice(at(9032), true), None);
}

/// From now on whoever counts something for this stream panics.
#[cfg(video_player)]
fn poison_counters(commands: &RuntimeCommandQueue) {
    std::thread::scope(|scope| {
        let holder = scope.spawn(|| {
            let _counters = commands.playback.lock();
            panic!("while counting");
        });
        assert!(holder.join().is_err());
    });
}

#[test]
#[cfg(video_player)]
fn a_panic_in_the_transport_ends_the_stream_with_a_message() {
    let stream = |connected: bool| {
        let settings = crate::protocol::StreamSettings {
            hardware_acceleration: false,
            keep_awake: false,
            ..Default::default()
        };
        let parameters = super::OwnedParameters {
            #[cfg(feature = "audio-output")]
            playback: None,
            host: "127.0.0.1".into(),
            loopback: true,
            app_version: "7.1.431.1".into(),
            gfe_version: String::new(),
            rtsp_session_url: String::new(),
            settings,
            server_codecs: 0x10101,
            remote_input_key: [0; 16],
            remote_input_iv: [0; 16],
            runtime_id: 0,
        };
        let commands = RuntimeCommandQueue::new();
        if connected {
            let (waker, _) = std::sync::mpsc::sync_channel(1);
            commands.waker.set(waker).unwrap();
        }
        // The transport uses the counters before it calls the host.
        poison_counters(&commands);
        let (events, received) = std::sync::mpsc::sync_channel(4);
        super::run(parameters, commands.clone(), events);
        assert!(commands.stop_requested());
        received.try_iter().collect::<Vec<_>>()
    };
    let [NativeRuntimeEvent::StartFailed(reason)] = &stream(false)[..] else {
        panic!("a start that nobody hears about")
    };
    assert!(reason.contains("Try again"), "{reason}");
    let end = NativeRuntimeEvent::VideoStopped(super::INTERNAL_ERROR.into());
    assert!(super::is_critical_runtime_event(&end));
    assert_eq!(stream(true), [end], "the last picture would stay for good");
}

#[test]
#[cfg(feature = "software-video")]
fn a_panic_beside_the_decoder_ends_the_stream_instead_of_freezing_it() {
    use super::{VideoDecoder, decode_video};
    let commands = RuntimeCommandQueue::new();
    let codec = crate::protocol::VideoCodec::H264;
    let decoder = VideoDecoder::new(Some(codec)).unwrap();
    let units = stand_in_units([(1, true)]);
    let (events, received) = std::sync::mpsc::sync_channel(1);
    poison_counters(&commands);
    decode_video(decoder, queue(units), &commands, &events);
    assert_eq!(
        received.try_recv(),
        Ok(NativeRuntimeEvent::VideoStopped(
            super::INTERNAL_ERROR.into()
        ))
    );
    assert!(commands.stop_requested());
}

#[test]
#[cfg(hardware_decoder)]
fn a_gpu_that_worked_is_tried_again_after_growing_waits() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut gpu = super::GpuReturn::default();
    // It cannot decode this stream at all, so nothing is gained by waiting.
    gpu.failed(at(0));
    assert!(!gpu.due(at(100)));

    gpu.worked();
    let mut now = 200;
    for wait in [1, 2, 4, 8, 16] {
        gpu.failed(at(now));
        assert!(!gpu.due(at(now + wait) - Duration::from_millis(1)));
        assert!(gpu.due(at(now + wait)));
        assert!(!gpu.due(at(now + wait)), "one attempt per wait");
        now += wait;
    }
    gpu.failed(at(now));
    assert!(!gpu.due(at(now + 59)));

    // The next driver restart, hours later, starts from the beginning.
    gpu.failed(at(now + 7200));
    assert!(gpu.due(at(now + 7201)));
}

/// The failure is a stand-in. Nothing here can take a real device away.
#[test]
#[cfg(all(hardware_decoder, feature = "software-video"))]
#[ignore = "requires an accessible H.264 hardware decoder"]
fn a_stream_returns_to_the_gpu_after_its_device_failed() {
    use super::{VideoDecoder, decode_units};
    use crate::protocol::VideoCodec::H264;
    use openh264::{encoder::Encoder, formats::YUVBuffer};

    let encoded = Encoder::new()
        .unwrap()
        .encode(&YUVBuffer::new(640, 480))
        .unwrap()
        .to_vec();
    let decoder = VideoDecoder::preferred(Some(H264), true).unwrap();
    let hardware = decoder.label();
    assert_ne!(hardware, "Software");
    let runtime = idle_runtime(false);
    let (sender, units) = std::sync::mpsc::sync_channel(1);
    let labels = std::thread::scope(|scope| {
        scope.spawn(move || {
            for frame_number in 1..=30 {
                let unit = NativeEvent::VideoFrame {
                    frame_number,
                    frame_type: 1,
                    frame_host_processing_latency: 0,
                    received_at: Instant::now(),
                    rtp_timestamp: 0,
                    presentation_time_us: 0,
                    hdr: false,
                    colorspace: 0,
                    data: encoded.clone(),
                };
                sender.send(unit).unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let mut labels = Vec::new();
        decode_units(decoder, queue(units), &runtime.commands, |decoder, unit| {
            let result = if unit.frame_number == 3 {
                decoder.retry_in_software(H264, unit)
            } else {
                decoder.decode(unit)
            };
            assert!(matches!(&result, Ok(Some(_))), "{}", unit.frame_number);
            labels.push(decoder.label());
            result
        })
        .unwrap();
        labels
    });
    assert_eq!(labels[..4], [hardware, hardware, "Software", "Software"]);
    assert_eq!(labels.last(), Some(&hardware));
}

#[test]
#[cfg(video_player)]
fn a_missed_failure_message_is_replaced_by_the_recovery() {
    let runtime = idle_runtime(false);
    let ready = runtime.frame_notifications();
    let commands = &runtime.commands;
    commands.set_video_notice(NativeRuntimeEvent::MediaFailed("damaged".into()));
    commands.set_video_notice(NativeRuntimeEvent::MediaRecovered);
    assert_eq!(ready.try_recv(), Ok(()));
    assert_eq!(runtime.try_recv(), Some(NativeRuntimeEvent::MediaRecovered));
    assert_eq!(runtime.try_recv(), None);
}

#[test]
#[cfg(feature = "software-video")]
fn draw_latency_counts_each_picture_once_from_the_end_of_its_decoding() {
    let runtime = idle_runtime(false);
    runtime.frame_drawn();
    assert_eq!(runtime.playback_stats().drawn_frames, 0);
    runtime.commands.present(stand_in_picture(1, true));
    std::thread::sleep(Duration::from_millis(5));
    assert!(runtime.try_recv().is_some());
    // A repeated scene with the same picture is not another measurement.
    runtime.frame_drawn();
    runtime.frame_drawn();
    let stats = runtime.playback_stats();
    assert_eq!((stats.drawn_frames, stats.undrawn_frames), (1, 0));
    assert!(stats.draw_us >= 5_000);
    // The window takes three more and is drawn once.
    for number in 2..=4 {
        assert_eq!(runtime.commands.present(stand_in_picture(number, true)), 0);
        assert!(runtime.try_recv().is_some());
    }
    runtime.frame_drawn();
    let stats = runtime.playback_stats();
    assert_eq!((stats.drawn_frames, stats.undrawn_frames), (2, 2));
}

#[test]
#[cfg(feature = "software-video")]
fn decoder_worker_skips_stale_interframes_and_resumes_at_the_next_keyframe() {
    use super::{VideoDecoder, decode_video};
    use openh264::{encoder::Encoder, formats::YUVBuffer};
    use std::sync::{atomic::Ordering, mpsc};

    let frame = YUVBuffer::new(320, 240);
    let idr = Encoder::new().unwrap().encode(&frame).unwrap().to_vec();
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let runtime = idle_runtime(false);
    let (video_tx, video_rx) = mpsc::sync_channel(3);
    let (events_tx, events_rx) = mpsc::sync_channel(1);
    // Frame 2 is intentionally decodable. Only the recovery gate
    // can prevent the worker from presenting it without references.
    let encoded_bytes = 2 * idr.len() as u64;
    for (frame_number, frame_type, data, latency) in
        [(1, 0, vec![], 0), (2, 0, idr.clone(), 12), (4, 1, idr, 39)]
    {
        video_tx
            .send(NativeEvent::VideoFrame {
                frame_number,
                frame_type,
                data,
                frame_host_processing_latency: latency,
                received_at: Instant::now(),
                rtp_timestamp: 0,
                presentation_time_us: 0,
                hdr: false,
                colorspace: 0,
            })
            .unwrap();
    }
    drop(video_tx);
    decode_video(decoder, queue(video_rx), &runtime.commands, &events_tx);
    assert!(runtime.commands.idr_requested.load(Ordering::Acquire));
    assert!(events_rx.try_recv().is_err());
    let stats = runtime.playback_stats();
    assert_eq!(stats.codec, Some("H.264"));
    assert_eq!(stats.decoded_frames, 1);
    assert_eq!(stats.video.received_frames, 3);
    assert_eq!(stats.video.encoded_bytes, encoded_bytes);
    assert_eq!(stats.video.missing_frames, 1);
    assert_eq!(stats.video.decode_calls, 2);
    assert_eq!(stats.video.decode_errors, 1);
    assert_eq!(stats.video.host_latency_samples, 2);
    assert_eq!(stats.video.host_latency_us, 5100);
    assert_eq!(stats.video.replaced_frames, 0);
    let Some(NativeRuntimeEvent::DecodedFrame(frame)) = runtime.try_recv() else {
        panic!("missing replacement keyframe");
    };
    assert_eq!(frame.frame_number, 4);
}

#[test]
#[cfg(feature = "software-video")]
fn dedicated_decoder_presents_the_latest_frame_after_a_busy_ui() {
    use super::{VideoDecoder, decode_video};
    use openh264::{encoder::Encoder, formats::YUVBuffer};
    use std::{sync::mpsc, thread};

    let frame = YUVBuffer::new(1920, 1080);
    let mut encoder = Encoder::new().unwrap();
    let encoded = encoder.encode(&frame).unwrap().to_vec();
    let decoder = VideoDecoder::new(Some(crate::protocol::VideoCodec::H264)).unwrap();
    let runtime = idle_runtime(false);
    let (video_tx, video_rx) = mpsc::sync_channel(2);
    let (events_tx, events_rx) = mpsc::sync_channel(1);
    let started = Instant::now();
    thread::scope(|scope| {
        let commands = runtime.commands.clone();
        scope.spawn(move || decode_video(decoder, queue(video_rx), &commands, &events_tx));
        for frame_number in 1..=16 {
            video_tx
                .send(NativeEvent::VideoFrame {
                    frame_number,
                    frame_type: 1,
                    frame_host_processing_latency: 0,
                    received_at: Instant::now(),
                    rtp_timestamp: 0,
                    presentation_time_us: frame_number as u64 * 16_666,
                    hdr: false,
                    colorspace: 0,
                    data: encoded.clone(),
                })
                .unwrap();
        }
        drop(video_tx);
    });
    eprintln!(
        "1080p average decode and presentation time: {:?}",
        started.elapsed() / 16
    );
    assert!(events_rx.try_recv().is_err());
    let Some(NativeRuntimeEvent::DecodedFrame(frame)) = runtime.try_recv() else {
        panic!("no frame")
    };
    assert_eq!(frame.frame_number, 16);
    let stats = runtime.playback_stats();
    assert_eq!(stats.decoded_frames, 16);
    assert_eq!(stats.decoder, Some("Software"));
    assert_eq!(stats.codec, Some("H.264"));
    assert_eq!(stats.video.received_frames, 16);
    assert_eq!(stats.video.encoded_bytes, 16 * encoded.len() as u64);
    assert_eq!(stats.video.missing_frames, 0);
    assert_eq!(stats.video.decode_calls, 16);
    assert_eq!(stats.video.decode_errors, 0);
    assert!(stats.video.decode_us > 0);
    assert_eq!(stats.video.replaced_frames, 15);
    assert_eq!(frame.pixels.into_rgba().unwrap().len(), 1920 * 1080 * 4);
    assert!(runtime.try_recv().is_none());
}

#[test]
fn essential_connection_events_survive_progress_notifications() {
    for event in [
        NativeEvent::ConnectionStarted,
        NativeEvent::StageFailed {
            stage: 4,
            error: -1,
        },
        NativeEvent::ConnectionTerminated(0),
    ] {
        assert!(super::is_critical_runtime_event(&NativeRuntimeEvent::Core(
            event
        )));
    }
    assert!(!super::is_critical_runtime_event(
        &NativeRuntimeEvent::Core(NativeEvent::StageComplete(1))
    ));
}

#[test]
#[cfg(feature = "gamepad-input")]
fn shoulder_buttons_and_analog_triggers_are_independent() {
    use gilrs::Button;
    assert_eq!(super::button_flag(Button::LeftTrigger, false), Some(0x100));
    assert_eq!(super::button_flag(Button::RightTrigger, false), Some(0x200));
    assert_eq!(super::button_flag(Button::LeftTrigger2, false), None);
    assert_eq!(super::button_flag(Button::RightTrigger2, false), None);
}

#[test]
fn coalesces_pointer_motion_without_reordering_critical_input() {
    let queue = RuntimeCommandQueue::new();
    assert!(queue.push_input(InputEvent::MouseMove {
        delta_x: 3,
        delta_y: -2,
    }));
    assert!(queue.push_input(InputEvent::MouseMove {
        delta_x: 4,
        delta_y: 5,
    }));
    assert!(queue.push_input(InputEvent::Keyboard(KeyboardEvent {
        key_code: 0x41,
        action: ButtonAction::Press,
        modifiers: 0,
    })));
    assert!(queue.push_input(InputEvent::MouseMove {
        delta_x: 1,
        delta_y: 1,
    }));

    let commands = queue.drain_batch(usize::MAX);
    assert_eq!(commands.len(), 3);
    assert!(matches!(
        commands.first(),
        Some(NativeRuntimeCommand::Input(InputEvent::MouseMove {
            delta_x: 7,
            delta_y: 3,
        }))
    ));
    assert!(matches!(
        commands.get(1),
        Some(NativeRuntimeCommand::Input(InputEvent::Keyboard(_)))
    ));
    assert!(matches!(
        commands.get(2),
        Some(NativeRuntimeCommand::Input(InputEvent::MouseMove {
            delta_x: 1,
            delta_y: 1,
        }))
    ));
}

fn controller(number: u8, button_flags: i32, left_stick_x: i16) -> crate::input::ControllerEvent {
    crate::input::ControllerEvent {
        controller_number: number,
        active_gamepad_mask: 0b11,
        button_flags,
        left_trigger: 0,
        right_trigger: 0,
        left_stick_x,
        left_stick_y: 0,
        right_stick_x: 0,
        right_stick_y: 0,
    }
}

fn queued_controllers(queue: &RuntimeCommandQueue) -> Vec<crate::input::ControllerEvent> {
    queue
        .drain_batch(usize::MAX)
        .into_iter()
        .filter_map(|command| match command {
            NativeRuntimeCommand::Input(InputEvent::Controller(state)) => Some(state),
            _ => None,
        })
        .collect()
}

#[test]
fn a_stalled_connection_ends_in_the_newest_controller_state() {
    let queue = RuntimeCommandQueue::new();
    for x in 0..600 {
        for number in [0, 1] {
            assert!(queue.push_input(InputEvent::Controller(controller(number, 0, x))));
        }
        assert!(queue.push_input(InputEvent::MouseMove {
            delta_x: 1,
            delta_y: 0,
        }));
    }
    assert!(queue.commands.lock().unwrap().len() <= 3);
    assert_eq!(
        queued_controllers(&queue),
        [controller(0, 0, 599), controller(1, 0, 599)]
    );
}

#[test]
fn coalescing_keeps_every_controller_button_change() {
    let queue = RuntimeCommandQueue::new();
    let states = [(0, 1), (0, 2), (0x1000, 2), (0x1000, 3), (0, 3), (0, 4)];
    for (flags, x) in states {
        queue.push_input(InputEvent::Controller(controller(0, flags, x)));
    }
    assert_eq!(
        queued_controllers(&queue),
        [
            controller(0, 0, 2),
            controller(0, 0x1000, 3),
            controller(0, 0, 4)
        ]
    );
}

#[test]
fn a_controller_state_never_passes_an_arrival() {
    let queue = RuntimeCommandQueue::new();
    let arrival = InputEvent::ControllerArrival(crate::input::ControllerArrivalEvent {
        controller_number: 0,
        active_gamepad_mask: 0b11,
        controller_type: 1,
        supported_button_flags: 0,
        capabilities: 0,
    });
    queue.push_input(InputEvent::Controller(controller(0, 0, 1)));
    queue.push_input(arrival);
    queue.push_input(InputEvent::Controller(controller(0, 0, 2)));
    assert_eq!(
        queued_controllers(&queue),
        [controller(0, 0, 1), controller(0, 0, 2)]
    );
}

#[test]
fn a_full_queue_still_accepts_the_newest_controller_state() {
    let queue = RuntimeCommandQueue::new();
    for press in 0..super::INPUT_QUEUE_CAPACITY as i32 {
        assert!(queue.push_input(InputEvent::Controller(controller(0, press % 2, 0))));
    }
    assert!(queue.push_input(InputEvent::Controller(controller(0, 0, 0))));
    let states = queued_controllers(&queue);
    assert_eq!(states.len(), super::INPUT_QUEUE_CAPACITY);
    assert_eq!(states.last(), Some(&controller(0, 0, 0)));
}

#[test]
fn waiting_motion_and_scrolling_keep_their_full_distance() {
    let queue = RuntimeCommandQueue::new();
    for _ in 0..5 {
        assert!(queue.push_input(InputEvent::MouseMove {
            delta_x: 20_000,
            delta_y: -20_000,
        }));
    }
    for _ in 0..5 {
        assert!(queue.push_input(InputEvent::HighResScroll { amount: 30_000 }));
        assert!(queue.push_input(InputEvent::HighResHorizontalScroll { amount: -30_000 }));
    }
    let mut total = [0; 4];
    for command in queue.drain_batch(usize::MAX) {
        match command {
            NativeRuntimeCommand::Input(InputEvent::MouseMove { delta_x, delta_y }) => {
                total[0] += i32::from(delta_x);
                total[1] += i32::from(delta_y);
            }
            NativeRuntimeCommand::Input(InputEvent::HighResScroll { amount }) => {
                total[2] += i32::from(amount);
            }
            NativeRuntimeCommand::Input(InputEvent::HighResHorizontalScroll { amount }) => {
                total[3] += i32::from(amount);
            }
            _ => panic!("unexpected command"),
        }
    }
    assert_eq!(total, [100_000, -100_000, 150_000, -150_000]);
}

#[test]
fn closed_command_queue_rejects_new_input() {
    let queue = RuntimeCommandQueue::new();
    queue.close();
    assert!(!queue.push_input(InputEvent::Text("ignored".into())));
}

#[test]
fn stop_request_does_not_wait_behind_a_full_input_queue() {
    let queue = RuntimeCommandQueue::new();
    for _ in 0..super::INPUT_QUEUE_CAPACITY {
        assert!(queue.push_input(InputEvent::Keyboard(KeyboardEvent {
            key_code: 0x41,
            action: ButtonAction::Press,
            modifiers: 0,
        })));
    }
    assert!(!queue.push_input(InputEvent::Keyboard(KeyboardEvent {
        key_code: 0x42,
        action: ButtonAction::Press,
        modifiers: 0,
    })));
    assert!(queue.request_stop());
    assert!(queue.stop_requested());
}

#[test]
fn critical_input_evicts_queued_motion_before_rejecting() {
    let queue = RuntimeCommandQueue::new();
    assert!(queue.push_input(InputEvent::MouseMove {
        delta_x: 1,
        delta_y: 1,
    }));
    for _ in 1..super::INPUT_QUEUE_CAPACITY {
        assert!(queue.push_input(InputEvent::Keyboard(KeyboardEvent {
            key_code: 0x41,
            action: ButtonAction::Press,
            modifiers: 0,
        })));
    }
    assert!(queue.push_input(InputEvent::Keyboard(KeyboardEvent {
        key_code: 0x42,
        action: ButtonAction::Press,
        modifiers: 0,
    })));
    let commands = queue.drain_batch(usize::MAX);
    assert_eq!(commands.len(), super::INPUT_QUEUE_CAPACITY);
    assert!(commands.iter().all(|command| {
        !matches!(
            command,
            NativeRuntimeCommand::Input(InputEvent::MouseMove { .. })
        )
    }));
}

#[test]
fn command_drain_batch_bounds_input_work() {
    let queue = RuntimeCommandQueue::new();
    for key_code in 0x30..0x35 {
        assert!(queue.push_input(InputEvent::Keyboard(KeyboardEvent {
            key_code,
            action: ButtonAction::Press,
            modifiers: 0,
        })));
    }
    assert_eq!(queue.drain_batch(2).len(), 2);
    let remaining = queue.drain_batch(usize::MAX);
    assert_eq!(remaining.len(), 3);
    assert!(matches!(
        remaining.first(),
        Some(NativeRuntimeCommand::Input(InputEvent::Keyboard(event)))
            if event.key_code == 0x32
    ));
}

fn key(key_code: u16, action: ButtonAction) -> InputEvent {
    InputEvent::Keyboard(KeyboardEvent {
        key_code,
        action,
        modifiers: 0,
    })
}

/// Everything the worker would send, one batch after the other, with the
/// milliseconds that it waits before each.
fn sent_batches(queue: &RuntimeCommandQueue) -> Vec<(u64, Vec<InputEvent>)> {
    let mut pace = super::TypingPace::default();
    let mut now = Instant::now();
    let batches = std::iter::from_fn(|| {
        let pause = queue.pause_before_text(&pace, now);
        now += pause;
        let batch = queue.drain_batch(128);
        for command in &batch {
            pace.sent(command, now);
        }
        let inputs = batch.into_iter().map(|command| match command {
            NativeRuntimeCommand::Input(input) => input,
            _ => panic!("unexpected command"),
        });
        let inputs: Vec<_> = inputs.collect();
        (!inputs.is_empty()).then_some((pause.as_millis() as u64, inputs))
    });
    batches.collect()
}

fn text(characters: &str) -> InputEvent {
    InputEvent::Text(characters.into())
}

#[test]
fn a_text_goes_out_one_character_at_a_time_after_the_keys_before_it() {
    use ButtonAction::{Press, Release};

    let queue = RuntimeCommandQueue::new();
    let releases = vec![key(0xa4, Release), key(0xa2, Release)];
    assert!(queue.push_text(releases.clone(), "\u{e4}\n\u{1f600}".into()));
    // Typed while the text is still on its way.
    assert!(queue.push_input(key(0x41, Press)));
    assert_eq!(
        sent_batches(&queue),
        [
            (0, releases),
            (20, vec![text("\u{e4}")]),
            (8, vec![key(0x0d, Press), key(0x0d, Release)]),
            (20, vec![text("\u{1f600}")]),
            (0, vec![key(0x41, Press)]),
        ]
    );
}

#[test]
fn a_text_keeps_its_distance_to_a_key_that_went_out_before_it_was_there() {
    let queue = RuntimeCommandQueue::new();
    let released = Instant::now();
    let mut pace = super::TypingPace::default();
    pace.sent(
        &NativeRuntimeCommand::Input(key(0xa2, ButtonAction::Release)),
        released,
    );
    let pause = |after| {
        let now = released + Duration::from_millis(after);
        queue.pause_before_text(&pace, now).as_millis()
    };
    assert_eq!(pause(5), 0);
    assert!(queue.push_text(Vec::new(), "a".into()));
    assert_eq!([5, 20, 500].map(pause), [15, 0, 0]);
}

fn moved(delta_x: i16) -> InputEvent {
    InputEvent::MouseMove {
        delta_x,
        delta_y: 0,
    }
}

fn button(action: ButtonAction) -> InputEvent {
    InputEvent::MouseButton {
        button: crate::input::MouseButton::Left,
        action,
    }
}

#[test]
fn the_pointer_and_controllers_overtake_a_text_and_the_keys_behind_it() {
    use ButtonAction::{Press, Release};

    let queue = RuntimeCommandQueue::new();
    let wheel = |amount| InputEvent::HighResScroll { amount };
    let stick = |x| InputEvent::Controller(controller(0, 0, x));
    let click = button(Press);
    assert!(queue.push_text(Vec::new(), "abc".into()));
    let mut sent = Vec::new();
    for later in [
        vec![moved(1), wheel(120), stick(9)],
        // Ctrl and the wheel belong together, but games look around while
        // someone types.
        vec![key(0xa2, Press), moved(2), wheel(240), stick(8), moved(3)],
        // The click must land where the pointer was.
        vec![key(0xa2, Release), click.clone(), moved(4), stick(7)],
    ] {
        for input in later {
            assert!(queue.push_input(input));
        }
        let batch = queue.drain_batch(128).into_iter().map(|command| {
            let NativeRuntimeCommand::Input(input) = command else {
                panic!("unexpected command");
            };
            input
        });
        sent.push(batch.collect::<Vec<_>>());
    }
    assert_eq!(
        sent,
        [
            vec![text("a"), moved(1), wheel(120), stick(9)],
            vec![text("b"), moved(2), stick(8)],
            // A wheel step belongs to its place just like a click.
            vec![text("c")],
        ]
    );
    let rest: Vec<_> = sent_batches(&queue).into_iter().map(|(_, b)| b).collect();
    assert_eq!(
        rest,
        [vec![
            key(0xa2, Press),
            wheel(240),
            moved(3),
            key(0xa2, Release),
            click,
            moved(4),
            stick(7)
        ]]
    );
}

#[test]
fn letting_go_of_the_mouse_keeps_a_text_and_what_was_done_behind_it() {
    use ButtonAction::Press;

    let mut runtime = idle_runtime(false);
    runtime.events = None;
    let queue = &runtime.commands;
    assert!(queue.push_text(Vec::new(), "ab".into()));
    assert!(queue.push_input(key(0x0d, Press)));
    runtime.release_input();
    let mut sent = Vec::new();
    while runtime.is_typing() || !queue.commands.lock().unwrap().is_empty() {
        sent.extend(
            queue
                .drain_batch(128)
                .into_iter()
                .map(|command| match command {
                    NativeRuntimeCommand::Input(input) => Some(input),
                    NativeRuntimeCommand::ReleaseInput {
                        include_controllers: false,
                    } => None,
                    _ => panic!("unexpected command"),
                }),
        );
    }
    // What was down before the text comes up at once. The key behind it was
    // released here before the host even knew it.
    let expected = [
        None,
        Some(text("a")),
        Some(text("b")),
        Some(key(0x0d, Press)),
        None,
    ];
    assert_eq!(sent, expected);
    assert!(
        !queue
            .text_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    // Without a text nothing may reach the host any more.
    assert!(queue.push_input(key(0x41, Press)));
    runtime.release_input();
    assert!(matches!(
        queue.drain_batch(128).as_slice(),
        [NativeRuntimeCommand::ReleaseInput { .. }]
    ));
}

#[test]
fn the_user_can_stop_a_text_but_not_lose_a_key_that_way() {
    let runtime = idle_runtime(false);
    assert!(!runtime.stop_typing());
    runtime.type_text(Vec::new(), "wrong".into()).unwrap();
    runtime.send_input(key(0x1b, ButtonAction::Press)).unwrap();
    runtime.commands.drain_batch(128);
    assert!(runtime.is_typing());
    assert!(runtime.stop_typing());
    assert!(!runtime.is_typing() && !runtime.stop_typing());
    assert_eq!(
        sent_batches(&runtime.commands),
        [(0, vec![key(0x1b, ButtonAction::Press)])]
    );
    // It was the user, so there is nothing to report.
    assert_eq!(runtime.try_recv(), None);
}

#[test]
fn losing_the_focus_drops_the_rest_of_a_text_and_says_so_once() {
    let runtime = idle_runtime(false);
    runtime.type_text(Vec::new(), "secret".into()).unwrap();
    assert_eq!(runtime.commands.drain_batch(128).len(), 1);
    assert_eq!(runtime.try_recv(), None);
    runtime.set_window_active(false);
    assert!(!runtime.is_typing());
    assert!(matches!(
        runtime.commands.drain_batch(128).as_slice(),
        [NativeRuntimeCommand::ReleaseInput { .. }]
    ));
    assert_eq!(runtime.try_recv(), Some(NativeRuntimeEvent::TextDropped));
    assert_eq!(runtime.try_recv(), None);
}

#[test]
fn geforce_experience_gets_a_text_in_one_piece() {
    let queue = RuntimeCommandQueue::new();
    queue
        .whole_text
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let release = key(0xa2, ButtonAction::Release);
    assert!(queue.push_text(vec![release.clone()], "two\nlines".into()));
    assert_eq!(
        sent_batches(&queue),
        [(0, vec![release, text("two\nlines")])]
    );
}

#[test]
fn a_text_without_room_for_its_releases_stays_here() {
    let queue = RuntimeCommandQueue::new();
    for _ in 1..super::INPUT_QUEUE_CAPACITY {
        assert!(queue.push_input(key(0x41, ButtonAction::Press)));
    }
    let release = key(0xa2, ButtonAction::Release);
    assert!(!queue.push_text(vec![release], "text".into()));
    let commands = queue.drain_batch(usize::MAX);
    assert_eq!(commands.len(), super::INPUT_QUEUE_CAPACITY - 1);
    queue.close();
    assert!(!queue.push_text(Vec::new(), "text".into()));
}

#[test]
fn reports_controller_capabilities_without_claiming_portable_support() {
    assert_eq!(
        unsupported_controller_capability(&NativeEvent::MotionEventState {
            controller_number: 1,
            motion_type: 2,
            report_rate_hz: 120,
        }),
        Some((1, ControllerCapability::Motion))
    );
    assert_eq!(
        unsupported_controller_capability(&NativeEvent::ControllerLed {
            controller_number: 2,
            red: 1,
            green: 2,
            blue: 3,
        }),
        Some((2, ControllerCapability::Led))
    );
    assert_eq!(
        unsupported_controller_capability(&NativeEvent::AdaptiveTriggers {
            controller_number: 3,
            event_flags: 0,
            type_left: 1,
            type_right: 2,
            left: [0; 10],
            right: [0; 10],
        }),
        Some((3, ControllerCapability::AdaptiveTriggers))
    );
    assert_eq!(
        unsupported_controller_capability(&NativeEvent::ConnectionStarted),
        None
    );
}

#[test]
fn repeated_requests_for_a_missing_feature_are_reported_once() {
    let queue = RuntimeCommandQueue::new();
    let (events, receiver) = std::sync::mpsc::sync_channel(8);
    let led = |controller_number, red| NativeEvent::ControllerLed {
        controller_number,
        red,
        green: 0,
        blue: 0,
    };
    for event in [led(0, 1), led(0, 2), led(1, 3), led(0, 4)] {
        assert!(!super::forward_core_event(&queue, &events, event));
    }
    drop(events);
    let reported = |controller_number| NativeRuntimeEvent::ControllerCapabilityUnavailable {
        controller_number,
        capability: ControllerCapability::Led,
    };
    assert_eq!(
        receiver.iter().collect::<Vec<_>>(),
        [reported(0), reported(1)]
    );
}

#[cfg(feature = "gamepad-input")]
#[test]
fn rumble_bypasses_the_player_and_shortcuts_reach_it() {
    let mut runtime = idle_runtime(false);
    let (events, receiver) = std::sync::mpsc::sync_channel(1);
    runtime.events = Some(receiver);
    let rumble = NativeEvent::Rumble {
        controller_number: 0,
        low_frequency: 1,
        high_frequency: 2,
    };
    assert!(!super::forward_core_event(
        &runtime.commands,
        &events,
        rumble
    ));
    assert!(runtime.try_recv().is_none());
    runtime
        .commands
        .request_shortcut(super::ControllerShortcut::Disconnect);
    assert_eq!(
        runtime.try_recv(),
        Some(NativeRuntimeEvent::ControllerShortcut(
            super::ControllerShortcut::Disconnect
        ))
    );
    assert!(runtime.try_recv().is_none());
}

#[test]
fn controller_capability_labels_are_stable() {
    assert_eq!(ControllerCapability::Motion.label(), "motion sensors");
    assert_eq!(ControllerCapability::Led.label(), "controller LEDs");
    assert_eq!(
        ControllerCapability::AdaptiveTriggers.label(),
        "adaptive triggers"
    );
}

#[test]
fn runtime_does_not_retain_raw_media_payloads() {
    assert!(!should_forward_core_event(&NativeEvent::VideoFrame {
        frame_number: 1,
        frame_type: 1,
        frame_host_processing_latency: 0,
        received_at: Instant::now(),
        rtp_timestamp: 0,
        presentation_time_us: 0,
        hdr: false,
        colorspace: 0,
        data: vec![1, 2, 3],
    }));
    assert!(!should_forward_core_event(&NativeEvent::AudioSamples(
        vec![1, 2, 3]
    )));
    assert!(should_forward_core_event(&NativeEvent::AudioConfig {
        audio_configuration: 2,
        sample_rate: 48_000,
        channel_count: 2,
        streams: 1,
        coupled_streams: 1,
        samples_per_frame: 960,
        mapping: [0, 1, 0, 0, 0, 0, 0, 0],
    }));
}

#[test]
fn decoder_availability_matches_compiled_features() {
    assert_eq!(decoder_unavailable_reason().is_none(), cfg!(video_player));
}

#[cfg(video_player)]
#[test]
fn decoder_startup_rejects_an_unresolved_media_negotiation() {
    assert!(super::VideoDecoder::new(None).is_err());
}

#[cfg(feature = "gamepad-input")]
use super::{announce_persistent_gamepad, battery_info, button_flag};

#[cfg(feature = "gamepad-input")]
#[test]
fn background_gamepad_preference_controls_forwarding() {
    for preference in [false, true] {
        let mut runtime = idle_runtime(false);
        runtime.commands = RuntimeCommandQueue::for_stream(super::InputStart::Direct, preference);
        assert!(runtime.commands.gamepad_sender().enabled());
        runtime.set_window_active(false);
        assert_eq!(runtime.commands.gamepad_sender().enabled(), preference);
    }
}

#[cfg(feature = "gamepad-input")]
#[test]
fn swaps_face_button_flags_for_nintendo_layout() {
    assert_eq!(button_flag(gilrs::Button::South, false), Some(0x1000));
    assert_eq!(button_flag(gilrs::Button::South, true), Some(0x2000));
    assert_eq!(button_flag(gilrs::Button::West, true), Some(0x8000));
}

#[cfg(feature = "gamepad-input")]
#[test]
fn maps_gamepad_power_states_to_host_battery_states() {
    assert_eq!(battery_info(gilrs::PowerInfo::Wired), (0x01, 0xff));
    assert_eq!(battery_info(gilrs::PowerInfo::Charging(42)), (0x03, 42));
    assert_eq!(battery_info(gilrs::PowerInfo::Charged), (0x05, 100));
}

#[cfg(feature = "gamepad-input")]
#[test]
fn persistent_gamepad_announces_controller_zero() {
    let sender = RuntimeCommandQueue::new();
    announce_persistent_gamepad(&sender.gamepad_sender(), 1);
    let events = sender.drain_batch(usize::MAX);
    assert!(matches!(
        events.first(),
        Some(NativeRuntimeCommand::Input(crate::input::InputEvent::ControllerArrival(
            arrival
        ))) if arrival.controller_number == 0 && arrival.active_gamepad_mask == 1
    ));
    assert!(matches!(
        events.get(1),
        Some(NativeRuntimeCommand::Input(crate::input::InputEvent::ControllerBattery(
            battery
        ))) if battery.controller_number == 0
    ));
    assert!(matches!(
        events.get(2),
        Some(NativeRuntimeCommand::Input(crate::input::InputEvent::Controller(
            controller
        ))) if controller.controller_number == 0 && controller.active_gamepad_mask == 1
    ));
}
