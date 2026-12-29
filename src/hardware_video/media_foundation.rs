//! H.264, HEVC and AV1 decoding through Media Foundation on Direct3D 11.
//!
//! Windows ships the H.264 transform. HEVC and AV1 come from the Microsoft
//! Store extensions, so a missing one is an ordinary reason to decode in
//! software. Only synchronous transforms that decode on the GPU are used:
//! they can hand over the picture of an access unit before the next one.

use std::{ffi::c_void, mem::ManuallyDrop, sync::OnceLock};

use windows::{
    Win32::{
        Graphics::{Direct3D11::*, Dxgi::IDXGIAdapter1},
        Media::MediaFoundation::*,
        System::{
            Com::{CoIncrementMTAUsage, CoTaskMemFree},
            Variant::VARIANT,
        },
    },
    core::{Error, GUID, HRESULT, Interface, Result},
};

use super::{
    DecodeError, Stamp, Stamps,
    d3d11::{Converted, Converter, Matrix, PictureFormat, adapters, is_software, open_device},
};
use crate::{
    media::{DecodedBatch, DecodedVideoFrame, FramePixels},
    protocol::VideoCodec,
};

const LABEL: &str = "D3D11";
const MAX_DIMENSION: u32 = 8192;

/// The few functions used from mfplat.dll. Windows N editions do not have it,
/// so importing it normally would stop the whole app from starting there.
struct MediaFoundation {
    enumerate: unsafe extern "system" fn(
        GUID,
        u32,
        *const MFT_REGISTER_TYPE_INFO,
        *const MFT_REGISTER_TYPE_INFO,
        *mut *mut Option<IMFActivate>,
        *mut u32,
    ) -> HRESULT,
    create_device_manager: unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT,
    create_media_type: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
    create_memory_buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT,
    create_sample: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
}

impl MediaFoundation {
    /// Start Media Foundation once and keep it for the life of the process.
    fn get() -> std::result::Result<&'static Self, String> {
        static INSTANCE: OnceLock<std::result::Result<MediaFoundation, String>> = OnceLock::new();
        INSTANCE
            .get_or_init(Self::start)
            .as_ref()
            .map_err(Clone::clone)
    }

    fn start() -> std::result::Result<Self, String> {
        // SAFETY: mfplat.dll is a system library loaded by full name from the
        // system directory. Each symbol is read with its documented signature,
        // and the library is never unloaded.
        unsafe {
            let library = libloading::os::windows::Library::load_with_flags(
                "mfplat.dll",
                libloading::os::windows::LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map_err(|_| "Windows Media Foundation is not installed".to_owned())?;
            let library = ManuallyDrop::new(library);
            macro_rules! load {
                ($name:literal) => {
                    *library
                        .get($name)
                        .map_err(|error| format!("Media Foundation: {error}"))?
                };
            }
            let startup: unsafe extern "system" fn(u32, u32) -> HRESULT = load!(b"MFStartup\0");
            let instance = Self {
                enumerate: load!(b"MFTEnumEx\0"),
                create_device_manager: load!(b"MFCreateDXGIDeviceManager\0"),
                create_media_type: load!(b"MFCreateMediaType\0"),
                create_memory_buffer: load!(b"MFCreateMemoryBuffer\0"),
                create_sample: load!(b"MFCreateSample\0"),
            };
            // The transforms live in the multithreaded apartment. Holding it
            // open lets the video worker use them without initialising COM.
            CoIncrementMTAUsage().map_err(describe)?;
            startup(MF_VERSION, MFSTARTUP_LITE).ok().map_err(describe)?;
            Ok(instance)
        }
    }

    fn device_manager(&self, device: &ID3D11Device) -> Result<IMFDXGIDeviceManager> {
        let mut token = 0;
        // SAFETY: On success the function returns one owned reference.
        unsafe {
            let manager: IMFDXGIDeviceManager =
                created(|output| (self.create_device_manager)(&mut token, output))?;
            manager.ResetDevice(device, token)?;
            Ok(manager)
        }
    }

    fn media_type(&self) -> Result<IMFMediaType> {
        // SAFETY: On success the function returns one owned reference.
        unsafe { created(|output| (self.create_media_type)(output)) }
    }

    fn sample(&self, data: &[u8], token: i64) -> Result<IMFSample> {
        let length = u32::try_from(data.len()).map_err(|_| Error::from(MF_E_BUFFERTOOSMALL))?;
        // SAFETY: Lock returns at least the requested capacity, and the
        // packet is copied before Unlock ends that access.
        unsafe {
            let buffer: IMFMediaBuffer =
                created(|output| (self.create_memory_buffer)(length, output))?;
            let mut bytes = std::ptr::null_mut();
            buffer.Lock(&mut bytes, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), bytes, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            let sample: IMFSample = created(|output| (self.create_sample)(output))?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(token)?;
            sample.SetSampleDuration(1)?;
            Ok(sample)
        }
    }

    /// Synchronous, Direct3D 11 aware decoders for a codec, best first.
    fn transforms(&self, subtype: GUID) -> Result<Vec<IMFTransform>> {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let mut list = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: The callee allocates `count` references that this function
        // takes over one by one before freeing the array itself.
        unsafe {
            (self.enumerate)(
                MFT_CATEGORY_VIDEO_DECODER,
                (MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER).0 as u32,
                &input,
                std::ptr::null(),
                &mut list,
                &mut count,
            )
            .ok()?;
            let candidates: Vec<IMFActivate> = (0..count as usize)
                .filter_map(|index| list.add(index).read())
                .collect();
            CoTaskMemFree(Some(list.cast_const().cast()));
            Ok(candidates
                .iter()
                .filter_map(|candidate| candidate.ActivateObject::<IMFTransform>().ok())
                .filter(|transform| {
                    transform.GetAttributes().is_ok_and(|attributes| {
                        attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0
                    })
                })
                .collect())
        }
    }
}

/// # Safety
/// On success `create` must store one owned reference to a `T`.
unsafe fn created<T: Interface>(create: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut output = std::ptr::null_mut();
    create(&mut output).ok()?;
    if output.is_null() {
        return Err(Error::empty());
    }
    // SAFETY: Guaranteed by the caller.
    Ok(unsafe { T::from_raw(output) })
}

fn describe(error: Error) -> String {
    format!("{LABEL}: {error}")
}

struct Codec {
    format: VideoCodec,
    name: &'static str,
    subtype: GUID,
    profile: GUID,
}

impl Codec {
    fn new(format: VideoCodec) -> std::result::Result<Self, String> {
        let (name, subtype, profile) = match format {
            VideoCodec::Auto => return Err("select a video codec before decoding".into()),
            VideoCodec::H264 => (
                "H.264",
                MFVideoFormat_H264,
                D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
            ),
            VideoCodec::Hevc => (
                "HEVC",
                MFVideoFormat_HEVC,
                D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
            ),
            VideoCodec::Av1 => (
                "AV1",
                MFVideoFormat_AV1,
                D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0,
            ),
        };
        Ok(Self {
            format,
            name,
            subtype,
            profile,
        })
    }
}

/// The part of the output format that comes from the stream itself. Missing
/// colour fields fall back to what the host negotiated for the packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Picture {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    matrix: Option<Matrix>,
    pq: Option<bool>,
    full_range: bool,
}

impl Picture {
    #[allow(non_upper_case_globals)] // Windows names its enum values this way.
    fn from_media_type(output: &IMFMediaType) -> std::result::Result<Self, String> {
        let mut area = MFVideoArea::default();
        // SAFETY: MFVideoArea is plain data and the slice covers it exactly.
        let (coded, cropped, field) = unsafe {
            let bytes = std::slice::from_raw_parts_mut(
                (&raw mut area).cast::<u8>(),
                size_of::<MFVideoArea>(),
            );
            (
                output.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0),
                output
                    .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None)
                    .is_ok(),
                |key| output.GetUINT32(key).ok().map(|value| value as i32),
            )
        };
        let (coded_width, coded_height) = ((coded >> 32) as u32, coded as u32);
        let (left, top, width, height) = if cropped {
            (
                area.OffsetX.value.max(0) as u32,
                area.OffsetY.value.max(0) as u32,
                area.Area.cx.max(0) as u32,
                area.Area.cy.max(0) as u32,
            )
        } else {
            (0, 0, coded_width, coded_height)
        };
        if !(1..=MAX_DIMENSION).contains(&width)
            || !(1..=MAX_DIMENSION).contains(&height)
            || left + width > coded_width
            || top + height > coded_height
        {
            return Err(format!(
                "{LABEL} reported an invalid {width}x{height} picture in {coded_width}x{coded_height}"
            ));
        }
        Ok(Self {
            left,
            top,
            width,
            height,
            matrix: field(&MF_MT_YUV_MATRIX).and_then(|value| match MFVideoTransferMatrix(value) {
                MFVideoTransferMatrix_BT601 => Some(Matrix::Rec601),
                MFVideoTransferMatrix_BT709 => Some(Matrix::Rec709),
                MFVideoTransferMatrix_BT2020_10 | MFVideoTransferMatrix_BT2020_12 => {
                    Some(Matrix::Rec2020)
                }
                _ => None,
            }),
            pq: field(&MF_MT_TRANSFER_FUNCTION)
                .filter(|value| *value != MFVideoTransFunc_Unknown.0)
                .map(|value| value == MFVideoTransFunc_2084.0),
            full_range: field(&MF_MT_VIDEO_NOMINAL_RANGE) == Some(MFNominalRange_0_255.0),
        })
    }

    /// The stream describes the frame at hand. The negotiated values can lag
    /// behind by a few frames when the host switches HDR on or off.
    fn format(self, stamp: Stamp) -> PictureFormat {
        let matrix = self.matrix.unwrap_or(match stamp.colorspace {
            0 => Matrix::Rec601,
            1 => Matrix::Rec709,
            _ => Matrix::Rec2020,
        });
        PictureFormat {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            matrix,
            full_range: self.full_range,
            // An SDR desktop streamed over an HDR connection uses the BT.2020
            // matrix, but hosts leave its sRGB primaries and gamma alone.
            hdr10: self.pq.unwrap_or(stamp.hdr),
        }
    }
}

pub struct HardwareDecoder {
    api: &'static MediaFoundation,
    transform: IMFTransform,
    codec: VideoCodec,
    picture: Picture,
    /// From the bitstream. The HEVC extension reports every colour attribute
    /// except this one.
    hevc_matrix: Option<Matrix>,
    converter: Converter,
    stamps: Stamps,
}

// SAFETY: The transform and the device live in the multithreaded apartment and
// have no thread affinity. Ownership moves to the video worker as a whole, and
// `&mut self` keeps every call on one thread at a time.
unsafe impl Send for HardwareDecoder {}

impl HardwareDecoder {
    pub fn new(format: VideoCodec) -> std::result::Result<Self, String> {
        let codec = Codec::new(format)?;
        let api = MediaFoundation::get()?;
        let mut failures = Vec::new();
        for (index, adapter) in adapters().map_err(describe)?.iter().enumerate() {
            if is_software(adapter) {
                continue;
            }
            match Self::open(api, &codec, adapter, index == 0) {
                Ok(decoder) => return Ok(decoder),
                Err(error) if !failures.contains(&error) => failures.push(error),
                Err(_) => {}
            }
        }
        if failures.is_empty() {
            failures.push("no graphics adapter with a Direct3D 11 driver".into());
        }
        Err(format!("{LABEL}: {}", failures.join(", ")))
    }

    fn open(
        api: &'static MediaFoundation,
        codec: &Codec,
        adapter: &IDXGIAdapter1,
        shareable: bool,
    ) -> std::result::Result<Self, String> {
        let device = open_device(adapter).map_err(|error| error.to_string())?;
        if !supports_profile(&device, codec.profile) {
            return Err(format!(
                "the graphics driver does not decode {}",
                codec.name
            ));
        }
        let transforms = api
            .transforms(codec.subtype)
            .map_err(|error| error.to_string())?;
        let mut failure = format!(
            "Windows has no {} decoder. Install its video extension from the Microsoft Store",
            codec.name
        );
        for transform in transforms {
            match configure(api, &transform, codec, &device) {
                Ok(picture) => {
                    return Ok(Self {
                        api,
                        transform,
                        codec: codec.format,
                        picture,
                        hevc_matrix: None,
                        converter: Converter::new(&device, shareable)
                            .map_err(|error| error.to_string())?,
                        stamps: Stamps::default(),
                    });
                }
                Err(error) => failure = error,
            }
        }
        Err(failure)
    }

    pub fn label(&self) -> &'static str {
        LABEL
    }

    /// Why pictures go through memory and not straight to the window. Returned
    /// only once, for the log of the stream. The check which codecs the GPU
    /// decodes opens decoders too, and says nothing about the stream.
    pub(crate) fn copy_reason(&mut self) -> Option<&str> {
        self.converter.rejection()
    }

    /// Whether it decodes on after lost pictures that nothing refers to.
    /// Compared with a stream without losses on an NVIDIA GPU only. On others
    /// it should hold because Windows keeps the list of references, not the
    /// driver, and Moonlight relies on it for every GPU.
    pub(crate) fn continues_after_loss(&self) -> bool {
        true
    }

    pub fn decode(
        &mut self,
        data: &[u8],
        frame_number: i32,
        presentation_time_us: u64,
        hdr: bool,
    ) -> std::result::Result<Option<DecodedVideoFrame>, String> {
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

    /// Every picture is converted, wanted or not. The GPU does that so fast
    /// that a late stream gains nothing from showing fewer of them.
    pub(crate) fn decode_with_colorspace(
        &mut self,
        data: &[u8],
        frame_number: i32,
        presentation_time_us: u64,
        hdr: bool,
        colorspace: u8,
        _wanted: bool,
    ) -> std::result::Result<Option<DecodedBatch>, DecodeError> {
        if data.is_empty() {
            return Err(DecodeError::Packet("empty video decode unit".into()));
        }
        let token = self.stamps.record(Stamp {
            frame_number,
            presentation_time_us,
            hdr,
            colorspace,
        });
        #[cfg(feature = "software-hevc")]
        if self.codec == VideoCodec::Hevc
            && let Some(code) = crate::media::hevc_matrix_code(data)
        {
            self.hevc_matrix = Matrix::from_code(code);
        }
        let sample = self.api.sample(data, token).map_err(classify)?;
        // SAFETY: The transform is configured, and it takes its own reference
        // to the sample.
        unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(classify)?;

        let mut newest = self.newest_picture()?;
        if newest.is_none() && self.codec == VideoCodec::Av1 {
            // Now and then the AV1 extension keeps a finished picture until
            // the next unit arrives, which may be never on a still desktop.
            // Draining releases it and leaves the reference pictures alone.
            // SAFETY: The transform is streaming. The message has no operand.
            unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
                .map_err(classify)?;
            newest = self.newest_picture()?;
        }
        let Some(sample) = newest else {
            return self.stamps.missed(LABEL).map(|()| None);
        };
        // SAFETY: Plain getters on a live sample.
        let token = unsafe { sample.GetSampleTime() }.map_err(classify)?;
        let stamp = self.stamps.resolve(token, LABEL)?;
        let picture = self.present(&sample, stamp)?;
        Ok(Some(picture.into()))
    }

    /// Empties the transform, which refuses further input before that.
    fn newest_picture(&mut self) -> std::result::Result<Option<IMFSample>, DecodeError> {
        let mut newest = None;
        while let Some(sample) = self.next_picture()? {
            newest = Some(sample);
        }
        Ok(newest)
    }

    /// The next finished picture, or `None` when the transform wants input.
    fn next_picture(&mut self) -> std::result::Result<Option<IMFSample>, DecodeError> {
        // A stream change is followed by the picture it announced. Two in a
        // row mean that the transform refuses the type it was just given.
        for _ in 0..2 {
            let mut output = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            // SAFETY: The transform allocates its own samples, so the buffer
            // starts empty. Both references it may return are taken over here.
            let (result, sample) = unsafe {
                let result = self.transform.ProcessOutput(0, &mut output, &mut status);
                drop(ManuallyDrop::take(&mut output[0].pEvents));
                (result, ManuallyDrop::take(&mut output[0].pSample))
            };
            match result {
                Ok(()) => return Ok(sample),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                // Never call a transform again after it refused a format. The
                // HEVC extension hangs instead of returning an error.
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.picture = negotiate_output(&self.transform)?;
                }
                Err(error) => return Err(classify(error)),
            }
        }
        Err(format!("{LABEL} did not settle on an output format").into())
    }

    fn present(
        &mut self,
        sample: &IMFSample,
        stamp: Stamp,
    ) -> std::result::Result<DecodedVideoFrame, DecodeError> {
        let format = Picture {
            matrix: self.picture.matrix.or(self.hevc_matrix),
            ..self.picture
        }
        .format(stamp);
        // SAFETY: GetResource returns one owned reference of the requested
        // interface. The sample keeps the surface alive until it is copied.
        let (surface, slice) = unsafe {
            let buffer = sample.GetBufferByIndex(0).map_err(classify)?;
            let buffer: IMFDXGIBuffer = buffer
                .cast()
                .map_err(|_| format!("{LABEL} decoded on the CPU"))?;
            let surface: ID3D11Texture2D = created(|output| {
                (Interface::vtable(&buffer).GetResource)(
                    buffer.as_raw(),
                    &ID3D11Texture2D::IID,
                    output,
                )
            })
            .map_err(classify)?;
            (surface, buffer.GetSubresourceIndex().map_err(classify)?)
        };
        let pixels = match self
            .converter
            .convert(&surface, slice, format)
            .map_err(|error| DecodeError::Device(describe(error)))?
        {
            Converted::Shared(texture) => FramePixels::Shared(texture),
            Converted::Rgba(rgba) => FramePixels::Rgba(rgba),
        };
        Ok(DecodedVideoFrame {
            frame_number: stamp.frame_number,
            presentation_time_us: stamp.presentation_time_us,
            hdr: format.hdr10,
            width: format.width,
            height: format.height,
            pixels,
        })
    }
}

fn classify(error: Error) -> DecodeError {
    let damaged = error.code() == MF_E_INVALID_STREAM_DATA;
    let message = describe(error);
    if damaged {
        DecodeError::Packet(message)
    } else {
        DecodeError::Device(message)
    }
}

fn supports_profile(device: &ID3D11Device, profile: GUID) -> bool {
    // SAFETY: Plain queries on a live device.
    unsafe {
        device.cast::<ID3D11VideoDevice>().is_ok_and(|video| {
            (0..video.GetVideoDecoderProfileCount())
                .any(|index| video.GetVideoDecoderProfile(index) == Ok(profile))
        })
    }
}

fn configure(
    api: &MediaFoundation,
    transform: &IMFTransform,
    codec: &Codec,
    device: &ID3D11Device,
) -> std::result::Result<Picture, String> {
    let apply = || -> Result<()> {
        // SAFETY: The transform keeps its own reference to the device manager.
        // Every attribute is set before the types it influences.
        unsafe {
            let manager = api.device_manager(device)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            // Return each picture at once instead of filling a reorder queue.
            // The in-box H.264 decoder only listens to the codec property and
            // the store extensions only to the attribute.
            let property = transform.cast::<ICodecAPI>().and_then(|codec| {
                codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1_u32))
            });
            transform
                .GetAttributes()?
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .or(property)?;

            let input = api.media_type()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &codec.subtype)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // HEVC and AV1 insist on a size before the first sequence header.
            // The header replaces it with a stream change.
            input.SetUINT64(&MF_MT_FRAME_SIZE, 1920 << 32 | 1080)?;
            transform.SetInputType(0, &input, 0)
        }
    };
    apply().map_err(|error| error.to_string())?;
    let picture = negotiate_output(transform)?;
    // SAFETY: Both types are set, which is all these messages require.
    unsafe {
        let info = transform
            .GetOutputStreamInfo(0)
            .map_err(|error| error.to_string())?;
        if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
            return Err(format!("Windows decodes {} on the CPU here", codec.name));
        }
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .and_then(|()| transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0))
            .map_err(|error| error.to_string())?;
    }
    Ok(picture)
}

/// Choose NV12 or P010, whichever the transform offers first for the stream.
fn negotiate_output(transform: &IMFTransform) -> std::result::Result<Picture, String> {
    // SAFETY: Plain type negotiation. The loop ends at the first index the
    // transform does not offer.
    let current = unsafe {
        (0..)
            .map_while(|index| transform.GetOutputAvailableType(0, index).ok())
            .find(|candidate| {
                candidate.GetGUID(&MF_MT_SUBTYPE).is_ok_and(|subtype| {
                    subtype == MFVideoFormat_NV12 || subtype == MFVideoFormat_P010
                })
            })
            .ok_or_else(|| format!("{LABEL} has no 4:2:0 output for this stream"))
            .and_then(|output| {
                transform
                    .SetOutputType(0, &output, 0)
                    .and_then(|()| transform.GetOutputCurrentType(0))
                    .map_err(describe)
            })?
    };
    Picture::from_media_type(&current)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: Picture = Picture {
        left: 0,
        top: 0,
        width: 1920,
        height: 1080,
        matrix: None,
        pq: None,
        full_range: false,
    };

    fn stamp(hdr: bool, colorspace: u8) -> Stamp {
        Stamp {
            frame_number: 1,
            presentation_time_us: 0,
            hdr,
            colorspace,
        }
    }

    #[test]
    fn colours_come_from_the_stream_and_fall_back_to_the_negotiated_values() {
        for (colorspace, matrix) in [
            (0, Matrix::Rec601),
            (1, Matrix::Rec709),
            (2, Matrix::Rec2020),
        ] {
            let format = PICTURE.format(stamp(false, colorspace));
            assert_eq!((format.matrix, format.hdr10), (matrix, false));
        }
        assert!(PICTURE.format(stamp(true, 2)).hdr10);

        // The host has already left HDR although the packet still says so.
        let signalled = Picture {
            matrix: Some(Matrix::Rec709),
            pq: Some(false),
            ..PICTURE
        };
        let format = signalled.format(stamp(true, 2));
        assert_eq!((format.matrix, format.hdr10), (Matrix::Rec709, false));
    }

    #[test]
    fn only_damaged_data_leaves_the_device_usable() {
        for (code, usable) in [
            (MF_E_INVALID_STREAM_DATA, true),
            (MF_E_NOTACCEPTING, false),
            (
                windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED,
                false,
            ),
        ] {
            let error = classify(Error::from(code));
            assert_eq!(matches!(error, DecodeError::Packet(_)), usable);
        }
    }

    #[test]
    #[ignore = "requires a GPU and the Windows extension that decode HEVC"]
    fn a_picture_counts_as_hdr_when_the_stream_says_so() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        // One grey HDR10 frame. The transport hears of a switch later.
        const HDR10: &str = concat!(
            "AAAAAUABDAH//wIgAAADAJAAAAMAAAMAP5qAkAAAAAFCAQECIAAAAwCQAAADAAAD",
            "AD+gCAgEBNlmqSRtrwFqEiASCAAAAwAIAAADAeBAAAAAAUQBwXK2IkAAAAEoAa94",
            "62LV/rqttHKSl8G1rhwBWgWIcgAAAwAAAwAAAwAAjoA="
        );
        let mut decoder = HardwareDecoder::new(VideoCodec::Hevc).unwrap();
        let data = STANDARD.decode(HDR10).unwrap();
        assert!(decoder.decode(&data, 1, 0, false).unwrap().unwrap().hdr);
    }

    #[cfg(feature = "software-video")]
    fn solid_keyframe(rgb: [u8; 3]) -> Vec<u8> {
        use openh264::{
            encoder::Encoder,
            formats::{RgbSliceU8, YUVBuffer},
        };
        let pixels = rgb.repeat(640 * 360);
        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&pixels, (640, 360)));
        Encoder::new().unwrap().encode(&yuv).unwrap().to_vec()
    }

    #[test]
    #[cfg(feature = "software-video")]
    #[ignore = "requires a Direct3D 11 adapter that decodes H.264"]
    fn every_adapter_shares_and_reads_back_the_same_picture() {
        let data = solid_keyframe([255, 0, 0]);
        let api = MediaFoundation::get().unwrap();
        let codec = Codec::new(VideoCodec::H264).unwrap();
        let mut tested = 0;
        for adapter in adapters().unwrap().iter().filter(|a| !is_software(a)) {
            let decode = |shareable| {
                let mut decoder = HardwareDecoder::open(api, &codec, adapter, shareable)?;
                let frame = decoder.decode(&data, 1, 0, false)?;
                Ok::<_, String>(frame.expect("a keyframe decodes at once").pixels)
            };
            let shared = match decode(true) {
                Ok(pixels) => pixels,
                Err(error) => {
                    eprintln!("skipped an adapter: {error}");
                    continue;
                }
            };
            let read_back = decode(false).unwrap();
            assert!(matches!(shared, FramePixels::Shared(_)));
            assert!(read_back.as_rgba().is_some());
            assert_eq!(shared.into_rgba().unwrap(), read_back.into_rgba().unwrap());
            tested += 1;
        }
        assert!(tested > 0, "no adapter decodes H.264");
    }

    #[test]
    #[cfg(feature = "software-video")]
    #[ignore = "requires a Direct3D 11 adapter that decodes H.264"]
    fn a_picture_on_screen_is_never_overwritten() {
        let mut decoder = HardwareDecoder::new(VideoCodec::H264).unwrap();
        let [red, blue] = [[255, 0, 0], [0, 0, 255]].map(solid_keyframe);
        // The window keeps every picture, so the pool runs dry.
        let held: Vec<_> = (0..10)
            .map(|index| {
                let data = if index % 2 == 0 { &red } else { &blue };
                decoder.decode(data, index, 0, false).unwrap().unwrap()
            })
            .collect();
        assert!(held.last().unwrap().pixels.as_rgba().is_some());
        for (index, frame) in held.into_iter().enumerate() {
            let rgba = frame.pixels.into_rgba().unwrap();
            let (bright, dark) = if index % 2 == 0 { (0, 2) } else { (2, 0) };
            assert!(rgba[bright] > 200 && rgba[dark] < 60, "picture {index}");
        }
        // Released textures are used again.
        let frame = decoder.decode(&red, 10, 0, false).unwrap().unwrap();
        let FramePixels::Shared(texture) = &frame.pixels else {
            panic!("a free texture was not reused");
        };
        assert_eq!(decoder.copy_reason(), None);
        // A window that cannot open the texture gets pixels from then on.
        texture.reject(&"a test");
        let frame = decoder.decode(&red, 11, 0, false).unwrap().unwrap();
        assert!(frame.pixels.as_rgba().is_some());
        assert_eq!(decoder.copy_reason(), Some("a test"));
    }
}
