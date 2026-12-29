//! What full screen means for the mouse. It takes the mouse along if the user
//! wants that, and otherwise says how to capture it.

use super::Player;
use gpui::{Context, Window};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Keep,
    Capture,
    Release,
    Explain,
}

/// How things are while a frame is drawn.
#[derive(Debug, Clone, Copy)]
struct Now {
    fullscreen: bool,
    /// No other stream is beside this one. With several on screen the pointer
    /// has to stay free to select another.
    alone: bool,
    has_input: bool,
    captured: bool,
    /// The user captured the mouse before, and it has yet to come back.
    wished: bool,
    /// The preference that full screen captures the mouse.
    preferred: bool,
}

#[derive(Default)]
pub(super) struct FullscreenCapture {
    /// The mouse has been seen to since the stream began to fill the screen.
    entered: bool,
    /// Full screen captured the mouse, so it ends with full screen.
    owned: bool,
    /// The user knows the shortcut, or has no need for it.
    explained: bool,
}

impl FullscreenCapture {
    fn step(&mut self, now: Now) -> Step {
        let fills_screen = now.fullscreen && now.alone;
        if !fills_screen {
            self.entered = false;
            if std::mem::take(&mut self.owned) {
                return Step::Release;
            }
        }
        // A window that opens behind another one gets the mouse later.
        if !now.fullscreen || !now.has_input {
            return Step::Keep;
        }
        let entering = fills_screen && !std::mem::replace(&mut self.entered, true);
        if entering && now.preferred && !now.captured {
            self.owned = !now.wished;
            self.explained = true;
            Step::Capture
        } else if std::mem::replace(&mut self.explained, true) {
            Step::Keep
        } else {
            Step::Explain
        }
    }

    /// The user pressed the shortcut. From here on the user decides.
    pub(super) fn user_decides(&mut self) {
        self.owned = false;
        self.explained = true;
    }
}

impl Player {
    /// Call for every frame. Full screen begins and ends in many ways, and the
    /// desktop can take part in each.
    pub(super) fn follow_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live_stream().is_none() {
            return;
        }
        let captured = self.pointer_capture.is_some();
        let step = self.fullscreen_capture.step(Now {
            fullscreen: self.is_fullscreen(window),
            alone: self.viewport(window) == window.viewport_size(),
            has_input: self.has_input,
            captured,
            wished: self.capture_wish.waits_for_click(captured),
            preferred: self.settings.capture_in_fullscreen,
        });
        match step {
            Step::Keep => {}
            Step::Capture => self.start_mouse_capture(false, window, cx),
            Step::Release => {
                self.release_mouse_capture();
                self.capture_wish.withdraw();
            }
            Step::Explain => self.capture_hint(if self.settings.absolute_mouse_mode {
                "Ctrl + Alt + Shift + Z keeps the pointer in the picture."
            } else {
                "Ctrl + Alt + Shift + Z captures the mouse for games."
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Step::*, *};

    /// A single stream in a window that has the focus, with the preference on.
    const WINDOW: Now = Now {
        fullscreen: false,
        alone: true,
        has_input: true,
        captured: false,
        wished: false,
        preferred: true,
    };
    const SCREEN: Now = Now {
        fullscreen: true,
        ..WINDOW
    };
    const TILE: Now = Now {
        alone: false,
        ..SCREEN
    };

    fn captured(now: Now) -> Now {
        Now {
            captured: true,
            ..now
        }
    }

    fn wished(now: Now) -> Now {
        Now {
            wished: true,
            ..now
        }
    }

    fn off(now: Now) -> Now {
        Now {
            preferred: false,
            ..now
        }
    }

    #[test]
    fn full_screen_takes_the_mouse_and_gives_it_back() {
        let mut capture = FullscreenCapture::default();
        for (now, step) in [
            (WINDOW, Keep),
            (SCREEN, Capture),
            (captured(SCREEN), Keep),
            // The desktop ended the capture. It returns with the focus.
            (wished(SCREEN), Keep),
            (captured(SCREEN), Keep),
            (captured(WINDOW), Release),
            (WINDOW, Keep),
            (SCREEN, Capture),
        ] {
            assert_eq!(capture.step(now), step, "{now:?}");
        }
    }

    #[test]
    fn the_mouse_waits_until_the_stream_has_the_input() {
        let mut capture = FullscreenCapture::default();
        let behind = Now {
            has_input: false,
            ..SCREEN
        };
        for (now, step) in [(behind, Keep), (behind, Keep), (SCREEN, Capture)] {
            assert_eq!(capture.step(now), step, "{now:?}");
        }
    }

    #[test]
    fn a_stream_beside_others_leaves_the_mouse_free() {
        let mut capture = FullscreenCapture::default();
        for (now, step) in [
            (TILE, Explain),
            (TILE, Keep),
            // Enlarged, and back among the others.
            (SCREEN, Capture),
            (captured(TILE), Release),
            (TILE, Keep),
        ] {
            assert_eq!(capture.step(now), step, "{now:?}");
        }
        // The user can still capture it there.
        capture.user_decides();
        for now in [captured(TILE), captured(SCREEN), captured(TILE)] {
            assert_eq!(capture.step(now), Keep);
        }
    }

    #[test]
    fn a_capture_of_the_user_returns_after_full_screen() {
        let mut capture = FullscreenCapture::default();
        capture.user_decides();
        for (now, step) in [
            (captured(WINDOW), Keep),
            (captured(SCREEN), Keep),
            // The controls of the window need the mouse. It comes back with a
            // click on the picture.
            (wished(WINDOW), Keep),
            (captured(WINDOW), Keep),
            // It ended with the focus, and full screen brings it back.
            (wished(WINDOW), Keep),
            (wished(SCREEN), Capture),
            (captured(SCREEN), Keep),
            (wished(WINDOW), Keep),
        ] {
            assert_eq!(capture.step(now), step, "{now:?}");
        }
    }

    #[test]
    fn a_mouse_that_the_user_released_stays_free_until_the_next_full_screen() {
        let mut capture = FullscreenCapture::default();
        assert_eq!(capture.step(SCREEN), Capture);
        capture.user_decides();
        for (now, step) in [(SCREEN, Keep), (WINDOW, Keep), (SCREEN, Capture)] {
            assert_eq!(capture.step(now), step, "{now:?}");
        }
    }

    #[test]
    fn without_the_preference_full_screen_explains_the_shortcut_once() {
        let mut capture = FullscreenCapture::default();
        for (now, step) in [
            (WINDOW, Keep),
            (SCREEN, Explain),
            (SCREEN, Keep),
            (WINDOW, Keep),
            (SCREEN, Keep),
        ] {
            assert_eq!(capture.step(off(now)), step, "{now:?}");
        }
        // Whoever has used the shortcut knows it.
        let mut capture = FullscreenCapture::default();
        capture.user_decides();
        assert_eq!(capture.step(off(SCREEN)), Keep);
    }
}
