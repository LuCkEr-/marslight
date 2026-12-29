//! Software video decoding and presentation buffers.
//!
//! The native transport delivers codec packets from common-c. The decoders in
//! `software` keep the state of one stream each, and `convert` turns their
//! pictures into frames that can be handed to a UI renderer without retaining
//! decoder buffers.

mod convert;
#[cfg(all(test, any(feature = "software-hevc", feature = "software-av1")))]
pub(crate) mod loss_clips;
mod pool;
mod software;
mod tone_map;

pub use convert::{ColorInfo, Matrix, Plane, Sample, YuvImage, to_rgba, write_rgba};
pub use pool::{PicturePool, PooledPixels};
#[cfg(feature = "software-av1")]
pub use software::Av1Decoder;
#[cfg(feature = "software-video")]
pub use software::H264Decoder;
#[cfg(feature = "software-hevc")]
pub use software::HevcDecoder;
#[cfg(all(windows, hardware_decoder, feature = "software-hevc"))]
pub(crate) use software::hevc_matrix_code;

#[derive(Debug, thiserror::Error)]
pub enum VideoDecodeError {
    #[error("could not create the video decoder: {0}")]
    Create(String),
    #[error("video decode failed: {0}")]
    Decode(String),
    /// Another keyframe would fail in the same way.
    #[error("this decoder does not support the stream: {0}")]
    Unsupported(String),
    /// The decoder is unusable from now on and has to be replaced.
    #[error("the video decoder stopped working")]
    Stopped,
    #[error("decoded frame dimensions are invalid")]
    InvalidDimensions,
}

/// What the transport knows about one encoded unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitInfo {
    pub frame_number: i32,
    pub presentation_time_us: u64,
    /// Used where the bitstream does not describe its own colours.
    pub color: ColorInfo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedVideoFrame {
    pub frame_number: i32,
    pub presentation_time_us: u64,
    /// The host sent HDR10. The pixels are sRGB like those of any other frame.
    pub hdr: bool,
    pub width: u32,
    pub height: u32,
    pub pixels: FramePixels,
}

/// Where a decoded picture lives. Cloning never copies a GPU texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FramePixels {
    /// RGBA8 pixels in row-major order.
    Rgba(Vec<u8>),
    /// The same in memory that the decoder wants back.
    Pooled(std::sync::Arc<PooledPixels>),
    /// A converted texture on the GPU that the window can open directly.
    #[cfg(all(windows, hardware_decoder))]
    Shared(std::sync::Arc<crate::hardware_video::SharedTexture>),
}

impl FramePixels {
    /// The pixels if they are already in memory.
    pub fn as_rgba(&self) -> Option<&[u8]> {
        match self {
            Self::Rgba(rgba) => Some(rgba),
            Self::Pooled(pixels) => Some((**pixels).as_ref()),
            #[cfg(all(windows, hardware_decoder))]
            Self::Shared(_) => None,
        }
    }

    /// RGBA8 pixels in row-major order, downloaded from the GPU if needed.
    pub fn into_rgba(self) -> Result<Vec<u8>, VideoDecodeError> {
        match self {
            Self::Rgba(rgba) => Ok(rgba),
            Self::Pooled(pixels) => Ok(std::sync::Arc::try_unwrap(pixels)
                .map_or_else(|shared| (*shared).as_ref().to_vec(), PooledPixels::into_vec)),
            #[cfg(all(windows, hardware_decoder))]
            Self::Shared(texture) => texture.to_rgba().map_err(VideoDecodeError::Decode),
        }
    }
}

/// One decoder call can release several pictures in display order. The
/// streaming worker only needs pixels from the last one for its single slot.
pub(crate) struct DecodedBatch {
    /// Missing if the caller asked for no pixels.
    pub(crate) latest: Option<DecodedVideoFrame>,
    /// Pictures that were decoded and not converted.
    pub(crate) replaced: u64,
}

impl From<DecodedVideoFrame> for DecodedBatch {
    fn from(latest: DecodedVideoFrame) -> Self {
        Self {
            latest: Some(latest),
            replaced: 0,
        }
    }
}

impl DecodedBatch {
    fn convert_latest<T>(
        pictures: impl IntoIterator<Item = T>,
        convert: Option<impl FnOnce(T) -> Result<DecodedVideoFrame, VideoDecodeError>>,
    ) -> Result<Option<Self>, VideoDecodeError> {
        let Some((index, picture)) = pictures.into_iter().enumerate().last() else {
            return Ok(None);
        };
        let earlier = index as u64;
        Ok(Some(match convert {
            Some(convert) => Self {
                latest: Some(convert(picture)?),
                replaced: earlier,
            },
            None => Self {
                latest: None,
                replaced: earlier + 1,
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_drains_every_picture_but_only_converts_the_last() {
        let mut drained = 0;
        let pictures = (1..=4).inspect(|_| drained += 1);
        let convert = |frame_number| {
            assert_eq!(frame_number, 4);
            Ok(DecodedVideoFrame {
                frame_number,
                presentation_time_us: 0,
                hdr: false,
                width: 1,
                height: 1,
                pixels: FramePixels::Rgba(vec![0; 4]),
            })
        };
        let batch = DecodedBatch::convert_latest(pictures, Some(convert))
            .unwrap()
            .unwrap();
        assert_eq!(drained, 4);
        assert_eq!(batch.replaced, 3);
        assert_eq!(batch.latest.unwrap().frame_number, 4);

        type Convert = fn(i32) -> Result<DecodedVideoFrame, VideoDecodeError>;
        let unwanted = DecodedBatch::convert_latest(1..=4, None::<Convert>)
            .unwrap()
            .unwrap();
        assert!(unwanted.latest.is_none());
        assert_eq!(unwanted.replaced, 4);

        let failing: Convert = |_| Err(VideoDecodeError::InvalidDimensions);
        assert!(
            DecodedBatch::convert_latest([], Some(failing))
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            DecodedBatch::convert_latest(1..=2, Some(failing)),
            Err(VideoDecodeError::InvalidDimensions)
        ));
    }
}
