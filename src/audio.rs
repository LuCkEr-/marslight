//! Optional Opus decoding and device playback.
//!
//! The native common-c transport delivers self-delimited Opus packets through
//! its renderer callback. This module keeps decoding off the realtime device
//! callback, buffers a short bounded queue of interleaved PCM, and adapts the
//! negotiated channel layout to the selected CPAL output device.

#![cfg(feature = "audio-output")]

use std::{sync::Arc, thread, time::Duration};

#[cfg(not(windows))]
use cpal::traits::HostTrait;
use cpal::{
    FromSample, I24, SampleFormat, SizedSample, Stream, StreamConfig, U24,
    traits::{DeviceTrait, StreamTrait},
};
use opus_pure::SoftClip;

mod decoder;
mod downmix;
mod envelope;
mod latency;
use decoder::Decoder;
use downmix::{Limiter, mix_frame};

#[cfg(any(test, windows, target_os = "linux"))]
mod output_layout;
mod playback;
mod priority;
mod resample;
mod ring;
mod spatial;
mod splice;
mod startup;
#[cfg(windows)]
mod wasapi;
pub use playback::AudioPlaybackStats;
use playback::{PlaybackBuffer, PlaybackRenderer};
pub(crate) use priority::raise_worker;
use resample::Resampler;
pub use spatial::AudioPosition;
pub(crate) use startup::{PendingPlayback, StreamOpener};

const MAX_OPUS_FRAME_SAMPLES: usize = 5_760;

#[cfg(test)]
mod decoder_tests;
#[cfg(test)]
mod latency_tests;
#[cfg(test)]
mod playback_tests;
#[cfg(test)]
mod startup_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioConfig {
    pub audio_configuration: i32,
    pub sample_rate: i32,
    pub channel_count: i32,
    pub streams: i32,
    pub coupled_streams: i32,
    pub samples_per_frame: i32,
    pub mapping: [u8; 8],
}

#[derive(Debug, thiserror::Error)]
pub enum AudioOutputError {
    #[error("invalid Opus configuration: {0}")]
    InvalidConfig(String),
    #[error("Opus decoder initialization failed: {0}")]
    Decoder(String),
    #[error("no default audio output device is available")]
    NoDevice,
    /// The endpoint named by MARSLIGHT_WASAPI_ENDPOINT is not connected.
    #[cfg(any(test, windows))]
    #[error("{0}")]
    NoEndpoint(String),
    #[error("could not query the audio output configuration: {0}")]
    DeviceConfig(String),
    #[error("audio output stream failed: {0}")]
    Stream(String),
    #[error("Opus packet decode failed: {0}")]
    Decode(String),
}

/// What keeps a stream silent, as far as the user can act on it. The error
/// text goes to the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFault {
    /// No output to play on. One may be connected at any time.
    NoDevice,
    /// The output exists but does not open, or stopped working.
    Device,
    /// The host announced a layout this client cannot decode.
    Format,
    /// The packets themselves do not decode.
    Decoder,
}

impl AudioOutputError {
    pub fn fault(&self) -> AudioFault {
        match self {
            Self::NoDevice => AudioFault::NoDevice,
            #[cfg(any(test, windows))]
            Self::NoEndpoint(_) => AudioFault::NoDevice,
            Self::DeviceConfig(_) | Self::Stream(_) => AudioFault::Device,
            Self::InvalidConfig(_) => AudioFault::Format,
            Self::Decoder(_) | Self::Decode(_) => AudioFault::Decoder,
        }
    }
}

/// How long closing a device may hold up its owner.
const CLOSE_LIMIT: Duration = Duration::from_millis(250);

pub struct AudioOutput {
    mixer: AudioMixer,
    queue: Arc<PlaybackBuffer>,
    // Taken only on drop.
    stream: Option<Stream>,
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        close(self.stream.take(), CLOSE_LIMIT);
    }
}

/// Drop a device without trusting its driver to return. CPAL joins its
/// callback thread, which a stuck driver can hold forever. Normally the
/// device is closed on return, so another stream can open it at once.
fn close<T: Send + 'static>(device: T, limit: Duration) {
    let (closed, done) = std::sync::mpsc::channel::<()>();
    let closer = thread::Builder::new()
        .name("marslight-audio-close".into())
        .spawn(move || {
            drop(device);
            drop(closed);
        });
    // Without a thread the failed spawn has already dropped the device here.
    if closer.is_ok() {
        let _ = done.recv_timeout(limit);
    }
}

impl AudioOutput {
    fn attach(decoder: Decoder, ((stream, queue), _): (Playback, cpal::HostId)) -> Self {
        let device = queue.stats();
        queue.set_packet_frames(
            (decoder.frame_size * device.sample_rate as usize)
                .div_ceil(decoder.sample_rate as usize),
        );
        Self {
            mixer: AudioMixer::new(decoder, device, queue.alsa_order),
            queue,
            stream: Some(stream),
        }
    }

    pub fn submit(&mut self, packet: &[u8]) -> Result<(), AudioOutputError> {
        if let Some(error) = self.failure() {
            return Err(AudioOutputError::Stream(error.to_owned()));
        }
        self.queue.enqueue(self.mixer.decode(packet)?);
        Ok(())
    }

    /// Silence this output without pausing decoding or device consumption.
    pub fn set_muted(&self, muted: bool) {
        self.queue.set_muted(muted);
    }

    /// Change the speaker placement without reopening the audio device.
    pub fn set_position(&self, position: AudioPosition) {
        self.queue.set_position(position);
    }

    /// Set the loudness from 0 to 100 percent. 100 is the original level.
    pub fn set_volume(&self, percent: u8) {
        self.queue.set_volume(percent);
    }

    pub fn stats(&self) -> AudioPlaybackStats {
        self.queue.stats()
    }

    /// Keeps counting while the device works, even when nothing plays.
    pub(crate) fn callbacks(&self) -> u64 {
        self.queue.callbacks()
    }

    /// True once if the callback runs at an ordinary priority.
    pub fn take_priority_warning(&self) -> bool {
        self.queue.take_priority_warning()
    }

    pub fn failure(&self) -> Option<&str> {
        self.queue.failure()
    }

    /// An output whose device opened but never asks for audio.
    #[cfg(test)]
    pub(crate) fn silent(config: AudioConfig) -> Self {
        let decoder = Decoder::new(config).unwrap();
        let queue = Arc::new(PlaybackBuffer::new(48_000, 2));
        Self {
            mixer: AudioMixer::new(decoder, queue.stats(), false),
            queue,
            stream: None,
        }
    }
}

// Decode and mix on the producer thread, before touching the queue.
struct AudioMixer {
    decoder: Decoder,
    decoded: Vec<f32>,
    resampler: Option<Resampler>,
    mixed: Vec<f32>,
    /// Only for surround that is folded into fewer speakers.
    limiter: Option<Limiter>,
    clip: SoftClip,
    source_channels: usize,
    output_channels: usize,
    alsa_order: bool,
}

impl AudioMixer {
    fn new(decoder: Decoder, device: AudioPlaybackStats, alsa_order: bool) -> Self {
        let output_rate = device.sample_rate;
        let output_channels = usize::from(device.channels);
        let source_channels = decoder.channels;
        let decoder_rate = decoder.sample_rate;
        let output_frames =
            (decoder.frame_size * output_rate as usize).div_ceil(decoder_rate as usize);

        Self {
            decoded: vec![0.0; decoder.frame_size * source_channels],
            decoder,
            resampler: (decoder_rate != output_rate)
                .then(|| Resampler::new(decoder_rate, output_rate, source_channels)),
            mixed: Vec::with_capacity(output_frames * output_channels),
            limiter: (source_channels > output_channels.max(2)).then(|| Limiter::new(output_rate)),
            clip: SoftClip::new(output_channels),
            source_channels,
            output_channels,
            alsa_order,
        }
    }

    fn decode(&mut self, packet: &[u8]) -> Result<&[f32], AudioOutputError> {
        let frames = self
            .decoder
            .decode(packet, &mut self.decoded)
            .map_err(|error| AudioOutputError::Decode(error.to_string()))?;
        let decoded = &self.decoded[..frames * self.source_channels];
        let samples = match self.resampler.as_mut() {
            Some(resampler) => resampler.process(decoded),
            None => decoded,
        };

        self.mixed.clear();
        if self.output_channels == self.source_channels
            && (self.source_channels <= 2 || !self.alsa_order)
        {
            self.mixed.extend_from_slice(samples);
        } else {
            self.mixed.resize(
                samples.len() / self.source_channels * self.output_channels,
                0.,
            );
            for (input, output) in samples
                .chunks_exact(self.source_channels)
                .zip(self.mixed.chunks_exact_mut(self.output_channels))
            {
                mix_frame(input, output, self.alsa_order);
                if let Some(limiter) = &mut self.limiter {
                    limiter.apply(output);
                }
            }
        }
        self.clip.apply(&mut self.mixed);
        Ok(&self.mixed)
    }
}

fn is_opus_rate(rate: u32) -> bool {
    matches!(rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000)
}

type Playback = (Stream, Arc<PlaybackBuffer>);

#[cfg(any(test, target_os = "linux"))]
fn pulse_period(rate: u32) -> u32 {
    rate / 100
}

fn alsa_speaker_order(_host: cpal::HostId) -> bool {
    #[cfg(target_os = "linux")]
    {
        _host == cpal::HostId::Alsa
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn linux_output<T>(
    pulse_available: bool,
    mut open: impl FnMut(cpal::HostId) -> Result<T, AudioOutputError>,
) -> Result<(T, cpal::HostId), AudioOutputError> {
    use cpal::HostId::{Alsa, PulseAudio};
    let pulse_error = if pulse_available {
        match open(PulseAudio) {
            Ok(output) => return Ok((output, PulseAudio)),
            Err(error) => Some(error),
        }
    } else {
        None
    };
    match (open(Alsa), pulse_error) {
        (Ok(output), _) => Ok((output, Alsa)),
        // The sound server owns the hardware, so its answer decides.
        (Err(_), Some(AudioOutputError::NoDevice)) => Err(AudioOutputError::NoDevice),
        (Err(alsa), Some(pulse)) => Err(AudioOutputError::Stream(format!(
            "PulseAudio: {pulse}, ALSA: {alsa}"
        ))),
        (Err(alsa), None) => Err(alsa),
    }
}

fn open_playback(rate: u32, channels: u16) -> Result<(Playback, cpal::HostId), AudioOutputError> {
    #[cfg(target_os = "linux")]
    {
        let pulse = cpal::available_hosts().contains(&cpal::HostId::PulseAudio);
        linux_output(pulse, |id| {
            let host = cpal::host_from_id(id)
                .map_err(|error| AudioOutputError::DeviceConfig(error.to_string()))?;
            open_host(&host, rate, channels)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let host = cpal::default_host();
        open_host(&host, rate, channels).map(|playback| (playback, host.id()))
    }
}

fn open_host(host: &cpal::Host, rate: u32, channels: u16) -> Result<Playback, AudioOutputError> {
    let alsa_order = alsa_speaker_order(host.id());
    // The ALSA pulse plugin limits its client buffer but does not request
    // an end-to-end sink latency. Direct PulseAudio (including PipeWire's
    // Pulse server) uses ADJUST_LATENCY with a two-period 20 ms target.
    // The server handles hardware rate, format and speaker layout changes.
    #[cfg(target_os = "linux")]
    if host.id() == cpal::HostId::PulseAudio {
        let device = host
            .default_output_device()
            .ok_or(AudioOutputError::NoDevice)?;
        // CPAL reads the cached sink info, so no additional server round trip.
        let sink = device
            .default_output_config()
            .ok()
            .map(|cfg| cfg.channels());
        let config = output_layout::pulse_config(rate, channels, sink);
        return build_stream(&device, config, SampleFormat::F32, alsa_order);
    }

    #[cfg(windows)]
    let device = wasapi::output_device(host);
    #[cfg(not(windows))]
    let device = host
        .default_output_device()
        .ok_or(AudioOutputError::NoDevice);
    let result = device.and_then(|device| open_device(&device, rate, channels, alsa_order));
    // Some desktops expose PulseAudio through the ALSA pulse PCM even when
    // "default" still points at a busy or unavailable hardware device.
    #[cfg(target_os = "linux")]
    if let Err(default_error) = &result
        && let Some(pulse) = host.device_by_id(&cpal::DeviceId::new(cpal::HostId::Alsa, "pulse"))
    {
        return open_device(&pulse, rate, channels, alsa_order).map_err(|pulse_error| {
            AudioOutputError::Stream(format!("default: {default_error}, pulse: {pulse_error}"))
        });
    }
    result
}

fn open_device(
    device: &cpal::Device,
    rate: u32,
    _channels: u16,
    alsa_order: bool,
) -> Result<Playback, AudioOutputError> {
    // ALSA virtual devices can advertise hundreds of layouts. Try the
    // fixed speaker map or negotiated layout at a low-latency period first.
    #[cfg(target_os = "linux")]
    let layout =
        output_layout::alsa_layout(device).unwrap_or(output_layout::AlsaLayout::Unspecified);
    #[cfg(target_os = "linux")]
    let (channels, alsa_order) = layout.preferred(_channels, alsa_order)?;
    #[cfg(target_os = "linux")]
    {
        for format in [SampleFormat::F32, SampleFormat::I16] {
            let config = StreamConfig {
                sample_rate: rate,
                channels,
                buffer_size: cpal::BufferSize::Fixed(rate / 100),
            };
            if let Ok(playback) = build_stream(device, config, format, alsa_order) {
                return Ok(playback);
            }
        }
    }

    // Capture the physical endpoint before CPAL caches the audio client
    // for the virtual default device in default_output_config.
    #[cfg(windows)]
    let endpoint = wasapi::endpoint(device);
    // Prefer the system mix rate and format. The same fallback supports
    // Linux hardware that cannot accept the source rate or layout.
    let supported = device
        .default_output_config()
        .map_err(|error| AudioOutputError::DeviceConfig(error.to_string()))?;
    let config = supported.config();
    #[cfg(target_os = "linux")]
    let config = layout.fallback(config);
    #[cfg(target_os = "linux")]
    {
        let mut period = config.sample_rate / 100;
        if let cpal::SupportedBufferSize::Range { min, max } = *supported.buffer_size()
            && min <= max
        {
            period = period.clamp(min, max);
        }
        let low_latency = StreamConfig {
            buffer_size: cpal::BufferSize::Fixed(period),
            ..config
        };
        if let Ok(playback) =
            build_stream(device, low_latency, supported.sample_format(), alsa_order)
        {
            return Ok(playback);
        }
    }
    let open = |config| build_stream(device, config, supported.sample_format(), alsa_order);
    #[cfg(windows)]
    let playback = output_layout::open_wasapi(
        config,
        || wasapi::mix_layout(endpoint.as_ref()?),
        |config| {
            let converted = output_layout::converted_rate(config, rate);
            open(converted).or_else(|error| match converted == config {
                true => Err(error),
                false => open(config),
            })
        },
        || wasapi::endpoint_id(&wasapi::endpoint(device)?),
    );
    #[cfg(not(windows))]
    let playback = open(config);
    #[cfg(target_os = "linux")]
    if layout == output_layout::AlsaLayout::StereoOnly
        && let Err(error) = &playback
    {
        return Err(AudioOutputError::DeviceConfig(format!(
            "Unsupported ALSA speaker layout. Could not open stereo output. {error}"
        )));
    }
    playback
}

fn build_stream(
    device: &cpal::Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    alsa_order: bool,
) -> Result<Playback, AudioOutputError> {
    if !(1..=64).contains(&config.channels) || !(1_000..=768_000).contains(&config.sample_rate) {
        return Err(AudioOutputError::DeviceConfig(format!(
            "invalid device layout: {config:?}"
        )));
    }
    let queue = Arc::new(PlaybackBuffer::new_ordered(
        config.sample_rate,
        config.channels,
        alsa_order,
    ));
    macro_rules! typed {
        ($sample:ty) => {
            build_typed_stream::<$sample>(device, config, queue.clone())
        };
    }
    let stream = match sample_format {
        SampleFormat::I8 => typed!(i8),
        SampleFormat::I16 => typed!(i16),
        SampleFormat::I24 => typed!(I24),
        SampleFormat::I32 => typed!(i32),
        SampleFormat::I64 => typed!(i64),
        SampleFormat::U8 => typed!(u8),
        SampleFormat::U16 => typed!(u16),
        SampleFormat::U24 => typed!(U24),
        SampleFormat::U32 => typed!(u32),
        SampleFormat::U64 => typed!(u64),
        SampleFormat::F32 => typed!(f32),
        SampleFormat::F64 => typed!(f64),
        format => Err(AudioOutputError::Stream(format!(
            "unsupported output sample format {format:?}"
        ))),
    }?;
    stream
        .play()
        .map_err(|error| AudioOutputError::Stream(error.to_string()))?;
    Ok((stream, queue))
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    queue: Arc<PlaybackBuffer>,
) -> Result<Stream, AudioOutputError>
where
    T: SizedSample + FromSample<f32>,
{
    let mut renderer = PlaybackRenderer::new(queue.clone());
    #[cfg(target_os = "linux")]
    let timeout = device
        .id()
        .is_ok_and(|id| id.host() == cpal::HostId::PulseAudio)
        .then_some(Duration::from_millis(500));
    #[cfg(not(target_os = "linux"))]
    let timeout = None;
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| renderer.render(output),
            move |error| queue.device_error(error),
            timeout,
        )
        .map_err(|error| AudioOutputError::Stream(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_stuck_device_returns_after_the_limit() {
        struct Device(std::sync::mpsc::Receiver<()>);
        impl Drop for Device {
            fn drop(&mut self) {
                let _ = self.0.recv();
            }
        }
        let (release, stuck) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        close(Device(stuck), Duration::from_millis(20));
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(20) && elapsed < Duration::from_secs(5));
        drop(release);
    }

    #[test]
    fn closing_waits_for_a_working_device_before_the_next_one_opens() {
        struct Device(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Device {
            fn drop(&mut self) {
                thread::sleep(Duration::from_millis(5));
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        close(Device(closed.clone()), Duration::from_secs(10));
        assert!(closed.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn only_a_missing_device_is_reported_as_missing() {
        let text = String::new;
        for (error, fault) in [
            (AudioOutputError::NoDevice, AudioFault::NoDevice),
            (AudioOutputError::NoEndpoint(text()), AudioFault::NoDevice),
            (AudioOutputError::DeviceConfig(text()), AudioFault::Device),
            (AudioOutputError::Stream(text()), AudioFault::Device),
            (AudioOutputError::InvalidConfig(text()), AudioFault::Format),
            (AudioOutputError::Decoder(text()), AudioFault::Decoder),
            (AudioOutputError::Decode(text()), AudioFault::Decoder),
        ] {
            assert_eq!(error.fault(), fault);
        }
    }

    #[test]
    fn packet_loss_before_the_first_surround_frame_produces_silence() {
        let config = AudioConfig {
            sample_rate: 48_000,
            channel_count: 6,
            streams: 4,
            coupled_streams: 2,
            audio_configuration: 0,
            samples_per_frame: 240,
            mapping: [0, 4, 1, 5, 2, 3, 0, 0],
        };
        let mut decoder = Decoder::new(config).unwrap();
        let mut pcm = [1.; 1440];
        assert_eq!(decoder.decode(&[], &mut pcm).unwrap(), 240);
        assert!(pcm.iter().all(|sample| *sample == 0.));
    }

    #[test]
    fn downmix_to_stereo_preserves_center_dialog_and_left_surround() {
        let center = [0., 0., 1., 0., 0., 0., 0., 0.];
        let left_rear = [0., 0., 0., 0., 1., 0., 0., 0.];
        let mut out = [0.; 2];
        mix_frame(&center[..6], &mut out, false);
        assert!(out[0] > 0.);
        assert_eq!(out[0], out[1]);
        mix_frame(&left_rear[..6], &mut out, false);
        assert!(out[0] > 0.);
        assert_eq!(out[1], 0.);
    }

    #[test]
    fn downmixes_to_mono() {
        let source = [0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut out = [1.];
        mix_frame(&source[..2], &mut out, false);
        assert_eq!(out, [0.]);
    }

    #[test]
    fn accepts_only_opus_native_sample_rates() {
        for rate in [8_000, 12_000, 16_000, 24_000, 48_000] {
            assert!(is_opus_rate(rate));
        }
        for rate in [0, 44_100, 96_000] {
            assert!(!is_opus_rate(rate));
        }
    }
}
