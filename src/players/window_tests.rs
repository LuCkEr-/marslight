//! Clicks and types in the real window with two streams that never get an
//! answer. Run through tests/linux-x11-input.sh, which provides a private X
//! server and an empty profile.

use super::{Layout, tests::target, tiles};
use crate::{assets, library::Library, theme};
use gpui::{
    Application, AsyncApp, Entity, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke,
    PhysicalKeyEvent, PlatformInput, WindowHandle, WindowOptions, prelude::*,
};
use gpui_kit::Root;
use marslight::{
    backend::{ClientIdentity, HostManager},
    cli::StreamTarget,
    config::{AppConfig, HostRecord},
    discovery::HostId,
    protocol::SoundMix,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    net::{Ipv4Addr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use x11rb::{
    CURRENT_TIME,
    connection::Connection as _,
    protocol::{
        xproto::{ConnectionExt as _, InputFocus},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

// How X11 numbers what can happen to a key, a button and the pointer.
const KEY: u8 = 2;
const BUTTON: u8 = 4;
const MOTION: u8 = 6;

const TAB: u8 = 15;
const LEFT_SHIFT: u8 = 42;
const F11: u8 = 87;
const FULLSCREEN: [u8; 4] = [29, 56, 42, 45]; // Ctrl + Alt + Shift + X
const DISCONNECT: [u8; 4] = [29, 56, 42, 16]; // Ctrl + Alt + Shift + Q
const STATISTICS: [u8; 4] = [29, 56, 42, 31]; // Ctrl + Alt + Shift + S

struct Desktop {
    connection: RustConnection,
    root: u32,
    window: u32,
}

impl Desktop {
    fn new(window: u32) -> Self {
        let (connection, screen) = x11rb::connect(None).unwrap();
        Self {
            root: connection.setup().roots[screen].root,
            connection,
            window,
        }
    }

    fn fake(&self, kind: u8, detail: u8, (x, y): (i16, i16)) {
        self.connection
            .xtest_fake_input(kind, detail, CURRENT_TIME, self.root, x, y, 0)
            .unwrap();
        self.connection.sync().unwrap();
    }

    /// There is no window manager here to hand over the focus.
    fn focus(&self) {
        self.connection
            .set_input_focus(InputFocus::PARENT, self.window, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    fn press(&self, keys: &[u8]) {
        self.hold(keys);
        self.release(keys);
    }

    fn hold(&self, keys: &[u8]) {
        // X11 counts keys from 8.
        for key in keys {
            self.fake(KEY, key + 8, (0, 0));
        }
    }

    fn release(&self, keys: &[u8]) {
        for key in keys.iter().rev() {
            self.fake(KEY + 1, key + 8, (0, 0));
        }
    }

    fn click(&self, (x, y): (i16, i16)) {
        let place = self
            .connection
            .translate_coordinates(self.window, self.root, x, y)
            .unwrap()
            .reply()
            .unwrap();
        let at = (place.dst_x, place.dst_y);
        self.fake(MOTION, 0, at);
        self.fake(BUTTON, 1, at);
        self.fake(BUTTON + 1, 1, at);
    }
}

/// The main window with both streams, and the one who uses it.
struct Stage {
    library: Entity<Library>,
    window: WindowHandle<Root>,
    desktop: Desktop,
    cx: AsyncApp,
}

impl Stage {
    fn open(manager: HostManager, targets: [StreamTarget; 2], mut cx: AsyncApp) -> Self {
        let mut opened = None;
        let window = cx
            .open_window(WindowOptions::default(), |window, cx| {
                let library = cx.new(|cx| Library::new(window, cx));
                opened = Some(library.clone());
                cx.new(|cx| Root::new(library.into(), window, cx))
            })
            .unwrap();
        let library = opened.unwrap();
        let id = window.update(&mut cx, |_, window, cx| {
            library.update(cx, |library, cx| {
                library.manager = manager;
                library.settings.sound_mix = SoundMix::Selected;
                for target in targets {
                    library.open_target(target, window, cx);
                }
                library.players.live(HostId(1));
                library.players.live(HostId(2));
            });
            match HasWindowHandle::window_handle(window).unwrap().as_raw() {
                RawWindowHandle::Xcb(handle) => handle.window.get(),
                handle => panic!("not an X11 window: {handle:?}"),
            }
        });
        Self {
            library,
            window,
            desktop: Desktop::new(id.unwrap()),
            cx,
        }
    }

    fn see<T>(&self, look: impl FnOnce(&Library) -> T) -> T {
        self.library
            .read_with(&self.cx, |library, _| look(library))
            .unwrap()
    }

    async fn until(&self, what: &str, reached: impl Fn(&Library) -> bool) {
        for _ in 0..300 {
            if self.see(&reached) {
                return;
            }
            self.wait(10).await;
        }
        panic!("{what}");
    }

    async fn wait(&self, milliseconds: u64) {
        let pause = Duration::from_millis(milliseconds);
        self.cx.background_executor().timer(pause).await;
    }

    fn click_stream(&mut self, index: usize) {
        let place = self.window.update(&mut self.cx, |_, window, _| {
            let size = window.viewport_size();
            let (w, h) = (size.width.into(), size.height.into());
            let tile = tiles(2, Layout::Auto, w, h, false)[index];
            // Away from the message in the middle and the controls.
            ((tile.x + 30.) as i16, (tile.y + tile.h * 0.6) as i16)
        });
        self.desktop.click(place.unwrap());
    }

    async fn check(mut self) {
        let selected = |id| {
            move |library: &Library| {
                let players = &library.players;
                players.focused == Some(HostId(id)) && players.heard == Some(HostId(id))
            }
        };
        let fullscreen = |library: &Library| library.fullscreen.active(false);
        self.desktop.focus();
        // The window has to draw the streams before one can be clicked.
        self.wait(500).await;
        assert!(self.see(selected(2)));
        self.click_stream(0);
        self.until("the click moved no sound", selected(1)).await;

        self.desktop.press(&[F11]);
        self.until("F11 opened no full screen", fullscreen).await;
        self.desktop.press(&FULLSCREEN);
        self.until("the shortcut kept full screen", |library| {
            !fullscreen(library)
        })
        .await;

        self.library
            .update(&mut self.cx, |library, cx| {
                library.settings.f11_fullscreen = false;
                cx.notify();
            })
            .unwrap();
        self.wait(200).await;
        self.desktop.press(&[F11]);
        self.click_stream(1);
        // The click came later, so F11 has had its effect by then.
        self.until("the click moved no sound", selected(2)).await;
        assert!(!self.see(fullscreen), "F11 belongs to the host now");
        self.desktop.press(&FULLSCREEN);
        self.until("the shortcut needs F11", fullscreen).await;
    }

    /// Disconnects both streams while the keyboard is on a control above their
    /// picture. Every picture of another stream draws the board again, also
    /// while the letter is down.
    async fn leave_from_a_control(mut self) {
        // A stream that failed to start would leave a message.
        let streams = |count| {
            move |library: &Library| library.players.len() == count && library.notice.is_none()
        };
        self.desktop.focus();
        self.move_to_a_control(1).await;
        self.desktop.hold(&DISCONNECT);
        self.wait(200).await;
        self.draw().await;
        assert!(self.see(streams(2)), "the letter is still down");
        self.desktop.release(&DISCONNECT);
        self.until("the shortcut kept the stream", streams(1)).await;

        // On a Cyrillic layout the letter has its Latin name only while Ctrl is
        // down, and here Ctrl comes up first.
        self.move_to_a_control(0).await;
        self.letter_q("ctrl-alt-shift-q", true);
        self.draw().await;
        assert!(self.see(streams(1)), "the letter is still down");
        self.letter_q("й", false);
        self.until("only the name counted", streams(0)).await;
    }

    /// The shortcuts that change the window, and one that changes the stream,
    /// while the keyboard is on the bar above both of them.
    async fn use_the_bar(mut self) {
        let streams = |count| {
            move |library: &Library| library.players.len() == count && library.notice.is_none()
        };
        let fullscreen = |library: &Library| library.fullscreen.active(false);
        self.desktop.focus();
        for keys in [&[F11][..], &FULLSCREEN] {
            self.move_to_the_bar().await;
            self.desktop.press(keys);
            self.until("the bar has no full screen", fullscreen).await;
            self.desktop.press(keys);
            self.until("full screen has no end", |library| !fullscreen(library))
                .await;
        }
        self.move_to_the_bar().await;
        self.desktop.press(&STATISTICS);
        self.wait(200).await;
        let statistics = [0, 1].map(|tile| {
            let adjustments = |library: &Library, cx: &gpui::App| {
                library.players.player(tile).read(cx).adjustments()
            };
            let adjustments = self.library.read_with(&self.cx, adjustments).unwrap();
            adjustments.statistics
        });
        assert_eq!(statistics, [false, true], "only the selected stream");

        self.move_to_the_bar().await;
        self.desktop.hold(&DISCONNECT);
        self.wait(200).await;
        self.draw().await;
        assert!(self.see(streams(2)), "the letter is still down");
        self.desktop.release(&DISCONNECT);
        self.until("the shortcut kept the stream", streams(1)).await;
    }

    async fn move_to_the_bar(&mut self) {
        for _ in 0..30 {
            self.draw().await;
            let outside = self.window.update(&mut self.cx, |_, window, cx| {
                let players = &self.library.read(cx).players;
                (0..players.len()).all(|tile| !players.has_keyboard(tile, window, cx))
            });
            if outside.unwrap() {
                return;
            }
            self.desktop.press(&[LEFT_SHIFT, TAB]);
        }
        panic!("Shift + Tab does not reach the bar");
    }

    async fn move_to_a_control(&mut self, tile: usize) {
        self.draw().await;
        let picture = self.focused(tile);
        self.desktop.press(&[TAB]);
        self.draw().await;
        assert_ne!(self.focused(tile), picture, "Tab reached no control");
    }

    /// What has the keyboard in this stream.
    fn focused(&mut self, tile: usize) -> FocusHandle {
        let focused = self.window.update(&mut self.cx, |_, window, cx| {
            let players = &self.library.read(cx).players;
            assert!(players.has_keyboard(tile, window, cx));
            window.focused(cx).unwrap()
        });
        focused.unwrap()
    }

    async fn draw(&mut self) {
        self.library
            .update(&mut self.cx, |_, cx| cx.notify())
            .unwrap();
        self.wait(200).await;
    }

    /// What the window makes of the key with this name in the place of Q.
    fn letter_q(&mut self, name: &str, pressed: bool) {
        let keystroke = Keystroke::parse(name).unwrap();
        let position = PhysicalKeyEvent {
            code: 16,
            key: keystroke.key.clone(),
            modifiers: keystroke.modifiers,
            pressed,
            is_held: false,
        };
        let key = if pressed {
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke,
                is_held: false,
            })
        } else {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        };
        self.window
            .update(&mut self.cx, |_, window, cx| {
                window.dispatch_event(PlatformInput::PhysicalKey(position), cx);
                window.dispatch_event(key, cx);
            })
            .unwrap();
    }
}

#[test]
#[ignore = "requires a private X server"]
fn x11_a_click_selects_what_is_heard_and_f11_follows_the_preference() {
    on_stage(Stage::check);
}

#[test]
#[ignore = "requires a private X server"]
fn x11_a_control_above_the_picture_keeps_no_one_in_a_stream() {
    on_stage(Stage::leave_from_a_control);
}

#[test]
#[ignore = "requires a private X server"]
fn x11_shortcuts_work_on_the_bar_above_the_streams() {
    on_stage(Stage::use_the_bar);
}

fn on_stage(play: impl AsyncFnOnce(Stage) + 'static) {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "Run tests/linux-x11-input.sh."
    );
    // They accept the connection and then say nothing, so both streams stay.
    let hosts = [1, 2].map(|n| TcpListener::bind((Ipv4Addr::new(127, 0, 0, n), 0)).unwrap());
    let identity = ClientIdentity::generate("0123456789ABCDEF").unwrap();
    let records = hosts.each_ref().map(|host| {
        let address = host.local_addr().unwrap();
        HostRecord {
            https_port: Some(address.port()),
            paired: true,
            server_cert: Some(identity.certificate_pem.clone()),
            ..HostRecord::new("PC", address.ip().to_string())
        }
    });
    let targets = [1, 2].map(|id| {
        let mut target = target(id);
        target.host.address = records[id as usize - 1].address.clone();
        target
    });
    let manager = HostManager::new(AppConfig {
        hosts: records.into(),
        ..AppConfig::default()
    })
    .with_identity(identity)
    // A copy for the background never writes the profile.
    .background();
    let done = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&done);
    let app = Application::new().with_assets(assets::Assets);
    app.run(move |cx| {
        gpui_kit::init(cx);
        theme::configure_theme(cx);
        cx.spawn(async move |cx| {
            play(Stage::open(manager, targets, cx.clone())).await;
            finished.store(true, Ordering::Relaxed);
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    assert!(done.load(Ordering::Relaxed));
    drop(hosts);
}
