//! NVDEC and VA-API decoding through the FFmpeg helper in native/hardware_video.c.

use super::{DecodeError, Stamp, Stamps};
use crate::{
    media::{
        ColorInfo, DecodedBatch, DecodedVideoFrame, FramePixels, PicturePool, Plane, Sample,
        YuvImage, write_rgba,
    },
    protocol::VideoCodec,
};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    mem::MaybeUninit,
    ptr::NonNull,
};

#[derive(Default)]
#[repr(C)]
struct Frame {
    token: i64,
    width: i32,
    height: i32,
}

/// The component positions come from FFmpeg's description of the format.
/// `plane` and `offset` are already part of `samples`.
#[derive(Clone, Copy)]
#[repr(C)]
struct NativePlane {
    samples: *const u8,
    stride: i32,
    step: i32,
    plane: i32,
    offset: i32,
}

/// Mirrors `MlPicture`.
#[repr(C)]
struct Picture {
    planes: [NativePlane; 3],
    halved_across: i32,
    halved_down: i32,
    bit_depth: i32,
    padding: i32,
    matrix: i32,
    transfer: i32,
    full_range: i32,
}

unsafe extern "C" {
    fn ml_hw_open(
        codec: *const c_char,
        device: *const c_char,
        render_node: *const c_char,
        error: *mut c_char,
        size: usize,
    ) -> *mut c_void;
    fn ml_hw_close(decoder: *mut c_void);
    fn ml_hw_decode(
        decoder: *mut c_void,
        input: *const u8,
        len: usize,
        token: i64,
        frame: *mut Frame,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
    fn ml_hw_download(
        decoder: *mut c_void,
        picture: *mut Picture,
        error: *mut c_char,
        size: usize,
    ) -> c_int;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Nvdec,
    Vaapi,
}

impl Backend {
    fn device_name(self) -> &'static CStr {
        match self {
            Self::Nvdec => c"cuda",
            Self::Vaapi => c"vaapi",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Nvdec => "NVDEC",
            Self::Vaapi => "VA-API",
        }
    }

    fn error(self, message: &[u8]) -> String {
        let detail = CStr::from_bytes_until_nul(message)
            .unwrap_or(c"unknown FFmpeg error")
            .to_string_lossy();
        format!("{}: {detail}", self.label())
    }
}

fn from_submit(status: i32, error: String) -> DecodeError {
    match status {
        -2 => DecodeError::Packet(error),
        _ => DecodeError::Device(error),
    }
}

struct Device {
    handle: NonNull<c_void>,
    backend: Backend,
    pool: PicturePool,
}

// SAFETY: Each handle owns a distinct AVCodecContext, its hardware
// device and its frames. FFmpeg manages device context binding per call.
// Moving ownership to the worker never shares these objects.
unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: Only a successful ml_hw_open constructs a Device.
        // Its unique handle is freed exactly once, after the last use.
        unsafe { ml_hw_close(self.handle.as_ptr()) };
    }
}

fn render_node(path: &str) -> Result<CString, String> {
    if !path
        .strip_prefix("/dev/dri/renderD")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(
            "MARSLIGHT_VAAPI_DEVICE must name a DRM render node such as /dev/dri/renderD128".into(),
        );
    }
    CString::new(path).map_err(|e| e.to_string())
}

impl Device {
    fn open(codec: &CStr, backend: Backend) -> Result<Self, String> {
        Self::open_at(codec, backend, None)
    }

    fn open_at(codec: &CStr, backend: Backend, node: Option<&CStr>) -> Result<Self, String> {
        let mut error = [0u8; 256];
        // SAFETY: All non-null strings are NUL-terminated and live
        // through device creation. The error buffer is
        // writable for the supplied length and borrowed only for this call.
        let handle = unsafe {
            ml_hw_open(
                codec.as_ptr(),
                backend.device_name().as_ptr(),
                node.map_or(std::ptr::null(), CStr::as_ptr),
                error.as_mut_ptr().cast(),
                error.len(),
            )
        };
        let handle = NonNull::new(handle).ok_or_else(|| backend.error(&error))?;
        Ok(Self {
            handle,
            backend,
            pool: PicturePool::default(),
        })
    }

    fn submit(&mut self, data: &[u8], token: i64) -> Result<Option<Frame>, DecodeError> {
        let mut frame = Frame::default();
        let mut error = [0u8; 256];
        // SAFETY: The native decoder copies the packet and retains no
        // pointers to data, frame or error after returning.
        let result = unsafe {
            ml_hw_decode(
                self.handle.as_ptr(),
                data.as_ptr(),
                data.len(),
                token,
                &mut frame,
                error.as_mut_ptr().cast(),
                error.len(),
            )
        };
        match result {
            1 => Ok(Some(frame)),
            0 => Ok(None),
            _ => Err(from_submit(result, self.backend.error(&error))),
        }
    }

    fn download(&mut self, frame: Frame, stamp: Stamp) -> Result<DecodedVideoFrame, String> {
        let mut picture = MaybeUninit::<Picture>::uninit();
        let mut error = [0u8; 256];
        // SAFETY: The buffers are writable for their full size and are
        // borrowed only for this call.
        let result = unsafe {
            ml_hw_download(
                self.handle.as_ptr(),
                picture.as_mut_ptr(),
                error.as_mut_ptr().cast(),
                error.len(),
            )
        };
        if result != 0 {
            return Err(self.backend.error(&error));
        }
        // SAFETY: Success means that every field is set and that the planes
        // hold a picture of this size. They stay valid until the next call,
        // which needs the exclusive borrow this function is holding.
        let picture = unsafe { picture.assume_init() };
        let color = picture.color(stamp);
        // SAFETY: As above.
        let pixels = self
            .pool
            .fill(|rgba| unsafe { picture.write_rgba(&frame, color, rgba) })?;
        Ok(DecodedVideoFrame {
            frame_number: stamp.frame_number,
            presentation_time_us: stamp.presentation_time_us,
            hdr: color.pq,
            width: frame.width as u32,
            height: frame.height as u32,
            pixels: FramePixels::Pooled(pixels.into()),
        })
    }
}

impl Picture {
    /// # Safety
    /// The planes must be readable and hold a picture of the frame's size.
    unsafe fn write_rgba(
        &self,
        frame: &Frame,
        color: ColorInfo,
        rgba: &mut Vec<u8>,
    ) -> Result<(), String> {
        // SAFETY: Passed on to the caller. The bit depth says which of the
        // two sample types the planes hold.
        unsafe {
            if self.bit_depth > 8 {
                self.convert::<u16>(frame, color, rgba)
            } else {
                self.convert::<u8>(frame, color, rgba)
            }
        }
    }

    unsafe fn convert<T: Sample>(
        &self,
        frame: &Frame,
        color: ColorInfo,
        rgba: &mut Vec<u8>,
    ) -> Result<(), String> {
        let (width, height) = frame.size()?;
        let (across, down) = (self.halved_across as u32, self.halved_down as u32);
        let chroma = (width.div_ceil(1 << across), height.div_ceil(1 << down));
        // SAFETY: Passed on to the caller. Chroma is smaller by the factors
        // that FFmpeg gives for the format.
        let [luma, cb, cr] = unsafe {
            [
                self.planes[0].samples::<T>(width, height)?,
                self.planes[1].samples::<T>(chroma.0, chroma.1)?,
                self.planes[2].samples::<T>(chroma.0, chroma.1)?,
            ]
        };
        let image = YuvImage {
            width,
            height,
            luma,
            cb,
            cr,
            subsampling: (across, down),
            bit_depth: self.bit_depth as u32,
            padding: self.padding as u32,
        };
        write_rgba(&image, color, rgba).map_err(|error| error.to_string())
    }

    fn color(&self, stamp: Stamp) -> ColorInfo {
        ColorInfo::negotiated(stamp.colorspace, stamp.hdr).signalled(
            self.matrix as u8,
            self.transfer as u8,
            self.full_range != 0,
        )
    }
}

impl NativePlane {
    /// # Safety
    /// The plane must hold `width` by `height` samples for as long as `'a`.
    unsafe fn samples<'a, T: Sample>(
        &self,
        width: usize,
        height: usize,
    ) -> Result<Plane<'a, T>, String> {
        let samples = self.samples.cast::<T>();
        let size = size_of::<T>();
        let (stride, step) = (self.stride as usize / size, self.step as usize / size);
        if self.stride <= 0
            || step == 0
            || stride * size != self.stride as usize
            || (width - 1) * step >= stride
            || !samples.is_aligned()
        {
            return Err("FFmpeg returned an unexpected picture layout".into());
        }
        let length = (height - 1) * stride + (width - 1) * step + 1;
        // SAFETY: The pointer is aligned, and this is exactly the distance
        // from the first sample to the last one that the caller vouches for.
        let samples = unsafe { std::slice::from_raw_parts(samples, length) };
        Ok(Plane {
            samples,
            stride,
            step,
        })
    }
}

impl Frame {
    fn size(&self) -> Result<(usize, usize), String> {
        if !(1..=8192).contains(&self.width) || !(1..=8192).contains(&self.height) {
            return Err(format!(
                "invalid hardware frame dimensions {}x{}",
                self.width, self.height
            ));
        }
        Ok((self.width as usize, self.height as usize))
    }
}

pub struct HardwareDecoder {
    device: Device,
    codec: &'static CStr,
    stamps: Stamps,
}

impl HardwareDecoder {
    pub fn new(codec: VideoCodec) -> Result<Self, String> {
        let codec = match codec {
            VideoCodec::Auto => return Err("select a video codec before decoding".into()),
            VideoCodec::H264 => c"h264",
            VideoCodec::Hevc => c"hevc",
            VideoCodec::Av1 => c"av1",
        };
        let device = if let Ok(path) = std::env::var("MARSLIGHT_VAAPI_DEVICE") {
            // A specific GPU can be requested on multi-adapter systems
            // or where FFmpeg's automatic DRM scan skips a virtual GPU.
            Device::open_at(codec, Backend::Vaapi, Some(&render_node(&path)?))?
        } else {
            Device::open(codec, Backend::Nvdec).or_else(|nvdec| {
                Device::open(codec, Backend::Vaapi).map_err(|vaapi| format!("{nvdec}, {vaapi}"))
            })?
        };
        Ok(Self {
            device,
            codec,
            stamps: Stamps::default(),
        })
    }

    pub fn label(&self) -> &'static str {
        self.device.backend.label()
    }

    /// Whether it decodes on after lost pictures that nothing refers to.
    /// Compared with a stream without losses on NVDEC. VA-API has a driver for
    /// each vendor, and Moonlight met one that showed glitches.
    pub(crate) fn continues_after_loss(&self) -> bool {
        self.device.backend == Backend::Nvdec
    }

    pub fn decode(
        &mut self,
        data: &[u8],
        frame_number: i32,
        presentation_time_us: u64,
        hdr: bool,
    ) -> Result<Option<DecodedVideoFrame>, String> {
        self.decode_with_colorspace(
            data,
            frame_number,
            presentation_time_us,
            hdr,
            if hdr { 2 } else { 0 },
            true,
        )
        .map(|batch| batch.and_then(|batch| batch.latest))
        .map_err(|error| error.to_string())
    }

    /// An unwanted picture is only a reference for later ones. It stays on
    /// the GPU, because copying and converting it takes longer than decoding.
    pub(crate) fn decode_with_colorspace(
        &mut self,
        data: &[u8],
        frame_number: i32,
        presentation_time_us: u64,
        hdr: bool,
        colorspace: u8,
        wanted: bool,
    ) -> Result<Option<DecodedBatch>, DecodeError> {
        if data.is_empty() {
            return Err(DecodeError::Packet("empty video decode unit".into()));
        }
        let token = self.stamps.record(Stamp {
            frame_number,
            presentation_time_us,
            hdr,
            colorspace,
        });
        let first_cuda_packet = token == 1 && self.device.backend == Backend::Nvdec;
        match self.decode_packet(data, token, wanted) {
            // Hardware negotiation often completes only after parsing
            // the first sequence header. Retry that same keyframe, never
            // a later interframe without its reference pictures.
            Err(nvdec) if first_cuda_packet => {
                self.device = Device::open(self.codec, Backend::Vaapi)
                    .map_err(|vaapi| format!("{nvdec}, {vaapi}"))?;
                self.decode_packet(data, token, wanted)
                    .map_err(|vaapi| DecodeError::Device(format!("{nvdec}, {vaapi}")))
            }
            result => result,
        }
    }

    fn decode_packet(
        &mut self,
        data: &[u8],
        token: i64,
        wanted: bool,
    ) -> Result<Option<DecodedBatch>, DecodeError> {
        let Some(frame) = self.device.submit(data, token)? else {
            return self.stamps.missed(self.label()).map(|()| None);
        };
        let stamp = self.stamps.resolve(frame.token, self.label())?;
        if !wanted {
            return Ok(Some(DecodedBatch {
                latest: None,
                replaced: 1,
            }));
        }
        self.device
            .download(frame, stamp)
            .map(|picture| Some(picture.into()))
            .map_err(DecodeError::Device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vaapi_render_device_must_be_a_drm_render_node() {
        assert_eq!(
            render_node("/dev/dri/renderD129").unwrap().as_c_str(),
            c"/dev/dri/renderD129"
        );
        for bad in [
            "",
            "129",
            "device-name",
            "/dev/dri/renderD",
            "/dev/dri/renderD128/other",
        ] {
            assert!(render_node(bad).is_err());
        }
    }

    #[test]
    fn only_a_damaged_packet_leaves_the_device_usable() {
        assert!(matches!(
            from_submit(-2, String::new()),
            DecodeError::Packet(_)
        ));
        assert!(matches!(
            from_submit(-1, String::new()),
            DecodeError::Device(_)
        ));
    }

    #[test]
    fn frame_dimensions_are_checked_before_the_planes_are_read() {
        for (width, height) in [(0, 1), (-1, 1), (8193, 10), (1, i32::MAX)] {
            assert!(frame(width, height).size().is_err());
        }
        assert_eq!(frame(3840, 2160).size(), Ok((3840, 2160)));
    }

    fn frame(width: i32, height: i32) -> Frame {
        Frame {
            token: 0,
            width,
            height,
        }
    }

    unsafe extern "C" {
        fn av_get_pix_fmt(name: *const c_char) -> c_int;
        fn ml_hw_layout(format: c_int, picture: *mut Picture) -> c_int;
    }

    fn layout(format: &CStr) -> Option<Picture> {
        // SAFETY: All fields are integers or a pointer that may be null, and
        // the helper only writes to the structure.
        unsafe {
            let mut picture = MaybeUninit::<Picture>::zeroed();
            let known = ml_hw_layout(av_get_pix_fmt(format.as_ptr()), picture.as_mut_ptr());
            (known != 0).then(|| picture.assume_init())
        }
    }

    const STAMP: Stamp = Stamp {
        frame_number: 0,
        presentation_time_us: 0,
        hdr: false,
        colorspace: 1,
    };

    /// A picture with one luma ramp and constant chroma in the given format,
    /// built only from FFmpeg's description of it.
    fn converted(format: &CStr) -> Vec<u8> {
        let mut picture = layout(format).unwrap();
        let (width, height) = (6, 4);
        let scale = 1 << (picture.bit_depth - 8 + picture.padding);
        let mut planes = vec![vec![0_u16; 64 * 8 / 2]; 4];
        for (index, component) in picture.planes.iter_mut().enumerate() {
            component.stride = 64;
            let halved = index > 0;
            let columns = width >> (halved as i32 * picture.halved_across);
            let rows = height >> (halved as i32 * picture.halved_down);
            let memory = planes[component.plane as usize].as_mut_ptr().cast::<u8>();
            for (x, y) in (0..rows).flat_map(|y| (0..columns).map(move |x| (x, y))) {
                let value = [16 + 30 * x, 90, 180][index] * scale;
                let at = y * component.stride + x * component.step + component.offset;
                // SAFETY: Every row ends within the 64 bytes of its stride.
                unsafe {
                    let sample = memory.add(at as usize);
                    if picture.bit_depth > 8 {
                        sample.cast::<u16>().write(value as u16);
                    } else {
                        sample.write(value as u8);
                    }
                }
            }
            // SAFETY: The offset is smaller than the first row.
            component.samples = unsafe { memory.add(component.offset as usize) };
        }
        let mut rgba = Vec::new();
        // SAFETY: The planes above hold a picture of this size.
        unsafe { picture.write_rgba(&frame(width, height), picture.color(STAMP), &mut rgba) }
            .unwrap();
        rgba
    }

    #[test]
    fn every_layout_a_driver_may_return_shows_the_same_picture() {
        let expected = converted(c"yuv420p");
        assert_eq!(expected.len(), 6 * 4 * 4);
        for format in [
            c"nv12",
            c"nv21",
            c"yuv422p",
            c"nv16",
            c"yuv444p",
            c"p010le",
            c"p016le",
            c"yuv420p10le",
            c"yuv444p10le",
            c"yuv444p16le",
        ] {
            let picture = converted(format);
            let close = picture
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.abs_diff(*b) <= 1);
            assert!(close, "{format:?}: {picture:?} instead of {expected:?}");
        }
    }

    #[test]
    fn a_row_that_is_longer_than_its_stride_is_never_read() {
        let memory = [0_u8; 16];
        let plane = NativePlane {
            samples: memory.as_ptr(),
            stride: 8,
            step: 2,
            plane: 0,
            offset: 0,
        };
        // SAFETY: Even the refused sizes would stay inside these 16 bytes.
        let length = |width| unsafe {
            let plane = plane.samples::<u8>(width, 1);
            plane.map(|plane| plane.samples.len())
        };
        assert_eq!(length(4), Ok(7));
        assert!(length(5).is_err());
    }

    #[test]
    fn formats_without_separate_samples_go_to_the_software_decoder() {
        for format in [
            c"rgba",
            c"cuda",
            c"vaapi",
            c"gray",
            c"p010be",
            c"x2rgb10le",
            c"missing",
        ] {
            assert!(layout(format).is_none(), "{format:?}");
        }
    }

    #[test]
    fn the_stream_decides_about_color_and_the_negotiation_fills_the_gaps() {
        let color = |matrix, transfer, full_range, colorspace, hdr| {
            let mut picture = layout(c"p010le").unwrap();
            (picture.matrix, picture.transfer, picture.full_range) = (matrix, transfer, full_range);
            picture.color(Stamp {
                hdr,
                colorspace,
                ..STAMP
            })
        };
        // H.273: 2 is unspecified, 9 is BT.2020 and 16 is PQ.
        assert_eq!(color(2, 2, 0, 0, false), ColorInfo::negotiated(0, false));
        assert_eq!(color(2, 2, 0, 2, true), ColorInfo::negotiated(2, true));
        assert_eq!(color(9, 16, 0, 0, false), ColorInfo::negotiated(2, true));
        assert_eq!(color(1, 1, 0, 2, true), ColorInfo::negotiated(1, false));
        assert!(color(1, 1, 1, 1, false).full_range);
    }

    #[test]
    fn ffmpeg_errors_cross_the_ffi_boundary_without_a_gpu() {
        let error = Device::open(c"marslight-invalid-codec", Backend::Nvdec)
            .err()
            .unwrap();
        assert!(error.starts_with("NVDEC: find native decoder"), "{error}");
    }
}
