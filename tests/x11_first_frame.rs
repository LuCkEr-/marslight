//! A new window must appear on its own. Run through tests/linux-x11-input.sh,
//! which provides a private X server without a window manager.
#![cfg(target_os = "linux")]

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{AppContext as _, Application, Context, IntoElement, Render, Window, WindowOptions};

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::div()
    }
}

/// GPUI reads the first events of a window while it waits for a reply. If it
/// leaves them there, the window stays black until the pointer moves.
#[test]
#[ignore = "requires a private X server"]
fn x11_a_new_window_shows_its_first_frame_without_input() {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "Run tests/linux-x11-input.sh."
    );
    let shown = Arc::new(AtomicBool::new(false));
    let frame = Arc::clone(&shown);
    Application::new().run(move |cx| {
        assert_eq!(cx.compositor_name(), "X11");
        cx.open_window(WindowOptions::default(), |window, cx| {
            window.on_next_frame(move |_, cx| {
                frame.store(true, Ordering::Relaxed);
                cx.quit();
            });
            cx.new(|_| Page)
        })
        .unwrap();
        cx.spawn(async move |cx| {
            let timer = cx.background_executor().timer(Duration::from_secs(5));
            timer.await;
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    assert!(shown.load(Ordering::Relaxed), "the window was never drawn");
}
