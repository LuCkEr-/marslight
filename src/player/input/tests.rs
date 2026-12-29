use super::*;
use gpui::{px, size};

fn key_event(key: &str, modifiers: gpui::Modifiers, is_held: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: gpui::Keystroke {
            key: key.to_owned(),
            modifiers,
            key_char: None,
        },
        is_held,
    }
}

#[test]
fn toolbar_releases_never_belong_to_the_stream() {
    let mut mouse = StreamMouse::default();
    assert!(!mouse.release(GpuiMouseButton::Left));
    mouse.press(GpuiMouseButton::Right);
    assert!(!mouse.release(GpuiMouseButton::Left));
    assert!(mouse.release(GpuiMouseButton::Right));
    assert!(!mouse.release(GpuiMouseButton::Right));
    mouse.press(GpuiMouseButton::Left);
    mouse.reset();
    assert!(!mouse.release(GpuiMouseButton::Left));
}

#[test]
fn fullscreen_shortcut_consumes_repeat_and_release_without_toggling_again() {
    let mut keys = PlayerShortcuts::default();
    let plain = gpui::Modifiers::default();
    assert_eq!(
        keys.down(&key_event("f11", plain, false), None, true),
        KeyRoute::Run(LocalChord::Fullscreen)
    );
    assert_eq!(
        keys.down(&key_event("F11", plain, true), None, true),
        KeyRoute::Consume
    );
    assert_eq!(keys.release("f11", None), KeyRoute::Consume);
}

#[test]
fn f11_belongs_to_whoever_had_it_when_it_went_down() {
    let alt = gpui::Modifiers {
        alt: true,
        ..Default::default()
    };
    for modifiers in [gpui::Modifiers::default(), alt] {
        let press = key_event("f11", modifiers, false);
        let repeat = key_event("f11", modifiers, true);
        let mut keys = PlayerShortcuts::default();
        assert_eq!(keys.down(&press, None, false), KeyRoute::Forward);
        assert_eq!(keys.down(&repeat, None, false), KeyRoute::Forward);
        assert_eq!(keys.release("f11", None), KeyRoute::Forward);

        // The preference changes while the key is down. The host has to get
        // the release of a press that it knows, and no other.
        assert_eq!(keys.down(&press, None, false), KeyRoute::Forward);
        assert_eq!(keys.down(&repeat, None, true), KeyRoute::Consume);
        assert_eq!(keys.release("f11", None), KeyRoute::Forward);
        assert!(matches!(keys.down(&press, None, true), KeyRoute::Run(_)));
        assert_eq!(keys.down(&repeat, None, false), KeyRoute::Consume);
        assert_eq!(keys.release("f11", None), KeyRoute::Consume);

        // The release went to another window.
        assert!(matches!(keys.down(&press, None, true), KeyRoute::Run(_)));
        assert_eq!(keys.down(&press, None, false), KeyRoute::Forward);
        assert_eq!(keys.release("f11", None), KeyRoute::Forward);
    }
}

#[test]
fn chords_require_exact_modifiers_whoever_has_f11() {
    let modifiers = gpui::Modifiers {
        control: true,
        alt: true,
        shift: true,
        ..Default::default()
    };
    let mut keys = PlayerShortcuts::default();
    let extra = gpui::Modifiers {
        platform: true,
        ..modifiers
    };
    for (key, chord) in [
        ("z", LocalChord::Capture),
        ("q", LocalChord::Disconnect),
        ("s", LocalChord::Statistics),
        ("c", LocalChord::Cursor),
        ("x", LocalChord::Fullscreen),
        ("v", LocalChord::TypeClipboard),
        ("d", LocalChord::Minimize),
    ] {
        for f11_is_local in [true, false] {
            let mut down = |modifiers, is_held| {
                keys.down(&key_event(key, modifiers, is_held), None, f11_is_local)
            };
            // The next program must not get a letter that is still down.
            let (press, release) = match chord {
                LocalChord::Minimize | LocalChord::Disconnect => {
                    (KeyRoute::Consume, KeyRoute::Run(chord))
                }
                _ => (KeyRoute::Run(chord), KeyRoute::Consume),
            };
            assert_eq!(down(modifiers, false), press);
            assert_eq!(down(modifiers, true), KeyRoute::Consume);
            // Releasing modifiers first must not send the remaining key to the host.
            let plain = gpui::Modifiers::default();
            assert_eq!(down(plain, true), KeyRoute::Consume);
            assert_eq!(keys.release(key, None), release);
            assert_eq!(
                keys.down(&key_event(key, plain, false), None, f11_is_local),
                KeyRoute::Forward
            );
            assert_eq!(keys.release(key, None), KeyRoute::Forward);
            // A stuck Windows key must not keep anyone in a stream.
            keys.down(&key_event(key, extra, false), None, f11_is_local);
            let leaves = chord == LocalChord::Disconnect;
            assert_eq!(keys.release(key, None) == KeyRoute::Run(chord), leaves);
        }
    }
}

#[test]
fn adding_modifiers_to_a_remote_key_does_not_steal_its_release() {
    let mut keys = PlayerShortcuts::default();
    let plain = gpui::Modifiers::default();
    let chord = gpui::Modifiers {
        control: true,
        alt: true,
        shift: true,
        ..Default::default()
    };
    assert_eq!(
        keys.down(&key_event("z", plain, false), None, true),
        KeyRoute::Forward
    );
    assert_eq!(
        keys.down(&key_event("z", chord, true), None, true),
        KeyRoute::Consume
    );
    assert_eq!(keys.release("z", None), KeyRoute::Forward);
}

#[test]
fn a_chord_that_waits_for_its_release_knows_which_one_is_its_own() {
    const Q: Option<u32> = Some(16);
    let modifiers = gpui::Modifiers {
        control: true,
        alt: true,
        shift: true,
        ..Default::default()
    };
    let chord = key_event("q", modifiers, false);
    let mut keys = PlayerShortcuts::default();

    // On a Cyrillic layout the key is only called Q while Ctrl is down.
    assert_eq!(keys.down(&chord, Q, true), KeyRoute::Consume);
    assert_eq!(keys.release("a", Some(30)), KeyRoute::Forward);
    assert_eq!(
        keys.release("cyrillic_shorti", Q),
        KeyRoute::Run(LocalChord::Disconnect)
    );
    assert_eq!(keys.release("q", Q), KeyRoute::Forward);

    // The release went to another window, and this one is of another press.
    assert_eq!(keys.down(&chord, Q, true), KeyRoute::Consume);
    keys.lose_focus();
    assert_eq!(keys.release("q", Q), KeyRoute::Forward);
}

#[test]
fn maps_navigation_buttons_to_game_stream_x_buttons() {
    assert_eq!(
        native_mouse_button(GpuiMouseButton::Navigate(NavigationDirection::Back)),
        Some(NativeMouseButton::X1)
    );
    assert_eq!(
        native_mouse_button(GpuiMouseButton::Navigate(NavigationDirection::Forward)),
        Some(NativeMouseButton::X2)
    );
}

#[test]
fn swaps_primary_mouse_buttons_when_requested() {
    assert_eq!(
        native_mouse_button_with_swap(GpuiMouseButton::Left, true),
        Some(NativeMouseButton::Right)
    );
    assert_eq!(
        native_mouse_button_with_swap(GpuiMouseButton::Right, true),
        Some(NativeMouseButton::Left)
    );
}

fn scrolled(
    mouse: &mut StreamMouse,
    (x, y): (f32, f32),
    reverse: bool,
) -> (Option<i16>, Option<i16>) {
    let (mut horizontal, mut vertical) = (None, None);
    for event in mouse.scroll(gpui::point(x, y), reverse) {
        match event {
            InputEvent::HighResScroll { amount } => vertical = Some(amount),
            InputEvent::HighResHorizontalScroll { amount } => horizontal = Some(amount),
            event => panic!("scrolling sent {event:?}"),
        }
    }
    (horizontal, vertical)
}

#[test]
fn one_notch_reaches_the_host_as_exactly_one_notch() {
    let mut mouse = StreamMouse::default();
    // Positive is up and to the right, for GPUI and for the host alike.
    assert_eq!(scrolled(&mut mouse, (0., 120.), false), (None, Some(120)));
    assert_eq!(scrolled(&mut mouse, (120., 0.), false), (Some(120), None));
    assert_eq!(
        scrolled(&mut mouse, (120., -240.), true),
        (Some(-120), Some(240))
    );
}

#[test]
fn fractional_wheel_travel_adds_up_to_whole_notches() {
    let mut mouse = StreamMouse::default();
    let mut total = (0, 0);
    // A touchpad that reports a notch in 128 slices.
    for _ in 0..128 {
        let (x, y) = scrolled(&mut mouse, (-0.9375, 0.9375), false);
        total.0 += i32::from(x.unwrap_or(0));
        total.1 += i32::from(y.unwrap_or(0));
    }
    assert_eq!(total, (-120, 120));
    // A remainder from before a focus change is not part of the next gesture.
    scrolled(&mut mouse, (0., 0.9), false);
    mouse.reset();
    assert_eq!(scrolled(&mut mouse, (0., 0.9), false), (None, None));
}

#[test]
fn capture_returns_after_focus_only_if_the_user_had_it_on() {
    use GpuiMouseButton::{Left, Right};
    let mut wish = CaptureWish::default();
    for fullscreen in [false, true] {
        assert!(!wish.resumes_with_focus(fullscreen));
    }
    assert!(!wish.press(Left, true, false));
    assert!(!wish.release(Left));

    wish.grant(true);
    assert!(wish.resumes_with_focus(true));
    // The pointer might be heading for the toolbar of a window.
    assert!(!wish.resumes_with_focus(false));
    for (button, inside, captured, arms) in [
        (Right, true, false, false),
        (Left, false, false, false),
        (Left, true, true, false),
        (Left, true, false, true),
    ] {
        assert_eq!(wish.press(button, inside, captured), arms);
        assert!(!wish.release(Right));
        assert_eq!(wish.release(Left), arms);
        assert!(!wish.release(Left));
    }

    wish.withdraw();
    assert!(!wish.resumes_with_focus(true));
    assert!(!wish.press(Left, true, false));
}

#[test]
fn the_capture_shortcut_always_offers_a_way_back_to_the_desktop() {
    // Only a press that gets the mouse takes the desktop's shortcuts too.
    assert!(!CaptureWish::frees_keyboard(false, true));
    assert!(CaptureWish::frees_keyboard(true, false));
    // The pointer was beside the picture, or the desktop has no capture.
    assert!(CaptureWish::frees_keyboard(false, false));

    let mut wish = CaptureWish::default();
    wish.grant(true);
    assert!(wish.refusal_frees_keyboard(true));
    // Losing a capture that worked is not the user's decision.
    assert!(!wish.refusal_frees_keyboard(false));
    // Neither is a refusal after the focus came back.
    wish.grant(false);
    assert!(!wish.refusal_frees_keyboard(true));
}

#[test]
fn full_screen_video_and_absolute_input_share_the_ultrawide_viewport() {
    let screen = (3440., 1440.);
    let frame = (1280, 720);
    let rect = picture_bounds(screen, frame);
    assert_eq!((rect.left, rect.top), (440., 0.));
    assert_eq!((rect.width, rect.height), (2560., 1440.));
    assert_eq!(
        native_mouse_position((440., 0.), screen, frame),
        (0, 0, 1280, 720)
    );
    assert_eq!(
        native_mouse_position((3000., 1440.), screen, frame),
        (1279, 719, 1280, 720)
    );
    let rect = picture_bounds((1280., 900.), frame);
    assert_eq!((rect.left, rect.top), (0., 90.));
    assert_eq!((rect.width, rect.height), (1280., 720.));
}

#[test]
fn visible_cursor_is_absolute_at_4k_even_with_default_game_controls() {
    let defaults = StreamSettings::default();
    assert!(!defaults.absolute_mouse_mode);
    assert!(StreamMouse::uses_position(&defaults, false));
    assert!(!StreamMouse::uses_position(&defaults, true));
    let confined = StreamSettings {
        absolute_mouse_mode: true,
        ..defaults
    };
    assert!(StreamMouse::uses_position(&confined, true));
    let viewport = size(px(3840.), px(2160.));
    for (x, y, expected) in [
        (0., 0., (0, 0)),
        (1920., 1080., (960, 540)),
        (3839., 2159., (1919, 1079)),
    ] {
        assert_eq!(
            StreamMouse::absolute_position((x, y), viewport, true, (1920, 1080)),
            InputEvent::MousePosition {
                x: expected.0,
                y: expected.1,
                reference_width: 1920,
                reference_height: 1080
            }
        );
    }
}

#[test]
fn absolute_mouse_positions_scale_to_stream_dimensions() {
    assert_eq!(
        native_mouse_position((100., 100.), (1000., 500.), (800, 800)),
        (0, 160, 800, 800)
    );
    assert_eq!(
        native_mouse_position((500.0, 250.0), (1000.0, 500.0), (1920, 1080)),
        (960, 540, 1920, 1080)
    );
}

#[test]
fn absolute_presses_in_the_black_bars_never_click_the_remote_edge() {
    let frame = Some((1280, 720));
    let press = |point, viewport, full| {
        StreamMouse::press_events(NativeMouseButton::Left, point, viewport, full, frame)
            .into_iter()
            .flatten()
            .count()
    };
    let wide = size(px(3440.), px(1440.));
    assert_eq!(press((439., 500.), wide, true), 0);
    assert_eq!(press((440., 500.), wide, true), 2);
    assert_eq!(press((3000., 500.), wide, true), 0);
    let tall = size(px(1280.), px(948.));
    assert_eq!(press((50., 137.), tall, false), 0);
    assert_eq!(press((50., 138.), tall, false), 2);
    assert_eq!(press((50., 858.), tall, false), 0);
}

#[test]
fn first_click_after_refocus_positions_absolute_pointer_before_press() {
    let settings = StreamSettings {
        width: 1920,
        height: 1080,
        absolute_mouse_mode: true,
        ..Default::default()
    };
    let button = NativeMouseButton::Left;
    let press = InputEvent::MouseButton {
        button,
        action: ButtonAction::Press,
    };
    let events = |settings: &StreamSettings| {
        StreamMouse::press_events(
            button,
            (500., 298.),
            size(px(1000.), px(548.)),
            false,
            settings
                .absolute_mouse_mode
                .then_some((settings.width, settings.height)),
        )
        .expect("press inside the picture")
        .collect::<Vec<_>>()
    };
    assert_eq!(
        events(&settings),
        [
            InputEvent::MousePosition {
                x: 960,
                y: 540,
                reference_width: 1920,
                reference_height: 1080,
            },
            press.clone()
        ]
    );
    assert_eq!(
        events(&StreamSettings {
            absolute_mouse_mode: false,
            ..settings
        }),
        [press]
    );
}
