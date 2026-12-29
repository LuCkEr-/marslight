use super::{super::device_motion::tests::*, *};
use crate::input::InputEvent;
use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};
use x11rb::protocol::{
    xinput::{DeviceClass, DeviceClassData},
    xproto::{BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, MOTION_NOTIFY_EVENT},
    xtest::ConnectionExt as _,
};

fn point(value: f64) -> Fp3232 {
    let integral = value.floor();
    Fp3232 {
        integral: integral as i32,
        frac: ((value - integral) * 4_294_967_296.) as u32,
    }
}

#[test]
fn raw_values_are_found_by_axis_and_keep_their_fraction() {
    // Axis 0 did not change, axis 1 and the horizontal wheel did.
    let values = [point(-1.75), point(120.)];
    assert_eq!(raw_value(&[0b1010], &values, 0), None);
    assert_eq!(raw_value(&[0b1010], &values, 1), Some(-1.75));
    assert_eq!(raw_value(&[0b1010], &values, 3), Some(120.));
    assert_eq!(raw_value(&[1, 0b10], &values, 33), Some(120.));
    // A mask that promises more than the event holds.
    assert_eq!(raw_value(&[0b111], &values, 2), None);
    assert_eq!(raw_value(&[], &values, 0), None);
}

#[test]
fn a_tablet_moves_by_the_pixels_between_two_positions() {
    let axis = |mode, max| {
        let class = DeviceClass {
            len: 0,
            sourceid: 0,
            data: DeviceClassData::Valuator(DeviceClassDataValuator {
                number: 0,
                label: 0,
                min: point(0.),
                max: point(max),
                value: point(0.),
                resolution: 0,
                mode,
            }),
        };
        Axis::new(class.data.as_valuator().unwrap(), 2048.)
    };
    let mut tablet = axis(ValuatorMode::ABSOLUTE, 65536.);
    assert_eq!(
        [32_000., 32_032., 31_968.].map(|at| tablet.travel(at)),
        [0., 1., -2.]
    );
    let mut mouse = axis(ValuatorMode::RELATIVE, 0.);
    assert_eq!([3., 3.].map(|by| mouse.travel(by)), [3., 3.]);
    // Without a range there is nothing to scale by.
    let mut broken = axis(ValuatorMode::ABSOLUTE, 0.);
    assert_eq!(broken.travel(4.), 4.);
}

/// A window on a private X server, with the event selection GPUI uses.
struct Desktop {
    connection: RustConnection,
    root: xproto::Window,
    window: xproto::Window,
    _pointer: MutexGuard<'static, ()>,
}

const ORIGIN: (i16, i16) = (100, 50);
const SIZE: (u16, u16) = (640, 400);
// ORIGIN and SIZE without a toolbar of 48 pixels.
const PICTURE: [i32; 4] = [100, 98, 740, 450];
const CENTER: (i32, i32) = (420, 274);

fn region() -> Option<Bounds<Pixels>> {
    use gpui::{bounds, point, px, size};
    Some(bounds(point(px(0.), px(48.)), size(px(640.), px(352.))))
}

impl Desktop {
    fn open() -> Self {
        static POINTER: Mutex<()> = Mutex::new(());
        assert!(
            std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
            "Run tests/linux-x11-input.sh. This test moves the pointer."
        );
        let pointer = POINTER.lock().unwrap_or_else(|error| error.into_inner());
        let (connection, screen) = x11rb::connect(None).unwrap();
        let root = connection.setup().roots[screen].root;
        let window = connection.generate_id().unwrap();
        connection
            .create_window(
                0,
                window,
                root,
                ORIGIN.0,
                ORIGIN.1,
                SIZE.0,
                SIZE.1,
                0,
                xproto::WindowClass::INPUT_ONLY,
                0,
                &xproto::CreateWindowAux::new().override_redirect(1),
            )
            .unwrap();
        connection.map_window(window).unwrap();
        connection.xinput_xi_query_version(2, 1).unwrap();
        connection
            .xinput_xi_select_events(
                window,
                &[EventMask {
                    deviceid: Device::ALL_MASTER.into(),
                    mask: vec![
                        XIEventMask::MOTION
                            | XIEventMask::BUTTON_PRESS
                            | XIEventMask::BUTTON_RELEASE,
                    ],
                }],
            )
            .unwrap();
        connection
            .set_input_focus(
                xproto::InputFocus::POINTER_ROOT,
                window,
                x11rb::CURRENT_TIME,
            )
            .unwrap();
        let desktop = Self {
            connection,
            root,
            window,
            _pointer: pointer,
        };
        desktop.point_at(300, 200);
        desktop
    }

    fn point_at(&self, x: i16, y: i16) {
        self.connection
            .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, x, y)
            .unwrap();
        self.connection.sync().unwrap();
    }

    fn pointer(&self) -> (i32, i32) {
        let pointer = self.connection.query_pointer(self.root).unwrap();
        let pointer = pointer.reply().unwrap();
        (pointer.root_x.into(), pointer.root_y.into())
    }

    fn input(&self, kind: u8, detail: u8, x: i16, y: i16) {
        self.connection
            .xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0)
            .unwrap();
    }

    fn nudge(&self, x: i16, y: i16) {
        const RELATIVE: u8 = 1;
        self.input(MOTION_NOTIFY_EVENT, RELATIVE, x, y);
    }

    fn click(&self, button: u8) {
        self.input(BUTTON_PRESS_EVENT, button, 0, 0);
        self.input(BUTTON_RELEASE_EVENT, button, 0, 0);
    }

    /// Buttons that reached the window, as GPUI would see them.
    fn window_buttons(&self) -> Vec<u32> {
        self.connection.sync().unwrap();
        std::iter::from_fn(|| self.connection.poll_for_event().unwrap())
            .filter_map(|event| match event {
                Event::XinputButtonPress(event) => Some(event.detail),
                _ => None,
            })
            .collect()
    }

    fn capture(&self, relative: bool) -> Fence {
        let (connection, screen) = x11rb::connect(None).unwrap();
        let mut fence = Fence::new(connection, screen, self.window, relative).unwrap();
        fence.enclose(1., region()).unwrap();
        fence
    }
}

fn wait_for(events: &Mutex<Vec<InputEvent>>, done: impl Fn(&[InputEvent]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(&events.lock().unwrap()) {
        assert!(
            Instant::now() < deadline,
            "waited in vain, got {} events and {:?}",
            events.lock().unwrap().len(),
            distance(&events.lock().unwrap())
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires a private X server"]
fn x11_capture_delivers_every_count_click_and_notch() {
    let desktop = Desktop::open();
    // Acceleration changes where the pointer goes, not what the hand did.
    desktop
        .connection
        .change_pointer_control(20, 1, 1, true, true)
        .unwrap();
    let fence = desktop.capture(true);
    let (mouse, events) = recorded();
    let reader = Reader::start(mouse).unwrap();
    assert_eq!(desktop.pointer(), CENTER);

    // Far more than the 125 reports per second of an office mouse, and far
    // beyond the edges of the screen.
    for _ in 0..8000 {
        desktop.nudge(3, -2);
    }
    desktop.connection.flush().unwrap();
    wait_for(&events, |events| distance(events) == (24_000, -16_000));
    let (x, y) = desktop.pointer();
    assert!((x - CENTER.0).abs() <= 1 && (y - CENTER.1).abs() <= 1);

    // The held button gives its window an implicit grab, like in the player.
    events.lock().unwrap().clear();
    desktop.window_buttons();
    desktop.nudge(5, 0);
    desktop.input(BUTTON_PRESS_EVENT, 1, 0, 0);
    desktop.nudge(0, 7);
    desktop.input(BUTTON_RELEASE_EVENT, 1, 0, 0);
    for button in [2, 3, 8, 9] {
        desktop.click(button);
    }
    // The wheel stays with the window, which knows about finer steps.
    for button in [4, 5, 6, 7] {
        desktop.click(button);
    }
    assert_eq!(desktop.window_buttons(), [1, 2, 3, 8, 9, 4, 5, 6, 7]);
    wait_for(&events, |events| events.len() == 12);
    use {ButtonAction::*, MouseButton::*};
    let button = |button, action| InputEvent::MouseButton { button, action };
    let moved = |delta_x, delta_y| InputEvent::MouseMove { delta_x, delta_y };
    let mut expected = vec![
        moved(5, 0),
        button(Left, Press),
        moved(0, 7),
        button(Left, Release),
    ];
    for other in [Middle, Right, X1, X2] {
        expected.extend([button(other, Press), button(other, Release)]);
    }
    assert_eq!(*events.lock().unwrap(), expected);

    // The reader is blocked in a read here, not on its way through a loop.
    thread::sleep(Duration::from_millis(50));
    let stopping = Instant::now();
    drop(reader);
    assert!(stopping.elapsed() < Duration::from_millis(100));
    drop(fence);
    assert_eq!(desktop.pointer(), (300, 200));
    desktop.nudge(-290, -190);
    desktop.connection.sync().unwrap();
    assert!(desktop.pointer().0 < PICTURE[0]);
    assert_eq!(events.lock().unwrap().len(), expected.len());
}

#[test]
#[ignore = "requires a private X server"]
fn x11_capture_applies_the_left_handed_mapping() {
    let desktop = Desktop::open();
    let mapping = desktop.connection.get_pointer_mapping().unwrap();
    let mapping = mapping.reply().unwrap().map;
    let mut swapped = mapping.clone();
    swapped.swap(0, 2);
    let set = |map: &[u8]| {
        let reply = desktop.connection.set_pointer_mapping(map).unwrap();
        assert_eq!(
            reply.reply().unwrap().status,
            xproto::MappingStatus::SUCCESS
        );
    };
    set(&swapped);
    let (mouse, events) = recorded();
    let reader = Reader::start(mouse).unwrap();
    desktop.click(1);
    let window = desktop.window_buttons();
    wait_for(&events, |events| events.len() == 2);
    set(&mapping);
    drop(reader);
    assert_eq!(window, [3]);
    assert!(events.lock().unwrap().iter().all(|event| matches!(
        event,
        InputEvent::MouseButton {
            button: MouseButton::Right,
            ..
        }
    )));
}

#[test]
#[ignore = "requires a private X server"]
fn x11_absolute_capture_holds_the_pointer_in_the_picture_as_it_moves() {
    let desktop = Desktop::open();
    let mut fence = desktop.capture(false);
    // An absolute capture must not move a pointer that is already inside.
    assert_eq!(desktop.pointer(), (300, 200));
    let corners = |[left, top, right, bottom]: [i32; 4]| {
        for (x, y, corner) in [
            (-2000, -2000, (left, top)),
            (2000, -2000, (right - 1, top)),
            (2000, 2000, (right - 1, bottom - 1)),
            (-2000, 2000, (left, bottom - 1)),
        ] {
            desktop.nudge(x, y);
            desktop.connection.sync().unwrap();
            // The first step stops at whichever side it meets first.
            desktop.nudge(x, y);
            desktop.connection.sync().unwrap();
            assert_eq!(desktop.pointer(), corner);
        }
    };
    corners(PICTURE);
    desktop
        .connection
        .configure_window(
            desktop.window,
            &xproto::ConfigureWindowAux::new().x(500).y(300).width(400),
        )
        .unwrap();
    desktop.connection.sync().unwrap();
    fence.enclose(1., region()).unwrap();
    corners([500, 348, 900, 700]);
    drop(fence);
    // The pointer stays where the user left it.
    assert_eq!(desktop.pointer(), (500, 699));
}
