//! Converts decoded Direct3D 11 pictures to sRGB and hands them to the window.
//!
//! The picture never leaves the GPU when the window renders on the same
//! adapter: it is drawn into a pooled texture that GPUI opens by handle and
//! copies into its atlas. Other adapters read the pixels back instead.

use std::{
    ffi::c_void,
    mem::size_of,
    os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    sync::{Arc, OnceLock},
};

use windows::{
    Win32::{
        Foundation::{E_FAIL, HMODULE},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D,
                Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
                ID3DBlob,
            },
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{Error, Interface, PCSTR, Result, s},
};

/// Pictures that can be alive at once: one being drawn, one waiting for the
/// window, one on screen and one being replaced, plus slack for a busy UI.
const POOL_LIMIT: usize = 6;
/// Both sides hand a texture back with the key it was taken with.
const MUTEX_KEY: u64 = 0;
const MUTEX_TIMEOUT_MS: u32 = 100;

const RENDER_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

/// Rows of the Y'CbCr to R'G'B' matrix, with the offset in the last column.
pub(super) type MatrixRows = [[f32; 4]; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Matrix {
    Rec601,
    Rec709,
    Rec2020,
}

/// How one picture is laid out and what its numbers mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PictureFormat {
    pub(super) left: u32,
    pub(super) top: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) matrix: Matrix,
    pub(super) full_range: bool,
    /// HDR10 needs tone mapping because GPUI composites in sRGB.
    pub(super) hdr10: bool,
}

impl Matrix {
    /// The matrix behind an H.273 code, or `None` if the code leaves it open.
    #[cfg(feature = "software-hevc")]
    pub(super) fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Rec709),
            4..=6 => Some(Self::Rec601),
            9 | 10 => Some(Self::Rec2020),
            _ => None,
        }
    }

    /// `ten_bit` is P010, which stores 10-bit codes in the high bits of 16.
    pub(super) fn rows(self, full_range: bool, ten_bit: bool) -> MatrixRows {
        let (kr, kb) = match self {
            Self::Rec601 => (0.299, 0.114),
            Self::Rec709 => (0.2126, 0.0722),
            Self::Rec2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        // A sampled value times `codes` is the original integer code.
        let (codes, step, top) = if ten_bit {
            (65535.0 / 64.0, 4.0, 1023.0)
        } else {
            (255.0, 1.0, 255.0)
        };
        let (luma, black, chroma, neutral) = if full_range {
            (codes / top, 0.0, codes / top, 128.0 * step / top)
        } else {
            let (luma, chroma) = (219.0 * step, 224.0 * step);
            (codes / luma, 16.0 / 219.0, codes / chroma, 128.0 / 224.0)
        };
        let row = |cb: f64, cr: f64| {
            [
                luma as f32,
                (cb * chroma) as f32,
                (cr * chroma) as f32,
                (-black - (cb + cr) * neutral) as f32,
            ]
        };
        [
            row(0.0, 2.0 * (1.0 - kr)),
            row(-2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg),
            row(2.0 * (1.0 - kb), 0.0),
        ]
    }
}

/// Matches `cbuffer Conversion` in convert.hlsl.
#[repr(C)]
struct Constants {
    rows: MatrixRows,
    origin: [f32; 2],
    extent: [f32; 2],
    chroma_texel: [f32; 2],
    tone_map: u32,
    padding: u32,
}

/// A converted BGRA8 picture that another device on the same adapter can open.
///
/// Whoever holds the last reference decides when the texture is reused, so a
/// picture stays valid for as long as the window needs it.
pub struct SharedTexture {
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
    target: ID3D11RenderTargetView,
    handle: OwnedHandle,
    width: u32,
    height: u32,
    rejected: Arc<OnceLock<String>>,
}

// SAFETY: Direct3D 11 resources are free-threaded. The keyed mutex serialises
// GPU access, and every use of the immediate context goes through a device
// with multithread protection switched on.
unsafe impl Send for SharedTexture {}
// SAFETY: As above. No method hands out unsynchronised mutable state.
unsafe impl Sync for SharedTexture {}

/// Two frames are the same picture only if they are the same texture.
impl PartialEq for SharedTexture {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for SharedTexture {}

impl std::fmt::Debug for SharedTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedTexture({}x{})", self.width, self.height)
    }
}

impl SharedTexture {
    pub fn handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }

    /// The window could not open the texture. Later pictures are read back.
    pub fn reject(&self, reason: &dyn std::fmt::Display) {
        self.rejected.get_or_init(|| reason.to_string());
    }

    /// Copy the picture into tightly packed RGBA8.
    pub fn to_rgba(&self) -> std::result::Result<Vec<u8>, String> {
        // SAFETY: The texture belongs to this live device, whose immediate
        // context is protected for use from any thread.
        unsafe {
            let device = self.texture.GetDevice().map_err(describe)?;
            let context = device.GetImmediateContext().map_err(describe)?;
            let staging = Staging::new(&device, self.width, self.height).map_err(describe)?;
            let _lock = TextureLock::acquire(&self.mutex).map_err(describe)?;
            staging.read(&context, &self.texture).map_err(describe)
        }
    }
}

fn describe(error: Error) -> String {
    format!("Direct3D 11: {error}")
}

/// Holds a keyed mutex, which orders the GPU work of the two devices.
struct TextureLock<'a>(&'a IDXGIKeyedMutex);

impl<'a> TextureLock<'a> {
    fn acquire(mutex: &'a IDXGIKeyedMutex) -> Result<Self> {
        // SAFETY: The interface is live. Call through the vtable because a
        // timeout is a positive HRESULT, which the wrapper reports as success.
        let result = unsafe {
            (Interface::vtable(mutex).AcquireSync)(mutex.as_raw(), MUTEX_KEY, MUTEX_TIMEOUT_MS)
        };
        if result.0 == 0 {
            Ok(Self(mutex))
        } else {
            Err(Error::new(
                if result.is_err() { result } else { E_FAIL },
                "the picture is still in use",
            ))
        }
    }
}

impl Drop for TextureLock<'_> {
    fn drop(&mut self) {
        // SAFETY: This thread acquired the mutex in `acquire`.
        let _ = unsafe { self.0.ReleaseSync(MUTEX_KEY) };
    }
}

/// CPU-readable copy of a converted picture.
struct Staging {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
}

impl Staging {
    fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..texture_desc(width, height, RENDER_FORMAT)
        };
        Ok(Self {
            texture: create_texture(device, &desc)?,
            width,
            height,
        })
    }

    /// # Safety
    /// `source` must be a BGRA8 texture of the same size and device.
    unsafe fn read(
        &self,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
    ) -> Result<Vec<u8>> {
        let row = self.width as usize * 4;
        let mut rgba = vec![0; row * self.height as usize];
        // SAFETY: The caller vouches for the copy. Direct3D keeps the mapped
        // rows alive until Unmap, and each is at least `row` bytes long.
        unsafe {
            context.CopyResource(&self.texture, source);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&self.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let bytes = mapped.pData.cast::<u8>().cast_const();
            for (y, output) in rgba.chunks_exact_mut(row).enumerate() {
                let input =
                    std::slice::from_raw_parts(bytes.add(y * mapped.RowPitch as usize), row);
                let pixels = output.as_chunks_mut::<4>().0.iter_mut();
                for (rgba, &[b, g, r, a]) in pixels.zip(input.as_chunks::<4>().0) {
                    *rgba = [r, g, b, a];
                }
            }
            context.Unmap(&self.texture, 0);
        }
        Ok(rgba)
    }
}

/// The decoder's picture, copied out so its surface can be reused at once and
/// so any driver can sample it, whatever its decoder surfaces allow.
struct Source {
    texture: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
    views: [Option<ID3D11ShaderResourceView>; 2],
}

pub(super) enum Converted {
    Shared(Arc<SharedTexture>),
    Rgba(Vec<u8>),
}

pub(super) struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
    source: Option<Source>,
    pool: Vec<Arc<SharedTexture>>,
    readback: Option<(Staging, ID3D11Texture2D, ID3D11RenderTargetView)>,
    /// Why pictures are read back. Set once GPUI fails to open a texture, or
    /// from the start when it renders on another adapter.
    rejected: Arc<OnceLock<String>>,
    /// Whether `rejection` has returned the reason.
    told: bool,
}

impl Converter {
    pub(super) fn new(device: &ID3D11Device, shareable: bool) -> Result<Self> {
        let rejected = OnceLock::new();
        if !shareable {
            rejected.get_or_init(|| "the window is drawn by another graphics adapter".into());
        }
        let (vertex_code, pixel_code) = shaders()?;
        // SAFETY: The bytecode comes from D3DCompile and outlives the calls.
        // All descriptors are fully initialised locals.
        unsafe {
            let (mut vertex, mut pixel, mut sampler, mut constants) = (None, None, None, None);
            device.CreateVertexShader(vertex_code, None, Some(&mut vertex))?;
            device.CreatePixelShader(pixel_code, None, Some(&mut pixel))?;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Constants>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut constants),
            )?;
            Ok(Self {
                device: device.clone(),
                context: device.GetImmediateContext()?,
                vertex: vertex.ok_or_else(Error::empty)?,
                pixel: pixel.ok_or_else(Error::empty)?,
                sampler: sampler.ok_or_else(Error::empty)?,
                constants: constants.ok_or_else(Error::empty)?,
                source: None,
                pool: Vec::new(),
                readback: None,
                rejected: Arc::new(rejected),
                told: false,
            })
        }
    }

    /// Why pictures are no longer shared with the window. Returned only once.
    pub(super) fn rejection(&mut self) -> Option<&str> {
        let reason = self.rejected.get().filter(|_| !self.told)?;
        self.told = true;
        Some(reason)
    }

    /// Convert one array slice of a decoder surface.
    pub(super) fn convert(
        &mut self,
        surface: &ID3D11Texture2D,
        slice: u32,
        format: PictureFormat,
    ) -> Result<Converted> {
        self.copy_source(surface, slice)?;
        if self.rejected.get().is_none() {
            match self.shared_target(format.width, format.height) {
                Ok(Some(target)) => {
                    let lock = TextureLock::acquire(&target.mutex)?;
                    self.draw(&target.target, format);
                    drop(lock);
                    // The window waits on the GPU, not on this thread, so the
                    // work has to be on its way before the handle is.
                    // SAFETY: The context is live and protected.
                    unsafe { self.context.Flush() };
                    return Ok(Converted::Shared(target));
                }
                // The window holds every texture. Reading back is slower but
                // never shows a picture that is still being drawn.
                Ok(None) => {}
                Err(error) => {
                    self.rejected.get_or_init(|| error.to_string());
                }
            }
        }
        self.read_back(format).map(Converted::Rgba)
    }

    fn copy_source(&mut self, surface: &ID3D11Texture2D, slice: u32) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Both textures belong to this device. The copy names one
        // slice of the decoder's array and a target with identical planes.
        unsafe {
            surface.GetDesc(&mut desc);
            let (luma, chroma) = plane_formats(desc.Format)?;
            let desc = D3D11_TEXTURE2D_DESC {
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..texture_desc(desc.Width, desc.Height, desc.Format)
            };
            if self
                .source
                .as_ref()
                .is_none_or(|source| source.desc != desc)
            {
                let texture = create_texture(&self.device, &desc)?;
                let views = [
                    Some(plane_view(&self.device, &texture, luma)?),
                    Some(plane_view(&self.device, &texture, chroma)?),
                ];
                self.source = Some(Source {
                    texture,
                    desc,
                    views,
                });
            }
            let source = self
                .source
                .as_ref()
                .expect("source texture was just created");
            self.context
                .CopySubresourceRegion(&source.texture, 0, 0, 0, 0, surface, slice, None);
        }
        Ok(())
    }

    /// A pooled texture nobody else holds, or `None` while all are in use.
    fn shared_target(&mut self, width: u32, height: u32) -> Result<Option<Arc<SharedTexture>>> {
        self.pool
            .retain(|texture| (texture.width, texture.height) == (width, height));
        if let Some(free) = self
            .pool
            .iter()
            .find(|texture| Arc::strong_count(texture) == 1)
        {
            return Ok(Some(free.clone()));
        }
        if self.pool.len() >= POOL_LIMIT {
            return Ok(None);
        }
        let desc = D3D11_TEXTURE2D_DESC {
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0
                | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
            ..texture_desc(width, height, RENDER_FORMAT)
        };
        let texture = create_texture(&self.device, &desc)?;
        // SAFETY: CreateSharedHandle returns a new handle that nothing else
        // owns, so OwnedHandle closes it exactly once.
        let handle = unsafe {
            let handle = texture.cast::<IDXGIResource1>()?.CreateSharedHandle(
                None,
                DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                None,
            )?;
            OwnedHandle::from_raw_handle(handle.0)
        };
        let shared = Arc::new(SharedTexture {
            mutex: texture.cast()?,
            target: render_target(&self.device, &texture)?,
            texture,
            handle,
            width,
            height,
            rejected: self.rejected.clone(),
        });
        self.pool.push(shared.clone());
        Ok(Some(shared))
    }

    fn read_back(&mut self, format: PictureFormat) -> Result<Vec<u8>> {
        let (width, height) = (format.width, format.height);
        if self
            .readback
            .as_ref()
            .is_none_or(|(staging, ..)| (staging.width, staging.height) != (width, height))
        {
            let desc = D3D11_TEXTURE2D_DESC {
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..texture_desc(width, height, RENDER_FORMAT)
            };
            let texture = create_texture(&self.device, &desc)?;
            let target = render_target(&self.device, &texture)?;
            let staging = Staging::new(&self.device, width, height)?;
            self.readback = Some((staging, texture, target));
        }
        let (staging, texture, target) = self
            .readback
            .as_ref()
            .expect("readback textures were just created");
        self.draw(target, format);
        // SAFETY: The two textures were created above with the same size.
        unsafe { staging.read(&self.context, texture) }
    }

    fn draw(&self, target: &ID3D11RenderTargetView, format: PictureFormat) {
        let source = self.source.as_ref().expect("a picture was copied");
        let ten_bit = source.desc.Format == DXGI_FORMAT_P010;
        let constants = Constants {
            rows: format.matrix.rows(format.full_range, ten_bit),
            origin: [format.left as f32, format.top as f32],
            extent: [format.width as f32, format.height as f32],
            chroma_texel: [
                2.0 / source.desc.Width as f32,
                2.0 / source.desc.Height as f32,
            ],
            tone_map: u32::from(format.hdr10),
            padding: 0,
        };
        let viewport = D3D11_VIEWPORT {
            Width: format.width as f32,
            Height: format.height as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        // SAFETY: Every object belongs to this device and outlives the calls,
        // and the constant buffer is exactly the size of `Constants`.
        unsafe {
            let context = &self.context;
            context.UpdateSubresource(
                &self.constants,
                0,
                None,
                (&raw const constants).cast::<c_void>(),
                0,
                0,
            );
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.PSSetShaderResources(0, Some(&source.views));
            context.RSSetViewports(Some(&[viewport]));
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.Draw(3, 0);
            // Leave nothing bound that the next copy writes to.
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None, None]));
        }
    }
}

fn texture_desc(width: u32, height: u32, format: DXGI_FORMAT) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        ..Default::default()
    }
}

fn create_texture(device: &ID3D11Device, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
    let mut texture = None;
    // SAFETY: The descriptor is initialised and the output is a local.
    unsafe { device.CreateTexture2D(desc, None, Some(&mut texture))? };
    texture.ok_or_else(Error::empty)
}

fn render_target(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11RenderTargetView> {
    let mut view = None;
    // SAFETY: The texture belongs to the device and allows render targets.
    unsafe { device.CreateRenderTargetView(texture, None, Some(&mut view))? };
    view.ok_or_else(Error::empty)
}

/// Direct3D picks the plane of a video texture from the format of its view.
fn plane_formats(format: DXGI_FORMAT) -> Result<(DXGI_FORMAT, DXGI_FORMAT)> {
    match format {
        DXGI_FORMAT_NV12 => Ok((DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM)),
        DXGI_FORMAT_P010 => Ok((DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM)),
        other => Err(Error::new(
            E_FAIL,
            format!("unsupported picture format {}", other.0),
        )),
    }
}

fn plane_view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> Result<ID3D11ShaderResourceView> {
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    let mut view = None;
    // SAFETY: The union field matches ViewDimension.
    unsafe { device.CreateShaderResourceView(texture, Some(&desc), Some(&mut view))? };
    view.ok_or_else(Error::empty)
}

/// The compiled vertex and pixel shaders, shared by every stream.
fn shaders() -> Result<(&'static [u8], &'static [u8])> {
    static SHADERS: OnceLock<Result<(Vec<u8>, Vec<u8>)>> = OnceLock::new();
    SHADERS
        .get_or_init(|| {
            Ok((
                compile(s!("vertex"), s!("vs_5_0"))?,
                compile(s!("pixel"), s!("ps_5_0"))?,
            ))
        })
        .as_ref()
        .map(|(vertex, pixel)| (vertex.as_slice(), pixel.as_slice()))
        .map_err(Clone::clone)
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    const SOURCE: &str = include_str!("convert.hlsl");
    let (mut code, mut messages) = (None, None);
    // SAFETY: The source and names are static, and the blobs are locals.
    let result = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("convert.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut messages),
        )
    };
    // SAFETY: A blob owns `GetBufferSize` readable bytes while it lives.
    let bytes = |blob: ID3DBlob| unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            .to_vec()
    };
    match result {
        Ok(()) => code.map(bytes).ok_or_else(Error::empty),
        Err(error) => Err(match messages {
            Some(blob) => Error::new(error.code(), String::from_utf8_lossy(&bytes(blob))),
            None => error,
        }),
    }
}

/// Hardware adapters in the order Windows prefers them. GPUI renders on the
/// first one, so only its pictures can be shared with the window.
pub(super) fn adapters() -> Result<Vec<IDXGIAdapter1>> {
    // SAFETY: Plain factory and enumeration calls on live interfaces.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        Ok((0..)
            .map_while(|index| factory.EnumAdapters1(index).ok())
            .collect())
    }
}

pub(super) fn is_software(adapter: &IDXGIAdapter1) -> bool {
    // SAFETY: The adapter is live and the call fills a local descriptor.
    unsafe { adapter.GetDesc1() }
        .is_ok_and(|desc| desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
}

/// A device for decoding and drawing on `adapter`, safe to use from any thread.
pub(super) fn open_device(adapter: &IDXGIAdapter1) -> Result<ID3D11Device> {
    let mut device = None;
    // SAFETY: An explicit adapter requires D3D_DRIVER_TYPE_UNKNOWN. All
    // pointers refer to locals that live through the call.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(Error::empty)?;
        // Media Foundation decodes from its own worker threads.
        let _ = device
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        Ok(device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;

    fn apply(rows: MatrixRows, [y, cb, cr]: [f64; 3]) -> [f64; 3] {
        rows.map(|[ky, kb, kr, offset]| {
            f64::from(ky) * y + f64::from(kb) * cb + f64::from(kr) * cr + f64::from(offset)
        })
    }

    #[test]
    #[cfg(feature = "software-hevc")]
    fn matrix_codes_of_a_stream_name_a_matrix_or_leave_it_open() {
        for (code, matrix) in [
            (1, Some(Matrix::Rec709)),
            (5, Some(Matrix::Rec601)),
            (6, Some(Matrix::Rec601)),
            (9, Some(Matrix::Rec2020)),
            (0, None),
            (2, None),
        ] {
            assert_eq!(Matrix::from_code(code), matrix, "code {code}");
        }
    }

    #[test]
    fn every_matrix_keeps_greys_neutral_and_reaches_exact_black_and_white() {
        for matrix in [Matrix::Rec601, Matrix::Rec709, Matrix::Rec2020] {
            for (full_range, ten_bit, black, white, neutral) in [
                (false, false, 16.0, 235.0, 128.0),
                (true, false, 0.0, 255.0, 128.0),
                (false, true, 64.0, 940.0, 512.0),
                (true, true, 0.0, 1023.0, 512.0),
            ] {
                let rows = matrix.rows(full_range, ten_bit);
                // P010 keeps the code in the top ten bits of a 16-bit sample.
                let sampled = |code: f64| {
                    if ten_bit {
                        code * 64.0 / 65535.0
                    } else {
                        code / 255.0
                    }
                };
                for step in 0..=8 {
                    let expected = f64::from(step) / 8.0;
                    let code = black + (white - black) * expected;
                    let rgb = apply(rows, [sampled(code), sampled(neutral), sampled(neutral)]);
                    for channel in rgb {
                        assert!(
                            (channel - expected).abs() < 1e-5,
                            "{matrix:?} full={full_range} ten_bit={ten_bit}: {rgb:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn matrices_reproduce_their_own_primaries() {
        // 8-bit limited-range codes for pure red, from each standard.
        for (matrix, red) in [
            (Matrix::Rec601, [81.481, 90.203, 240.0]),
            (Matrix::Rec709, [62.559, 102.336, 240.0]),
            (Matrix::Rec2020, [73.531, 96.725, 240.0]),
        ] {
            let rgb = apply(matrix.rows(false, false), red.map(|code| code / 255.0));
            for (channel, expected) in rgb.into_iter().zip([1.0, 0.0, 0.0]) {
                assert!((channel - expected).abs() < 1e-3, "{matrix:?}: {rgb:?}");
            }
        }
    }

    #[test]
    fn shader_constants_match_the_layout_of_the_shader() {
        assert_eq!(size_of::<Constants>(), 80);
        assert_eq!(size_of::<Constants>() % 16, 0);
        assert_eq!(std::mem::offset_of!(Constants, origin), 48);
        assert_eq!(std::mem::offset_of!(Constants, tone_map), 72);
    }

    #[test]
    fn the_shader_compiles() {
        shaders().unwrap();
    }

    /// Draws on the processor, so every computer has it.
    fn software_device() -> ID3D11Device {
        let mut device = None;
        // SAFETY: All pointers refer to locals that live through the call.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .unwrap();
        }
        device.unwrap()
    }

    #[test]
    fn a_picture_that_is_not_shared_has_one_reason() {
        let device = software_device();
        let desc = D3D11_TEXTURE2D_DESC {
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..texture_desc(64, 32, DXGI_FORMAT_NV12)
        };
        let surface = create_texture(&device, &desc).unwrap();
        let picture = PictureFormat {
            left: 0,
            top: 0,
            width: 64,
            height: 32,
            matrix: Matrix::Rec709,
            full_range: false,
            hdr10: false,
        };

        let mut converter = Converter::new(&device, true).unwrap();
        let mut held = Vec::new();
        // One more than there are textures. The window can open them, so this
        // is not the state that the log should mention.
        while let Converted::Shared(texture) = converter.convert(&surface, 0, picture).unwrap() {
            held.push(texture);
        }
        assert_eq!(held.len(), POOL_LIMIT);
        assert_eq!(converter.rejection(), None);
        // Several pictures can fail before the decoder hears of the first.
        held[0].reject(&"access denied");
        held[1].reject(&"device lost");
        drop(held);
        let converted = converter.convert(&surface, 0, picture).unwrap();
        assert!(matches!(converted, Converted::Rgba(_)));
        assert_eq!(converter.rejection(), Some("access denied"));
        assert_eq!(converter.rejection(), None);

        let mut elsewhere = Converter::new(&device, false).unwrap();
        let converted = elsewhere.convert(&surface, 0, picture).unwrap();
        assert!(matches!(converted, Converted::Rgba(_)));
        let reason = "the window is drawn by another graphics adapter";
        assert_eq!(elsewhere.rejection(), Some(reason));
        assert_eq!(elsewhere.rejection(), None);
    }
}
