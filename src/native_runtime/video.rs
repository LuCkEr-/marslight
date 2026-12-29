//! Decoder selection, keyframe recovery and the video worker.

use super::*;
use crate::{
    media::{ColorInfo, DecodedBatch, UnitInfo, VideoDecodeError},
    session::VideoQueue,
};

/// Show something at least this often while catching up. Skipping pixels is
/// meant to hide a burst, not to freeze the picture on a slow computer.
pub(super) const CATCH_UP_REFRESH: Duration = Duration::from_millis(50);
/// A keyframe usually repairs the picture before anyone could read about it.
const WORTH_REPORTING: Duration = Duration::from_secs(1);
const DECODER_KEEPS_STOPPING: &str = "The video decoder keeps stopping. \
    Choose another video codec in Preferences, then connect again.";
const NO_DECODER_LEFT: &str = "This computer cannot decode the video that the host sends. \
    Turn off YUV 4:4:4 or choose another video codec in Preferences, then connect again.";

pub(super) enum VideoDecoder {
    #[cfg(hardware_decoder)]
    Accelerated {
        device: Box<crate::hardware_video::HardwareDecoder>,
        codec: crate::protocol::VideoCodec,
        recovering: bool,
    },
    #[cfg(feature = "software-video")]
    H264(crate::media::H264Decoder),
    #[cfg(feature = "software-hevc")]
    Hevc(Box<crate::media::HevcDecoder>),
    #[cfg(feature = "software-av1")]
    Av1(Box<crate::media::Av1Decoder>),
}

#[derive(Clone, Copy)]
pub(super) struct VideoUnit<'a> {
    pub(super) data: &'a [u8],
    pub(super) frame_number: i32,
    pub(super) presentation_time_us: u64,
    pub(super) hdr: bool,
    pub(super) colorspace: u8,
    pub(super) keyframe: bool,
    /// Decode it for later frames only. A newer picture is already waiting.
    pub(super) superseded: bool,
}

impl VideoUnit<'_> {
    fn info(&self) -> UnitInfo {
        UnitInfo {
            frame_number: self.frame_number,
            presentation_time_us: self.presentation_time_us,
            color: ColorInfo::negotiated(self.colorspace, self.hdr),
        }
    }
}

#[derive(Debug)]
pub(super) enum VideoProblem {
    RequestKeyframe,
    Failed(String),
    /// Neither another keyframe nor a new decoder would help.
    Unsupported(String),
    /// The decoder is gone. Only a new one can continue.
    Stopped,
}

impl From<VideoDecodeError> for VideoProblem {
    fn from(error: VideoDecodeError) -> Self {
        match error {
            VideoDecodeError::Stopped => Self::Stopped,
            VideoDecodeError::Unsupported(reason) => Self::Unsupported(reason),
            error => Self::Failed(error.to_string()),
        }
    }
}

type Decoded = Result<Option<DecodedBatch>, VideoProblem>;

/// How long to wait for a keyframe before asking for another one.
const KEYFRAME_PATIENCE: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct KeyframeRecovery {
    retry_at: Option<Instant>,
    /// The last request that has not led to a picture yet.
    unanswered: Option<Instant>,
}

impl KeyframeRecovery {
    /// Asks at once, unless the keyframe of the last request failed as well.
    /// common-c passes on every request, and a host that answers each of them
    /// sends nothing but keyframes.
    pub(super) fn request(&mut self, now: Instant, commands: &RuntimeCommandQueue) {
        let next = self.unanswered.map(|asked| asked + KEYFRAME_PATIENCE);
        if let Some(next) = next.filter(|next| now < *next) {
            self.retry_at = Some(next);
            return;
        }
        self.unanswered = Some(now);
        self.expect(now);
        commands.idr_requested.store(true, Ordering::Release);
        commands.wake_worker();
    }

    /// Someone else has asked for the keyframe. Only repeat that if it fails.
    pub(super) fn expect(&mut self, now: Instant) {
        self.retry_at = Some(now + KEYFRAME_PATIENCE);
    }

    /// The stream shows pictures, so the next loss is a new one.
    pub(super) fn decoded(&mut self) {
        self.unanswered = None;
    }

    /// The unit after a loss is a keyframe or a picture that avoids the lost
    /// ones. The stream may have moved to a decoder that needs the former.
    fn after_loss(&mut self, continues: bool, now: Instant, commands: &RuntimeCommandQueue) {
        if !continues && self.retry_at.is_none() {
            self.request(now, commands);
        }
    }

    pub(super) fn accept(
        &mut self,
        keyframe: bool,
        now: Instant,
        commands: &RuntimeCommandQueue,
    ) -> bool {
        if keyframe {
            self.retry_at = None;
        }
        let Some(deadline) = self.retry_at else {
            return true;
        };
        // Units from before the request can still be in the queue. Never submit
        // unreferenced interframes into a fresh decoder.
        if now >= deadline {
            self.request(now, commands);
        }
        false
    }
}

/// Tells a glitch from a failure that the user has to know about.
#[derive(Default)]
pub(super) struct DecoderHealth {
    /// The first moment without a picture and the latest reason.
    failing: Option<(Instant, String)>,
    reported: bool,
    restarts: Restarts,
}

impl DecoderHealth {
    pub(super) fn failed(&mut self, now: Instant, reason: String) {
        let since = self.failing.as_ref().map_or(now, |(since, _)| *since);
        self.failing = Some((since, reason));
    }

    /// The change to tell the user about, if there is one.
    pub(super) fn notice(&mut self, now: Instant, decoded: bool) -> Option<NativeRuntimeEvent> {
        if decoded {
            self.failing = None;
            return std::mem::take(&mut self.reported)
                .then_some(NativeRuntimeEvent::MediaRecovered);
        }
        let (since, reason) = self.failing.as_ref()?;
        if self.reported || now.saturating_duration_since(*since) < WORTH_REPORTING {
            return None;
        }
        self.reported = true;
        Some(NativeRuntimeEvent::MediaFailed(reason.clone()))
    }
}

/// When to go back from software to the GPU. A driver restart takes the device
/// away for a moment, but a stream can go on for hours.
#[cfg(hardware_decoder)]
#[derive(Default)]
pub(super) struct GpuReturn {
    worked: bool,
    failures: u32,
    failed_at: Option<Instant>,
    retry_at: Option<Instant>,
}

#[cfg(hardware_decoder)]
impl GpuReturn {
    /// Doubled after each failure, so a broken driver costs a few keyframes.
    /// All waits together outlast the update of a driver.
    const FIRST_WAIT: Duration = Duration::from_secs(1);
    const RETRIES: u32 = 5;
    /// A failure this long after the previous one is a new event.
    const STABLE: Duration = Duration::from_secs(60);

    pub(super) fn worked(&mut self) {
        self.worked = true;
    }

    /// A GPU that never showed a picture of this stream cannot decode it.
    pub(super) fn failed(&mut self, now: Instant) {
        if !self.worked {
            return;
        }
        let previous = self.failed_at.replace(now);
        if previous.is_some_and(|at| now.saturating_duration_since(at) >= Self::STABLE) {
            self.failures = 0;
        }
        self.retry_at =
            (self.failures < Self::RETRIES).then(|| now + Self::FIRST_WAIT * (1 << self.failures));
        self.failures += 1;
    }

    /// True once for each time the GPU should be tried again.
    pub(super) fn due(&mut self, now: Instant) -> bool {
        self.retry_at.take_if(|at| now >= *at).is_some()
    }
}

impl VideoDecoder {
    #[cfg(hardware_decoder)]
    fn accelerated(codec: crate::protocol::VideoCodec) -> Result<Self, String> {
        Ok(Self::Accelerated {
            device: Box::new(crate::hardware_video::HardwareDecoder::new(codec)?),
            codec,
            recovering: false,
        })
    }

    #[cfg(hardware_decoder)]
    fn is_accelerated(&self) -> bool {
        matches!(self, Self::Accelerated { .. })
    }

    pub(super) fn preferred(
        codec: Option<crate::protocol::VideoCodec>,
        _accelerate: bool,
    ) -> Result<Self, String> {
        #[cfg(hardware_decoder)]
        if _accelerate && let Some(format) = codec {
            match Self::accelerated(format) {
                Ok(decoder) => return Ok(decoder),
                Err(error) => crate::log!("Using software decoding: {error}"),
            }
        }
        Self::new(codec)
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            #[cfg(hardware_decoder)]
            Self::Accelerated { device, .. } => device.label(),
            _ => "Software",
        }
    }

    /// The codec selected by negotiation, never the requested preference
    /// (which may be Auto). A fallback keeps this codec.
    fn format(&self) -> crate::protocol::VideoCodec {
        use crate::protocol::VideoCodec;
        match self {
            #[cfg(hardware_decoder)]
            Self::Accelerated { codec, .. } => *codec,
            #[cfg(feature = "software-video")]
            Self::H264(_) => VideoCodec::H264,
            #[cfg(feature = "software-hevc")]
            Self::Hevc(_) => VideoCodec::Hevc,
            #[cfg(feature = "software-av1")]
            Self::Av1(_) => VideoCodec::Av1,
        }
    }

    pub(super) fn codec(&self) -> Option<&'static str> {
        let codec = self.format();
        (codec != crate::protocol::VideoCodec::Auto).then(|| codec.label())
    }

    pub(super) fn traits(&self) -> crate::session::DecoderTraits {
        crate::session::DecoderTraits {
            slices_per_frame: self.slices_per_frame(),
            continues_after_loss: self.continues_after_loss(),
        }
    }

    /// Only the AV1 crate decodes parts of one picture in parallel.
    pub(super) fn slices_per_frame(&self) -> u8 {
        match self {
            #[cfg(feature = "software-av1")]
            Self::Av1(_) => crate::media::Av1Decoder::preferred_tiles(),
            #[allow(unreachable_patterns)]
            _ => 1,
        }
    }

    /// Whether the host may answer a loss with a picture that refers to older
    /// ones than those that got lost, in place of a keyframe. H.264 is left
    /// out as in Moonlight, because its levels allow few older pictures at
    /// high resolutions.
    pub(super) fn continues_after_loss(&self) -> bool {
        match self {
            #[cfg(hardware_decoder)]
            Self::Accelerated { device, codec, .. } => {
                *codec != crate::protocol::VideoCodec::H264 && device.continues_after_loss()
            }
            #[cfg(feature = "software-video")]
            Self::H264(_) => false,
            #[allow(unreachable_patterns)]
            _ => true,
        }
    }

    pub(super) fn new(codec: Option<crate::protocol::VideoCodec>) -> Result<Self, String> {
        match codec {
            #[cfg(feature = "software-video")]
            Some(crate::protocol::VideoCodec::H264) => crate::media::H264Decoder::new()
                .map(Self::H264)
                .map_err(|error| error.to_string()),
            #[cfg(feature = "software-hevc")]
            Some(crate::protocol::VideoCodec::Hevc) => Ok(Self::Hevc(Box::default())),
            #[cfg(feature = "software-av1")]
            Some(crate::protocol::VideoCodec::Av1) => crate::media::Av1Decoder::new()
                .map(|decoder| Self::Av1(Box::new(decoder)))
                .map_err(|error| error.to_string()),
            Some(codec) => Err(format!("this build has no {} decoder", codec.label())),
            None => Err("media negotiation did not select a video codec".into()),
        }
    }

    #[cfg(any(all(test, feature = "software-video"), hardware_decoder,))]
    pub(super) fn retry_in_software(
        &mut self,
        codec: crate::protocol::VideoCodec,
        unit: VideoUnit<'_>,
    ) -> Decoded {
        *self = Self::new(Some(codec)).map_err(VideoProblem::Failed)?;
        if !unit.keyframe {
            return Err(VideoProblem::RequestKeyframe);
        }
        self.decode(unit)
    }

    pub(super) fn decode(&mut self, unit: VideoUnit<'_>) -> Decoded {
        if unit.data.is_empty() {
            return Err(VideoProblem::RequestKeyframe);
        }
        match self {
            #[cfg(hardware_decoder)]
            Self::Accelerated {
                device,
                codec,
                recovering,
            } => {
                let decoded = device.decode_with_colorspace(
                    unit.data,
                    unit.frame_number,
                    unit.presentation_time_us,
                    unit.hdr,
                    unit.colorspace,
                    !unit.superseded,
                );
                // This costs far more than sharing textures. Under Linux every
                // picture takes that way.
                #[cfg(windows)]
                if let Some(reason) = device.copy_reason() {
                    crate::log!("Copying pictures from the GPU through memory: {reason}");
                }
                match decoded {
                    Ok(batch) => {
                        // A replacement keyframe alone does not prove that
                        // interframe decoding is working again.
                        if batch.is_some() && !unit.keyframe {
                            *recovering = false;
                        }
                        Ok(batch)
                    }
                    Err(error) if error.request_keyframe(unit.keyframe, *recovering) => {
                        *recovering = true;
                        Err(VideoProblem::RequestKeyframe)
                    }
                    Err(error) => {
                        crate::log!("Switching to software decoding: {error}");
                        let codec = *codec;
                        self.retry_in_software(codec, unit)
                    }
                }
            }
            #[cfg(feature = "software-video")]
            Self::H264(decoder) => {
                Ok(decoder.decode_latest(unit.data, unit.info(), !unit.superseded)?)
            }
            #[cfg(feature = "software-hevc")]
            Self::Hevc(decoder) => {
                Ok(decoder.decode_latest(unit.data, unit.info(), !unit.superseded)?)
            }
            #[cfg(feature = "software-av1")]
            Self::Av1(decoder) => {
                Ok(decoder.decode_latest(unit.data, unit.info(), !unit.superseded)?)
            }
        }
    }
}

/// Consume the bounded common-c queue directly, with no second encoded
/// backlog. Only the transport worker calls the C input and IDR APIs.
pub(super) fn decode_video(
    decoder: VideoDecoder,
    video: VideoQueue,
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
) {
    report_video_end(commands, events, || {
        decode_units(decoder, video, commands, VideoDecoder::decode)
    });
}

/// Without a worker the picture would freeze while the sound goes on, so the
/// stream ends with it, also after a panic outside of the decoder.
fn report_video_end(
    commands: &RuntimeCommandQueue,
    events: &mpsc::SyncSender<NativeRuntimeEvent>,
    decode: impl FnOnce() -> Result<(), String>,
) {
    let result =
        catch_unwind(AssertUnwindSafe(decode)).unwrap_or_else(|_| Err(INTERNAL_ERROR.into()));
    if let Err(reason) = result {
        // Critical delivery can block until the client drains its queue, so
        // stop the transport first.
        commands.request_stop();
        let _ = emit_runtime_event(events, NativeRuntimeEvent::VideoStopped(reason));
    }
}

pub(super) fn is_recent(presented: Option<Instant>, now: Instant) -> bool {
    presented.is_some_and(|at| now.saturating_duration_since(at) < CATCH_UP_REFRESH)
}

/// Returns an error if there is no decoder left that could continue.
pub(super) fn decode_units(
    decoder: VideoDecoder,
    video: VideoQueue,
    commands: &RuntimeCommandQueue,
    mut decode: impl FnMut(&mut VideoDecoder, VideoUnit<'_>) -> Decoded,
) -> Result<(), String> {
    commands.playback.lock().expect("playback counters").codec = decoder.codec();
    crate::log!(
        "Decoding {} with {}",
        decoder.codec().unwrap_or("video"),
        decoder.label()
    );
    let mut worker = Worker::new(decoder, commands);
    let mut previous = None;
    let mut waiting = None;
    while let Some(NativeEvent::VideoFrame {
        frame_number,
        frame_type,
        frame_host_processing_latency,
        received_at,
        presentation_time_us,
        hdr,
        colorspace,
        data,
        ..
    }) = waiting.take().or_else(|| video.units.recv().ok())
    {
        if commands.stop_requested() {
            break;
        }
        waiting = video.units.try_recv().ok();
        let unit = VideoUnit {
            data: &data,
            frame_number,
            presentation_time_us,
            hdr,
            colorspace,
            // FRAME_TYPE_IDR, moonlight-common-c/Limelight.h
            keyframe: frame_type == 1,
            superseded: waiting.is_some() && is_recent(worker.presented, Instant::now()),
        };
        let missing = worker.counters.missing_frames;
        worker.counters.receive(
            &mut previous,
            frame_number,
            data.len(),
            frame_host_processing_latency,
        );
        let overflows = video.overflows.load(Ordering::Relaxed);
        if std::mem::replace(&mut worker.counters.overflows, overflows) != overflows {
            // common-c has asked for a keyframe and delivers nothing until it
            // arrives. What is still queued would only delay that keyframe.
            worker.recovery.expect(Instant::now());
        }
        if worker.counters.missing_frames != missing && !unit.keyframe {
            let continues = worker.decoder.continues_after_loss();
            worker
                .recovery
                .after_loss(continues, Instant::now(), commands);
        }
        worker.process(unit, received_at, &mut decode)?;
    }
    Ok(())
}

/// A decoder and what it needs to remember from one unit to the next.
struct Worker<'a> {
    decoder: VideoDecoder,
    commands: &'a RuntimeCommandQueue,
    recovery: KeyframeRecovery,
    health: DecoderHealth,
    #[cfg(hardware_decoder)]
    gpu: GpuReturn,
    counters: VideoCounters,
    presented: Option<Instant>,
}

impl<'a> Worker<'a> {
    fn new(decoder: VideoDecoder, commands: &'a RuntimeCommandQueue) -> Self {
        Self {
            decoder,
            commands,
            recovery: KeyframeRecovery::default(),
            health: DecoderHealth::default(),
            #[cfg(hardware_decoder)]
            gpu: GpuReturn::default(),
            counters: VideoCounters::default(),
            presented: None,
        }
    }

    fn process(
        &mut self,
        unit: VideoUnit<'_>,
        received_at: Instant,
        decode: &mut impl FnMut(&mut VideoDecoder, VideoUnit<'_>) -> Decoded,
    ) -> Result<(), String> {
        let mut outputs = 0;
        let mut now = Instant::now();
        #[cfg(hardware_decoder)]
        if self.gpu.due(now) {
            self.return_to_gpu(unit.keyframe, now);
            now = Instant::now();
        }
        #[cfg(hardware_decoder)]
        let accelerated = self.decoder.is_accelerated();
        if self.recovery.accept(unit.keyframe, now, self.commands) {
            let started = now;
            self.counters.queue_us += micros(started.saturating_duration_since(received_at));
            // A panic would end this worker and leave the last picture on
            // screen for good. The decoder is replaced, so nothing sees the
            // state that it left behind.
            let result = catch_unwind(AssertUnwindSafe(|| decode(&mut self.decoder, unit)))
                .unwrap_or(Err(VideoProblem::Stopped));
            now = Instant::now();
            self.counters.decode_us += micros(now.saturating_duration_since(started));
            self.counters.decode_calls += 1;
            match result {
                Ok(Some(batch)) => {
                    self.recovery.decoded();
                    outputs = self.present(batch, now);
                }
                // A buffered decode must leave the pending frame in place.
                Ok(None) => {}
                Err(problem) => self.recover(problem, now)?,
            }
        }
        #[cfg(hardware_decoder)]
        if accelerated && !self.decoder.is_accelerated() {
            self.gpu.failed(now);
        } else if accelerated && outputs > 0 {
            self.gpu.worked();
        }
        self.publish(outputs);
        if let Some(notice) = self.health.notice(now, outputs > 0) {
            self.commands.set_video_notice(notice);
        }
        Ok(())
    }

    /// Tries the GPU again after the processor had to take over.
    #[cfg(hardware_decoder)]
    fn return_to_gpu(&mut self, keyframe: bool, now: Instant) {
        match VideoDecoder::accelerated(self.decoder.format()) {
            Ok(device) => {
                crate::log!("Decoding on the GPU again");
                self.decoder = device;
                if !keyframe {
                    self.recovery.request(now, self.commands);
                }
            }
            Err(_) => self.gpu.failed(now),
        }
    }

    /// Returns how many pictures the batch stands for.
    fn present(&mut self, batch: DecodedBatch, now: Instant) -> u64 {
        let outputs = batch.replaced + u64::from(batch.latest.is_some());
        if batch.latest.is_some() {
            self.presented = Some(now);
        }
        self.counters.skipped_frames += batch.replaced;
        self.counters.replaced_frames += self.commands.present(batch);
        outputs
    }

    /// Asks for a keyframe, after replacing the decoder if it is gone.
    fn recover(&mut self, problem: VideoProblem, now: Instant) -> Result<(), String> {
        self.counters.decode_errors += 1;
        self.recovery.request(now, self.commands);
        let reason = match problem {
            VideoProblem::RequestKeyframe => "the picture was damaged".into(),
            VideoProblem::Failed(reason) => reason,
            VideoProblem::Unsupported(reason) => {
                crate::log!("No decoder is left for this stream: {reason}");
                return Err(NO_DECODER_LEFT.into());
            }
            VideoProblem::Stopped if self.health.restarts.allowed(now) => {
                crate::log!("The video decoder stopped. Starting a new one.");
                self.decoder = VideoDecoder::new(Some(self.decoder.format()))?;
                "the decoder stopped".into()
            }
            VideoProblem::Stopped => return Err(DECODER_KEEPS_STOPPING.into()),
        };
        self.health.failed(now, reason);
        Ok(())
    }

    /// One short publication per unit, including skipped and failed units.
    /// Never hold the playback lock while decoding, freeing pixels or sending
    /// events. Audio and input also update this snapshot.
    fn publish(&self, outputs: u64) {
        let mut playback = self.commands.playback.lock().expect("playback counters");
        playback.video = self.counters;
        if outputs > 0 {
            playback.decoder = Some(self.decoder.label());
            playback.decoded_frames += outputs;
        }
    }
}
