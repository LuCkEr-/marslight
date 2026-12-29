use super::*;

#[test]
fn a_move_while_muted_starts_at_the_new_speaker_on_unmute() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    queue.enqueue(&[0.5; 60]);
    let mut output = [0.0f32; 20];
    queue.set_position(AudioPosition::Left);
    device.render(&mut output);
    assert_eq!(output[..2], [0.5, 0.]);
    queue.set_muted(true);
    queue.set_position(AudioPosition::Right);
    device.render(&mut output);
    assert_eq!(output[8..], [0.; 12], "faded out within five frames");
    queue.set_muted(false);
    device.render(&mut output);
    assert!(output.as_chunks::<2>().0.iter().all(|frame| frame[0] == 0.));
    assert_eq!(output[8..10], [0., 0.5]);
    assert_eq!(queue.stats().rendered_frames, 30);
    assert_eq!(queue.stats().audible_frames, 24);
}

#[test]
fn a_move_after_underrun_does_not_restart_the_old_crossfade() {
    for remaining in [0, 2] {
        let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
        let mut device = PlaybackRenderer::new(queue.clone());
        queue.enqueue(&[0.5; 40]);
        queue.set_position(AudioPosition::Left);
        let mut output = [0.0f32; 20];
        device.render(&mut output);
        device.render(&mut output);
        queue.set_position(AudioPosition::Right);
        queue.enqueue(&[0.5; 4][..2 * remaining]);
        device.render(&mut output);
        assert_eq!(queue.stats().underrun_frames, (10 - remaining) as u64);
        queue.enqueue(&[0.25; 30]);
        device.render(&mut output);
        assert!(output.as_chunks::<2>().0.iter().all(|frame| frame[0] == 0.));
        assert_eq!(output[8..10], [0., 0.25]);
    }
}

#[test]
fn a_zero_length_callback_preserves_an_active_crossfade() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    queue.enqueue(&[0.5; 20]);
    queue.set_position(AudioPosition::Left);
    let mut output = [0.0f32; 2];
    device.render(&mut output);
    queue.set_position(AudioPosition::Right);
    device.render(&mut output);
    let previous = output[0];
    device.render::<f32>(&mut []);
    device.render(&mut output);
    assert!(output[0] > 0. && output[0] < previous);
}

#[test]
fn screen_audio_moves_queued_frames_without_buffering_or_changing_another_player() {
    let a = Arc::new(PlaybackBuffer::new(48_000, 2));
    let b = Arc::new(PlaybackBuffer::new(48_000, 2));
    let mut left = PlaybackRenderer::new(a.clone());
    let mut right = PlaybackRenderer::new(b.clone());
    let tone = [0.25, 0.75].repeat(4 * 480);
    let mut output = [0.; 960];
    // The device opens before host negotiation. Silent prefill must not leak
    // any of the first frame onto the opposite speaker.
    left.render(&mut output);
    a.enqueue(&tone);
    b.enqueue(&tone);
    a.set_position(AudioPosition::Left);
    b.set_position(AudioPosition::Right);
    left.render(&mut output);
    assert!(output.as_chunks::<2>().0.iter().all(|s| *s == [0.5, 0.]));
    a.set_position(AudioPosition::Right);
    left.render(&mut output);
    assert_eq!(&output[958..], &[0., 0.5]);
    a.set_position(AudioPosition::Direct);
    left.render(&mut output);
    assert_eq!(&output[958..], &[0.25, 0.75]);
    right.render(&mut output);
    assert!(output.as_chunks::<2>().0.iter().all(|s| *s == [0., 0.5]));
    a.set_muted(true);
    left.render(&mut output);
    assert!(output[480..].iter().all(|v| *v == 0.));
    assert_eq!(a.stats().rendered_frames, 1920);
    assert_eq!(a.stats().audible_frames, 1440 + 239);
    assert_eq!(a.stats().underrun_frames, 0);
    assert_eq!(a.stats().dropped_frames, 0);
}

#[test]
#[cfg(target_os = "linux")]
fn prefers_direct_pulse_for_latency_control_and_retries_alsa_on_failure() {
    use cpal::HostId::{Alsa, PulseAudio};
    for (available, failure, expected) in [
        (true, false, vec![PulseAudio]),
        (true, true, vec![PulseAudio, Alsa]),
        (false, false, vec![Alsa]),
    ] {
        let mut attempted = Vec::new();
        let (_, chosen) = linux_output(available, |host| {
            attempted.push(host);
            if host == PulseAudio && failure {
                Err(AudioOutputError::NoDevice)
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempted, expected);
        assert_eq!(chosen, *expected.last().unwrap());
        assert_eq!(alsa_speaker_order(chosen), chosen == Alsa);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_failed_desktop_server_does_not_hide_the_alsa_error() {
    let error = linux_output::<()>(true, |host| {
        Err(AudioOutputError::Stream(format!("{host:?} unavailable")))
    })
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("PulseAudio") && error.contains("Alsa"),
        "{error}"
    );
}

#[test]
fn rendered_audio_and_padded_silence_are_counted_in_device_frames() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut output = [1.0f32; 25];
    device.render(&mut output);
    assert_eq!(output, [0.0; 25]);
    assert_eq!(
        queue.stats().underrun_frames,
        0,
        "pre-roll is not an underrun"
    );

    let mut pcm = [0.0f32; 34];
    pcm[0] = 0.125;
    pcm[1] = -0.5;
    pcm[17] = 0.25;
    queue.enqueue(&pcm);
    device.render(&mut output);
    assert_eq!(output[..24], pcm[..24]);
    assert_eq!(output[24], 0.);
    assert_eq!(queue.stats().queued_frames, 5);
    assert_eq!(queue.stats().underrun_frames, 0);
    device.render(&mut output);
    assert_eq!(output, [0.; 25]);
    let stats = queue.stats();
    assert_eq!(stats.rendered_frames, 17);
    assert_eq!(stats.audible_frames, 2);
    assert_eq!(stats.underrun_frames, 7);
    assert_eq!(stats.queued_frames, 0);
    assert_eq!((stats.sample_rate, stats.channels), (1_000, 2));
}

#[test]
fn muting_a_stream_silences_queued_audio_without_affecting_other_players() {
    let first = Arc::new(PlaybackBuffer::new(1_000, 2));
    let second = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut muted = PlaybackRenderer::new(first.clone());
    let mut live = PlaybackRenderer::new(second.clone());
    first.enqueue(&[0.5; 30]);
    second.enqueue(&[0.5; 30]);
    first.set_muted(true);
    let mut output = [0u16; 20];
    muted.render(&mut output);
    assert_eq!(output, [32768; 20]);
    assert_eq!(
        first.stats(),
        AudioPlaybackStats {
            rendered_frames: 10,
            queued_frames: 5,
            sample_rate: 1_000,
            channels: 2,
            ..Default::default()
        }
    );
    live.render(&mut output);
    assert!(output.iter().all(|&sample| sample > 32768));
    assert_eq!(second.stats().audible_frames, 10);
}

#[test]
fn mute_keeps_pace_and_unmute_plays_the_next_packet_without_preroll() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 6));
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut output = [1.0f32; 60];
    queue.set_muted(true);
    for _ in 0..20 {
        queue.enqueue(&[0.5; 60]);
        device.render(&mut output);
        assert_eq!(output, [0.; 60]);
    }
    assert_eq!(queue.stats().queued_frames, 0);
    queue.set_muted(false);
    // Five frames are less than the startup threshold.
    queue.enqueue(&[-0.25; 30]);
    device.render(&mut output[..30]);
    assert!(output[0] < 0. && output[0] > -0.25, "fades in");
    assert_eq!(output[24..30], [-0.25; 6]);
    let stats = queue.stats();
    assert_eq!(stats.rendered_frames, 205);
    assert_eq!(stats.audible_frames, 5);
    assert_eq!(stats.dropped_frames, 0);
    assert_eq!(stats.underrun_frames, 0);
}

#[test]
fn a_short_muted_sound_cannot_wait_in_preroll_until_unmute() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    queue.set_muted(true);
    queue.enqueue(&[0.5; 10]);
    let mut output = [1.0f32; 10];
    device.render(&mut output);
    assert_eq!(output, [0.; 10]);
    assert_eq!(queue.stats().rendered_frames, 5);
    queue.set_muted(false);
    queue.enqueue(&[-0.25; 10]);
    device.render(&mut output);
    assert!(output.iter().all(|sample| *sample < 0.));
    assert_eq!(output[8..], [-0.25; 2]);
}

#[test]
fn mute_counts_only_missing_frames_as_underruns() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    queue.enqueue(&[0.25; 20]);
    queue.set_muted(true);
    let mut output = [1i16; 25];
    device.render(&mut output);
    assert_eq!(output, [0; 25]);
    let stats = queue.stats();
    assert_eq!(stats.rendered_frames, 10);
    assert_eq!(stats.audible_frames, 0);
    assert_eq!(stats.underrun_frames, 2);
}

#[test]
fn queue_overflow_discards_the_oldest_whole_frames() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    queue.enqueue(&[0.1; 150]);
    queue.enqueue(&[0.5; 20]);
    let mut out = [0.0f32; 160];
    for period in out.as_chunks_mut::<20>().0 {
        device.render(period);
    }
    assert_eq!(queue.stats().dropped_frames, 5);
    assert_eq!(&out[..140], &[0.1; 140]);
    assert_eq!(&out[140..], &[0.5; 20]);
    assert_eq!(queue.stats().rendered_frames, 80);
    // While playing, the cut is crossfaded over a few frames instead.
    queue.enqueue(&[[0.5; 20], [-0.5; 20]].concat());
    queue.enqueue(&[-0.5; 160]);
    device.render(&mut out[..20]);
    let stats = queue.stats();
    assert_eq!((stats.dropped_frames, stats.queued_frames), (25, 70));
    assert!(out[0] > 0. && out[0] < 0.5 && out[2] < out[0]);
    assert_eq!(out[6..20], [-0.5; 14]);
}

#[test]
fn a_long_mute_cannot_build_up_delay_when_the_host_clock_runs_fast() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    queue.set_muted(true);
    let mut out = [1.0f32; 20];
    for _ in 0..200 {
        queue.enqueue(&[0.5; 22]);
        device.render(&mut out);
        assert_eq!(out, [0.; 20]);
        assert!(queue.stats().queued_frames <= 80);
    }
}

#[test]
fn delay_from_a_stall_during_a_mute_is_gone_soon_after() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut out = [1.0f32; 20];
    queue.set_muted(true);
    let mut run = |callbacks, packets| {
        for _ in 0..callbacks {
            for _ in 0..packets {
                queue.enqueue(&[0.5; 10]);
            }
            device.render(&mut out);
            assert_eq!(out, [0.; 20]);
        }
        queue.stats()
    };
    run(100, 2);
    run(7, 0);
    assert_eq!(run(1, 16).queued_frames, 70);
    let stats = run(250, 2);
    assert_eq!(stats.queued_frames, 10, "two packets");
    assert_eq!(stats.dropped_frames, 0, "not a sign of trouble");
}

#[test]
fn a_callback_for_one_frame_takes_exactly_one_from_the_queue() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut out = [0.0f32; 20];
    queue.enqueue(&[0.5; 30]);
    device.render(&mut out);
    // Less than a packet is left now, so the sound should be stretched.
    device.render(&mut out[..6]);
    for left in [1, 0] {
        device.render(&mut out[..2]);
        assert_eq!(out[..2], [0.5; 2]);
        assert_eq!(queue.stats().queued_frames, left);
    }
    queue.enqueue(&[0.25; 40]);
    device.render(&mut out);
    device.render(&mut out);
    assert_eq!(out[18..], [0.25; 2]);
}

#[test]
fn a_short_sound_survives_while_the_delay_after_a_stall_is_worked_off() {
    // A click of three milliseconds every tenth of a second.
    let click = |frame: usize| if frame % 4_800 < 144 { 0.5 } else { 0. };
    let count = |pcm: &[f32]| {
        let quiet = |pcm: &[f32]| pcm.iter().all(|v| *v < 0.1);
        pcm.windows(49)
            .filter(|pcm| quiet(&pcm[..48]) && pcm[48] >= 0.1)
            .count()
    };
    for shift in 0..24 {
        let queue = Arc::new(PlaybackBuffer::new(48_000, 1));
        let mut device = PlaybackRenderer::new(queue.clone());
        let mut frame = shift * 200;
        let mut sent = Vec::new();
        let mut heard = Vec::new();
        let mut output = [0.0f32; 480];
        for period in 0..350 {
            // The first period brings a backlog of 60 ms.
            for _ in 0..if period == 0 { 14 } else { 2 } {
                let pcm: Vec<f32> = (frame..frame + 240).map(click).collect();
                frame += 240;
                queue.enqueue(&pcm);
                sent.extend(pcm);
            }
            device.render(&mut output);
            heard.extend_from_slice(&output);
        }
        let queued = queue.stats().queued_frames as usize;
        assert!(queued <= 720, "the delay is gone");
        assert_eq!(
            count(&heard),
            count(&sent[..sent.len() - queued]),
            "shift {shift}"
        );
    }
}

#[test]
fn a_stopped_device_never_holds_up_the_producer_and_resumes_with_live_audio() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    for _ in 0..200 {
        queue.enqueue(&[0.25; 10]);
    }
    let mut out = [0u16; 20];
    device.render(&mut out);
    assert_eq!(out, [32768; 20], "the backlog is a second old");
    assert_eq!(queue.stats().dropped_frames, 1_000);
    queue.enqueue(&[-0.25; 30]);
    device.render(&mut out);
    assert!(out.iter().all(|sample| *sample < 32768));
    assert_eq!(queue.stats().underrun_frames, 0);
}

#[test]
fn transient_notifications_do_not_kill_playback_and_first_fatal_error_survives() {
    use cpal::ErrorKind::*;
    let queue = PlaybackBuffer::new(48_000, 2);
    for kind in [RealtimeDenied, DeviceChanged, Xrun] {
        queue.device_error(cpal::Error::new(kind));
    }
    assert_eq!(queue.failure(), None);
    assert_eq!(queue.stats().device_errors, 1);
    queue.device_error(cpal::Error::with_message(DeviceNotAvailable, "unplugged"));
    queue.device_error(cpal::Error::new(StreamInvalidated));
    assert_eq!(queue.failure(), Some("unplugged"));
    assert_eq!(queue.stats().device_errors, 3);
}

#[test]
fn surround_output_uses_the_device_speaker_order() {
    let input = [1., 2., 3., 4., 5., 6., 7., 8.];
    let mut out = [0.; 8];
    mix_frame(&input, &mut out, false);
    assert_eq!(out, input);
    mix_frame(&input, &mut out, true);
    assert_eq!(out, [1., 2., 5., 6., 3., 4., 7., 8.]);
    mix_frame(&input[..6], &mut out[..6], true);
    assert_eq!(&out[..6], &[1., 2., 5., 6., 3., 4.]);
}

#[test]
fn stereo_remains_front_only_when_the_default_device_is_surround() {
    let mut out = [1.; 8];
    mix_frame(&[0.25, -0.25], &mut out, false);
    assert_eq!(out, [0.25, -0.25, 0., 0., 0., 0., 0., 0.]);
}

#[test]
fn volume_follows_loudness_and_full_volume_is_the_original_signal() {
    let queue = Arc::new(PlaybackBuffer::new(1_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut output = [0.0f32; 20];
    for (percent, level) in [(100, 1.), (50, 0.25), (0, 0.), (100, 1.), (255, 1.)] {
        queue.set_volume(percent);
        queue.enqueue(&[0.5; 40]);
        device.render(&mut output);
        device.render(&mut output);
        assert_eq!(output, [0.5 * level; 20], "{percent} percent");
    }
    assert_eq!(queue.stats().underrun_frames, 0);
}

#[test]
fn an_interruption_fades_out_and_back_in_instead_of_clicking() {
    let queue = Arc::new(PlaybackBuffer::new(48_000, 2));
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut heard = Vec::new();
    let mut output = [0.0f32; 960];
    for packets in [3, 1, 0, 1, 3, 2, 2] {
        for _ in 0..packets {
            queue.enqueue(&[0.5; 480]);
        }
        device.render(&mut output);
        heard.extend_from_slice(&output);
    }
    assert!(queue.stats().underrun_frames > 480);
    assert!(heard[..960].iter().all(|sample| *sample == 0.5));
    assert!(heard.contains(&0.), "the gap is real");
    let steps = heard.iter().zip(&heard[2..]).map(|(a, b)| (a - b).abs());
    assert!(steps.fold(0., f32::max) <= 0.5 / 200.);
}
