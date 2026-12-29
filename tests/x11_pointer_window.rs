//! A captured mouse and a real GPUI window on the same X server. Run through
//! tests/linux-x11-input.sh, which provides a private one.
#![cfg(all(target_os = "linux", feature = "native-core"))]

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    Application, AsyncApp, Bounds, Context, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, Render, ScrollDelta, ScrollWheelEvent, Styled as _, Window,
    WindowBounds, WindowOptions, div, point, px, size,
};
use marslight::{
    input::{ButtonAction, InputEvent, MouseButton as HostButton},
    platform::PointerCapture,
};
use x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, InputFocus,
            MOTION_NOTIFY_EVENT,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

#[derive(Default)]
struct Received {
    stream: Vec<InputEvent>,
    clicks: Vec<MouseButton>,
    wheel: Vec<((f32, f32), (f32, f32))>,
}

struct Player {
    received: Arc<Mutex<Received>>,
    capture: Option<PointerCapture>,
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut picture = div().size_full().child("video");
        for button in [MouseButton::Left, MouseButton::Right] {
            picture = picture.on_mouse_down(
                button,
                cx.listener(|player, event: &MouseDownEvent, _, _| {
                    player.received.lock().unwrap().clicks.push(event.button);
                }),
            );
        }
        picture.on_scroll_wheel(cx.listener(|player, event: &ScrollWheelEvent, _, _| {
            let ScrollDelta::Lines(lines) = event.delta else {
                panic!("a wheel reported pixels");
            };
            player.received.lock().unwrap().wheel.push((
                (event.wheel_delta.x, event.wheel_delta.y),
                (lines.x, lines.y),
            ));
        }))
    }
}

struct Hand {
    connection: RustConnection,
    root: u32,
}

impl Hand {
    fn input(&self, kind: u8, detail: u8, x: i16, y: i16) {
        self.connection
            .xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0)
            .unwrap();
        self.connection.flush().unwrap();
    }

    fn nudge(&self, x: i16, y: i16) {
        self.input(MOTION_NOTIFY_EVENT, 1, x, y);
    }

    fn click(&self, button: u8) {
        self.input(BUTTON_PRESS_EVENT, button, 0, 0);
        self.input(BUTTON_RELEASE_EVENT, button, 0, 0);
    }

    fn center_of(&self, window: u32) -> (i16, i16) {
        let origin = self
            .connection
            .translate_coordinates(window, self.root, 0, 0)
            .unwrap()
            .reply()
            .unwrap();
        let size = self.connection.get_geometry(window).unwrap();
        let size = size.reply().unwrap();
        (
            origin.dst_x + size.width as i16 / 2,
            origin.dst_y + size.height as i16 / 2,
        )
    }

    fn pointer(&self) -> (i16, i16) {
        let pointer = self.connection.query_pointer(self.root).unwrap();
        let pointer = pointer.reply().unwrap();
        (pointer.root_x, pointer.root_y)
    }
}

async fn until(cx: &AsyncApp, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        cx.background_executor()
            .timer(Duration::from_millis(5))
            .await;
    }
}

#[test]
#[ignore = "requires a private X server"]
fn x11_capture_shares_the_mouse_with_the_window() {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "Run tests/linux-x11-input.sh. This test moves the pointer."
    );
    let received = Arc::new(Mutex::new(Received::default()));
    let finished = Arc::new(Mutex::new(false));
    let (log, done) = (Arc::clone(&received), Arc::clone(&finished));
    Application::new().run(move |cx| {
        assert_eq!(cx.compositor_name(), "X11");
        let bounds = Bounds::new(point(px(200.), px(100.)), size(px(640.), px(400.)));
        let player = Player {
            received: Arc::clone(&log),
            capture: None,
        };
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| gpui::AppContext::new(cx, |_| player),
            )
            .unwrap();
        cx.spawn(async move |cx| {
            let (connection, screen) = x11rb::connect(None).unwrap();
            let root = connection.setup().roots[screen].root;
            let hand = Hand { connection, root };
            let id = window
                .update(cx, |_, window, _| {
                    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
                    match window.window_handle().unwrap().as_raw() {
                        RawWindowHandle::Xcb(handle) => handle.window.get(),
                        handle => panic!("unexpected {handle:?}"),
                    }
                })
                .unwrap();
            until(cx, "the window", || {
                let attributes = hand.connection.get_window_attributes(id).unwrap();
                attributes.reply().unwrap().map_state == x11rb::protocol::xproto::MapState::VIEWABLE
            })
            .await;
            hand.connection
                .set_input_focus(InputFocus::POINTER_ROOT, id, x11rb::CURRENT_TIME)
                .unwrap();
            hand.connection
                .warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, 250, 150)
                .unwrap();

            // An ordinary click proves that GPUI sees the pointer at all.
            hand.click(1);
            until(cx, "the first click", || {
                log.lock().unwrap().clicks.len() == 1
            })
            .await;
            assert!(log.lock().unwrap().stream.is_empty());

            let sink = Arc::clone(&log);
            window
                .update(cx, |player, window, cx| {
                    let region = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
                    let send = move |event| sink.lock().unwrap().stream.push(event);
                    player.capture = Some(
                        PointerCapture::capture_for_window(
                            window,
                            cx,
                            false,
                            Some(region),
                            Box::new(send),
                        )
                        .unwrap(),
                    );
                    let capture = player.capture.as_mut().unwrap();
                    assert!(capture.reads_device() && !capture.is_pending());
                    capture.poll(window, Some(region)).unwrap();
                    assert!(!capture.needs_poll());
                })
                .unwrap();
            let center = hand.center_of(id);
            assert_eq!(hand.pointer(), center);

            for _ in 0..500 {
                hand.nudge(9, -9);
            }
            hand.click(1);
            hand.click(3);
            for button in [4, 5, 6, 7] {
                hand.click(button);
            }
            until(cx, "clicks and wheel in the window", || {
                let log = log.lock().unwrap();
                log.clicks.len() == 3 && log.wheel.len() == 4
            })
            .await;
            until(cx, "the clicks in the stream", || {
                let log = log.lock().unwrap();
                log.stream
                    .iter()
                    .filter(|event| matches!(event, InputEvent::MouseButton { .. }))
                    .count()
                    == 4
            })
            .await;

            {
                let log = log.lock().unwrap();
                assert_eq!(log.clicks[1..], [MouseButton::Left, MouseButton::Right]);
                // Up, down, left, right. One notch is 120 on the wire and
                // three lines in GPUI, whose x axis points the other way.
                assert_eq!(
                    log.wheel,
                    [
                        ((0., 120.), (0., 3.)),
                        ((0., -120.), (0., -3.)),
                        ((-120., 0.), (3., 0.)),
                        ((120., 0.), (-3., 0.)),
                    ]
                );
                let first_click = log
                    .stream
                    .iter()
                    .position(|event| matches!(event, InputEvent::MouseButton { .. }))
                    .unwrap();
                let travelled = log.stream[..first_click]
                    .iter()
                    .map(|event| match event {
                        InputEvent::MouseMove { delta_x, delta_y } => {
                            (i32::from(*delta_x), i32::from(*delta_y))
                        }
                        event => panic!("unexpected {event:?}"),
                    })
                    .fold((0, 0), |(x, y), (dx, dy)| (x + dx, y + dy));
                assert_eq!(travelled, (4500, -4500));
                use {ButtonAction::*, HostButton::*};
                assert_eq!(
                    log.stream[first_click..],
                    [
                        (Left, Press),
                        (Left, Release),
                        (Right, Press),
                        (Right, Release)
                    ]
                    .map(|(button, action)| InputEvent::MouseButton { button, action })
                );
            }
            let sent = log.lock().unwrap().stream.len();
            let (x, y) = hand.pointer();
            assert!((center.0 - x).abs() <= 1 && (center.1 - y).abs() <= 1);

            window
                .update(cx, |player, _, _| player.capture = None)
                .unwrap();
            assert_eq!(hand.pointer(), (250, 150));
            hand.nudge(1, 1);
            hand.click(1);
            until(cx, "a click after the capture", || {
                log.lock().unwrap().clicks.len() == 4
            })
            .await;
            assert_eq!(log.lock().unwrap().stream.len(), sent);
            *done.lock().unwrap() = true;
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    assert!(*finished.lock().unwrap(), "the window closed early");
}
