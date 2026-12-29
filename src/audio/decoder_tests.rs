use super::*;
use opus_pure::{Application, OpusEncoder, OpusMSDecoder, OpusMSEncoder, Repacketizer};

const STEREO: AudioConfig = AudioConfig {
    audio_configuration: 0,
    sample_rate: 48_000,
    channel_count: 2,
    streams: 1,
    coupled_streams: 1,
    samples_per_frame: 240,
    mapping: [0, 1, 0, 0, 0, 0, 0, 0],
};

const SURROUND: AudioConfig = AudioConfig {
    channel_count: 6,
    streams: 4,
    coupled_streams: 2,
    mapping: [0, 4, 1, 5, 2, 3, 0, 0],
    ..STEREO
};

fn tone(i: usize) -> f32 {
    ((i as f32 * std::f32::consts::TAU) / 48.).sin() * 0.25
}

#[test]
fn pulse_uses_the_sink_speakers_and_keeps_the_source_clock_and_period() {
    for rate in [24_000, 48_000] {
        for sink in [1, 2, 4, 6, 8] {
            for source in [2, 6, 8] {
                let config = output_layout::pulse_config(rate, source, Some(sink));
                assert_eq!(config.channels, sink);
                assert_eq!(config.sample_rate, rate);
                assert_eq!(config.buffer_size, cpal::BufferSize::Fixed(rate / 100));
            }
        }
    }
}

#[test]
fn pulse_does_not_invent_speakers_for_ambiguous_sink_counts() {
    for sink in [None, Some(0), Some(3), Some(5), Some(7), Some(16)] {
        assert_eq!(output_layout::pulse_config(48_000, 2, sink).channels, 2);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn alsa_recognizes_native_and_wave_speaker_orders_without_guessing() {
    use alsa::pcm::{Chmap, ChmapPosition::*};
    use output_layout::{AlsaLayout, alsa_map};
    for (positions, alsa) in [
        (&[FL, FR, RL, RR][..], true),
        (&[FL, FR, RL, RR, FC, LFE], true),
        (&[FL, FR, RL, RR, FC, LFE, SL, SR], true),
        (&[FL, FR, FC, LFE, RL, RR], false),
        (&[FL, FR, FC, LFE, SL, SR], false),
        (&[FL, FR, FC, LFE, RL, RR, SL, SR], false),
    ] {
        assert_eq!(
            alsa_map(&Chmap::from(positions)),
            AlsaLayout::Fixed(positions.len() as u16, alsa)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn rejected_alsa_maps_never_reenter_as_quad_or_surround_in_device_fallback() {
    use alsa::pcm::{Chmap, ChmapPosition::*};
    use output_layout::{AlsaLayout, alsa_map};

    for positions in [
        &[FL, FR, FC, LFE][..],
        &[FL, FR, Unknown, Unknown],
        &[FL, FR, FC, LFE, RL, RR, TFL, TFR],
    ] {
        let layout = alsa_map(&Chmap::from(positions));
        assert_eq!(layout, AlsaLayout::StereoOnly);
        for source in [2, 6, 8] {
            assert_eq!(layout.preferred(source, true).unwrap().0, 2);
        }
        let fallback = StreamConfig {
            channels: positions.len() as u16,
            sample_rate: 44_100,
            buffer_size: cpal::BufferSize::Default,
        };
        let safe = layout.fallback(fallback);
        assert_eq!(safe.channels, 2);
        assert_eq!(safe.sample_rate, fallback.sample_rate);
        assert_eq!(safe.buffer_size, fallback.buffer_size);
    }
    let incompatible = alsa_map(&Chmap::from(&[FC, LFE][..]));
    let err = incompatible.preferred(2, true).unwrap_err();
    assert!(err.to_string().contains("speaker layout"));
    // Missing map information is distinct from a known incompatible map.
    assert_eq!(
        AlsaLayout::Unspecified.preferred(8, true).unwrap(),
        (8, true)
    );
    assert_eq!(
        AlsaLayout::Fixed(6, false).preferred(2, true).unwrap(),
        (6, false)
    );
}

#[test]
fn quad_keeps_surrounds_in_the_rear_and_folds_dialog_into_both_fronts() {
    use std::f32::consts::FRAC_1_SQRT_2;
    for alsa in [true, false] {
        let mut quad = [0.; 4];
        let input = [0., 0., 1., 1., 0.5, 0., 0., 0.25];
        mix_frame(&input[..6], &mut quad, alsa);
        assert_eq!(quad, [FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0.5, 0.]);
        mix_frame(&input, &mut quad, alsa);
        assert_eq!(quad, [1., 1., 0.5, 0.25].map(|v| v * FRAC_1_SQRT_2));
    }
}

#[test]
fn stereo_on_a_stereo_device_plays_exactly_what_was_decoded() {
    let mut encoder = OpusEncoder::new(48_000, 2, Application::RestrictedLowDelay).unwrap();
    let mut decoder = Decoder::new(STEREO).unwrap();
    let device = PlaybackBuffer::new(48_000, 2).stats();
    let mut mixer = AudioMixer::new(Decoder::new(STEREO).unwrap(), device, false);
    let input: [f32; 480] = std::array::from_fn(|i| tone(i / 2) * 3.);
    let (mut packet, mut expected) = ([0; 1280], [0.; 480]);
    for _ in 0..8 {
        let n = encoder.encode(&input, 240, &mut packet).unwrap();
        decoder.decode(&packet[..n], &mut expected).unwrap();
        assert_eq!(mixer.decode(&packet[..n]).unwrap(), expected);
    }
}

#[test]
fn stereo_opus_moves_from_the_front_pair_to_a_rear_speaker_without_reopening() {
    let mut encoder = OpusEncoder::new(48_000, 2, Application::RestrictedLowDelay).unwrap();
    let input: [f32; 480] = std::array::from_fn(|i| tone(i / 2));
    let mut packet = [0; 1280];
    let n = encoder.encode(&input, 240, &mut packet).unwrap();
    for channels in [4, 6, 8] {
        for alsa in [true, false] {
            let queue = Arc::new(PlaybackBuffer::new_ordered(48_000, channels, alsa));
            let mut mixer = AudioMixer::new(Decoder::new(STEREO).unwrap(), queue.stats(), alsa);
            let samples = mixer.decode(&packet[..n]).unwrap();
            let channels = usize::from(channels);
            assert_eq!(samples.len(), 240 * channels);
            let mut device = PlaybackRenderer::new(queue.clone());
            for _ in 0..4 {
                queue.enqueue(samples);
            }
            let mut output = vec![0.0f32; samples.len()];
            device.render(&mut output);
            assert_eq!(output, samples);
            assert!(
                samples
                    .chunks_exact(channels)
                    .any(|frame| frame[0].abs() > 0.05)
            );
            assert!(
                samples
                    .chunks_exact(channels)
                    .all(|frame| frame[2..].iter().all(|v| *v == 0.))
            );
            queue.set_position(AudioPosition::RearRight);
            device.render(&mut output); // crossfade
            device.render(&mut output);
            let rear_right = if alsa || channels == 4 { 3 } else { 5 };
            for (speaker, sample) in output.iter().enumerate() {
                if speaker % channels != rear_right {
                    assert_eq!(*sample, 0.);
                }
            }
            assert!(output.iter().any(|sample| sample.abs() > 0.05));
            assert_eq!(queue.stats().rendered_frames, 720);
        }
    }
}

#[test]
fn actual_opus_packets_reach_the_output_callback_as_audible_pcm() {
    let mut encoder = OpusEncoder::new(48_000, 2, Application::RestrictedLowDelay).unwrap();
    let queue = Arc::new(PlaybackBuffer::new(48_000, 2));
    let mut mixer = AudioMixer::new(Decoder::new(STEREO).unwrap(), queue.stats(), false);
    let mut device = PlaybackRenderer::new(queue.clone());
    let mut packet = [0; 1280];
    let input: [f32; 480] = std::array::from_fn(|i| tone(i / 2));
    for _ in 0..5 {
        let n = encoder.encode(&input, 240, &mut packet).unwrap();
        queue.enqueue(mixer.decode(&packet[..n]).unwrap());
    }
    let mut output = [0i16; 1920];
    device.render(&mut output);
    assert!(output.iter().any(|&sample| sample > 1_000));
    assert_eq!(queue.stats().rendered_frames, 960);
    assert!(queue.stats().audible_frames > 480);
    assert_eq!(queue.stats().underrun_frames, 0);
}

/// Run explicitly against a test sink. This opens the real default CPAL
/// device and plays a quiet 250 ms tone, so it must stay opt-in.
#[test]
#[ignore = "opens the default audio device and plays a quiet tone"]
fn default_audio_device_consumes_decoded_opus() {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    let mut encoder = OpusEncoder::new(48_000, 2, Application::RestrictedLowDelay).unwrap();
    let input: [f32; 480] = std::array::from_fn(|i| tone(i / 2) * 0.05);
    let mut packets = Vec::new();
    for _ in 0..50 {
        let mut packet = [0; 1280];
        let n = encoder.encode(&input, 240, &mut packet).unwrap();
        packets.push(packet[..n].to_vec());
    }

    let opening = Instant::now();
    let decoder = Decoder::new(STEREO).unwrap();
    let playback = open_playback(48_000, 2).unwrap();
    let mut output = AudioOutput::attach(decoder, playback);
    // A sound server can take a while from the first request to a steady one.
    let opened = output.callbacks();
    while output.callbacks() < opened + 2 {
        assert!(opening.elapsed() < Duration::from_secs(3), "no demand");
        thread::sleep(Duration::from_millis(2));
    }
    eprintln!("CPAL open to ready {:?}", opening.elapsed());
    let start = Instant::now();
    for (i, packet) in packets.iter().enumerate() {
        let deadline = Duration::from_millis(5 * i.saturating_sub(3) as u64);
        thread::sleep(deadline.saturating_sub(start.elapsed()));
        output.submit(packet).unwrap();
    }
    let expected = u64::from(output.stats().sample_rate) / 4;
    while start.elapsed() < Duration::from_secs(2)
        && output.stats().rendered_frames < expected.saturating_sub(2)
        && output.failure().is_none()
    {
        thread::sleep(Duration::from_millis(5));
    }
    let stats = output.stats();
    eprintln!("CPAL test playback {stats:?}");
    assert_eq!(output.failure(), None);
    assert!(stats.dropped_frames <= expected / 10);
    assert!(stats.rendered_frames >= expected * 9 / 10);
    assert!(stats.audible_frames > expected / 2);
}

#[test]
fn surround_packet_loss_conceals_every_channel_and_resumes() {
    let mut encoder = OpusMSEncoder::new(48_000, 6, 1, Application::RestrictedLowDelay).unwrap();
    let mut decoder = Decoder::new(SURROUND).unwrap();
    let mut packet = [0; 4096];
    let input: [f32; 1440] = std::array::from_fn(|i| tone(i / 6));
    let mut pcm = [f32::NAN; 1440];
    let n = encoder.encode(&input, 240, &mut packet).unwrap();
    assert_eq!(decoder.decode(&packet[..n], &mut pcm).unwrap(), 240);
    pcm.fill(f32::NAN);
    assert_eq!(decoder.decode(&[], &mut pcm).unwrap(), 240);
    assert!(pcm.iter().all(|v| v.is_finite()));
    let n = encoder.encode(&input, 240, &mut packet).unwrap();
    assert_eq!(decoder.decode(&packet[..n], &mut pcm).unwrap(), 240);
    assert!(pcm.iter().any(|v| v.abs() > 0.1));
}

#[test]
fn each_surround_speaker_matches_the_reference_family_one_decoder() {
    let surround_71 = AudioConfig {
        channel_count: 8,
        streams: 5,
        coupled_streams: 3,
        mapping: [0, 6, 1, 7, 2, 3, 4, 5],
        ..SURROUND
    };
    for config in [SURROUND, surround_71] {
        let channels = config.channel_count as usize;
        let mut encoder =
            OpusMSEncoder::new(48_000, channels, 1, Application::RestrictedLowDelay).unwrap();
        let mut reference = OpusMSDecoder::new(48_000, channels, 1).unwrap();
        let mut decoder = Decoder::new(config).unwrap();
        let mut packet = [0; 4096];
        let input: Vec<_> = (0..240 * channels)
            .map(|i| tone(i / channels + 3 * (i % channels)))
            .collect();
        let n = encoder.encode(&input, 240, &mut packet).unwrap();
        let mut expected = vec![0.; input.len()];
        let mut actual = vec![0.; input.len()];
        reference.decode(&packet[..n], 240, &mut expected).unwrap();
        decoder.decode(&packet[..n], &mut actual).unwrap();
        for (speaker, coded) in config.mapping[..channels].iter().enumerate() {
            let vorbis = reference
                .layout()
                .mapping
                .iter()
                .position(|v| v == coded)
                .unwrap();
            for frame in 0..240 {
                assert_eq!(
                    actual[frame * channels + speaker],
                    expected[frame * channels + vorbis]
                );
            }
        }
    }
}

#[test]
fn uncoupled_surround_routes_a_tone_to_the_mapped_speaker() {
    let config = AudioConfig {
        streams: 6,
        coupled_streams: 0,
        ..SURROUND
    };
    let mut decoder = Decoder::new(config).unwrap();
    let mut encoder = OpusEncoder::new(48_000, 1, Application::RestrictedLowDelay).unwrap();
    let mut encoded = [0; 1280];
    let mut packet = Vec::new();
    let input: [f32; 240] = std::array::from_fn(tone);
    let n = encoder.encode(&input, 240, &mut encoded).unwrap();
    let mut repack = Repacketizer::new();
    repack.cat(&encoded[..n]).unwrap();
    let audible = repack.out_self_delimited().unwrap();
    for stream in 0..5 {
        // A 5 ms CELT frame with a zero-length payload denotes DTX.
        packet.extend_from_slice(if stream == 4 {
            &audible[..]
        } else {
            &[0xe8, 0]
        });
    }
    packet.push(0xe8);
    let mut pcm = [0.; 1440];
    assert_eq!(decoder.decode(&packet, &mut pcm).unwrap(), 240);
    for speaker in 0..6 {
        let peak = pcm
            .as_chunks::<6>()
            .0
            .iter()
            .map(|samples| samples[speaker].abs())
            .fold(0., f32::max);
        assert_eq!(peak > 0.05, speaker == 1, "speaker {speaker}, peak {peak}");
    }
}

#[test]
fn uncoupled_seven_one_preserves_the_final_mono_stream() {
    let config = AudioConfig {
        channel_count: 8,
        streams: 8,
        coupled_streams: 0,
        mapping: [0, 1, 2, 3, 4, 5, 6, 7],
        ..SURROUND
    };
    let mut decoder = Decoder::new(config).unwrap();
    let mut encoder = OpusEncoder::new(48_000, 1, Application::RestrictedLowDelay).unwrap();
    let mut encoded = [0; 1280];
    let input: [f32; 240] = std::array::from_fn(tone);
    let n = encoder.encode(&input, 240, &mut encoded).unwrap();
    // Seven self-delimited DTX streams followed by one ordinary Opus packet.
    let mut packet = [0xe8, 0].repeat(7);
    packet.extend_from_slice(&encoded[..n]);
    let mut pcm = [0.; 1920];
    assert_eq!(decoder.decode(&packet, &mut pcm).unwrap(), 240);
    let (frames, _) = pcm.as_chunks::<8>();
    assert!(frames.iter().any(|frame| frame[7].abs() > 0.1));
    assert!(
        frames
            .iter()
            .all(|frame| frame[..7].iter().all(|sample| sample.abs() < 0.05))
    );
}

#[test]
fn invalid_negotiation_is_rejected_before_opening_a_device() {
    for invalid in [
        AudioConfig {
            mapping: [0; 8],
            ..SURROUND
        },
        AudioConfig {
            mapping: [0, 4, 1, 99, 2, 3, 0, 0],
            ..SURROUND
        },
        AudioConfig {
            streams: i32::MAX,
            ..SURROUND
        },
        AudioConfig {
            samples_per_frame: 241,
            ..STEREO
        },
        AudioConfig {
            sample_rate: 8_000,
            samples_per_frame: 5_760,
            ..STEREO
        },
    ] {
        assert!(matches!(
            Decoder::new(invalid),
            Err(AudioOutputError::InvalidConfig(_))
        ));
    }
}

#[test]
fn malformed_framing_or_mismatched_durations_are_not_packet_loss() {
    let mut decoder = Decoder::new(SURROUND).unwrap();
    for packet in [
        &[0xe8, 252][..],
        &[0xe8, 0, 0xe8, 0, 0xe8, 0],
        &[0xe8, 0, 0xe8, 0, 0xe8, 0, 0xe0],
    ] {
        assert!(decoder.decode(packet, &mut [0.; 1440]).is_err());
    }
}
