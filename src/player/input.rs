//! Keyboard, mouse and wheel input on its way from the player to the host.

use super::{Player, notices, picture::picture_bounds, toolbar::toolbar_height};
use gpui::{
    Context, KeyDownEvent, KeyUpEvent, MouseButton as GpuiMouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, NavigationDirection, PhysicalKeyEvent, ScrollWheelEvent, Window,
};
use marslight::{
    input::{ButtonAction, InputEvent, LocalChord, MouseButton as NativeMouseButton},
    keymap::{HostKey, modifier_flags},
    protocol::StreamSettings,
};

#[derive(Debug, PartialEq, Eq)]
enum KeyRoute {
    Forward,
    Consume,
    Run(LocalChord),
}

/// A key that can belong to Marslight instead of the host.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalKey {
    F11,
    Letter(LocalChord),
}

impl LocalKey {
    fn named(key: &str) -> Option<Self> {
        if key.eq_ignore_ascii_case("f11") {
            Some(Self::F11)
        } else {
            LocalChord::from_key(key).map(Self::Letter)
        }
    }

    fn chord(self) -> LocalChord {
        match self {
            Self::F11 => LocalChord::Fullscreen,
            Self::Letter(chord) => chord,
        }
    }

    /// Whether another program has the keyboard afterwards. It would get the
    /// repeats of a letter that is still down, together with Ctrl.
    fn takes_window_away(self) -> bool {
        matches!(self.chord(), LocalChord::Minimize | LocalChord::Disconnect)
    }
}

struct HeldKey {
    key: LocalKey,
    /// The position tells the key if its name has changed with Ctrl, as it
    /// does on a Cyrillic layout.
    code: Option<u32>,
}

#[derive(Default)]
pub(super) struct PlayerShortcuts {
    /// Keys that belong to Marslight and are still down. Their release is not
    /// for the host.
    held: Vec<HeldKey>,
    /// Was pressed on a control and runs once the stream has the keyboard.
    waiting: Option<LocalChord>,
}

impl PlayerShortcuts {
    /// `f11_is_local` can change at any time. Only a new press asks for it.
    fn down(&mut self, event: &KeyDownEvent, code: Option<u32>, f11_is_local: bool) -> KeyRoute {
        let Some(key) = LocalKey::named(&event.keystroke.key) else {
            return KeyRoute::Forward;
        };
        let mods = event.keystroke.modifiers;
        let matches = match key {
            LocalKey::F11 => f11_is_local,
            // Leaving must work even while a Windows key is stuck.
            LocalKey::Letter(chord) => {
                mods.control
                    && mods.alt
                    && mods.shift
                    && (chord == LocalChord::Disconnect || !mods.platform && !mods.function)
            }
        };
        // Ownership follows the first press, even if modifiers change mid-repeat.
        if event.is_held {
            return if matches || self.held.iter().any(|held| held.key == key) {
                KeyRoute::Consume
            } else {
                KeyRoute::Forward
            };
        }
        self.held.retain(|held| held.key != key);
        if !matches {
            return KeyRoute::Forward;
        }
        self.held.push(HeldKey { key, code });
        if key.takes_window_away() {
            KeyRoute::Consume
        } else {
            KeyRoute::Run(key.chord())
        }
    }

    fn release(&mut self, name: &str, code: Option<u32>) -> KeyRoute {
        let key = LocalKey::named(name);
        let Some(index) = self.held.iter().position(|held| {
            Some(held.key) == key || held.code.is_some_and(|held| Some(held) == code)
        }) else {
            return KeyRoute::Forward;
        };
        let key = self.held.remove(index).key;
        if key.takes_window_away() {
            KeyRoute::Run(key.chord())
        } else {
            KeyRoute::Consume
        }
    }

    /// Another window may get the release now. A later one here belongs to
    /// another press and must not take this window away.
    pub(super) fn lose_focus(&mut self) {
        self.held.retain(|held| !held.key.takes_window_away());
        self.waiting = None;
    }

    pub(super) fn take_waiting(&mut self) -> Option<LocalChord> {
        self.waiting.take()
    }
}

fn native_mouse_button(button: GpuiMouseButton) -> Option<NativeMouseButton> {
    match button {
        GpuiMouseButton::Left => Some(NativeMouseButton::Left),
        GpuiMouseButton::Middle => Some(NativeMouseButton::Middle),
        GpuiMouseButton::Right => Some(NativeMouseButton::Right),
        GpuiMouseButton::Navigate(NavigationDirection::Back) => Some(NativeMouseButton::X1),
        GpuiMouseButton::Navigate(NavigationDirection::Forward) => Some(NativeMouseButton::X2),
    }
}

fn native_mouse_button_with_swap(
    button: GpuiMouseButton,
    swap_mouse_buttons: bool,
) -> Option<NativeMouseButton> {
    let button = native_mouse_button(button)?;
    Some(if swap_mouse_buttons {
        swap_primary(button)
    } else {
        button
    })
}

fn swap_primary(button: NativeMouseButton) -> NativeMouseButton {
    match button {
        NativeMouseButton::Left => NativeMouseButton::Right,
        NativeMouseButton::Right => NativeMouseButton::Left,
        button => button,
    }
}

fn native_mouse_position(
    position: (f32, f32),
    window_size: (f32, f32),
    stream_size: (u16, u16),
) -> (i16, i16, i16, i16) {
    let rect = picture_bounds(window_size, stream_size);
    // Moonlight sends reference dimensions minus one on the wire. Match the
    // first and last visible pixels even when the host and client scales differ.
    let axis = |local: f32, extent: f32, pixels: u16| {
        let reference = i16::try_from(pixels).unwrap_or(i16::MAX).max(2);
        let last = reference - 1;
        // Keep the center fixed when downscaling. The final displayed
        // pixel must still reach the remote edge even in a small tile.
        let value = if local > 0. && local >= extent - 1. {
            last
        } else {
            ((local / extent * f32::from(reference)).round() as i16).clamp(0, last)
        };
        (value, reference)
    };
    let (x, reference_width) = axis(position.0 - rect.left, rect.width, stream_size.0);
    let (y, reference_height) = axis(position.1 - rect.top, rect.height, stream_size.1);
    (x, y, reference_width, reference_height)
}

/// Whether the user turned mouse capture on. The desktop ends the capture itself
/// on a focus change, and the user expects it back without asking again.
#[derive(Default)]
pub(super) struct CaptureWish {
    wanted: bool,
    /// If the desktop refuses the mouse, the system shortcuts go back as well.
    /// The user pressed the shortcut for both, or had neither before.
    with_keyboard: bool,
    /// The left button went down on the picture to take the mouse back.
    armed: bool,
}

impl CaptureWish {
    fn grant(&mut self, with_keyboard: bool) {
        self.wanted = true;
        self.with_keyboard = with_keyboard;
    }

    /// One press of the shortcut hands the mouse and the desktop's shortcuts
    /// back, so that the user can always leave. That includes a press that
    /// could not get the mouse, or nothing would ever return the shortcuts.
    fn frees_keyboard(was_captured: bool, captured: bool) -> bool {
        was_captured || !captured
    }

    /// The same for a compositor that refuses the mouse only later.
    pub(super) fn refusal_frees_keyboard(&self, was_pending: bool) -> bool {
        was_pending && self.with_keyboard
    }

    /// The user let go of the mouse on purpose.
    pub(super) fn withdraw(&mut self) {
        *self = Self::default();
    }

    /// In a window the pointer may be on its way to the toolbar, so capture
    /// waits for a click. Full screen has nothing else to point at.
    fn resumes_with_focus(&self, fullscreen: bool) -> bool {
        self.wanted && fullscreen
    }

    pub(super) fn waits_for_click(&self, captured: bool) -> bool {
        self.wanted && !captured
    }

    fn press(&mut self, button: GpuiMouseButton, inside: bool, captured: bool) -> bool {
        self.armed = button == GpuiMouseButton::Left && inside && self.waits_for_click(captured);
        self.armed
    }

    /// Capture starts on the release. Until then the desktop may still route
    /// the held button elsewhere.
    fn release(&mut self, button: GpuiMouseButton) -> bool {
        button == GpuiMouseButton::Left && std::mem::take(&mut self.armed)
    }
}

/// What the window itself has sent to the host, as opposed to a capture that
/// reads the device.
#[derive(Default)]
pub(super) struct StreamMouse {
    pressed: std::collections::HashSet<GpuiMouseButton>,
    vertical: marslight::platform::WholeUnits,
    horizontal: marslight::platform::WholeUnits,
}

impl StreamMouse {
    // A visible pointer has a position in the picture. Sending its deltas
    // instead accumulates host acceleration and loses the initial position.
    fn uses_position(settings: &StreamSettings, captured: bool) -> bool {
        !captured || settings.absolute_mouse_mode
    }

    fn absolute_position(
        position: (f32, f32),
        viewport: gpui::Size<gpui::Pixels>,
        fullscreen: bool,
        frame_size: (u16, u16),
    ) -> InputEvent {
        let top = toolbar_height(fullscreen);
        let (x, y, reference_width, reference_height) = native_mouse_position(
            (position.0, position.1 - top),
            (f32::from(viewport.width), f32::from(viewport.height) - top),
            frame_size,
        );
        InputEvent::MousePosition {
            x,
            y,
            reference_width,
            reference_height,
        }
    }

    fn press_events(
        button: NativeMouseButton,
        position: (f32, f32),
        viewport: gpui::Size<gpui::Pixels>,
        fullscreen: bool,
        absolute_frame: Option<(u16, u16)>,
    ) -> Option<impl Iterator<Item = InputEvent>> {
        // A press on a letterbox bar has no host target. Continue sending
        // clamped motion and releases for drags that began inside the picture.
        if let Some(frame) = absolute_frame {
            let top = toolbar_height(fullscreen);
            let rect = picture_bounds(
                (f32::from(viewport.width), f32::from(viewport.height) - top),
                frame,
            );
            if !(rect.left..rect.left + rect.width).contains(&position.0)
                || !(rect.top..rect.top + rect.height).contains(&(position.1 - top))
            {
                return None;
            }
        }
        // Focus may have returned without any preceding mouse move.
        Some(
            absolute_frame
                .map(|frame| Self::absolute_position(position, viewport, fullscreen, frame))
                .into_iter()
                .chain(std::iter::once(InputEvent::MouseButton {
                    button,
                    action: ButtonAction::Press,
                })),
        )
    }

    /// The host turns notches into lines itself, so it gets the wheel travel
    /// without this system's lines per notch, and vertical even with Shift.
    fn scroll(
        &mut self,
        travel: gpui::Point<f32>,
        reverse: bool,
    ) -> impl Iterator<Item = InputEvent> + use<> {
        let direction = if reverse { -1. } else { 1. };
        self.vertical.add(f64::from(travel.y) * direction);
        self.horizontal.add(f64::from(travel.x) * direction);
        let vertical = match self.vertical.take() {
            0 => None,
            amount => Some(InputEvent::HighResScroll { amount }),
        };
        let horizontal = match self.horizontal.take() {
            0 => None,
            amount => Some(InputEvent::HighResHorizontalScroll { amount }),
        };
        vertical.into_iter().chain(horizontal)
    }

    fn press(&mut self, button: GpuiMouseButton) {
        self.pressed.insert(button);
    }
    // GPUI reports releases outside the video surface in the capture phase.
    // Only consume releases for presses we actually forwarded from the video.
    fn release(&mut self, button: GpuiMouseButton) -> bool {
        self.pressed.remove(&button)
    }
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

impl Player {
    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // While a stream has the keyboard, physical_key takes every key that
        // has a position. What is left is text from an input method, and what
        // a control above the picture has no use for.
        let code = self.key_position.take();
        if !self.local_shortcut(event, code, window, cx) {
            self.send_native_text(event);
            return;
        }
        cx.stop_propagation();
    }

    /// The same for the selected stream while the keyboard is on something of
    /// the board that lies outside every stream.
    pub(crate) fn key_beside(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let code = self.key_position.take();
        if self.local_shortcut(event, code, window, cx) {
            // As after a click there. The release of the key comes here too.
            self.focus.focus(window);
            cx.stop_propagation();
        }
    }

    /// Handles the shortcuts that belong to Marslight itself. Returns whether
    /// the key was one of them.
    fn local_shortcut(
        &mut self,
        event: &KeyDownEvent,
        code: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let f11_is_local = self.settings.f11_fullscreen;
        let route = self.shortcuts.down(event, code, f11_is_local);
        self.follow_route(route, window, cx)
    }

    fn follow_route(
        &mut self,
        route: KeyRoute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let chord = match route {
            KeyRoute::Forward => return false,
            KeyRoute::Consume => return true,
            KeyRoute::Run(chord) => chord,
        };
        let needs_input = matches!(chord, LocalChord::Capture | LocalChord::TypeClipboard);
        if needs_input && !self.has_input && self.live_stream().is_some() {
            // The keyboard is on a control. Without it the stream would hold a
            // mouse that it cannot use, and drop the text.
            self.shortcuts.waiting = Some(chord);
            self.focus.focus(window);
            cx.notify();
        } else {
            self.run_chord(chord, window, cx);
        }
        true
    }

    pub(super) fn run_chord(
        &mut self,
        chord: LocalChord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match chord {
            // The place of the picture says what is starting or why it ended.
            // Nothing would take another message away again.
            LocalChord::Capture | LocalChord::TypeClipboard if self.native_stream.is_none() => {}
            LocalChord::Fullscreen => self.toggle_fullscreen(window, cx),
            LocalChord::Minimize => window.minimize_window(),
            LocalChord::TypeClipboard => self.type_clipboard(cx),
            LocalChord::Disconnect => self.disconnect(cx),
            LocalChord::Capture => {
                let was_captured = self.pointer_capture.is_some();
                self.toggle_mouse_capture(window, cx);
                let captured = self.pointer_capture.is_some();
                if CaptureWish::frees_keyboard(was_captured, captured) {
                    self.release_system_shortcuts();
                }
            }
            LocalChord::Statistics => {
                self.show_native_stats = !self.show_native_stats;
                cx.notify();
            }
            LocalChord::Cursor => self.toggle_local_cursor(cx),
        }
    }

    /// Whoever misses F11 on the host wants it in the stream that is open, so
    /// the library passes on a change of the preference.
    pub(crate) fn set_f11_fullscreen(&mut self, changes_fullscreen: bool) {
        self.settings.f11_fullscreen = changes_fullscreen;
    }

    /// Handles a key before an input method, a key binding or the focused
    /// control can. Keys that are not for the host go on to them.
    pub(super) fn physical_key(
        &mut self,
        event: &PhysicalKeyEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_board() && !self.focus.is_focused(window) {
            self.key_position = Some(event.code);
            return;
        }
        self.key_position = None;
        self.forward_captured_keys(true);
        let handled = if event.pressed {
            // The window does not know about modifiers that the hook took.
            let held = i32::from(self.held_keys.modifiers());
            let mut modifiers = event.modifiers;
            modifiers.alt |= held & marslight::ffi::MODIFIER_ALT != 0;
            modifiers.shift |= held & marslight::ffi::MODIFIER_SHIFT != 0;
            modifiers.control |= held & marslight::ffi::MODIFIER_CTRL != 0;
            let shortcut = KeyDownEvent {
                keystroke: gpui::Keystroke {
                    modifiers,
                    key: event.key.clone(),
                    key_char: None,
                },
                is_held: event.is_held,
            };
            self.local_shortcut(&shortcut, Some(event.code), window, cx)
        } else {
            let route = self.shortcuts.release(&event.key, Some(event.code));
            self.follow_route(route, window, cx)
        };
        if handled || self.forward_key(event) {
            cx.stop_propagation();
        }
        if !event.is_held {
            self.step_handled(marslight::platform::input_time());
        }
    }

    /// Lets clicks go that a captured mouse made after this key or wheel step.
    fn step_handled(&self, time: u32) {
        if let Some(capture) = &self.pointer_capture {
            capture.step_handled(time);
        }
    }

    /// Call when the window gets its copy of a click, after sending the keys
    /// that came before it.
    fn click_handled(&self) {
        if let Some(capture) = &self.pointer_capture {
            capture.click_handled(marslight::platform::input_time());
        }
    }

    /// Sends a key to the host. Returns false if it is not for the host.
    fn forward_key(&mut self, event: &PhysicalKeyEvent) -> bool {
        let Some(key) = HostKey::from_physical(event.code) else {
            return false;
        };
        let takes_keys =
            self.stream_active && self.settings.enable_keyboard && self.remote_stream().is_some();
        let modifiers = modifier_flags(event.modifiers);
        if event.pressed {
            if !takes_keys
                || key.is_local(
                    modifiers | self.held_keys.modifiers(),
                    self.system_keyboard_capture.is_some(),
                )
            {
                return false;
            }
            // A key that was already down when the stream got the keyboard
            // repeats here, but it was not pressed for the host.
            if !event.is_held {
                self.send_key(key, true, modifiers);
            }
            return true;
        }
        if cfg!(windows) && takes_keys && self.held_keys.lacks_press(key) {
            self.send_key(key, true, modifiers);
        }
        // Even a stream that takes no keys may know this one from the stream
        // before it.
        let held = self.held_keys.is_down(key);
        self.send_key(key, false, modifiers);
        #[cfg(windows)]
        if key.is_shift() {
            for shift in self.held_keys.lost_shifts(marslight::platform::key_is_down) {
                self.send_key(shift, false, modifiers);
            }
        }
        held
    }

    fn send_key(&mut self, key: HostKey, pressed: bool, window_modifiers: u8) {
        let input = if pressed {
            self.held_keys.press(key, window_modifiers)
        } else {
            self.held_keys.release(key, window_modifiers)
        };
        let Some(input) = input else {
            return;
        };
        if pressed {
            self.give_up_reading();
        }
        if let Some(stream) = &self.native_stream {
            let _ = stream.send_input(input);
        }
    }

    /// Sends the keys that the Windows hook kept from the window. Call with
    /// `handling_input` before the window handles a key or a click, so that
    /// the host sees everything in the order it happened.
    pub(super) fn forward_captured_keys(&mut self, handling_input: bool) {
        while let Some(event) = self
            .system_keyboard_capture
            .as_ref()
            .and_then(|capture| capture.next_key(handling_input))
        {
            if let Some(key) = HostKey::from_physical(event.code) {
                self.send_key(key, event.pressed, 0);
            }
            self.step_handled(event.time);
        }
    }

    /// Gives the desktop its shortcuts back while the stream goes on.
    pub(super) fn release_system_shortcuts(&mut self) {
        let Some(capture) = self.system_keyboard_capture.take() else {
            return;
        };
        for event in capture.finish() {
            // The host must not keep a key that came up in the meantime.
            if !event.pressed
                && let Some(key) = HostKey::from_physical(event.code)
            {
                self.send_key(key, false, 0);
            }
        }
    }

    fn toggle_mouse_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fullscreen_capture.user_decides();
        if self.live_stream().is_none() {
            self.capture_hint("Mouse capture is available while streaming");
        } else if self.pointer_capture.is_some() {
            self.release_mouse_capture();
            self.capture_wish.withdraw();
        } else if !self.video_region(window).contains(&window.mouse_position()) {
            self.capture_hint("Move the pointer over the video before enabling capture.");
        } else {
            self.start_mouse_capture(true, window, cx);
        }
        cx.notify();
    }

    pub(super) fn start_mouse_capture(
        &mut self,
        by_shortcut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(stream) = self.native_stream.as_ref() else {
            return;
        };
        let send = stream.input_sender();
        let swap = self.settings.swap_mouse_buttons;
        let send = move |event| {
            send(match event {
                InputEvent::MouseButton { button, action } if swap => InputEvent::MouseButton {
                    button: swap_primary(button),
                    action,
                },
                event => event,
            });
        };
        match marslight::platform::PointerCapture::capture_for_window(
            window,
            cx,
            self.settings.absolute_mouse_mode,
            Some(self.video_region(window)),
            Box::new(send),
        ) {
            Ok(capture) => {
                self.pointer_capture = Some(capture);
                // The shortcut hands both back, so both return, no matter what
                // captures the mouse again.
                let keyboard_was_free = self.system_keyboard_capture.is_none();
                if keyboard_was_free {
                    self.capture_system_shortcuts(window, cx);
                }
                self.capture_wish.grant(by_shortcut || keyboard_was_free);
                // The hint that explained how to capture has done its job.
                self.notices.set(notices::Source::Capture, None);
            }
            Err(error) => {
                self.capture_hint(&format!("Mouse capture unavailable: {error}"));
            }
        }
        cx.notify();
    }

    pub(super) fn capture_hint(&mut self, text: &str) {
        self.notices.hint(notices::Source::Capture, text);
    }

    pub(super) fn resume_mouse_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fullscreen = self.is_fullscreen(window);
        if self.pointer_capture.is_none() && self.capture_wish.resumes_with_focus(fullscreen) {
            self.start_mouse_capture(false, window, cx);
        }
    }

    /// The capture sends motion and buttons itself. The window still gets its
    /// own copy of both.
    pub(super) fn capture_reads_device(&self) -> bool {
        self.pointer_capture
            .as_ref()
            .is_some_and(marslight::platform::PointerCapture::reads_device)
    }

    /// Hosts draw their own pointer into the picture, so a visible local one
    /// can look doubled. It stays visible outside the picture.
    fn toggle_local_cursor(&mut self, cx: &mut Context<Self>) {
        self.hide_local_cursor = !self.hide_local_cursor;
        self.notices.local_pointer(self.hide_local_cursor);
        cx.notify();
    }

    pub(super) fn release_mouse_capture(&mut self) {
        // Stop the reader first, or it could press a button after the release.
        if self.pointer_capture.take().is_some() {
            if let Some(stream) = &self.native_stream {
                stream.release_input();
            }
            self.stream_mouse.reset();
            self.held_keys.silence();
        }
    }

    pub(super) fn key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let code = self.key_position.take();
        let route = self.shortcuts.release(&event.keystroke.key, code);
        if self.follow_route(route, window, cx) {
            cx.stop_propagation();
        }
    }

    fn send_native_text(&self, event: &KeyDownEvent) {
        if event.is_held || !self.settings.enable_keyboard {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let Some(text) = event.keystroke.key_char.as_ref() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        if let Some(stream) = self.native_stream.as_ref() {
            let _ = stream.send_input(InputEvent::Text(text.clone()));
        }
    }

    pub(super) fn native_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = (f32::from(event.position.x), f32::from(event.position.y));
        if !self.stream_active {
            return;
        }
        // Relative motion never comes from here. Positions in the window have
        // been accelerated, scaled and stopped at the edges.
        if let Some(stream) = self.remote_stream()
            && StreamMouse::uses_position(&self.settings, self.pointer_capture.is_some())
        {
            let _ = stream.send_input(StreamMouse::absolute_position(
                self.local_position(position),
                self.viewport(window),
                self.is_fullscreen(window),
                self.frame_size(),
            ));
        }
        cx.stop_propagation();
    }

    pub(super) fn native_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_board() && !self.focus.is_focused(window) {
            self.focus.focus(window);
            cx.stop_propagation();
            return;
        }
        if !self.stream_active {
            return;
        }
        self.forward_captured_keys(true);
        self.click_handled();
        self.give_up_reading();
        let inside = self.video_region(window).contains(&event.position);
        let captured = self.pointer_capture.is_some();
        let recapture = self.capture_wish.press(event.button, inside, captured);
        // In relative mode the click that takes the mouse back is not for the
        // host. It would land wherever the host left its pointer.
        if self.capture_reads_device() || (recapture && !self.settings.absolute_mouse_mode) {
            cx.stop_propagation();
            return;
        }
        let Some(button) =
            native_mouse_button_with_swap(event.button, self.settings.swap_mouse_buttons)
        else {
            return;
        };
        let position = (f32::from(event.position.x), f32::from(event.position.y));
        if let Some(stream) = self.native_stream.as_ref() {
            if stream.is_loopback() {
                return;
            }
            let Some(inputs) = StreamMouse::press_events(
                button,
                self.local_position(position),
                self.viewport(window),
                self.is_fullscreen(window),
                StreamMouse::uses_position(&self.settings, self.pointer_capture.is_some())
                    .then(|| self.frame_size()),
            ) else {
                return;
            };
            for input in inputs {
                if stream.send_input(input).is_err() {
                    return;
                }
            }
            self.stream_mouse.press(event.button);
        }
        cx.stop_propagation();
    }

    pub(super) fn native_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.forward_captured_keys(true);
        self.click_handled();
        // Dragging off the picture takes the click back, as on any button.
        let recapture = self.capture_wish.release(event.button)
            && self.video_region(window).contains(&event.position);
        let pressed = self.stream_mouse.release(event.button);
        if pressed
            && let Some(button) =
                native_mouse_button_with_swap(event.button, self.settings.swap_mouse_buttons)
            && let Some(stream) = self.native_stream.as_ref()
        {
            let _ = stream.send_input(InputEvent::MouseButton {
                button,
                action: ButtonAction::Release,
            });
        }
        if recapture && self.stream_active {
            self.start_mouse_capture(false, window, cx);
        }
        if pressed || recapture {
            cx.stop_propagation();
        }
    }

    pub(super) fn native_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.stream_active {
            return;
        }
        self.forward_captured_keys(true);
        if let Some(stream) = self.native_stream.as_ref() {
            for input in self
                .stream_mouse
                .scroll(event.wheel_delta, self.settings.reverse_scroll)
            {
                let _ = stream.send_input(input);
            }
        }
        self.step_handled(marslight::platform::input_time());
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests;
