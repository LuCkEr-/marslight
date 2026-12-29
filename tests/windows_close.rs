//! The close button of a window. The window of this test is never shown.
#![cfg(all(windows, feature = "native-core"))]

use std::{
    ffi::c_void,
    sync::Mutex,
    thread::{self, ThreadId},
    time::Duration,
};

use gpui::{AppContext as _, Application, Context, IntoElement, Render, Window, WindowOptions};
use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

#[link(name = "user32")]
unsafe extern "system" {
    fn PostMessageW(window: *mut c_void, message: u32, wparam: usize, lparam: isize) -> i32;
    fn IsWindow(window: *mut c_void) -> i32;
}

const WM_CLOSE: u32 = 0x10;

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::div()
    }
}

/// What GPUI logs, which is where its failures end up, and on which thread.
struct Log(Mutex<Vec<(ThreadId, String)>>);

impl log::Log for Log {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let line = (thread::current().id(), record.args().to_string());
        self.0.lock().unwrap().push(line);
    }

    fn flush(&self) {}
}

static LOG: Log = Log(Mutex::new(Vec::new()));

/// Windows destroys such a window before GPUI lets go of it. GPUI then tried
/// to unregister the drop target of a window that was gone, which failed and
/// kept the window in memory.
#[test]
fn a_window_that_is_closed_from_its_title_bar_is_freed() {
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Warn);
    Application::new().run(|cx| {
        let options = || WindowOptions {
            show: false,
            focus: false,
            ..Default::default()
        };
        // The user closes the first one, and the program the other.
        let [asked, removed] = [(); 2].map(|()| {
            let window = cx.open_window(options(), |_, cx| cx.new(|_| Page));
            window.unwrap()
        });
        cx.spawn(async move |cx| {
            let [asked_id, removed_id] = [asked, removed].map(|window| {
                let id = window.update(cx, |_, window, _| {
                    match window.window_handle().unwrap().as_raw() {
                        RawWindowHandle::Win32(handle) => handle.hwnd.get(),
                        handle => panic!("unexpected {handle:?}"),
                    }
                });
                id.unwrap()
            });
            // Opening one can complain about missing developer tools.
            LOG.0.lock().unwrap().clear();
            // SAFETY: a message for a window of this thread.
            let posted = unsafe { PostMessageW(asked_id as *mut c_void, WM_CLOSE, 0, 0) };
            assert_ne!(posted, 0);
            removed
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            let timer = cx.background_executor().timer(Duration::from_millis(500));
            timer.await;
            for id in [asked_id, removed_id] {
                // SAFETY: only looks the number up.
                let exists = unsafe { IsWindow(id as *mut c_void) };
                assert_eq!(exists, 0);
            }
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    // Windows close on this thread. Others can report a missing display.
    let mut log = LOG.0.lock().unwrap();
    log.retain(|(thread, _)| *thread == thread::current().id());
    assert!(log.is_empty(), "{log:?}");
}
