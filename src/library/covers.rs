//! Loads an app list and its covers without blocking the library.

use super::{Library, apps};
use gpui::{Context, Image, ImageFormat, RenderImage, Window};
use image::{Frame, ImageBuffer, Rgba, imageops};
use marslight::{
    backend::{HostManager, LibraryCache, MoonlightApp, MoonlightHttpClient},
    discovery::{HostAvailability, HostId},
};
use std::{collections::HashSet, sync::Arc, time::Duration};

/// Covers rarely change, and every request costs the host a TLS handshake.
pub(super) const COVER_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const LANES: usize = 4;

type Cover = (u32, Arc<RenderImage>);

/// The size to keep a cover at: enough to fill the largest tile on a display
/// with this scale, and never more than the picture has.
fn kept_size((width, height): (u32, u32), scale: f32) -> (u32, u32) {
    let (tile_width, tile_height) = apps::LARGEST_COVER;
    let fill = (tile_width * scale / width as f32).max(tile_height * scale / height as f32);
    if fill >= 1. {
        return (width, height);
    }
    let shrink = |side: u32| (side as f32 * fill).ceil() as u32;
    (shrink(width), shrink(height))
}

/// Computers send covers several times the size of a tile. A large library
/// would hold hundreds of megabytes that nobody can see.
fn shrink(cover: Arc<RenderImage>, scale: f32) -> Arc<RenderImage> {
    let size = cover.size(0);
    let size = (size.width.0 as u32, size.height.0 as u32);
    let kept = kept_size(size, scale);
    if kept == size {
        return cover;
    }
    let pixels = cover
        .as_bytes(0)
        .and_then(|bytes| ImageBuffer::<Rgba<u8>, _>::from_raw(size.0, size.1, bytes));
    let Some(pixels) = pixels else {
        return cover;
    };
    let small = imageops::resize(&pixels, kept.0, kept.1, imageops::FilterType::Triangle);
    Arc::new(RenderImage::new([Frame::new(small)]))
}

/// Everything needed to fill in the covers of one app list.
struct CoverJob {
    ids: Vec<u32>,
    /// Covers already on screen.
    shown: HashSet<u32>,
    cache: LibraryCache,
    /// The paired computer, or `None` to use saved covers only.
    source: Option<(HostManager, String)>,
    max_age: Duration,
    decode: Box<dyn Fn(Vec<u8>) -> Option<Arc<RenderImage>> + Send + Sync>,
}

impl CoverJob {
    /// Fill the page from disk before asking the computer for anything. A
    /// closed channel means the user has moved on.
    async fn run_lane(&self, lane: usize, covers: smol::channel::Sender<Cover>) {
        let ids = || self.ids.iter().copied().skip(lane).step_by(LANES);
        for id in ids().filter(|id| !self.shown.contains(id)) {
            let Some(bytes) = self.cache.cover(id) else {
                continue;
            };
            let Some(image) = (self.decode)(bytes) else {
                self.cache.remove_cover(id);
                continue;
            };
            if covers.send((id, image)).await.is_err() {
                return;
            }
        }
        let client: Option<MoonlightHttpClient> = self
            .source
            .as_ref()
            .and_then(|(manager, address)| manager.paired_client(address).ok());
        let Some(client) = client else {
            return;
        };
        for id in ids() {
            if covers.is_closed() {
                return;
            }
            if let Some(image) = self
                .cache
                .refresh_cover(&client, id, self.max_age)
                .and_then(&self.decode)
                && covers.send((id, image)).await.is_err()
            {
                return;
            }
        }
    }
}

impl Library {
    fn clear_artwork(&mut self) {
        self.scene_images
            .retire_artwork(self.app_assets.drain().map(|(_, image)| image));
    }

    /// Load the covers again for a display with another scale.
    pub(super) fn fit_covers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scale = window.scale_factor();
        if self.cover_scale == scale {
            return;
        }
        self.cover_scale = scale;
        if let Some(id) = self.apps_host {
            self.clear_artwork();
            self.refresh_apps(id, COVER_LIFETIME, cx);
        }
    }

    pub(super) fn invalidate_library(&mut self) {
        // Ignore in-flight responses and stop artwork workers for the old host.
        self.generation += 1;
        self.apps_host = None;
        self.apps_loading = false;
        self.apps.clear();
        self.apps_error = None;
        self.clear_artwork();
    }

    /// Show the library of a paired computer from the last visit, then bring
    /// it up to date in place if the computer is online.
    pub(super) fn refresh_apps(&mut self, id: HostId, max_age: Duration, cx: &mut Context<Self>) {
        let Some(host) = self
            .hosts
            .iter()
            .find(|host| host.id == id && host.paired)
            .cloned()
        else {
            return;
        };
        let online = host.availability != HostAvailability::Offline;
        let cache = self.manager.library_cache(&host);
        if self.apps_host != Some(id) {
            self.invalidate_library();
            self.apps_host = Some(id);
        }
        self.generation += 1;
        let generation = self.generation;
        if self.apps.is_empty() {
            self.apps = cache.apps().unwrap_or_default();
        }
        self.apps_error = None;
        self.apps_loading = online;
        let saved = self.load_covers(&cache, None, max_age, cx);
        let manager = self.manager.background();
        cx.spawn(async move |view, cx| {
            if !Self::show_covers(&view, generation, saved, cx).await || !online {
                return;
            }
            let worker = manager.clone();
            let address = host.address.clone();
            let result = cx
                .background_executor()
                .spawn(async move { worker.apps(&address) })
                .await;
            let covers = view.update(cx, |library, cx| {
                if library.generation != generation {
                    return None;
                }
                library.apps_loading = false;
                cx.notify();
                match result {
                    Ok(apps) => {
                        library.show_apps(apps);
                        // A cache that cannot be written only costs time.
                        let _ = cache.save_apps(&library.apps);
                        Some(library.load_covers(
                            &cache,
                            Some((manager, host.address)),
                            max_age,
                            cx,
                        ))
                    }
                    Err(error) => {
                        if error.needs_pairing() {
                            library.pairing_refused(id, &error);
                        } else {
                            library.apps_error = Some(error.to_string());
                        }
                        None
                    }
                }
            });
            if let Ok(Some(covers)) = covers {
                Self::show_covers(&view, generation, covers, cx).await;
            }
        })
        .detach();
        cx.notify();
    }

    fn show_apps(&mut self, apps: Vec<MoonlightApp>) {
        let removed: Vec<_> = self
            .app_assets
            .extract_if(|id, _| !apps.iter().any(|app| app.id == *id))
            .map(|(_, image)| image)
            .collect();
        self.scene_images.retire_artwork(removed);
        self.apps = apps;
    }

    fn load_covers(
        &self,
        cache: &LibraryCache,
        source: Option<(HostManager, String)>,
        max_age: Duration,
        cx: &Context<Self>,
    ) -> smol::channel::Receiver<Cover> {
        let renderer = cx.svg_renderer();
        let scale = self.cover_scale;
        let decode = move |bytes| {
            let cover = Image::from_bytes(ImageFormat::Png, bytes)
                .to_image_data(renderer.clone())
                .ok()?;
            Some(shrink(cover, scale))
        };
        let job = Arc::new(CoverJob {
            ids: self.apps.iter().map(|app| app.id).collect(),
            shown: self.app_assets.keys().copied().collect(),
            cache: cache.clone(),
            source,
            max_age,
            decode: Box::new(decode),
        });
        let (sender, covers) = smol::channel::bounded(LANES);
        for lane in 0..LANES.min(job.ids.len()) {
            let (job, sender) = (job.clone(), sender.clone());
            cx.background_executor()
                .spawn(async move { job.run_lane(lane, sender).await })
                .detach();
        }
        covers
    }

    /// Returns whether the library is still open. Leaving it drops the
    /// receiver, which stops the lanes.
    async fn show_covers(
        view: &gpui::WeakEntity<Self>,
        generation: u64,
        covers: smol::channel::Receiver<Cover>,
        cx: &mut gpui::AsyncApp,
    ) -> bool {
        while let Ok((id, image)) = covers.recv().await {
            let wanted = view.update(cx, |library, cx| {
                if library.generation != generation {
                    return false;
                }
                if let Some(old) = library.app_assets.insert(id, image) {
                    library.scene_images.retire_artwork([old]);
                }
                cx.notify();
                true
            });
            if !matches!(wanted, Ok(true)) {
                return false;
            }
        }
        view.update(cx, |library, _| library.generation == generation)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_cover_fills_the_largest_tile_and_is_never_enlarged() {
        let (tile_width, tile_height) = apps::LARGEST_COVER;
        for scale in [1., 1.5, 2., 3.] {
            for size in [(600, 900), (900, 600), (300, 4000), (4000, 300), (1, 9000)] {
                let kept = kept_size(size, scale);
                assert!(kept.0 >= 1 && kept.1 >= 1);
                assert!(kept.0 <= size.0 && kept.1 <= size.1);
                if kept != size {
                    assert!(kept.0 as f32 >= tile_width * scale, "{size:?} at {scale}");
                    assert!(kept.1 as f32 >= tile_height * scale, "{size:?} at {scale}");
                }
            }
        }
        assert_eq!(kept_size((130, 180), 1.), (130, 180));
    }

    #[test]
    fn a_large_library_keeps_a_fraction_of_the_pixels_it_was_sent() {
        let sent = ImageBuffer::from_pixel(600, 900, Rgba([10, 20, 30, 255]));
        let kept = shrink(Arc::new(RenderImage::new([Frame::new(sent)])), 1.);
        let bytes = kept.as_bytes(0).unwrap();
        assert!(bytes.len() * 3 < 600 * 900 * 4);
        assert_eq!(bytes[..4], [10, 20, 30, 255]);
    }
}
