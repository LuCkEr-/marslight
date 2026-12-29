//! The close button of a window. Run through tests/linux-x11-input.sh, which
//! provides a private X server without a window manager.
#![cfg(all(target_os = "linux", feature = "native-core"))]

use std::time::Duration;

use gpui::{AppContext as _, Application, Context, IntoElement, Render, Window, WindowOptions};
use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::div()
    }
}

/// What a window manager does when someone clicks the close button.
fn ask_to_close(window: u32) {
    let (connection, _) = x11rb::connect(None).unwrap();
    let atom = |name: &[u8]| {
        let atom = connection.intern_atom(false, name).unwrap();
        atom.reply().unwrap().atom
    };
    let data = [atom(b"WM_DELETE_WINDOW"), x11rb::CURRENT_TIME, 0, 0, 0];
    let message = ClientMessageEvent::new(32, window, atom(b"WM_PROTOCOLS"), data);
    connection
        .send_event(false, window, EventMask::NO_EVENT, message)
        .unwrap()
        .check()
        .unwrap();
}

/// The library quits this way when no stream is left to disconnect. GPUI
/// panicked, because it still held its own state during the question.
#[test]
#[ignore = "requires a private X server"]
fn x11_an_app_can_quit_when_its_window_is_asked_to_close() {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "Run tests/linux-x11-input.sh."
    );
    Application::new().run(|cx| {
        assert_eq!(cx.compositor_name(), "X11");
        let window = cx
            .open_window(WindowOptions::default(), |window, cx| {
                window.on_window_should_close(cx, |_, cx| {
                    cx.quit();
                    false
                });
                cx.new(|_| Page)
            })
            .unwrap();
        cx.spawn(async move |cx| {
            let id = window.update(cx, |_, window, _| {
                match window.window_handle().unwrap().as_raw() {
                    RawWindowHandle::Xcb(handle) => handle.window.get(),
                    handle => panic!("unexpected {handle:?}"),
                }
            });
            ask_to_close(id.unwrap());
            cx.background_executor().timer(Duration::from_secs(5)).await;
            panic!("the app is still running");
        })
        .detach();
    });
}
