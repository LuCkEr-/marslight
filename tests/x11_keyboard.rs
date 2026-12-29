//! Checks the keyboard path of the vendored GPUI against a real X server.
//!
//! The test types with XTEST, so it only runs on a private display.
//!
//! ```sh
//! bash tests/linux-x11-input.sh
//! ```
#![cfg(all(target_os = "linux", feature = "native-core"))]

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    time::Duration,
};

use gpui::{
    Application, Context, FocusHandle, IntoElement, KeyDownEvent, PhysicalKeyEvent, Render,
    Subscription, Window, WindowOptions, div, prelude::*,
};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME,
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            ConnectionExt as _, CreateWindowAux, GrabMode, InputFocus, MapState, ModMask,
            WindowClass,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const ESCAPE: u32 = 1;
const TAB: u32 = 15;
const A: u32 = 30;
const LEFT_SHIFT: u32 = 42;
const RIGHT_SHIFT: u32 = 54;
const LEFT_ALT: u32 = 56;
const GRAB: u32 = 59; // F1
const UNGRAB: u32 = 60; // F2
const TAKE_KEYS: u32 = 61; // F3

#[derive(Debug)]
enum Seen {
    Active(bool),
    CommandDone,
    Key(PhysicalKeyEvent),
    KeyDown(KeyDownEvent),
}

struct Player {
    focus: FocusHandle,
    seen: Sender<Seen>,
    grab: Option<Subscription>,
    takes_keys: bool,
}

impl Player {
    fn new(seen: Sender<Seen>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        cx.observe_window_activation(window, |player, window, _| {
            let _ = player.seen.send(Seen::Active(window.is_window_active()));
        })
        .detach();
        cx.capture_physical_keys(window, Self::physical_key)
            .detach();
        Self {
            focus,
            seen,
            grab: None,
            takes_keys: false,
        }
    }

    fn physical_key(
        &mut self,
        event: &PhysicalKeyEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.code {
            GRAB if event.pressed => self.grab = Some(window.grab_keyboard().unwrap()),
            UNGRAB if event.pressed => self.grab = None,
            TAKE_KEYS if event.pressed => self.takes_keys = true,
            GRAB | UNGRAB | TAKE_KEYS => {
                let _ = self.seen.send(Seen::CommandDone);
            }
            _ => {
                let _ = self.seen.send(Seen::Key(event.clone()));
                if self.takes_keys {
                    cx.stop_propagation();
                }
                return;
            }
        }
        cx.stop_propagation();
    }
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|player, event: &KeyDownEvent, _, _| {
                let _ = player.seen.send(Seen::KeyDown(event.clone()));
            }))
    }
}

/// Another X11 client that types, and that owns Alt+Tab like a window manager.
struct Desktop {
    connection: RustConnection,
    root: u32,
    seen: Receiver<Seen>,
}

impl Desktop {
    fn key(&self, code: u32, pressed: bool) {
        self.fake_key(code, pressed);
        self.connection.sync().unwrap();
    }

    fn fake_key(&self, code: u32, pressed: bool) {
        // 2 and 3 are KeyPress and KeyRelease. X11 numbers keys from 8.
        let kind = if pressed { 2 } else { 3 };
        self.connection
            .xtest_fake_input(kind, code as u8 + 8, CURRENT_TIME, self.root, 0, 0, 0)
            .unwrap();
    }

    fn tap(&self, code: u32) {
        self.key(code, true);
        self.key(code, false);
    }

    #[track_caller]
    fn command(&self, code: u32) {
        self.tap(code);
        assert!(matches!(self.next(), Seen::CommandDone));
    }

    #[track_caller]
    fn next(&self) -> Seen {
        self.seen
            .recv_timeout(Duration::from_secs(10))
            .expect("the window saw nothing")
    }

    #[track_caller]
    fn expect_key(&self, code: u32, pressed: bool) -> PhysicalKeyEvent {
        match self.next() {
            Seen::Key(key) if (key.code, key.pressed) == (code, pressed) => key,
            seen => panic!("expected key {code} pressed={pressed}, saw {seen:?}"),
        }
    }

    #[track_caller]
    fn expect_key_down(&self) -> KeyDownEvent {
        match self.next() {
            Seen::KeyDown(event) => event,
            seen => panic!("expected a key down event, saw {seen:?}"),
        }
    }

    #[track_caller]
    fn expect_active(&self, active: bool) {
        match self.next() {
            Seen::Active(seen) if seen == active => {}
            seen => panic!("expected active={active}, saw {seen:?}"),
        }
    }

    #[track_caller]
    fn expect_silence(&self) {
        match self.seen.recv_timeout(Duration::from_millis(200)) {
            Err(RecvTimeoutError::Timeout) => {}
            seen => panic!("expected nothing, saw {seen:?}"),
        }
    }

    fn wait_for_window(&self) -> u32 {
        let windows = || self.connection.query_tree(self.root).unwrap().reply();
        let visible = |window: &u32| {
            let attributes = self.connection.get_window_attributes(*window).unwrap();
            attributes
                .reply()
                .is_ok_and(|window| window.map_state == MapState::VIEWABLE)
        };
        for _ in 0..500 {
            if let Some(window) = windows().unwrap().children.into_iter().find(visible) {
                return window;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the window did not open");
    }

    fn open_window(&self) -> u32 {
        let window = self.connection.generate_id().unwrap();
        self.connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                self.root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .unwrap();
        self.connection.map_window(window).unwrap();
        window
    }

    fn focus(&self, window: u32) {
        self.connection
            .set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    /// How many presses reached the desktop's own shortcut.
    fn shortcuts(&self) -> usize {
        self.connection.sync().unwrap();
        std::iter::from_fn(|| self.connection.poll_for_event().unwrap())
            .filter(|event| matches!(event, Event::KeyPress(_)))
            .count()
    }

    fn check(&self) {
        let window = self.wait_for_window();
        // There is no window manager here to hand over the focus.
        self.focus(window);
        while !matches!(self.next(), Seen::Active(true)) {}

        self.both_sides_of_a_modifier_and_its_position();
        self.a_held_key_repeats_without_being_released();
        self.keys_released_together_are_all_released();
        self.taken_keys_reach_nothing_else();
        self.a_grab_beats_the_shortcuts_of_the_desktop(window);
        self.a_minimized_window_under_the_pointer_is_not_active(window);
    }

    fn both_sides_of_a_modifier_and_its_position(&self) {
        for shift in [LEFT_SHIFT, RIGHT_SHIFT] {
            self.key(shift, true);
            assert!(!self.expect_key(shift, true).modifiers.shift);
            self.tap(A);
            let key = self.expect_key(A, true);
            assert_eq!(key.key, "a");
            assert!(key.modifiers.shift);
            assert_eq!(self.expect_key_down().keystroke.key, "a");
            self.expect_key(A, false);
            self.key(shift, false);
            assert!(self.expect_key(shift, false).modifiers.shift);
        }
    }

    fn a_held_key_repeats_without_being_released(&self) {
        self.key(A, true);
        for repeat in 0..4 {
            assert_eq!(self.expect_key(A, true).is_held, repeat > 0);
            assert_eq!(self.expect_key_down().is_held, repeat > 0);
        }
        self.key(A, false);
        loop {
            match self.next() {
                Seen::Key(key) if !key.pressed => break,
                Seen::Key(key) => assert!(key.is_held),
                Seen::KeyDown(key) => assert!(key.is_held),
                seen => panic!("unexpected {seen:?}"),
            }
        }
        self.expect_silence();
        // Two quick taps are not a repeat.
        for _ in 0..2 {
            self.tap(A);
        }
        for _ in 0..2 {
            assert!(!self.expect_key(A, true).is_held);
            assert!(!self.expect_key_down().is_held);
            self.expect_key(A, false);
        }
    }

    fn keys_released_together_are_all_released(&self) {
        let keys = [LEFT_SHIFT, TAB, ESCAPE];
        for code in keys {
            self.key(code, true);
            self.expect_key(code, true);
            if code != LEFT_SHIFT {
                self.expect_key_down();
            }
        }
        for code in keys {
            self.fake_key(code, false);
        }
        self.connection.sync().unwrap();
        for code in keys {
            self.expect_key(code, false);
        }
    }

    fn taken_keys_reach_nothing_else(&self) {
        self.command(TAKE_KEYS);
        for code in [TAB, ESCAPE, A] {
            self.tap(code);
            self.expect_key(code, true);
            self.expect_key(code, false);
        }
        self.expect_silence();
    }

    fn a_grab_beats_the_shortcuts_of_the_desktop(&self, window: u32) {
        self.connection
            .grab_key(
                true,
                self.root,
                ModMask::M1,
                TAB as u8 + 8,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .unwrap()
            .check()
            .unwrap();
        let alt_tab = || {
            self.key(LEFT_ALT, true);
            self.tap(TAB);
            self.key(LEFT_ALT, false);
        };

        alt_tab();
        self.expect_key(LEFT_ALT, true);
        self.expect_active(false);
        self.expect_active(true);
        self.expect_key(LEFT_ALT, false);
        assert_eq!(self.shortcuts(), 1);

        // Neither taking nor returning the keyboard looks like a lost focus.
        self.command(GRAB);
        alt_tab();
        self.expect_key(LEFT_ALT, true);
        assert!(self.expect_key(TAB, true).modifiers.alt);
        self.expect_key(TAB, false);
        self.expect_key(LEFT_ALT, false);
        assert_eq!(self.shortcuts(), 0);
        self.command(UNGRAB);
        self.expect_silence();

        alt_tab();
        self.expect_key(LEFT_ALT, true);
        self.expect_active(false);
        self.expect_active(true);
        self.expect_key(LEFT_ALT, false);
        assert_eq!(self.shortcuts(), 1);

        // Moving the focus while the keyboard is grabbed still counts.
        self.command(GRAB);
        self.focus(self.open_window());
        self.expect_active(false);
        self.key(UNGRAB, true);
        self.expect_silence();
        self.key(UNGRAB, false);
        self.focus(window);
        self.expect_active(true);
    }

    fn a_minimized_window_under_the_pointer_is_not_active(&self, window: u32) {
        self.connection
            .warp_pointer(x11rb::NONE, window, 0, 0, 0, 0, 100, 100)
            .unwrap();
        // The focus then falls back to whatever is under the pointer, and the X
        // server names this window once more while it goes away.
        self.connection
            .set_input_focus(InputFocus::POINTER_ROOT, window, CURRENT_TIME)
            .unwrap();
        self.connection.unmap_window(window).unwrap();
        self.connection.sync().unwrap();
        self.expect_active(false);
        self.expect_silence();
        self.connection.map_window(window).unwrap();
        self.connection.sync().unwrap();
        self.focus(window);
        self.expect_active(true);
    }
}

#[test]
#[ignore = "types on the X display, so it needs a private one from xvfb-run"]
fn x11_keys_arrive_by_position_once_and_despite_desktop_shortcuts() {
    let authority = std::env::var("XAUTHORITY").unwrap_or_default();
    assert!(
        authority.contains("xvfb-run") && std::env::var_os("WAYLAND_DISPLAY").is_none(),
        "run this test with env -u WAYLAND_DISPLAY xvfb-run -a"
    );
    let (sender, seen) = channel();
    let (done, finished) = smol::channel::bounded::<()>(1);
    let desktop = std::thread::spawn(move || {
        // Closes on success and on a panic, and either way ends the app.
        let _done = done;
        let (connection, screen) = x11rb::connect(None).unwrap();
        let root = connection.setup().roots[screen].root;
        Desktop {
            connection,
            root,
            seen,
        }
        .check();
    });
    Application::new().run(move |cx| {
        cx.open_window(WindowOptions::default(), |window, cx| {
            cx.new(|cx| Player::new(sender, window, cx))
        })
        .unwrap();
        cx.spawn(async move |cx| {
            let _ = finished.recv().await;
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });
    desktop.join().unwrap();
}
