// Modified for Marslight, 2026. See VENDOR_NOTICES.md.
use collections::FxHashMap;
use etagere::BucketedAtlasAllocator;
use parking_lot::Mutex;
use std::os::windows::io::AsRawHandle;
use windows::{
    Win32::{
        Foundation::HANDLE,
        Graphics::{
            Direct3D11::{
                D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                ID3D11Device, ID3D11Device1, ID3D11DeviceContext, ID3D11ShaderResourceView,
                ID3D11Texture2D,
            },
            Dxgi::{Common::*, IDXGIKeyedMutex},
        },
    },
    core::Interface,
};

use crate::{
    AtlasKey, AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, DevicePixels, PlatformAtlas,
    Point, SharedTexture, Size,
    platform::{AtlasTextureList, stream_tiles::StreamTiles},
};

pub(crate) struct DirectXAtlas(Mutex<DirectXAtlasState>);

struct DirectXAtlasState {
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    monochrome_textures: AtlasTextureList<DirectXAtlasTexture>,
    polychrome_textures: AtlasTextureList<DirectXAtlasTexture>,
    tiles_by_key: FxHashMap<AtlasKey, AtlasTile>,
    streams: StreamTiles<AtlasKey, AtlasTile>,
}

struct DirectXAtlasTexture {
    id: AtlasTextureId,
    bytes_per_pixel: u32,
    allocator: BucketedAtlasAllocator,
    texture: ID3D11Texture2D,
    view: [Option<ID3D11ShaderResourceView>; 1],
    live_atlas_keys: u32,
}

impl DirectXAtlas {
    pub(crate) fn new(device: &ID3D11Device, device_context: &ID3D11DeviceContext) -> Self {
        DirectXAtlas(Mutex::new(DirectXAtlasState {
            device: device.clone(),
            device_context: device_context.clone(),
            monochrome_textures: Default::default(),
            polychrome_textures: Default::default(),
            tiles_by_key: Default::default(),
            streams: Default::default(),
        }))
    }

    pub(crate) fn get_texture_view(
        &self,
        id: AtlasTextureId,
    ) -> [Option<ID3D11ShaderResourceView>; 1] {
        let lock = self.0.lock();
        let tex = lock.texture(id);
        tex.view.clone()
    }

    pub(crate) fn handle_device_lost(
        &self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
    ) {
        let mut lock = self.0.lock();
        lock.device = device.clone();
        lock.device_context = device_context.clone();
        lock.monochrome_textures = AtlasTextureList::default();
        lock.polychrome_textures = AtlasTextureList::default();
        lock.tiles_by_key.clear();
        lock.streams.clear();
    }
}

impl PlatformAtlas for DirectXAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: &AtlasKey,
        build: &mut dyn FnMut() -> anyhow::Result<
            Option<(Size<DevicePixels>, std::borrow::Cow<'a, [u8]>)>,
        >,
    ) -> anyhow::Result<Option<AtlasTile>> {
        let mut lock = self.0.lock();
        let cached = if key.is_stream() {
            lock.streams.get(key)
        } else {
            lock.tiles_by_key.get(key)
        };
        if let Some(tile) = cached {
            Ok(Some(tile.clone()))
        } else {
            let Some((size, bytes)) = build()? else {
                return Ok(None);
            };
            let tile = if key.is_stream() {
                lock.stream_tile(key, size)?
            } else {
                let tile = lock
                    .allocate(size, key.texture_kind())
                    .ok_or_else(|| anyhow::anyhow!("failed to allocate"))?;
                lock.tiles_by_key.insert(key.clone(), tile.clone());
                tile
            };
            let texture = lock.texture(tile.texture_id);
            texture.upload(&lock.device_context, tile.bounds, &bytes);
            Ok(Some(tile))
        }
    }

    fn get_or_insert_shared(
        &self,
        key: &AtlasKey,
        size: Size<DevicePixels>,
        texture: &dyn SharedTexture,
    ) -> anyhow::Result<AtlasTile> {
        let mut lock = self.0.lock();
        if let Some(tile) = lock.streams.get(key) {
            return Ok(tile.clone());
        }
        // Take the picture before a tile, so a failure leaves nothing behind.
        let source = SharedSource::open(&lock.device, texture).inspect_err(|error| {
            // A renderer that lost its own device gets a new one soon, and that
            // one can open the texture.
            // SAFETY: a plain query on a live interface.
            if unsafe { lock.device.GetDeviceRemovedReason() }.is_ok() {
                texture.reject(error);
            }
        })?;
        let tile = lock.stream_tile(key, size)?;
        let target = lock.texture(tile.texture_id);
        source.copy_to(&lock.device_context, target, tile.bounds);
        Ok(tile)
    }

    fn remove(&self, key: &AtlasKey) {
        let mut lock = self.0.lock();

        if key.is_stream() {
            for tile in lock.streams.remove(key) {
                lock.release(tile.texture_id);
            }
        } else if let Some(tile) = lock.tiles_by_key.remove(key) {
            lock.release(tile.texture_id);
        }
    }
}

/// Marslight: a picture from another device, held for the duration of a copy.
struct SharedSource {
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
}

impl SharedSource {
    // The producer hands a texture over after it has finished recording, so
    // the mutex is free. The GPU, not this thread, waits for the drawing.
    const TIMEOUT_MS: u32 = 10;

    fn open(device: &ID3D11Device, shared: &dyn SharedTexture) -> anyhow::Result<Self> {
        let handle = HANDLE(shared.handle().as_raw_handle());
        // SAFETY: The borrowed handle stays open for this call. The mutex is
        // called through its vtable because the wrapper reports a timeout,
        // which is a positive HRESULT, as success.
        unsafe {
            let texture: ID3D11Texture2D = device
                .cast::<ID3D11Device1>()?
                .OpenSharedResource1(handle)?;
            let mutex: IDXGIKeyedMutex = texture.cast()?;
            let acquired =
                (Interface::vtable(&mutex).AcquireSync)(mutex.as_raw(), 0, Self::TIMEOUT_MS);
            anyhow::ensure!(acquired.0 == 0, "shared texture is busy: {acquired:?}");
            Ok(Self { texture, mutex })
        }
    }

    fn copy_to(
        &self,
        context: &ID3D11DeviceContext,
        target: &DirectXAtlasTexture,
        bounds: Bounds<DevicePixels>,
    ) {
        let source = D3D11_BOX {
            right: bounds.size.width.0 as u32,
            bottom: bounds.size.height.0 as u32,
            back: 1,
            ..Default::default()
        };
        // SAFETY: Both textures are BGRA8 on this device, and the tile was
        // allocated with the size of the picture.
        unsafe {
            context.CopySubresourceRegion(
                &target.texture,
                0,
                bounds.left().0 as u32,
                bounds.top().0 as u32,
                0,
                &self.texture,
                0,
                Some(&source),
            );
        }
    }
}

impl Drop for SharedSource {
    fn drop(&mut self) {
        // SAFETY: `open` acquired the mutex on this thread with key 0.
        let _ = unsafe { self.mutex.ReleaseSync(0) };
    }
}

impl DirectXAtlasState {
    /// Marslight: a tile for a video frame, reusing a retired one if possible.
    fn stream_tile(
        &mut self,
        key: &AtlasKey,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<AtlasTile> {
        let extent = (size.width.0, size.height.0);
        let tile = self
            .streams
            .take(extent)
            .or_else(|| self.allocate(size, key.texture_kind()))
            .ok_or_else(|| anyhow::anyhow!("failed to allocate"))?;
        let backing = self.texture(tile.texture_id).allocator.size();
        self.streams.insert(
            key.clone(),
            extent,
            (backing.width, backing.height),
            tile.clone(),
        );
        Ok(tile)
    }

    fn release(&mut self, id: AtlasTextureId) {
        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
        };

        let Some(texture_slot) = textures.textures.get_mut(id.index as usize) else {
            return;
        };

        if let Some(mut texture) = texture_slot.take() {
            texture.decrement_ref_count();
            if texture.is_unreferenced() {
                textures.free_list.push(texture.id.index as usize);
            } else {
                *texture_slot = Some(texture);
            }
        }
    }

    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
    ) -> Option<AtlasTile> {
        {
            let textures = match texture_kind {
                AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
                AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            };

            if let Some(tile) = textures
                .iter_mut()
                .rev()
                .find_map(|texture| texture.allocate(size))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind)?;
        texture.allocate(size)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
    ) -> Option<&mut DirectXAtlasTexture> {
        const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
            width: DevicePixels(1024),
            height: DevicePixels(1024),
        };
        // Max texture size for DirectX. See:
        // https://learn.microsoft.com/en-us/windows/win32/direct3d11/overviews-direct3d-11-resources-limits
        const MAX_ATLAS_SIZE: Size<DevicePixels> = Size {
            width: DevicePixels(16384),
            height: DevicePixels(16384),
        };
        let size = min_size.min(&MAX_ATLAS_SIZE).max(&DEFAULT_ATLAS_SIZE);
        let pixel_format;
        let bind_flag;
        let bytes_per_pixel;
        match kind {
            AtlasTextureKind::Monochrome => {
                pixel_format = DXGI_FORMAT_R8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 1;
            }
            AtlasTextureKind::Polychrome => {
                pixel_format = DXGI_FORMAT_B8G8R8A8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 4;
            }
        }
        let texture_desc = D3D11_TEXTURE2D_DESC {
            Width: size.width.0 as u32,
            Height: size.height.0 as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: pixel_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flag.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            // This only returns None if the device is lost, which we will recreate later.
            // So it's ok to return None here.
            self.device
                .CreateTexture2D(&texture_desc, None, Some(&mut texture))
                .ok()?;
        }
        let texture = texture.unwrap();

        let texture_list = match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
        };
        let index = texture_list.free_list.pop();
        let view = unsafe {
            let mut view = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))
                .ok()?;
            [view]
        };
        let atlas_texture = DirectXAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            bytes_per_pixel,
            allocator: etagere::BucketedAtlasAllocator::new(size.into()),
            texture,
            view,
            live_atlas_keys: 0,
        };
        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list.textures.get_mut(ix).unwrap().as_mut()
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list.textures.last_mut().unwrap().as_mut()
        }
    }

    fn texture(&self, id: AtlasTextureId) -> &DirectXAtlasTexture {
        let textures = match id.kind {
            crate::AtlasTextureKind::Monochrome => &self.monochrome_textures,
            crate::AtlasTextureKind::Polychrome => &self.polychrome_textures,
        };
        textures[id.index as usize].as_ref().unwrap()
    }
}

impl DirectXAtlasTexture {
    fn allocate(&mut self, size: Size<DevicePixels>) -> Option<AtlasTile> {
        let allocation = self.allocator.allocate(size.into())?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id: allocation.id.into(),
            bounds: Bounds {
                origin: allocation.rectangle.min.into(),
                size,
            },
            padding: 0,
        };
        self.live_atlas_keys += 1;
        Some(tile)
    }

    fn upload(
        &self,
        device_context: &ID3D11DeviceContext,
        bounds: Bounds<DevicePixels>,
        bytes: &[u8],
    ) {
        unsafe {
            device_context.UpdateSubresource(
                &self.texture,
                0,
                Some(&D3D11_BOX {
                    left: bounds.left().0 as u32,
                    top: bounds.top().0 as u32,
                    front: 0,
                    right: bounds.right().0 as u32,
                    bottom: bounds.bottom().0 as u32,
                    back: 1,
                }),
                bytes.as_ptr() as _,
                bounds.size.width.to_bytes(self.bytes_per_pixel as u8),
                0,
            );
        }
    }

    fn decrement_ref_count(&mut self) {
        self.live_atlas_keys -= 1;
    }

    fn is_unreferenced(&mut self) -> bool {
        self.live_atlas_keys == 0
    }
}

impl From<Size<DevicePixels>> for etagere::Size {
    fn from(size: Size<DevicePixels>) -> Self {
        etagere::Size::new(size.width.into(), size.height.into())
    }
}

impl From<etagere::Point> for Point<DevicePixels> {
    fn from(value: etagere::Point) -> Self {
        Point {
            x: DevicePixels::from(value.x),
            y: DevicePixels::from(value.y),
        }
    }
}
