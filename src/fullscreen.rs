//! Whether a window shows its content in full screen, which can differ from what
//! the desktop has done about it so far.

use gpui::Keystroke;
use marslight::input::LocalChord;

/// Whether a key changes full screen. The user can leave F11 to the host, but
/// the chord always works, or nothing would show the controls again.
pub(super) fn is_fullscreen_key(key: &Keystroke, f11_is_local: bool) -> bool {
    let mods = key.modifiers;
    let chord = mods.control && mods.alt && mods.shift && !mods.platform && !mods.function;
    f11_is_local && key.key.eq_ignore_ascii_case("f11")
        || chord && LocalChord::from_key(&key.key) == Some(LocalChord::Fullscreen)
}

/// The key to name in a hint.
pub(super) fn fullscreen_key(f11_is_local: bool) -> &'static str {
    if f11_is_local {
        "F11"
    } else {
        "Ctrl + Alt + Shift + X"
    }
}

#[derive(Default)]
pub(super) struct FullscreenState {
    target: Option<bool>,
    pending: Option<bool>,
    rendered: bool,
    stream_request: Option<bool>,
    entered_by_stream: bool,
}

impl FullscreenState {
    pub(super) fn active(&self, native: bool) -> bool {
        self.target.unwrap_or(native)
    }

    pub(super) fn toggle(&mut self, native: bool) {
        self.target = Some(!self.active(native));
        // From here on the user decides, including after the stream.
        self.stream_request = None;
        self.entered_by_stream = false;
    }

    /// Streams start and end outside a render, where the window state is
    /// unknown. The next `request_native_toggle` decides what to do.
    pub(super) fn stream_started(&mut self) {
        self.stream_request = Some(true);
    }

    pub(super) fn stream_ended(&mut self) {
        self.stream_request = Some(false);
    }

    fn follow_stream(&mut self, native: bool) {
        match self.stream_request.take() {
            Some(true) if !self.active(native) => {
                self.target = Some(true);
                self.entered_by_stream = true;
            }
            // Leave only a full screen that a stream entered.
            Some(false) if std::mem::take(&mut self.entered_by_stream) && self.active(native) => {
                self.target = Some(false);
            }
            _ => {}
        }
    }

    // Keep at most one native request in flight. If a second F11 cancels
    // the first, the chrome changes immediately, but the second native
    // toggle must wait for the first acknowledgment.
    pub(super) fn request_native_toggle(&mut self, native: bool) -> bool {
        self.follow_stream(native);
        if self.pending.is_some_and(|sent| sent != native) {
            return false;
        }
        self.target = self.target.filter(|target| *target != native);
        self.pending = self.target;
        self.pending.is_some()
    }

    pub(super) fn exited(&mut self, fullscreen: bool) -> bool {
        std::mem::replace(&mut self.rendered, fullscreen) && !fullscreen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_that_a_hint_names_changes_full_screen() {
        let key = |name: &str| Keystroke::parse(name).unwrap();
        for f11_is_local in [true, false] {
            let named = fullscreen_key(f11_is_local).replace(" + ", "-");
            assert!(is_fullscreen_key(&key(&named.to_lowercase()), f11_is_local));
            assert!(is_fullscreen_key(&key("ctrl-alt-shift-x"), f11_is_local));
            assert_eq!(is_fullscreen_key(&key("f11"), f11_is_local), f11_is_local);
            for other in ["x", "ctrl-x", "ctrl-alt-shift-z", "ctrl-alt-shift-f12"] {
                assert!(!is_fullscreen_key(&key(other), f11_is_local), "{other}");
            }
        }
    }

    #[test]
    fn delayed_fullscreen_acknowledgment_cannot_undo_a_second_f11() {
        for initial in [false, true] {
            let mut state = FullscreenState::default();
            state.toggle(initial);
            assert!(state.request_native_toggle(initial));
            assert!(!state.request_native_toggle(initial));
            state.toggle(initial);
            assert_eq!(state.active(initial), initial);
            assert!(!state.request_native_toggle(initial));
            // The first transition finally completed. Send the inverse once.
            assert!(state.request_native_toggle(!initial));
            assert_eq!(state.active(!initial), initial);
            assert!(!state.request_native_toggle(!initial));
            assert!(!state.request_native_toggle(initial));
            // The compositor is now free to change the state independently.
            assert_eq!(state.active(!initial), !initial);
        }
    }

    #[test]
    fn ignored_fullscreen_requests_still_allow_local_controls_to_toggle() {
        let mut state = FullscreenState::default();
        for wanted in [true, false, true, false] {
            state.toggle(false);
            let _ = state.request_native_toggle(false);
            assert_eq!(state.active(false), wanted);
            assert!(!state.request_native_toggle(false));
        }
    }

    /// Follow the native window like a compositor that grants every request.
    fn settle(state: &mut FullscreenState, native: &mut bool) {
        while state.request_native_toggle(*native) {
            *native = !*native;
        }
    }

    #[test]
    fn a_stream_enters_full_screen_once_and_leaves_it_when_it_ends() {
        let mut state = FullscreenState::default();
        let mut native = false;
        settle(&mut state, &mut native);
        assert!(!native);
        state.stream_started();
        settle(&mut state, &mut native);
        assert!(native && state.active(native));
        settle(&mut state, &mut native);
        assert!(native);
        state.stream_ended();
        settle(&mut state, &mut native);
        assert!(!native && !state.active(native));
        // A stream that never connected has nothing to undo.
        state.stream_started();
        state.stream_ended();
        settle(&mut state, &mut native);
        assert!(!native);
    }

    #[test]
    fn a_user_who_chose_full_screen_keeps_it_after_the_stream() {
        // Already full screen before the stream started.
        let mut state = FullscreenState::default();
        let mut native = true;
        state.stream_started();
        settle(&mut state, &mut native);
        state.stream_ended();
        settle(&mut state, &mut native);
        assert!(native);

        // Left the stream's full screen, then came back with F11.
        native = false;
        state.stream_started();
        settle(&mut state, &mut native);
        for wanted in [false, true] {
            state.toggle(native);
            settle(&mut state, &mut native);
            assert_eq!(native, wanted);
        }
        state.stream_ended();
        settle(&mut state, &mut native);
        assert!(native);
    }

    #[test]
    fn leaving_full_screen_during_a_stream_is_not_undone_at_the_end() {
        let mut state = FullscreenState::default();
        let mut native = false;
        state.stream_started();
        settle(&mut state, &mut native);
        // The desktop ended full screen on its own.
        native = false;
        settle(&mut state, &mut native);
        state.stream_ended();
        settle(&mut state, &mut native);
        assert!(!native);
    }
}
