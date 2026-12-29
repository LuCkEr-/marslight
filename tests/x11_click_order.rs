//! Clicks of a captured mouse next to keys and the wheel, which reach the
//! stream through a busy GPUI window. The script that runs the other X11 tests
//! provides the private X server.
#![cfg(all(target_os = "linux", feature = "native-core"))]

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui::{
    Application, Bounds, Context, InteractiveElement as _, IntoElement, MouseButton, Render,
    ScrollWheelEvent, Styled as _, Window, WindowBounds, WindowOptions, div, point, px, size,
};
use marslight::{
    input::{ButtonAction, InputEvent, MouseButton as HostButton},
    platform::{PointerCapture, input_time},
};
use x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, InputFocus,
            KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MapState,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

const LEFT_CTRL: u32 = 29;
const ROUNDS: usize = 40;

/// What the host would see, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Ctrl(bool),
    Click(HostButton, ButtonAction),
    Wheel,
}

/// Passes keys and the wheel on by itself, like the player.
struct Player {
    sent: Arc<Mutex<Vec<Sent>>>,
    capture: Option<PointerCapture>,
}

impl Player {
    fn pass_on(&self, sent: Sent) {
        self.sent.lock().unwrap().push(sent);
        if let Some(capture) = &self.capture {
            capture.step_handled(input_time());
        }
    }

    fn click(&self) {
        if let Some(capture) = &self.capture {
            capture.click_handled(input_time());
        }
    }
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut picture = div().size_full();
        for button in [MouseButton::Left, MouseButton::Right] {
            picture = picture
                .on_mouse_down(button, cx.listener(|player, _, _, _| player.click()))
                .on_mouse_up(button, cx.listener(|player, _, _, _| player.click()));
        }
        picture.on_scroll_wheel(
            cx.listener(|player, _: &ScrollWheelEvent, _, _| player.pass_on(Sent::Wheel)),
        )
    }
}

struct Hand {
    connection: RustConnection,
    root: u32,
}

impl Hand {
    fn input(&self, kind: u8, detail: u8) {
        self.connection
            .xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, 0, 0, 0)
            .unwrap();
        self.connection.flush().unwrap();
        thread::sleep(Duration::from_millis(3));
    }

    fn click(&self, button: u8) {
        self.input(BUTTON_PRESS_EVENT, button);
        self.input(BUTTON_RELEASE_EVENT, button);
    }

    /// X11 numbers keys from 8.
    fn round(&self) {
        self.input(KEY_PRESS_EVENT, LEFT_CTRL as u8 + 8);
        self.click(1);
        self.input(KEY_RELEASE_EVENT, LEFT_CTRL as u8 + 8);
        self.click(3);
        self.click(4);
        self.click(1);
    }
}

fn expected_round() -> [Sent; 9] {
    use {ButtonAction::*, HostButton::*};
    [
        Sent::Ctrl(true),
        Sent::Click(Left, Press),
        Sent::Click(Left, Release),
        Sent::Ctrl(false),
        Sent::Click(Right, Press),
        Sent::Click(Right, Release),
        Sent::Wheel,
        Sent::Click(Left, Press),
        Sent::Click(Left, Release),
    ]
}

#[test]
#[ignore = "requires a private X server"]
fn x11_a_busy_window_keeps_clicks_behind_the_keys_and_wheel_before_them() {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "This test types and clicks, so it needs a private X server."
    );
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    Application::new().run(move |cx| {
        assert_eq!(cx.compositor_name(), "X11");
        let bounds = Bounds::new(point(px(200.), px(100.)), size(px(640.), px(400.)));
        let player = Player {
            sent: Arc::clone(&log),
            capture: None,
        };
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    gpui::AppContext::new(cx, |cx: &mut Context<Player>| {
                        cx.capture_physical_keys(window, |player, key, _, _| {
                            if key.code == LEFT_CTRL && !key.is_held {
                                player.pass_on(Sent::Ctrl(key.pressed));
                            }
                        })
                        .detach();
                        player
                    })
                },
            )
            .unwrap();
        cx.spawn(async move |cx| {
            let timer = cx.background_executor().clone();
            let pause = |ms| timer.timer(Duration::from_millis(ms));
            let (connection, screen) = x11rb::connect(None).unwrap();
            let root = connection.setup().roots[screen].root;
            let id = window
                .update(cx, |_, window, _| {
                    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
                    match window.window_handle().unwrap().as_raw() {
                        RawWindowHandle::Xcb(handle) => handle.window.get(),
                        handle => panic!("unexpected {handle:?}"),
                    }
                })
                .unwrap();
            let visible = || {
                let attributes = connection.get_window_attributes(id).unwrap();
                attributes.reply().unwrap().map_state == MapState::VIEWABLE
            };
            while !visible() {
                pause(5).await;
            }
            connection
                .set_input_focus(InputFocus::POINTER_ROOT, id, x11rb::CURRENT_TIME)
                .unwrap();
            connection.flush().unwrap();
            pause(100).await;
            let sink = Arc::clone(&log);
            window
                .update(cx, |player, window, cx| {
                    let region = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
                    let send = move |event| {
                        if let InputEvent::MouseButton { button, action } = event {
                            sink.lock().unwrap().push(Sent::Click(button, action));
                        }
                    };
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
                })
                .unwrap();

            let finished = Arc::new(AtomicBool::new(false));
            let hand = {
                let finished = Arc::clone(&finished);
                let hand = Hand { connection, root };
                thread::spawn(move || {
                    for _ in 0..ROUNDS {
                        hand.round();
                    }
                    finished.store(true, Ordering::Release);
                })
            };
            let deadline = Instant::now() + Duration::from_secs(30);
            let expected = ROUNDS * expected_round().len();
            while !finished.load(Ordering::Acquire) || log.lock().unwrap().len() < expected {
                assert!(Instant::now() < deadline, "input got lost");
                // Drawing keeps the window from its input for most of a frame.
                window
                    .update(cx, |_, _, _| thread::sleep(Duration::from_millis(12)))
                    .unwrap();
                pause(4).await;
            }
            hand.join().unwrap();
            window
                .update(cx, |player, _, _| player.capture = None)
                .unwrap();
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), ROUNDS * expected_round().len());
    for (round, sent) in sent.chunks(expected_round().len()).enumerate() {
        assert_eq!(sent, expected_round(), "round {round}");
    }
}
