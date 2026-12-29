//! Acquire the output while Sunshine is starting the app. No media enters
//! this channel. Only the negotiated audio worker can take the device.
use super::{AudioConfig, AudioOutput, AudioOutputError, Decoder, Playback, open_playback};
use crate::protocol::AudioConfiguration;
use std::{
    sync::mpsc,
    task::{Poll, ready},
    thread,
};

type Device = (Playback, cpal::HostId);

pub(crate) struct PendingPlayback(Pending<Device>);
pub(crate) struct StreamOpener(Opening<Device>);

pub(super) struct Pending<T> {
    format: (u32, u16),
    receiver: Option<mpsc::Receiver<Result<T, AudioOutputError>>>,
    worker: thread::JoinHandle<()>,
}

impl<T: Send + 'static> Pending<T> {
    pub(super) fn prepare(
        layout: AudioConfiguration,
        open: impl FnOnce(u32, u16) -> Result<T, AudioOutputError> + Send + 'static,
    ) -> Result<Self, AudioOutputError> {
        let channels = match layout {
            AudioConfiguration::Stereo => 2,
            AudioConfiguration::Surround51 => 6,
            AudioConfiguration::Surround71 => 8,
        };
        // common-c requests 48 kHz. Negotiation can still change this.
        Self::begin((48_000, channels), open)
    }

    fn begin(
        format: (u32, u16),
        open: impl FnOnce(u32, u16) -> Result<T, AudioOutputError> + Send + 'static,
    ) -> Result<Self, AudioOutputError> {
        // A rendezvous keeps ownership (including potentially blocking
        // teardown) on this thread if the UI or audio worker cancels.
        let (sender, receiver) = mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("marslight-audio-open".into())
            .spawn(move || {
                let _ = sender.send(open(format.0, format.1));
            })
            .map_err(|error| AudioOutputError::Stream(error.to_string()))?;
        Ok(Self {
            format,
            receiver: Some(receiver),
            worker,
        })
    }
}

/// One in-flight device at a time, including while a discarded exclusive
/// ALSA device is closing. Dropping the opener never joins a driver thread.
pub(super) struct Opening<T> {
    pending: Option<Pending<T>>,
    decoder: Option<(AudioConfig, Decoder)>,
    /// The pending device began to open when the host app was launched.
    early: bool,
}

impl<T: Send + 'static> Opening<T> {
    pub(super) fn new(pending: Option<Pending<T>>) -> Self {
        Self {
            early: pending.is_some(),
            pending,
            decoder: None,
        }
    }

    /// Poll, and let `attach` reject a device that has failed since it was
    /// opened. A launch can take minutes, in which the user may have plugged
    /// in the headset that is to play. A failure from that time says nothing
    /// about now, so try once more before reporting one.
    pub(super) fn poll_attached<U>(
        &mut self,
        config: AudioConfig,
        open: impl FnOnce(u32, u16) -> Result<T, AudioOutputError> + Clone + Send + 'static,
        attach: impl Fn(Decoder, T) -> Result<U, AudioOutputError>,
    ) -> Poll<Result<U, AudioOutputError>> {
        let result = ready!(self.poll(config, open.clone()));
        let result = result.and_then(|(decoder, device)| attach(decoder, device));
        if std::mem::take(&mut self.early) && result.is_err() {
            return self.poll_attached(config, open, attach);
        }
        Poll::Ready(result)
    }

    pub(super) fn poll(
        &mut self,
        config: AudioConfig,
        open: impl FnOnce(u32, u16) -> Result<T, AudioOutputError> + Send + 'static,
    ) -> Poll<Result<(Decoder, T), AudioOutputError>> {
        // Keep the untouched decoder across packet arrivals and device retries.
        if self
            .decoder
            .as_ref()
            .is_none_or(|(last, _)| *last != config)
        {
            self.decoder = match Decoder::new(config) {
                Ok(decoder) => Some((config, decoder)),
                Err(error) => {
                    if let Some(pending) = &mut self.pending {
                        pending.receiver.take();
                    }
                    return Poll::Ready(Err(error));
                }
            };
        }

        let format = (config.sample_rate as u32, config.channel_count as u16);
        if let Some(pending) = &mut self.pending
            && (pending.format != format || pending.receiver.is_none())
        {
            pending.receiver.take();
            if !pending.worker.is_finished() {
                return Poll::Pending;
            }
            self.pending = None;
            self.early = false;
        }
        let Some(receiver) = self.pending.as_ref().and_then(|p| p.receiver.as_ref()) else {
            self.pending = Some(Pending::begin(format, open)?);
            return Poll::Pending;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return Poll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => Err(AudioOutputError::Stream(
                "audio device worker exited without a result".into(),
            )),
        };
        self.pending = None;
        let device = result?;
        let (_, decoder) = self.decoder.take().expect("validated audio layout");
        Poll::Ready(Ok((decoder, device)))
    }
}

impl AudioOutput {
    pub(crate) fn prepare(layout: AudioConfiguration) -> Option<PendingPlayback> {
        // Failure to spawn is recoverable on the negotiated worker. Actual
        // device failures go through the channel and use normal retry delays.
        Pending::prepare(layout, open_playback)
            .ok()
            .map(PendingPlayback)
    }
}

impl StreamOpener {
    pub(crate) fn new(pending: Option<PendingPlayback>) -> Self {
        Self(Opening::new(pending.map(|p| p.0)))
    }

    pub(crate) fn poll(
        &mut self,
        config: AudioConfig,
    ) -> Poll<Result<AudioOutput, AudioOutputError>> {
        self.0
            .poll_attached(config, open_playback, |decoder, playback| {
                // Attach first, because only the finished output closes a
                // failed device without waiting for its driver.
                let output = AudioOutput::attach(decoder, playback);
                match output.failure() {
                    Some(error) => Err(AudioOutputError::Stream(error.to_owned())),
                    None => Ok(output),
                }
            })
    }
}
