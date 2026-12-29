//! Marslight: drives a renderer without a visible window, for tests that take
//! its device away. A release build does not contain it.
#![allow(missing_docs)]

use std::{
    borrow::Cow,
    os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    sync::atomic::{AtomicBool, Ordering},
};

use windows::{
    Win32::{
        Graphics::{
            Direct3D11on12::D3D11On12CreateDevice,
            Direct3D12::{
                D3D12_COMMAND_QUEUE_DESC, D3D12CreateDevice, ID3D12CommandQueue, ID3D12Device5,
            },
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        },
    },
    core::{PCWSTR, w},
};

use super::*;

const PICTURE_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(64),
    height: DevicePixels(64),
};

/// One renderer, the window it belongs to and the scene it has drawn last.
pub struct RendererProbe {
    renderer: DirectXRenderer,
    window: HWND,
    scene: Scene,
}

impl RendererProbe {
    pub fn new(disable_direct_composition: bool) -> Result<Self> {
        Self::on(&DirectXDevices::new()?, disable_direct_composition)
    }

    /// The window only takes messages, so it can never appear on a screen.
    fn on(devices: &DirectXDevices, disable_direct_composition: bool) -> Result<Self> {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("Static"),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?
        };
        let renderer = DirectXRenderer::new(window, devices, disable_direct_composition)?;
        Ok(Self {
            renderer,
            window,
            scene: Scene::default(),
        })
    }

    /// What a window does when Windows asks it to paint. Without a change it
    /// keeps what it shows, unless the renderer wants a new scene.
    pub fn paint(&mut self, changed: bool) -> Result<()> {
        if !self.renderer.begin_frame(changed).force_render {
            return Ok(());
        }
        let tile = self.renderer.atlas.get_or_insert_with(
            &AtlasKey::Image(RenderImageParams {
                image_id: ImageId(0),
                frame_index: 0,
                stream: false,
            }),
            &mut || Ok(Some((PICTURE_SIZE, Cow::Owned(vec![0xff; 64 * 64 * 4])))),
        )?;
        self.scene = scene_with(tile.context("The picture has no tile")?);
        self.repeat_last_scene()
    }

    /// The same for a frame with a video picture that stays on the GPU.
    pub fn paint_shared(&mut self, picture: &SharedPicture) -> Result<()> {
        self.renderer.begin_frame(true);
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
            stream: true,
        });
        let atlas = &self.renderer.atlas;
        self.scene = scene_with(atlas.get_or_insert_shared(&key, PICTURE_SIZE, picture)?);
        self.repeat_last_scene()
    }

    pub fn repeat_last_scene(&mut self) -> Result<()> {
        self.renderer.draw(&self.scene)
    }

    pub fn resize(&mut self, width: i32, height: i32) -> Result<()> {
        self.renderer
            .resize(size(DevicePixels(width), DevicePixels(height)))
    }

    /// The size of the surface that the next frame goes to.
    pub fn target_size(&self) -> Option<(u32, u32)> {
        let target = self.renderer.resources.render_target.as_ref()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { target.GetDesc(&mut desc) };
        Some((desc.Width, desc.Height))
    }

    /// How many frames the current swap chain has shown.
    pub fn presented(&self) -> Result<u32> {
        Ok(unsafe { self.renderer.resources.swap_chain()?.GetLastPresentCount()? })
    }

    /// The swap chain cannot change its size until the result is dropped.
    pub fn hold_buffer(&self) -> Result<impl Sized + use<>> {
        let buffer = unsafe { self.renderer.resources.swap_chain()?.GetBuffer(0)? };
        Ok::<ID3D11Texture2D, _>(buffer)
    }

    /// A window and what takes its device away as a driver update does. The
    /// device is Direct3D 11 on top of the software renderer of Direct3D 12, so
    /// no graphics card is touched.
    pub fn removable(disable_direct_composition: bool) -> Result<(Self, impl FnOnce())> {
        let mut lower: Option<ID3D12Device5> = None;
        let (mut device, mut device_context) = (None, None);
        // SAFETY: every out pointer is a local that outlives its call.
        let (adapter, dxgi_factory) = unsafe {
            let dxgi_factory: IDXGIFactory6 = CreateDXGIFactory2(Default::default())?;
            let adapter: IDXGIAdapter1 = dxgi_factory.EnumWarpAdapter()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut lower)?;
            let lower = lower.as_ref().context("No Direct3D 12 device")?;
            let queue: ID3D12CommandQueue =
                lower.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
            D3D11On12CreateDevice(
                lower,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
                None,
                Some(&[Some(queue.cast()?)]),
                0,
                Some(&mut device),
                Some(&mut device_context),
                None,
            )?;
            (adapter, dxgi_factory)
        };
        let devices = DirectXDevices {
            adapter,
            dxgi_factory,
            device: device.context("No device")?,
            device_context: device_context.context("No device context")?,
        };
        let probe = Self::on(&devices, disable_direct_composition)?;
        // SAFETY: takes no arguments.
        let remove = move || lower.iter().for_each(|lower| unsafe { lower.RemoveDevice() });
        Ok((probe, remove))
    }

    /// What the vsync thread asks after every refresh. A removed device can
    /// block for good in a frame that it gets before anyone has asked.
    pub fn has_lost_device(&self) -> bool {
        check_device_lost(&self.renderer.devices.device)
    }

    /// Moves to a new device, as if the driver had removed the current one.
    pub fn recover(&mut self) -> Result<()> {
        self.renderer.handle_device_lost(&DirectXDevices::new()?)
    }

    /// The same at a time when the system refuses a surface for the window.
    pub fn fail_to_recover(&mut self) -> Result<()> {
        self.renderer.hwnd = HWND::default();
        let result = self.recover();
        self.renderer.hwnd = self.window;
        result
    }
}

impl Drop for RendererProbe {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.window) }.log_err();
    }
}

fn scene_with(tile: AtlasTile) -> Scene {
    let bounds = Bounds {
        origin: Point::default(),
        size: size(ScaledPixels(64.0), ScaledPixels(64.0)),
    };
    let mut scene = Scene::default();
    scene.insert_primitive(PolychromeSprite {
        order: 0,
        source_rgba: 0,
        grayscale: false,
        opacity: 1.0,
        bounds,
        content_mask: ContentMask { bounds },
        corner_radii: Corners::default(),
        tile,
    });
    scene.finish();
    scene
}

/// A picture on a device that is not the renderer's, like one from a decoder.
pub struct SharedPicture {
    handle: OwnedHandle,
    rejected: AtomicBool,
}

impl SharedPicture {
    pub fn new() -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: PICTURE_SIZE.width.0 as u32,
            Height: PICTURE_SIZE.height.0 as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0
                | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32,
        };
        let device = DirectXDevices::new()?.device;
        let mut texture: Option<ID3D11Texture2D> = None;
        // SAFETY: The new handle has no other owner.
        let handle = unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let resource: IDXGIResource1 = texture.context("No texture")?.cast()?;
            let access = DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE;
            let handle = resource.CreateSharedHandle(None, access.0, PCWSTR::null())?;
            OwnedHandle::from_raw_handle(handle.0)
        };
        Ok(Self::from_handle(handle))
    }

    /// A handle that does not have to belong to a picture.
    pub fn from_handle(handle: OwnedHandle) -> Self {
        Self {
            handle,
            rejected: AtomicBool::new(false),
        }
    }

    pub fn rejected(&self) -> bool {
        self.rejected.load(Ordering::Relaxed)
    }
}

impl SharedTexture for SharedPicture {
    fn handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }

    fn reject(&self, _reason: &dyn std::fmt::Display) {
        self.rejected.store(true, Ordering::Relaxed);
    }
}
