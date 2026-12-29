use gpui::{Bounds, Pixels};

/// Where the pointer may go during a capture, in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CaptureArea {
    pub clip: [i32; 4],
    pub center_screen: (i32, i32),
}

impl CaptureArea {
    // ClipCursor can trim a partly obscured client to the virtual desktop.
    // Never hide the pointer where the center of the picture is out of reach.
    pub fn accepts_clip(&self, clip: [i32; 4]) -> bool {
        let [left, top, right, bottom] = clip;
        left >= self.clip[0]
            && top >= self.clip[1]
            && right <= self.clip[2]
            && bottom <= self.clip[3]
            && Self { clip, ..*self }.contains(self.center_screen)
    }

    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        let [left, top, right, bottom] = self.clip;
        (left..right).contains(&x) && (top..bottom).contains(&y)
    }

    /// The part on this screen, if that includes the center.
    #[cfg(any(test, target_os = "linux"))]
    pub fn within(self, [left, top, right, bottom]: [i32; 4]) -> Option<Self> {
        let clip = [
            left.max(self.clip[0]),
            top.max(self.clip[1]),
            right.min(self.clip[2]),
            bottom.min(self.clip[3]),
        ];
        self.accepts_clip(clip).then_some(Self { clip, ..self })
    }

    /// A few pixels in the middle. A relative capture parks the hidden pointer
    /// there, so a notification over the edge of the picture cannot be clicked.
    pub fn parked(self) -> Self {
        let (x, y) = self.center_screen;
        let [left, top, right, bottom] = self.clip;
        Self {
            clip: [
                left.max(x - 1),
                top.max(y - 1),
                right.min(x + 1),
                bottom.min(y + 1),
            ],
            ..self
        }
    }
}

pub(super) fn capture_area(
    (x, y): (i32, i32),
    (width, height): (i32, i32),
    scale: f32,
    region: Option<Bounds<Pixels>>,
) -> Option<CaptureArea> {
    if width <= 0 || height <= 0 || !scale.is_finite() || scale <= 0. {
        return None;
    }

    // Both ends round up. The first integer pixel at or above the near
    // edge is inside, and the first one at or above the far edge is outside.
    let (left, top, right, bottom) = if let Some(region) = region {
        let axis = |start: Pixels, length: Pixels, limit: i32| {
            let first = f32::from(start) * scale;
            let end = f32::from(start + length) * scale;
            if !first.is_finite() || !end.is_finite() {
                return None;
            }
            let first = (first.ceil() as i32).max(0);
            let end = (end.ceil() as i32).min(limit);
            (first < end).then_some((first, end))
        };
        let (left, right) = axis(region.origin.x, region.size.width, width)?;
        let (top, bottom) = axis(region.origin.y, region.size.height, height)?;
        (left, top, right, bottom)
    } else {
        (0, 0, width, height)
    };
    let center_x = left + (right - left) / 2;
    let center_y = top + (bottom - top) / 2;
    Some(CaptureArea {
        clip: [
            x.checked_add(left)?,
            y.checked_add(top)?,
            x.checked_add(right)?,
            y.checked_add(bottom)?,
        ],
        center_screen: (x.checked_add(center_x)?, y.checked_add(center_y)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{bounds, point, px, size};

    fn tile(x: f32, y: f32, width: f32, height: f32) -> Option<gpui::Bounds<gpui::Pixels>> {
        Some(bounds(point(px(x), px(y)), size(px(width), px(height))))
    }

    #[test]
    fn every_tile_parks_the_pointer_in_its_own_video_instead_of_the_window_gutter() {
        for x in [0., 593.] {
            for y in [100., 457.] {
                let area = capture_area((20, 40), (1180, 760), 1., tile(x, y, 587., 303.)).unwrap();
                let left = x as i32 + 20;
                let top = y as i32 + 40;
                assert_eq!(area.clip, [left, top, left + 587, top + 303]);
                assert_eq!(area.center_screen, (left + 293, top + 151));
                assert_eq!(
                    area.parked().clip,
                    [left + 292, top + 150, left + 294, top + 152]
                );
            }
        }
    }

    #[test]
    fn fractional_scale_maps_the_picture_to_physical_pixels() {
        let area = capture_area(
            (-1920, -180),
            (1475, 950),
            1.25,
            tile(593., 457., 587., 303.),
        )
        .unwrap();
        assert_eq!(area.clip, [-1178, 392, -445, 770]);
        assert_eq!(area.center_screen, (-812, 581));
    }

    #[test]
    fn parking_never_leaves_a_picture_smaller_than_the_parking_space() {
        let area = capture_area((7, 9), (1, 1), 1., None).unwrap();
        assert_eq!(area.parked().clip, [7, 9, 8, 10]);
        assert!(area.parked().accepts_clip([7, 9, 8, 10]));
    }

    #[test]
    fn clipping_never_escapes_the_client_and_rejects_empty_or_invalid_regions() {
        let area = |region| capture_area((2, 5), (300, 240), 1.5, region);
        assert_eq!(area(None).unwrap().clip, [2, 5, 302, 245]);
        assert_eq!(
            area(tile(-5., 100., 250., 75.)).unwrap().clip,
            [2, 155, 302, 245]
        );
        assert!(area(tile(205., 0., 10., 10.)).is_none());
        assert!(area(tile(50., 70., 0., 100.)).is_none());
        assert!(area(tile(f32::NAN, 1., 10., 10.)).is_none());
        assert!(capture_area((0, 0), (1, 0), 1., None).is_none());
        assert!(capture_area((0, 0), (1, 1), 0., None).is_none());
        assert!(capture_area((i32::MAX, 0), (1, 1), 1., None).is_none());
    }

    #[test]
    fn a_picture_reaching_past_the_screen_is_fenced_in_where_it_shows() {
        let screen = [0, 0, 1920, 1080];
        let area = capture_area((1000, 500), (1600, 900), 1., None).unwrap();
        let visible = area.within(screen).unwrap();
        assert_eq!(visible.clip, [1000, 500, 1920, 1080]);
        assert!(visible.contains((1919, 1079)));
        assert!(!visible.contains((1920, 1079)));
        // With the middle out of sight there is nowhere to park the pointer.
        let area = capture_area((1200, 0), (1600, 900), 1., None).unwrap();
        assert_eq!(area.within(screen), None);
    }

    #[test]
    fn moved_resized_and_rescaled_regions_are_detectable() {
        let size = (900, 600);
        let base = capture_area((12, 14), size, 1., None);
        assert_ne!(base, capture_area((12, 15), size, 1., None));
        assert_ne!(base, capture_area((12, 14), (880, 600), 1., None));
        let tile = tile(5., 0., 500., 400.);
        assert_ne!(
            capture_area((12, 14), size, 1., tile),
            capture_area((12, 14), size, 1.5, tile)
        );
        assert_ne!(base, capture_area((12, 14), size, 1., tile));
    }

    #[test]
    fn a_partially_offscreen_client_must_have_a_reachable_center() {
        let area = capture_area((-300, -100), (900, 600), 1., None).unwrap();
        assert!(area.accepts_clip([0, 0, 600, 500]));
        assert!(!area.accepts_clip([0, 0, 150, 500]));
        assert!(!area.accepts_clip([0, 0, 600, 200]));
        assert!(!area.accepts_clip([0, 0, 1920, 1080]));
    }
}
