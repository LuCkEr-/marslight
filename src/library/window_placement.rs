//! Where the main window opens, and remembering where it was left.
//!
//! This lives beside the profile instead of inside it. The profile holds
//! pairings, and moving a window should never rewrite those.

use super::Library;
use gpui::{
    App, Bounds, Context, Pixels, Point, Window, WindowBounds, WindowOptions, point, px, size,
};
use marslight::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const DEFAULT_SIZE: (f32, f32) = (1180., 760.);
const MINIMUM_SIZE: (f32, f32) = (920., 600.);
/// GPUI describes a window by its content and reports whole displays, without
/// the title bar or taskbar. Leave room for both.
const TOP_MARGIN: f32 = 20.;
const BOTTOM_MARGIN: f32 = 60.;
const SIDE_MARGIN: f32 = 16.;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Placement {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    #[serde(default)]
    maximized: bool,
    /// The display the window was on. Displays with different scales can claim
    /// the same coordinates, so the bounds alone do not always tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<String>,
}

impl Placement {
    fn new(bounds: Bounds<Pixels>, maximized: bool) -> Self {
        Self {
            display: None,
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
            maximized,
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.x), px(self.y)),
            size(px(self.width), px(self.height)),
        )
    }

    /// Reject what a damaged or edited file could hold.
    fn plausible(&self) -> bool {
        let numbers = [self.x, self.y, self.width, self.height];
        numbers.iter().all(|n| n.is_finite() && n.abs() < 100_000.)
            && self.width >= 1.
            && self.height >= 1.
    }
}

fn identity(display: &dyn gpui::PlatformDisplay) -> Option<String> {
    Some(display.uuid().ok()?.to_string())
}

fn path() -> Option<PathBuf> {
    Some(AppConfig::default_path()?.with_file_name("window.toml"))
}

/// The remembered placement. It is a convenience, so a missing or unreadable
/// file only means opening at the default size.
fn load() -> Option<Placement> {
    parse(&std::fs::read_to_string(path()?).ok()?)
}

fn parse(text: &str) -> Option<Placement> {
    toml::from_str::<Placement>(text)
        .ok()
        .filter(|placement| placement.plausible())
}

fn save(placement: &Placement, path: &Path) {
    let Ok(text) = toml::to_string(placement) else {
        return;
    };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, text));
    if let Err(error) = saved {
        eprintln!("Could not remember the window position: {error}");
    }
}

/// The part of a display a window can use without hiding its title bar.
fn usable(display: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::from_corners(
        display.origin + point(px(SIDE_MARGIN), px(TOP_MARGIN)),
        display.bottom_right() - point(px(SIDE_MARGIN), px(BOTTOM_MARGIN)),
    )
}

/// Shrink and move `bounds` until they lie within `area`.
fn fit(bounds: Bounds<Pixels>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = bounds.size.min(&area.size);
    let last: Point<Pixels> = area.bottom_right() - point(size.width, size.height);
    Bounds::new(
        point(
            bounds.origin.x.max(area.origin.x).min(last.x),
            bounds.origin.y.max(area.origin.y).min(last.y),
        ),
        size,
    )
}

fn shared_area(a: Bounds<Pixels>, b: Bounds<Pixels>) -> f32 {
    let shared = a.intersect(&b).size;
    f32::from(shared.width).max(0.) * f32::from(shared.height).max(0.)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Opening {
    /// The display's place in the list, when there is one to choose.
    display: Option<usize>,
    bounds: Bounds<Pixels>,
    maximized: bool,
    /// The bounds come from an earlier run.
    restored: bool,
}

/// Choose a display and the window bounds on it. `left_on` is the display the
/// window was on, if it is still there. A window left on a display that is gone
/// starts over on the first one, which is the primary. Without any displays to
/// check against, the desktop has the last word.
fn opening(
    saved: Option<Placement>,
    displays: &[Bounds<Pixels>],
    left_on: Option<usize>,
) -> Opening {
    if let Some(saved) = saved {
        let bounds = saved.bounds();
        let shared = |index: usize| shared_area(bounds, displays[index]);
        let home = left_on.filter(|index| shared(*index) > 0.).or_else(|| {
            (0..displays.len())
                .filter(|index| shared(*index) > 0.)
                .max_by(|a, b| shared(*a).total_cmp(&shared(*b)))
        });
        if home.is_some() || displays.is_empty() {
            return Opening {
                display: home,
                bounds: home.map_or(bounds, |index| fit(bounds, usable(displays[index]))),
                maximized: saved.maximized,
                restored: true,
            };
        }
    }
    let default = size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1));
    Opening {
        display: (!displays.is_empty()).then_some(0),
        bounds: displays.first().map_or_else(
            || Bounds::new(Point::default(), default),
            |primary| {
                fit(
                    Bounds::centered_at(primary.center(), default),
                    usable(*primary),
                )
            },
        ),
        maximized: false,
        restored: false,
    }
}

/// What to remember after a change. Full screen belongs to a stream, so the
/// window returns to where it was before. A maximized window keeps the size it
/// will restore to, which X11 does not report.
fn remember(
    previous: Option<Placement>,
    bounds: WindowBounds,
    display: Option<String>,
    fullscreen: bool,
) -> Option<Placement> {
    match bounds {
        _ if fullscreen => previous,
        WindowBounds::Fullscreen(_) => previous,
        WindowBounds::Windowed(bounds) => Some(Placement {
            display,
            ..Placement::new(bounds, false)
        }),
        WindowBounds::Maximized(bounds) => Some(Placement {
            maximized: true,
            display,
            ..previous.unwrap_or_else(|| Placement::new(bounds, true))
        }),
    }
}

/// Bounds, display and minimum size for the main window.
pub(crate) fn window_options(cx: &App) -> WindowOptions {
    let primary = cx.primary_display().map(|display| display.id());
    // Wayland places windows itself, and reports display sizes that ignore
    // fractional scaling.
    let mut displays = if cx.compositor_name() == "Wayland" {
        Vec::new()
    } else {
        cx.displays()
    };
    displays.sort_by_key(|display| Some(display.id()) != primary);
    let areas: Vec<_> = displays.iter().map(|display| display.bounds()).collect();
    let saved = load();
    let left_on = saved
        .as_ref()
        .and_then(|saved| saved.display.as_ref())
        .and_then(|left_on| {
            displays
                .iter()
                .position(|display| identity(&**display).as_ref() == Some(left_on))
        });
    let Opening {
        display,
        bounds,
        maximized,
        restored,
    } = opening(saved, &areas, left_on);
    WindowOptions {
        window_bounds: Some(if maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        restore_position: restored,
        display_id: display.map(|index| displays[index].id()),
        window_min_size: Some(size(px(MINIMUM_SIZE.0), px(MINIMUM_SIZE.1)).min(&bounds.size)),
        ..Default::default()
    }
}

/// Follows the main window and writes its placement once it comes to rest.
#[derive(Default)]
pub(super) struct PlacementWatch {
    file: Option<PathBuf>,
    last: Option<Placement>,
    /// What the file does not hold yet.
    unsaved: Option<Placement>,
    /// Replacing the task cancels the write that was waiting.
    resting: Option<gpui::Task<()>>,
}

impl Drop for PlacementWatch {
    /// The window can close before it has come to rest.
    fn drop(&mut self) {
        if let (Some(file), Some(placement)) = (&self.file, &self.unsaved) {
            save(placement, file);
        }
    }
}

impl Library {
    pub(super) fn watch_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.placement.file = path();
        self.placement.last = load();
        cx.observe_window_bounds(window, |library, window, cx| {
            library.window_moved(window, cx);
        })
        .detach();
    }

    fn window_moved(&mut self, window: &Window, cx: &mut Context<Self>) {
        let display = window.display(cx);
        let current = remember(
            self.placement.last.clone(),
            window.window_bounds(),
            display.and_then(|display| identity(&*display)),
            window.is_fullscreen(),
        );
        if current == self.placement.last {
            return;
        }
        self.placement.last = current.clone();
        self.placement.unsaved = current;
        self.placement.resting = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = view.update(cx, |library, cx| {
                let watch = &mut library.placement;
                if let (Some(file), Some(placement)) = (watch.file.clone(), watch.unsaved.take()) {
                    cx.background_executor()
                        .spawn(async move { save(&placement, &file) })
                        .detach();
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    fn placed(x: f32, y: f32, width: f32, height: f32) -> Placement {
        Placement::new(area(x, y, width, height), false)
    }

    #[test]
    fn a_first_window_keeps_its_title_bar_and_footer_on_screen() {
        for ((width, height), expected) in [
            // 1080p at 150% and 175%, 800p, and common laptop panels.
            ((1280., 720.), (1180., 640.)),
            ((1097., 617.), (1065., 537.)),
            ((1280., 800.), (1180., 720.)),
            ((1366., 768.), (1180., 688.)),
            ((1920., 1080.), (1180., 760.)),
            ((3440., 1440.), (1180., 760.)),
        ] {
            let display = area(0., 0., width, height);
            let opened = opening(None, &[display], None);
            assert_eq!(opened.display, Some(0));
            assert!(!opened.maximized && !opened.restored);
            let bounds = opened.bounds;
            assert_eq!(bounds.size, size(px(expected.0), px(expected.1)));
            assert!(bounds.origin.y >= px(TOP_MARGIN), "{width}x{height}");
            assert!(bounds.bottom() <= px(height - BOTTOM_MARGIN));
            assert!(bounds.origin.x >= px(SIDE_MARGIN) && bounds.right() <= px(width));
        }
    }

    #[test]
    fn a_window_opens_where_it_was_left() {
        let displays = [area(0., 0., 1920., 1080.), area(1920., 0., 2560., 1440.)];
        for (left, home) in [
            (placed(100., 80., 1000., 700.), 0),
            (placed(2400., 200., 1600., 900.), 1),
        ] {
            for maximized in [false, true] {
                let saved = Placement {
                    maximized,
                    ..left.clone()
                };
                assert_eq!(
                    opening(Some(saved), &displays, None),
                    Opening {
                        display: Some(home),
                        bounds: left.bounds(),
                        maximized,
                        restored: true,
                    }
                );
            }
        }
    }

    #[test]
    fn a_window_left_on_a_missing_display_starts_over() {
        let saved = Placement {
            maximized: true,
            ..placed(2400., 200., 1600., 900.)
        };
        let displays = [area(0., 0., 1920., 1080.)];
        assert_eq!(
            opening(Some(saved), &displays, None),
            opening(None, &displays, None)
        );
    }

    #[test]
    fn a_window_returns_to_its_own_display_where_scaling_makes_two_overlap() {
        // A 1080p display, and a 4K one to its right at 200%. Windows divides
        // every coordinate by the scale of the display it is on.
        let displays = [area(0., 0., 1920., 1080.), area(960., 0., 1920., 1080.)];
        let saved = placed(980., 100., 900., 600.);
        for (left_on, home) in [(Some(0), 0), (Some(1), 1)] {
            let opened = opening(Some(saved.clone()), &displays, left_on);
            assert_eq!(opened.display, Some(home));
            assert_eq!(opened.bounds, saved.bounds());
        }
        // The desktop was rearranged and the display is elsewhere now.
        let displays = [area(0., 0., 1920., 1080.), area(1920., 0., 1920., 1080.)];
        assert_eq!(opening(Some(saved), &displays, Some(1)).display, Some(0));
    }

    #[test]
    fn a_change_just_before_closing_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("marslight").join("window.toml");
        let placement = Placement {
            display: Some("desk".into()),
            ..placed(100., 80., 1000., 700.)
        };
        let watch = |unsaved| PlacementWatch {
            file: Some(file.clone()),
            last: None,
            unsaved,
            resting: None,
        };
        drop(watch(Some(placement.clone())));
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(parse(&saved), Some(placement));
        // A window that came to rest has nothing left to write.
        std::fs::remove_file(&file).unwrap();
        drop(watch(None));
        assert!(!file.exists());
    }

    #[test]
    fn a_window_that_no_longer_fits_is_moved_and_shrunk_into_view() {
        let displays = [area(0., 0., 1280., 720.)];
        let bounds = opening(Some(placed(-200., -50., 1600., 900.)), &displays, None).bounds;
        assert_eq!(bounds, usable(displays[0]));
        // The title bar comes back even when only a corner was visible.
        let bounds = opening(Some(placed(1200., 700., 1000., 600.)), &displays, None).bounds;
        assert_eq!(bounds.size, size(px(1000.), px(600.)));
        assert_eq!(bounds.bottom_right(), usable(displays[0]).bottom_right());
    }

    #[test]
    fn a_desktop_that_places_windows_itself_gets_the_saved_size() {
        let saved = Placement {
            maximized: true,
            ..placed(0., 0., 1600., 900.)
        };
        let opened = opening(Some(saved.clone()), &[], None);
        assert_eq!((opened.display, opened.maximized), (None, true));
        assert_eq!(opened.bounds, saved.bounds());
        let opened = opening(None, &[], None);
        assert_eq!((opened.display, opened.maximized), (None, false));
        assert_eq!(
            opened.bounds.size,
            size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1))
        );
    }

    #[test]
    fn full_screen_and_maximized_windows_keep_the_size_they_return_to() {
        let before = placed(100., 80., 1000., 700.);
        let screen = area(0., 0., 1920., 1080.);
        // X11 reports a full-screen window as an ordinary one.
        for bounds in [
            WindowBounds::Windowed(screen),
            WindowBounds::Fullscreen(screen),
        ] {
            assert_eq!(
                remember(Some(before.clone()), bounds, None, true),
                Some(before.clone())
            );
        }
        assert_eq!(
            remember(
                Some(before.clone()),
                WindowBounds::Maximized(screen),
                Some("desk".into()),
                false
            ),
            Some(Placement {
                maximized: true,
                display: Some("desk".into()),
                ..before.clone()
            })
        );
        let moved = area(300., 200., 1000., 700.);
        assert_eq!(
            remember(Some(before), WindowBounds::Windowed(moved), None, false),
            Some(Placement::new(moved, false))
        );
    }

    #[test]
    fn a_damaged_placement_file_is_ignored() {
        let saved = placed(100., 80., 1000., 700.);
        assert_eq!(parse(&toml::to_string(&saved).unwrap()), Some(saved));
        for text in [
            "",
            "not toml",
            "x = 1.0",
            "x = nan\ny = 0.0\nwidth = 900.0\nheight = 700.0",
            "x = 0.0\ny = 0.0\nwidth = 0.0\nheight = -5.0",
            "x = 1e30\ny = 0.0\nwidth = 900.0\nheight = 700.0",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
