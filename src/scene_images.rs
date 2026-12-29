//! Which images a window still draws. The GPU copy of an image can only be
//! freed once no scene uses it any more.

use gpui::{RenderImage, RenderImageKey, Window};
#[cfg(video_player)]
use image::{Frame as ImageFrame, ImageBuffer, Rgba};
#[cfg(video_player)]
use marslight::media::FramePixels;
use std::sync::Arc;

/// One window owns its atlas. Only a frame used to build a scene can have
/// been uploaded. A faster decoder can replace the pending frame freely.
#[derive(Default)]
pub(super) struct SceneImages {
    pub(super) latest: Option<Arc<RenderImage>>,
    // Unique frames used for a GPUI scene, excluding duplicate redraws.
    // This is a client draw count, not a scanout or vsync measurement.
    pub(super) painted: u64,
    pub(super) draws: u64,
    // Both renderers copy the pixels on upload. A retirement fence needs
    // only the atlas identity, even if the image was 32 MiB at 4K.
    drawn: Option<RenderImageKey>,
    retired: Vec<RenderImageKey>,
}

impl SceneImages {
    pub(super) fn retire_artwork(&mut self, images: impl IntoIterator<Item = Arc<RenderImage>>) {
        self.retired
            .extend(images.into_iter().map(|img| img.atlas_key()));
    }

    // The tiles of the board share the atlas of the library's window. Hand
    // what a player still has there to the library, which outlives it.
    pub(super) fn retire_player(&mut self, mut player: SceneImages) {
        self.retired.extend(player.replace_scene(false));
    }

    fn replace_scene(&mut self, playing: bool) -> Vec<RenderImageKey> {
        let next = self
            .latest
            .as_ref()
            .filter(|_| playing)
            .map(|img| img.atlas_key());
        if self.drawn != next {
            if next.is_some() {
                self.painted += 1;
            }
            self.retired
                .extend(std::mem::replace(&mut self.drawn, next));
        }
        std::mem::take(&mut self.retired)
    }

    /// Returns whether this scene is the first with the latest video image.
    pub(super) fn begin_scene(&mut self, window: &Window, playing: bool) -> bool {
        if playing {
            self.draws += 1;
        }
        let painted = self.painted;
        let retired = self.replace_scene(playing);
        let new_image = self.painted != painted;
        if retired.is_empty() {
            return new_image;
        }
        // GPUI 0.2 can draw during key dispatch without presenting. Frame
        // callbacks run BEFORE presentation. The replacement draw sets
        // needs_present, so pending atlas uploads flush by the end of A.
        // Blade waits for the previous GPU submission during B. Request a
        // redraw even if playback has stopped, then free the slots in C.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, _| {
                window.refresh();
                window.on_next_frame(move |window, _| {
                    for key in retired {
                        window.drop_image_by_key(key);
                    }
                });
            });
        });
        new_image
    }
}

/// Lets GPUI open a picture that the decoder left on the GPU.
#[cfg(all(windows, hardware_decoder))]
struct GpuFrame(Arc<marslight::hardware_video::SharedTexture>);

#[cfg(all(windows, hardware_decoder))]
impl gpui::SharedTexture for GpuFrame {
    fn handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        self.0.handle()
    }

    fn reject(&self, reason: &dyn std::fmt::Display) {
        self.0.reject(reason);
    }
}

#[cfg(video_player)]
pub(super) fn decoded_frame_to_render_image(
    frame: marslight::media::DecodedVideoFrame,
) -> Option<Arc<RenderImage>> {
    let (width, height) = (frame.width, frame.height);
    let size = gpui::size(width.into(), height.into());
    let image = match frame.pixels {
        #[cfg(all(windows, hardware_decoder))]
        FramePixels::Shared(texture) => {
            RenderImage::from_shared_texture(Arc::new(GpuFrame(texture)), size)
        }
        // The decoder gets the memory back once GPUI drops the image.
        FramePixels::Pooled(pixels) => RenderImage::from_pixels(pixels, size)?,
        FramePixels::Rgba(rgba) => {
            let pixels = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba)?;
            RenderImage::new_rgba([ImageFrame::new(pixels)])
        }
    };
    Some(Arc::new(image))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Arc<RenderImage> {
        Arc::new(RenderImage::new(Vec::new()))
    }

    #[test]
    fn new_scene_counts_each_video_image_once() {
        let mut scene = SceneImages {
            latest: Some(image()),
            ..Default::default()
        };
        scene.replace_scene(false);
        assert_eq!(scene.painted, 0);
        scene.replace_scene(true);
        scene.replace_scene(true);
        assert_eq!(scene.painted, 1);
        scene.latest = Some(image());
        scene.replace_scene(true);
        assert_eq!(scene.painted, 2);
    }

    #[test]
    #[cfg(video_player)]
    fn a_picture_returns_its_memory_when_the_window_moves_on() {
        let pool = marslight::media::PicturePool::default();
        let mut memory = Vec::new();
        let mut picture = || {
            let pixels = pool
                .fill(|rgba| {
                    rgba.resize(2 * 2 * 4, 0);
                    memory.push(rgba.as_ptr());
                    Ok::<_, ()>(())
                })
                .unwrap();
            decoded_frame_to_render_image(marslight::media::DecodedVideoFrame {
                frame_number: 1,
                presentation_time_us: 2,
                hdr: false,
                width: 2,
                height: 2,
                pixels: FramePixels::Pooled(Arc::new(pixels)),
            })
        };
        let mut scene = SceneImages::default();
        for _ in 0..4 {
            scene.latest = picture();
            assert!(scene.latest.is_some());
            scene.replace_scene(true);
        }
        // The next one is decoded while its predecessor is on screen.
        assert_eq!(memory[0], memory[2]);
        assert_eq!(memory[1], memory[3]);
    }

    #[test]
    fn pending_gpu_retirement_does_not_hold_cpu_pixels() {
        let frame = image();
        let weak = Arc::downgrade(&frame);
        let mut scene = SceneImages {
            latest: Some(frame),
            ..Default::default()
        };
        scene.replace_scene(true);
        scene.latest = None;
        let pending = scene.replace_scene(false);
        assert_eq!(pending.len(), 1);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn disconnect_retires_the_last_drawn_frame_once_even_if_decode_advanced() {
        let first = image();
        let mut images = SceneImages {
            latest: Some(first.clone()),
            ..Default::default()
        };
        assert!(images.replace_scene(true).is_empty());
        assert!(images.replace_scene(true).is_empty());
        images.latest = Some(image());
        images.latest = None;
        let retired = images.replace_scene(false);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0], first.atlas_key());
        assert!(images.replace_scene(false).is_empty());
    }

    #[test]
    fn unrendered_frames_do_not_accumulate_while_the_window_is_hidden() {
        let mut images = SceneImages {
            latest: Some(image()),
            ..Default::default()
        };
        images.replace_scene(true);
        let skipped = image();
        images.latest = Some(skipped.clone());
        for _ in 0..500 {
            images.latest = Some(image());
        }
        assert_eq!(Arc::strong_count(&skipped), 1);
        assert_eq!(images.replace_scene(true).len(), 1);
        assert!(images.replace_scene(true).is_empty());
    }

    #[test]
    fn replacing_artwork_and_video_in_one_scene_releases_both() {
        let mut images = SceneImages {
            latest: Some(image()),
            ..Default::default()
        };
        images.replace_scene(true);
        images.retire_artwork([image(), image()]);
        images.latest = Some(image());
        assert_eq!(images.replace_scene(true).len(), 3);
        assert!(images.replace_scene(true).is_empty());
    }

    #[cfg(video_player)]
    #[test]
    fn decoded_frames_keep_the_decoder_allocation_and_channel_order() {
        let rgba = vec![255, 0, 0, 255, 0, 0, 255, 77];
        let allocation = rgba.as_ptr();
        let frame = marslight::media::DecodedVideoFrame {
            frame_number: 1,
            presentation_time_us: 2,
            hdr: false,
            width: 2,
            height: 1,
            pixels: FramePixels::Rgba(rgba),
        };
        let image = decoded_frame_to_render_image(frame).expect("valid frame");
        assert_eq!(image.size(0).width, gpui::DevicePixels(2));
        assert_eq!(image.size(0).height, gpui::DevicePixels(1));
        let bytes = image.as_bytes(0).expect("frame bytes");
        assert_eq!(bytes.as_ptr(), allocation);
        assert!(image.is_rgba());
        assert_eq!(bytes, [255, 0, 0, 255, 0, 0, 255, 77]);

        // Existing artwork shares the atlas with video and stays BGRA.
        let artwork = RenderImage::new([ImageFrame::new(ImageBuffer::from_pixel(
            1,
            1,
            Rgba([0, 0, 255, 77]),
        ))]);
        assert!(!artwork.is_rgba());
        assert_eq!(artwork.as_bytes(0).unwrap(), [0, 0, 255, 77]);
        assert_ne!(artwork.id, image.id);
    }
}
