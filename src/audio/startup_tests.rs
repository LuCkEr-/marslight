use super::{
    AudioConfig, AudioOutputError,
    startup::{Opening, Pending},
};
use crate::protocol::AudioConfiguration::*;
use std::{
    sync::mpsc,
    task::Poll,
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(3);

fn layout(rate: i32, channels: i32) -> AudioConfig {
    AudioConfig {
        audio_configuration: 0,
        sample_rate: rate,
        channel_count: channels,
        streams: channels / 2,
        coupled_streams: channels / 2,
        samples_per_frame: rate / 200,
        mapping: [0, 1, 2, 3, 4, 5, 6, 7],
    }
}

fn finish<T>(mut poll: impl FnMut() -> Poll<T>) -> T {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Poll::Ready(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "output worker did not finish");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn preparation_starts_without_a_consumer_and_reuses_the_matching_device_once() {
    for (audio, channels) in [(Stereo, 2), (Surround51, 6), (Surround71, 8)] {
        let (tx, rx) = mpsc::channel();
        let pending = Pending::prepare(audio, move |rate, count| {
            tx.send((rate, count)).unwrap();
            Ok(42)
        })
        .unwrap();
        assert_eq!(rx.recv_timeout(LIMIT).unwrap(), (48_000, channels));
        let mut opening = Opening::new(Some(pending));
        let config = layout(48_000, i32::from(channels));
        let (decoder, device) =
            finish(|| opening.poll(config, |_, _| panic!("duplicate device"))).unwrap();
        assert_eq!(decoder.channels, usize::from(channels));
        assert_eq!(device, 42);
    }
}

#[test]
fn slow_prepare_and_retries_are_nonblocking_and_preserve_the_device_error() {
    let (permit, gate) = mpsc::channel();
    let pending = Pending::prepare(Stereo, move |_, _| {
        gate.recv_timeout(LIMIT).unwrap();
        Err(AudioOutputError::DeviceConfig("sink offline".into()))
    })
    .unwrap();
    let config = layout(48_000, 2);
    let mut opening = Opening::new(Some(pending));
    let never = |_, _| -> Result<i32, AudioOutputError> { panic!("duplicate device") };
    for _ in 0..16 {
        assert!(opening.poll(config, never).is_pending());
    }
    permit.send(()).unwrap();
    let failed = finish(|| opening.poll(config, never));
    assert!(
        matches!(failed, Err(AudioOutputError::DeviceConfig(ref msg)) if msg == "sink offline")
    );

    let (permit, gate) = mpsc::channel();
    let ready = opening.poll(config, move |_, _| {
        gate.recv_timeout(LIMIT).unwrap();
        Ok(7)
    });
    assert!(ready.is_pending());
    assert!(opening.poll(config, never).is_pending());
    permit.send(()).unwrap();
    let (_, device) = finish(|| opening.poll(config, never)).unwrap();
    assert_eq!(device, 7);
}

#[test]
fn a_device_lost_during_the_launch_is_replaced_before_anything_is_reported() {
    let attach = |_, device| match device {
        "headset" => Ok(device),
        _ => Err(AudioOutputError::Stream("unplugged".into())),
    };
    for early in [Ok("speakers"), Err(AudioOutputError::NoDevice)] {
        let pending = Pending::prepare(Stereo, move |_, _| early).unwrap();
        let mut opening = Opening::new(Some(pending));
        let config = layout(48_000, 2);
        let device = finish(|| opening.poll_attached(config, |_, _| Ok("headset"), attach));
        assert_eq!(device.unwrap(), "headset");
        // A later failure is news.
        let device = finish(|| opening.poll_attached(config, |_, _| Ok("speakers"), attach));
        assert!(matches!(device, Err(AudioOutputError::Stream(_))));
    }
}

#[test]
fn changes_to_opus_duration_reuse_the_pending_device_with_the_latest_decoder() {
    let (permit, gate) = mpsc::channel();
    let mut opening = Opening::new(None);
    let mut config = layout(48_000, 2);
    let initial = opening.poll(config, move |_, _| {
        gate.recv_timeout(LIMIT).unwrap();
        Ok(())
    });
    assert!(initial.is_pending());
    config.samples_per_frame = 480;
    permit.send(()).unwrap();
    let (decoder, ()) =
        finish(|| opening.poll(config, |_, _| panic!("unnecessary reopen"))).unwrap();
    assert_eq!(decoder.frame_size, 480);
}

#[test]
fn changed_format_releases_the_old_device_before_opening_the_negotiated_one() {
    struct Device(Option<mpsc::Sender<()>>);
    impl Drop for Device {
        fn drop(&mut self) {
            if let Some(closed) = self.0.take() {
                closed.send(()).unwrap();
            }
        }
    }
    for (rate, channels) in [(24_000, 2), (48_000, 6)] {
        let (permit, gate) = mpsc::channel();
        let (closed, observed) = mpsc::channel();
        let pending = Pending::prepare(Stereo, move |_, _| {
            gate.recv_timeout(LIMIT).unwrap();
            Ok(Device(Some(closed)))
        })
        .unwrap();
        let mut opening = Opening::new(Some(pending));
        let config = layout(rate, channels);
        assert!(
            opening
                .poll(config, |_, _| panic!("overlapping opens"))
                .is_pending()
        );
        permit.send(()).unwrap();
        let observed = std::sync::Arc::new(std::sync::Mutex::new(observed));
        let (decoder, _) = finish(|| {
            let observed = observed.clone();
            opening.poll(config, move |hz, count| {
                assert_eq!((hz, count), (rate as u32, channels as u16));
                observed.lock().unwrap().try_recv().unwrap();
                Ok(Device(None))
            })
        })
        .unwrap();
        assert_eq!(decoder.channels, channels as usize);
    }
}

#[test]
fn abandoned_launch_releases_device_on_its_worker_even_if_open_is_in_flight() {
    struct Device(mpsc::Sender<thread::ThreadId>);
    impl Drop for Device {
        fn drop(&mut self) {
            self.0.send(thread::current().id()).unwrap();
        }
    }
    let (closed, observed) = mpsc::channel();
    let (permit, gate) = mpsc::channel();
    let pending = Pending::prepare(Stereo, move |_, _| {
        gate.recv_timeout(LIMIT).unwrap();
        Ok(Device(closed))
    })
    .unwrap();
    drop(pending);
    permit.send(()).unwrap();
    assert_ne!(
        observed.recv_timeout(LIMIT).unwrap(),
        thread::current().id()
    );
}

#[test]
fn invalid_negotiation_is_terminal_without_opening_a_device() {
    let mut opening = Opening::<()>::new(None);
    let result = opening.poll(layout(48_000, 3), |_, _| panic!("invalid configuration"));
    assert!(matches!(
        result,
        Poll::Ready(Err(AudioOutputError::InvalidConfig(_)))
    ));
}
