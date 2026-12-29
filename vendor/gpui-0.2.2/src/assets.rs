// Modified for Marslight, 2026. See VENDOR_NOTICES.md.
use crate::{DevicePixels, Pixels, Result, SharedString, Size, size};
use smallvec::SmallVec;

use image::{Delay, Frame};
use std::{
    borrow::Cow,
    fmt,
    hash::Hash,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};

/// A source of assets for this app to use.
pub trait AssetSource: 'static + Send + Sync {
    /// Load the given asset from the source path.
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>>;

    /// List the assets at the given path.
    fn list(&self, path: &str) -> Result<Vec<SharedString>>;
}

impl AssetSource for () {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

/// A unique identifier for the image cache
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ImageId(pub usize);

#[derive(PartialEq, Eq, Hash, Clone)]
pub(crate) struct RenderImageParams {
    pub(crate) image_id: ImageId,
    pub(crate) frame_index: usize,
    // Marslight: video frames may reuse retired tiles of the same size.
    pub(crate) stream: bool,
}

/// Identity needed to retire an image's atlas entries without retaining
/// the CPU-side pixels while waiting for the GPU to finish drawing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RenderImageKey {
    pub(crate) id: ImageId,
    pub(crate) frames: usize,
    pub(crate) stream: bool,
}

/// Marslight: a BGRA8 picture that another Direct3D 11 device has drawn.
#[cfg(target_os = "windows")]
pub trait SharedTexture: Send + Sync {
    /// An NT handle from `IDXGIResource1::CreateSharedHandle`. The texture has
    /// a keyed mutex that both sides acquire and release with key 0.
    fn handle(&self) -> std::os::windows::io::BorrowedHandle<'_>;

    /// The renderer cannot use this texture, for example because it runs on
    /// another adapter. The caller should supply pixels from now on.
    fn reject(&self, reason: &dyn std::fmt::Display);
}

/// A cached image with one byte order shared by all its frames.
pub struct RenderImage {
    /// The ID associated with this image
    pub id: ImageId,
    /// The scale factor of this image on render.
    pub(crate) scale_factor: f32,
    rgba: bool,
    data: SmallVec<[Frame; 1]>,
    pixels: Option<(std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>, Size<DevicePixels>)>,
    #[cfg(target_os = "windows")]
    shared: Option<(std::sync::Arc<dyn SharedTexture>, Size<DevicePixels>)>,
}

impl PartialEq for RenderImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for RenderImage {}

impl RenderImage {
    /// Create an image from frames containing BGRA bytes.
    pub fn new(data: impl Into<SmallVec<[Frame; 1]>>) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

        Self {
            id: ImageId(NEXT_ID.fetch_add(1, SeqCst)),
            scale_factor: 1.0,
            rgba: false,
            data: data.into(),
            pixels: None,
            #[cfg(target_os = "windows")]
            shared: None,
        }
    }

    /// Create an image from RGBA frames without rewriting the pixels.
    /// Marslight's Linux and Windows shaders correct channel order when
    /// sampling the shared BGRA atlas.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn new_rgba(data: impl Into<SmallVec<[Frame; 1]>>) -> Self {
        Self {
            rgba: true,
            ..Self::new(data)
        }
    }

    /// Marslight: create an image from RGBA pixels that stay with their owner,
    /// which learns through its Drop that the image is gone and can then use
    /// the memory again. Returns nothing if the length does not fit the size.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn from_pixels(
        pixels: std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>,
        size: Size<DevicePixels>,
    ) -> Option<Self> {
        let [width, height] = [size.width, size.height].map(|side| usize::try_from(side.0).ok());
        let length = width?.checked_mul(height?)?.checked_mul(4)?;
        ((*pixels).as_ref().len() == length).then(|| Self {
            pixels: Some((pixels, size)),
            ..Self::new_rgba(SmallVec::new())
        })
    }

    /// Marslight: create an image from a texture on the GPU. The atlas copies
    /// it when the image is first painted, without going through the CPU.
    #[cfg(target_os = "windows")]
    pub fn from_shared_texture(
        texture: std::sync::Arc<dyn SharedTexture>,
        size: Size<DevicePixels>,
    ) -> Self {
        Self {
            shared: Some((texture, size)),
            ..Self::new(SmallVec::new())
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn shared_texture(&self) -> Option<&dyn SharedTexture> {
        self.shared.as_ref().map(|(texture, _)| texture.as_ref())
    }

    /// Video frames are the images that arrive as RGBA or as GPU textures.
    pub(crate) fn is_stream(&self) -> bool {
        #[cfg(target_os = "windows")]
        if self.shared.is_some() {
            return true;
        }
        self.rgba
    }

    /// Whether this image stores RGBA bytes instead of the default BGRA.
    pub fn is_rgba(&self) -> bool {
        self.rgba
    }

    /// Capture the key for a later call to `Window::drop_image_by_key`.
    pub fn atlas_key(&self) -> RenderImageKey {
        RenderImageKey {
            id: self.id,
            frames: self.frame_count(),
            stream: self.is_stream(),
        }
    }

    /// Borrow the original frame bytes in the order supplied at construction.
    pub fn as_bytes(&self, frame_index: usize) -> Option<&[u8]> {
        if let Some((pixels, _)) = &self.pixels {
            return (frame_index == 0).then(|| (**pixels).as_ref());
        }
        self.data
            .get(frame_index)
            .map(|frame| frame.buffer().as_raw().as_slice())
    }

    /// Get the size of this image, in pixels.
    pub fn size(&self, frame_index: usize) -> Size<DevicePixels> {
        if let Some((_, size)) = &self.pixels {
            return *size;
        }
        #[cfg(target_os = "windows")]
        if let Some((_, size)) = &self.shared {
            return *size;
        }
        let (width, height) = self.data[frame_index].buffer().dimensions();
        size(width.into(), height.into())
    }

    /// Get the size of this image, in pixels for display, adjusted for the scale factor.
    pub(crate) fn render_size(&self, frame_index: usize) -> Size<Pixels> {
        self.size(frame_index)
            .map(|v| (v.0 as f32 / self.scale_factor).into())
    }

    /// Get the delay of this frame from the previous
    pub fn delay(&self, frame_index: usize) -> Delay {
        self.data
            .get(frame_index)
            .map_or(Delay::from_numer_denom_ms(0, 1), Frame::delay)
    }

    /// Get the number of frames for this image.
    pub fn frame_count(&self) -> usize {
        if self.pixels.is_some() {
            return 1;
        }
        #[cfg(target_os = "windows")]
        if self.shared.is_some() {
            return 1;
        }
        self.data.len()
    }
}

impl fmt::Debug for RenderImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageData")
            .field("id", &self.id)
            .field("size", &self.size(0))
            .finish()
    }
}
