use std::sync::Mutex;

use super::{callbacks::*, slots::event_channels, *};

#[test]
fn key_codes_are_marked_as_us_positions_on_the_wire() {
    assert_eq!(wire_key_code(0x41) as u16, 0x8041);
    assert_eq!(wire_key_code(0xe2) as u16, 0x80e2);
}

pub(super) static EVENT_CALLBACK_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn empty_unit() -> ffi::DecodeUnit {
    // SAFETY: its fields are numbers, a flag and pointers, for which zero is
    // a valid value.
    unsafe { std::mem::zeroed() }
}

/// A host with every codec. Nothing listens there.
#[cfg(video_player)]
pub(super) fn parameters(
    settings: crate::protocol::StreamSettings,
) -> NativeSessionParameters<'static> {
    NativeSessionParameters {
        host: "127.0.0.1",
        app_version: "7.1.431.1",
        gfe_version: "3.23.0.74",
        rtsp_session_url: "rtsp://127.0.0.1:48021",
        settings: crate::protocol::StreamSettings {
            // The GPU of the computer running this test can change the
            // automatic codec.
            hardware_acceleration: false,
            ..settings
        },
        server_codecs: 0x10101,
        remote_input_key: [0x80; 16],
        remote_input_iv: [0xab; 16],
    }
}

fn install_test_sender(sender: mpsc::SyncSender<NativeEvent>) {
    let (wake_sender, _wake_receiver) = mpsc::sync_channel(1);
    *event_channels::<0>().lock().expect("event sender lock") = Some(EventChannels {
        critical: sender.clone(),
        control: sender.clone(),
        video: sender.clone(),
        video_overflows: Arc::default(),
        audio: sender,
        wake: wake_sender,
    });
}

#[test]
fn copies_decode_unit_buffer_chain_and_metadata() {
    let first_data = b"abc".to_vec();
    let second_data = b"defg".to_vec();
    let second = Box::new(ffi::ListEntry {
        next: std::ptr::null_mut(),
        data: second_data.as_ptr() as *mut c_char,
        length: second_data.len() as c_int,
        buffer_type: 0,
    });
    let first = Box::new(ffi::ListEntry {
        next: (&*second) as *const _ as *mut _,
        data: first_data.as_ptr() as *mut c_char,
        length: first_data.len() as c_int,
        buffer_type: 1,
    });
    let unit = ffi::DecodeUnit {
        frame_number: 7,
        frame_type: 1,
        frame_host_processing_latency: 0,
        receive_time_us: 10,
        enqueue_time_us: 20,
        presentation_time_us: 30,
        rtp_timestamp: 40,
        full_length: 7,
        buffer_list: (&*first) as *const _ as *mut _,
        hdr_active: true,
        colorspace: 2,
    };

    let event = copy_decode_unit(&unit).expect("valid decode unit");
    let NativeEvent::VideoFrame { received_at, .. } = event else {
        panic!("expected a video frame");
    };
    assert_eq!(
        event,
        NativeEvent::VideoFrame {
            frame_number: 7,
            frame_type: 1,
            frame_host_processing_latency: 0,
            received_at,
            rtp_timestamp: 40,
            presentation_time_us: 30,
            hdr: true,
            colorspace: 2,
            data: b"abcdefg".to_vec(),
        }
    );
}

#[test]
fn the_receive_time_moves_from_the_clock_of_the_core_to_ours() {
    let now = Instant::now() + Duration::from_secs(60);
    for (receive_time_us, enqueue_time_us, waited_us) in [
        (7_000_000, 7_004_500, 4_500),
        (7_000_000, 7_000_000, 0),
        // Never report a frame from the future.
        (7_000_001, 7_000_000, 0),
    ] {
        let unit = ffi::DecodeUnit {
            receive_time_us,
            enqueue_time_us,
            ..empty_unit()
        };
        assert_eq!(
            now - received_at(now, &unit),
            Duration::from_micros(waited_us)
        );
    }
}

#[test]
fn rejects_decode_units_larger_than_safety_limit() {
    let unit = ffi::DecodeUnit {
        full_length: (MAX_FRAME_BYTES + 1) as c_int,
        ..empty_unit()
    };
    assert!(copy_decode_unit(&unit).is_none());
}

#[test]
fn rejects_decode_units_with_inconsistent_buffer_lengths() {
    let bytes = b"abc".to_vec();
    let entry = Box::new(ffi::ListEntry {
        next: std::ptr::null_mut(),
        data: bytes.as_ptr() as *mut c_char,
        length: bytes.len() as c_int,
        buffer_type: 0,
    });
    let unit = ffi::DecodeUnit {
        full_length: (bytes.len() + 1) as c_int,
        buffer_list: (&*entry) as *const _ as *mut _,
        ..empty_unit()
    };
    assert!(copy_decode_unit(&unit).is_none());
}

#[test]
fn forwards_host_controller_capability_requests() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let (sender, receiver) = mpsc::sync_channel(3);
    install_test_sender(sender);
    let mut left = [1_u8; 10];
    let mut right = [2_u8; 10];
    // SAFETY: both trigger effects have the ten bytes the callback reads.
    unsafe {
        set_motion_event_state::<0>(2, 3, 120);
        set_controller_led::<0>(2, 8, 16, 32);
        set_adaptive_triggers::<0>(2, 0x0c, 1, 2, left.as_mut_ptr(), right.as_mut_ptr());
    }
    *event_channels::<0>().lock().expect("event sender lock") = None;

    assert_eq!(
        receiver.recv().expect("motion event"),
        NativeEvent::MotionEventState {
            controller_number: 2,
            motion_type: 3,
            report_rate_hz: 120,
        }
    );
    assert_eq!(
        receiver.recv().expect("LED event"),
        NativeEvent::ControllerLed {
            controller_number: 2,
            red: 8,
            green: 16,
            blue: 32,
        }
    );
    assert_eq!(
        receiver.recv().expect("trigger event"),
        NativeEvent::AdaptiveTriggers {
            controller_number: 2,
            event_flags: 0x0c,
            type_left: 1,
            type_right: 2,
            left: [1; 10],
            right: [2; 10],
        }
    );
}

#[test]
fn body_and_trigger_rumble_stay_separate() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let (sender, receiver) = mpsc::sync_channel(2);
    install_test_sender(sender);
    // SAFETY: these callbacks take plain values.
    unsafe {
        rumble::<0>(1, 10, 20);
        rumble_triggers::<0>(1, 30, 40);
    }
    *event_channels::<0>().lock().expect("event sender lock") = None;
    assert_eq!(
        receiver.iter().collect::<Vec<_>>(),
        [
            NativeEvent::Rumble {
                controller_number: 1,
                low_frequency: 10,
                high_frequency: 20,
            },
            NativeEvent::TriggerRumble {
                controller_number: 1,
                left: 30,
                right: 40,
            },
        ]
    );
}

#[test]
fn input_an_older_host_cannot_take_is_no_failure() {
    assert_eq!(input_was_sent(0).ok(), Some(true));
    assert_eq!(input_was_sent(ffi::LI_ERR_UNSUPPORTED).ok(), Some(false));
    assert!(matches!(
        input_was_sent(-1),
        Err(NativeSessionError::InputFailed(-1))
    ));
}

#[test]
fn direct_submit_publishes_valid_decode_units() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let bytes = b"direct-frame".to_vec();
    let entry = Box::new(ffi::ListEntry {
        next: std::ptr::null_mut(),
        data: bytes.as_ptr() as *mut c_char,
        length: bytes.len() as c_int,
        buffer_type: 0,
    });
    let mut unit = ffi::DecodeUnit {
        frame_number: 11,
        frame_type: 1,
        full_length: bytes.len() as c_int,
        buffer_list: (&*entry) as *const _ as *mut _,
        ..empty_unit()
    };
    let (sender, receiver) = mpsc::sync_channel(1);
    install_test_sender(sender);
    // SAFETY: the unit and its only entry live until the end of this test.
    let mut submit = || unsafe { submit_decode_unit::<0>(&mut unit) };
    let status = submit();
    let overflow = submit();
    assert_eq!(status, ffi::DR_OK);
    assert_eq!(overflow, ffi::DR_NEED_IDR);
    let NativeEvent::VideoFrame { data, .. } = receiver.recv().expect("video event") else {
        panic!("expected a video frame event");
    };
    assert_eq!(data, bytes);
    drop(receiver);
    let shutdown_status = submit();
    *event_channels::<0>().lock().expect("event sender lock") = None;
    assert_eq!(
        shutdown_status,
        ffi::DR_OK,
        "do not request keyframes during teardown"
    );
}

#[test]
#[cfg(feature = "audio-output")]
fn audio_worker_gets_layout_before_samples_without_starving_input() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let (control, rx) = mpsc::sync_channel(1);
    let (audio, audio_rx) = mpsc::sync_channel(2);
    let (wake, wake_rx) = mpsc::sync_channel(1);
    *event_channels::<0>().lock().unwrap() = Some(EventChannels {
        critical: control.clone(),
        control,
        video: mpsc::sync_channel(1).0,
        video_overflows: Arc::default(),
        audio,
        wake,
    });
    let mut events = NativeEventReceiver {
        critical: mpsc::sync_channel(1).1,
        control: rx,
        video: None,
        audio: Some(audio_rx),
        wake: wake_rx,
    };
    let sound = events.take_audio();
    let status = publish::<0>(NativeEvent::Status(3));
    let layout = publish::<0>(NativeEvent::AudioConfig {
        audio_configuration: 0,
        sample_rate: 48000,
        channel_count: 2,
        streams: 1,
        coupled_streams: 1,
        samples_per_frame: 240,
        mapping: [0; 8],
    });
    let packet = publish::<0>(NativeEvent::AudioSamples(vec![1]));
    *event_channels::<0>().lock().unwrap() = None;
    drop(_test_guard);
    assert!(status && layout && packet);
    assert_eq!(events.pending_event(), Some(NativeEvent::Status(3)));
    assert_eq!(events.pending_event(), None);
    assert!(matches!(
        sound.try_recv(),
        Ok(NativeEvent::AudioConfig { .. })
    ));
    assert_eq!(sound.try_recv(), Ok(NativeEvent::AudioSamples(vec![1])));
}

#[test]
fn audio_callback_requires_a_delivered_configuration() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let (sender, events) = mpsc::sync_channel(1);
    install_test_sender(sender);
    let config = ffi::OpusMultistreamConfiguration {
        sample_rate: 48000,
        channel_count: 2,
        streams: 1,
        coupled_streams: 1,
        samples_per_frame: 240,
        mapping: [0, 1, 0, 0, 0, 0, 0, 0],
    };
    // SAFETY: the configuration outlives every call.
    let initialize = || unsafe { init_audio_renderer::<0>(0, &config, std::ptr::null_mut(), 0) };
    let first = initialize();
    let saturated = initialize();
    let received = events.try_recv();
    drop(events);
    let closed = initialize();
    *event_channels::<0>().lock().unwrap() = None;
    drop(_test_guard);
    assert_eq!(first, 0);
    assert!(matches!(
        received,
        Ok(NativeEvent::AudioConfig {
            channel_count: 2,
            ..
        })
    ));
    assert_ne!(saturated, 0);
    assert_ne!(closed, 0);
}

#[test]
fn media_backpressure_preserves_control_events() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let (control_sender, control_receiver) = mpsc::sync_channel(1);
    let (critical_sender, critical_receiver) = mpsc::sync_channel(1);
    let (video_sender, video_receiver) = mpsc::sync_channel(1);
    let (audio_sender, audio_receiver) = mpsc::sync_channel(1);
    let (wake_sender, wake_receiver) = mpsc::sync_channel(1);
    let overflows = Arc::new(AtomicU64::new(0));
    *event_channels::<0>().lock().expect("event sender lock") = Some(EventChannels {
        critical: critical_sender,
        control: control_sender,
        video: video_sender,
        video_overflows: overflows.clone(),
        audio: audio_sender,
        wake: wake_sender,
    });

    let frame = |value| NativeEvent::VideoFrame {
        frame_number: value,
        frame_type: 1,
        frame_host_processing_latency: 0,
        received_at: Instant::now(),
        rtp_timestamp: 0,
        presentation_time_us: value as u64,
        hdr: false,
        colorspace: 0,
        data: vec![value as u8],
    };
    assert!(publish::<0>(frame(1)));
    assert_eq!(overflows.load(Ordering::Relaxed), 0);
    assert!(!publish::<0>(frame(2)));
    assert_eq!(overflows.load(Ordering::Relaxed), 1);
    assert!(publish::<0>(NativeEvent::AudioSamples(vec![1])));
    assert!(publish::<0>(NativeEvent::Status(17)));
    assert!(publish::<0>(NativeEvent::ConnectionTerminated(9)));

    let receiver = NativeEventReceiver {
        critical: critical_receiver,
        control: control_receiver,
        video: Some(VideoQueue {
            units: video_receiver,
            overflows,
        }),
        audio: Some(audio_receiver),
        wake: wake_receiver,
    };
    assert_eq!(
        receiver.pending_event(),
        Some(NativeEvent::ConnectionTerminated(9))
    );
    assert_eq!(receiver.pending_event(), Some(NativeEvent::Status(17)));
    assert_eq!(
        receiver.pending_event(),
        Some(NativeEvent::AudioSamples(vec![1]))
    );
    assert!(matches!(
        receiver.pending_event(),
        Some(NativeEvent::VideoFrame {
            frame_number: 1,
            ..
        })
    ));
    *event_channels::<0>().lock().expect("event sender lock") = None;
}

#[test]
fn command_wakeups_only_interrupt_the_worker_receive_path() {
    let (wake, signals) = mpsc::sync_channel(1);
    let receiver = NativeEventReceiver {
        critical: mpsc::sync_channel(1).1,
        control: mpsc::sync_channel(1).1,
        video: None,
        audio: Some(mpsc::sync_channel(1).1),
        wake: signals,
    };
    wake.try_send(()).unwrap();
    assert_eq!(
        receiver.recv_for_worker(Duration::from_millis(50)),
        Ok(None)
    );
    assert_eq!(
        receiver.recv_for_worker(Duration::from_millis(1)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
}

#[test]
fn startup_errors_preserve_the_failed_stage_and_transport_code() {
    let (sender, receiver) = mpsc::sync_channel(2);
    sender
        .try_send(NativeEvent::StageFailed {
            stage: 4,
            error: -53,
        })
        .unwrap();
    let failure = startup_error(&ffi::CORES[0], -1, &receiver, 0).to_string();
    assert!(failure.contains("RTSP handshake"));
    assert!(failure.contains("-53"));
    sender
        .try_send(NativeEvent::StageFailed {
            stage: 99,
            error: -1,
        })
        .unwrap();
    assert!(matches!(
        startup_error(&ffi::CORES[0], -2, &receiver, 0),
        NativeSessionError::StartFailed(-2)
    ));
}

/// Stopping can already be the consequence of a panic. A second one that got
/// out of it would end the program.
#[test]
#[cfg(feature = "software-video")]
fn a_panic_while_releasing_input_does_not_get_out_of_a_stop() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let mut session =
        NativeSession::new(parameters(Default::default()), next_connection_id()).unwrap();
    session.core = CoreLease::acquire();
    // Whoever looks for held keys from now on panics.
    std::mem::forget(session.held_inputs.borrow_mut());
    assert!(session.stop().is_ok());
    assert!(session.core.is_none());
}

#[test]
#[cfg(feature = "software-video")]
fn session_allows_low_latency_and_high_quality_audio_for_every_layout() {
    use crate::protocol::{AudioConfiguration, StreamSettings};
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let callbacks = CoreLease::acquire().unwrap().callbacks();
    for (audio, expected_layout) in [
        (AudioConfiguration::Stereo, ffi::AUDIO_CONFIGURATION_STEREO),
        (
            AudioConfiguration::Surround51,
            ffi::AUDIO_CONFIGURATION_51_SURROUND,
        ),
        (
            AudioConfiguration::Surround71,
            ffi::AUDIO_CONFIGURATION_71_SURROUND,
        ),
    ] {
        let settings = StreamSettings {
            audio,
            ..Default::default()
        };
        let session = NativeSession::new(parameters(settings), next_connection_id()).unwrap();
        assert_eq!(
            session.stream_config.supported_video_formats,
            ffi::VIDEO_FORMAT_H264
        );
        assert_eq!(
            session.stream_config.remote_input_aes_key.map(|b| b as u8),
            [0x80; 16]
        );
        assert_eq!(
            session.stream_config.remote_input_aes_iv.map(|b| b as u8),
            [0xab; 16]
        );
        assert!(callbacks.listener.rumble.is_some());
        assert!(callbacks.listener.rumble_triggers.is_some());
        assert_eq!(session.stream_config.audio_configuration, expected_layout);
        let capabilities = callbacks.audio.capabilities;
        assert_ne!(
            capabilities & ffi::CAPABILITY_SUPPORTS_ARBITRARY_AUDIO_DURATION,
            0
        );
    }
}

#[test]
fn missing_audio_packets_reach_the_decoder_for_concealment() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let (sender, receiver) = mpsc::sync_channel(2);
    install_test_sender(sender);
    // SAFETY: the callback accepts null for a missing packet.
    unsafe {
        decode_audio_sample::<0>(std::ptr::null_mut(), 0);
        decode_audio_sample::<0>(std::ptr::null_mut(), 1);
    }
    *event_channels::<0>().lock().expect("event sender lock") = None;
    assert_eq!(
        receiver.into_iter().collect::<Vec<_>>(),
        vec![NativeEvent::AudioSamples(vec![])]
    );
}

#[test]
fn lost_and_rejected_audio_packets_are_counted_per_connection() {
    let _test_guard = EVENT_CALLBACK_TEST_LOCK.lock().expect("event test lock");
    let core = CoreLease::acquire().unwrap();
    let deliver = core.callbacks().audio.decode_and_play_sample.unwrap();
    let mut packet = [1; 4];
    let mut send = |count| {
        for _ in 0..count {
            // SAFETY: the packet has four bytes.
            unsafe { deliver(packet.as_mut_ptr(), 4) };
        }
    };
    let (_wake, _receiver) = core.subscribe();
    assert_eq!(core.audio_delivery(), (0, 0));
    send(AUDIO_QUEUE_CAPACITY - 1);
    // SAFETY: the callback accepts null for a missing packet.
    unsafe { deliver(std::ptr::null_mut(), 0) };
    assert_eq!(core.audio_delivery(), (1, 0));
    send(3);
    assert_eq!(core.audio_delivery(), (1, 3));
    let _channels = core.subscribe();
    assert_eq!(core.audio_delivery(), (0, 0));
}
