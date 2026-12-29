//! Hardware video decoding: NVDEC and VA-API through FFmpeg on Linux, and
//! Media Foundation on Direct3D 11 on Windows.
//!
//! Every backend opens a real device for the negotiated codec and accepts only
//! pictures that live on the GPU, so a system decoder that quietly falls back
//! to the CPU never hides behind a hardware label. The video worker switches to
//! Marslight's own software decoders whenever a device fails, and tries a new
//! device a little later.

#[cfg(windows)]
mod d3d11;
#[cfg(marslight_ffmpeg)]
mod ffmpeg;
#[cfg(windows)]
mod media_foundation;

#[cfg(windows)]
pub use d3d11::SharedTexture;
#[cfg(marslight_ffmpeg)]
pub use ffmpeg::HardwareDecoder;
#[cfg(windows)]
pub use media_foundation::HardwareDecoder;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DecodeError {
    /// The access unit was damaged. The device can continue from a keyframe.
    #[error("{0}")]
    Packet(String),
    /// The device or its driver failed and must not be used again.
    #[error("{0}")]
    Device(String),
}

impl From<String> for DecodeError {
    fn from(error: String) -> Self {
        Self::Device(error)
    }
}

impl DecodeError {
    pub(crate) fn request_keyframe(&self, keyframe: bool, recovering: bool) -> bool {
        matches!(self, Self::Packet(_)) && !keyframe && !recovering
    }
}

/// What the transport knew about a packet when it was submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    frame_number: i32,
    presentation_time_us: u64,
    hdr: bool,
    colorspace: u8,
}

const HISTORY: usize = 32;
const MAX_EMPTY_PACKETS: u8 = 16;

/// Pairs pictures with the packets they came from. Host timestamps can repeat,
/// so the decoder gets a unique token and the original metadata is kept here
/// through any reordering inside the codec.
#[derive(Default)]
struct Stamps {
    sequence: i64,
    pending: [Option<(i64, Stamp)>; HISTORY],
    empty_packets: u8,
}

impl Stamps {
    fn record(&mut self, stamp: Stamp) -> i64 {
        self.sequence += 1;
        self.pending[self.sequence as usize % HISTORY] = Some((self.sequence, stamp));
        self.sequence
    }

    fn resolve(&mut self, token: i64, device: &str) -> Result<Stamp, DecodeError> {
        self.empty_packets = 0;
        self.pending[token as usize % HISTORY]
            .filter(|(recorded, _)| *recorded == token)
            .map(|(_, stamp)| stamp)
            .ok_or_else(|| format!("{device} returned an unknown frame timestamp").into())
    }

    /// Give a reordered stream time to prime, but do not leave the player
    /// waiting forever for an unusable device.
    fn missed(&mut self, device: &str) -> Result<(), DecodeError> {
        self.empty_packets = self.empty_packets.saturating_add(1);
        if self.empty_packets >= MAX_EMPTY_PACKETS {
            return Err(format!("{device} produced no hardware frames").into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
