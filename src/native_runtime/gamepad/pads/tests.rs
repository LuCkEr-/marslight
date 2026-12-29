use std::time::Duration;

use gilrs::{Axis, Button};

use super::{super::super::InputStart, *};
use crate::{
    input::{ButtonAction, MouseButton},
    session::NativeEvent,
};

const OPTIONS: PadOptions = PadOptions {
    swap_face_buttons: false,
    mouse: true,
    multiple: true,
    persist: false,
};

fn info(id: usize) -> PadInfo {
    PadInfo {
        id,
        controller_type: TYPE_XBOX,
        capabilities: capabilities(true),
        buttons: ALL_BUTTONS,
        battery: (0x02, 80),
    }
}

/// A stream with its command queue and a clock the test moves by hand.
struct Rig {
    stream: StreamPads,
    now: Instant,
}

impl Rig {
    fn new(options: PadOptions, connected: &[usize]) -> Self {
        Self::on(RuntimeCommandQueue::new(), options, connected)
    }

    /// One controller whose announcement has already been taken.
    fn playing() -> Self {
        let rig = Self::new(OPTIONS, &[0]);
        rig.sent();
        rig
    }

    fn on(queue: Arc<RuntimeCommandQueue>, options: PadOptions, connected: &[usize]) -> Self {
        let connected: Vec<_> = connected.iter().copied().map(info).collect();
        Self {
            stream: StreamPads::new(queue, options, &connected),
            now: Instant::now(),
        }
    }

    fn feed(&mut self, id: usize, input: PadInput) {
        self.stream.input(id, input, SystemTime::now(), self.now);
    }

    fn press(&mut self, buttons: &[Button]) {
        for button in buttons {
            self.feed(0, PadInput::Button(*button, true));
        }
    }

    fn release(&mut self, buttons: &[Button]) {
        for button in buttons {
            self.feed(0, PadInput::Button(*button, false));
        }
    }

    fn wait(&mut self, milliseconds: u64) {
        self.now += Duration::from_millis(milliseconds);
        self.stream.tick(self.now);
    }

    /// Hold Start alone long enough to switch mouse mode.
    fn long_press(&mut self) {
        self.press(&[Button::Start]);
        self.wait(800);
        self.release(&[Button::Start]);
    }

    fn sent(&self) -> Vec<InputEvent> {
        self.stream
            .queue
            .drain_batch(usize::MAX)
            .into_iter()
            .filter_map(|command| match command {
                NativeRuntimeCommand::Input(event) => Some(event),
                _ => None,
            })
            .collect()
    }

    fn states(&self) -> Vec<ControllerEvent> {
        self.sent()
            .into_iter()
            .filter_map(|event| match event {
                InputEvent::Controller(state) => Some(state),
                _ => None,
            })
            .collect()
    }

    fn flags(&self) -> Vec<i32> {
        self.states()
            .iter()
            .map(|state| state.button_flags)
            .collect()
    }

    /// Slots announced to the host, in order.
    fn arrivals(events: &[InputEvent]) -> Vec<u8> {
        events
            .iter()
            .filter_map(|event| match event {
                InputEvent::ControllerArrival(arrival) => Some(arrival.controller_number),
                _ => None,
            })
            .collect()
    }

    fn last_mask(&self) -> u16 {
        self.states().last().expect("a state").active_gamepad_mask
    }
}

const LEAVE: [Button; 4] = [
    Button::Start,
    Button::Select,
    Button::LeftTrigger,
    Button::RightTrigger,
];

fn click(button: MouseButton, action: ButtonAction) -> InputEvent {
    InputEvent::MouseButton { button, action }
}

#[test]
fn sticks_and_triggers_reach_the_game_unfiltered() {
    let mut rig = Rig::playing();
    for value in [0.002, 0.01, 0.05, 0.5, 1.0] {
        rig.feed(0, PadInput::Axis(Axis::LeftStickX, value));
        rig.feed(0, PadInput::Axis(Axis::RightStickY, -value));
        rig.wait(4);
        let expected = (value * 32767.0).round() as i16;
        let state = rig.states()[0];
        assert_eq!(
            (state.left_stick_x, state.right_stick_y),
            (expected, -expected)
        );
    }
}

#[test]
fn a_trigger_never_jumps_at_its_digital_threshold() {
    let mut rig = Rig::playing();
    let mut seen = Vec::new();
    for (value, edge) in [(0.70, None), (0.76, Some(true)), (0.60, Some(false))] {
        if let Some(pressed) = edge {
            rig.feed(0, PadInput::Button(Button::LeftTrigger2, pressed));
        }
        rig.feed(0, PadInput::Value(Button::LeftTrigger2, value));
        rig.wait(4);
        seen.extend(rig.states().iter().map(|state| state.left_trigger));
    }
    assert_eq!(seen, [179, 194, 153]);
}

#[test]
fn every_button_edge_is_sent_and_axes_travel_as_one_state() {
    let mut rig = Rig::playing();
    rig.press(&[Button::South]);
    rig.release(&[Button::South]);
    rig.press(&[Button::South]);
    assert_eq!(rig.flags(), [A, 0, A]);
    rig.feed(0, PadInput::Axis(Axis::LeftStickX, 1.0));
    rig.feed(0, PadInput::Axis(Axis::LeftStickY, 1.0));
    assert!(rig.sent().is_empty());
    rig.wait(4);
    let states = rig.states();
    assert_eq!(states.len(), 1);
    assert_eq!(
        (states[0].left_stick_x, states[0].left_stick_y),
        (i16::MAX, i16::MAX)
    );
    rig.wait(4);
    assert!(rig.sent().is_empty(), "nothing changed");
}

#[test]
fn the_leave_combination_neutralises_the_controller_and_fires_once() {
    let mut rig = Rig::playing();
    rig.press(&LEAVE);
    assert_eq!(
        rig.stream.queue.take_shortcut(),
        Some(ControllerShortcut::Disconnect)
    );
    assert_eq!(rig.flags().last(), Some(&0));
    // Letting go passes through smaller combinations. None may be sent.
    rig.release(&LEAVE[..1]);
    rig.press(&LEAVE[..1]);
    rig.release(&LEAVE);
    rig.wait(4);
    assert!(rig.sent().is_empty());
    assert_eq!(rig.stream.queue.take_shortcut(), None);
    rig.press(&[Button::South]);
    assert_eq!(rig.flags(), [A]);
}

#[test]
fn only_the_exact_combinations_are_shortcuts() {
    let statistics = SELECT | LEFT_BUMPER | RIGHT_BUMPER | X;
    let leave = SELECT | LEFT_BUMPER | RIGHT_BUMPER | START;
    for (flags, expected) in [
        (leave, Some(ControllerShortcut::Disconnect)),
        (statistics, Some(ControllerShortcut::ToggleStatistics)),
        (leave | A, None),
        (leave | X, None),
        (leave & !SELECT, None),
        (0, None),
    ] {
        assert_eq!(shortcut(flags), expected, "{flags:#x}");
    }
}

#[test]
fn a_short_start_press_reaches_the_game_at_once() {
    let mut rig = Rig::playing();
    rig.press(&[Button::Start]);
    assert_eq!(rig.flags(), [START]);
    rig.wait(700);
    rig.release(&[Button::Start]);
    assert_eq!(rig.flags(), [0]);
    rig.press(&[Button::South]);
    assert_eq!(rig.flags(), [A], "still an ordinary controller");
}

#[test]
fn mouse_mode_moves_and_clicks_while_the_game_sees_a_resting_controller() {
    let mut rig = Rig::playing();
    rig.long_press();
    assert_eq!(rig.flags(), [START, 0]);
    // One stick event must keep the pointer moving for as long as it is held.
    rig.feed(0, PadInput::Axis(Axis::LeftStickX, 1.0));
    for _ in 0..3 {
        rig.wait(8);
        assert_eq!(
            rig.sent(),
            [InputEvent::MouseMove {
                delta_x: 12,
                delta_y: 0
            }]
        );
    }
    rig.feed(0, PadInput::Axis(Axis::LeftStickX, 0.0));
    rig.press(&[Button::South]);
    rig.release(&[Button::South]);
    rig.wait(8);
    assert_eq!(
        rig.sent(),
        [
            click(MouseButton::Left, ButtonAction::Press),
            click(MouseButton::Left, ButtonAction::Release)
        ]
    );
    rig.long_press();
    assert!(rig.sent().is_empty());
    rig.press(&[Button::South]);
    assert_eq!(rig.flags(), [A]);
}

#[test]
fn touching_anything_else_cancels_the_long_press() {
    let interruptions: [&[PadInput]; 3] = [
        &[
            PadInput::Button(Button::South, true),
            PadInput::Button(Button::South, false),
        ],
        &[
            PadInput::Axis(Axis::LeftStickX, 0.8),
            PadInput::Axis(Axis::LeftStickX, 0.0),
        ],
        &[
            PadInput::Value(Button::RightTrigger2, 0.9),
            PadInput::Value(Button::RightTrigger2, 0.0),
        ],
    ];
    for inputs in interruptions {
        let mut rig = Rig::playing();
        rig.press(&[Button::Start]);
        for input in inputs {
            rig.feed(0, *input);
        }
        rig.wait(800);
        rig.release(&[Button::Start]);
        rig.sent();
        rig.press(&[Button::South]);
        assert_eq!(rig.flags(), [A], "{inputs:?}");
    }
}

#[test]
fn a_long_press_does_nothing_when_mouse_control_is_off() {
    let mut rig = Rig::new(
        PadOptions {
            mouse: false,
            ..OPTIONS
        },
        &[0],
    );
    rig.long_press();
    rig.sent();
    rig.press(&[Button::South]);
    assert_eq!(rig.flags(), [A]);
}

#[test]
fn swapped_face_buttons_also_swap_clicks() {
    let mut rig = Rig::new(
        PadOptions {
            swap_face_buttons: true,
            ..OPTIONS
        },
        &[0],
    );
    rig.long_press();
    rig.sent();
    rig.press(&[Button::East]);
    assert_eq!(rig.sent(), [click(MouseButton::Left, ButtonAction::Press)]);
}

#[test]
fn unplugging_in_mouse_mode_releases_the_held_click() {
    let mut rig = Rig::playing();
    rig.long_press();
    rig.press(&[Button::East]);
    rig.sent();
    rig.stream.disconnect(0);
    assert_eq!(
        rig.sent(),
        [
            click(MouseButton::Right, ButtonAction::Release),
            InputEvent::Controller(neutral(0, 0))
        ]
    );
}

#[test]
fn a_kept_controller_is_never_unplugged_on_the_host() {
    let options = PadOptions {
        persist: true,
        ..OPTIONS
    };
    let mut rig = Rig::new(options, &[]);
    let events = rig.sent();
    assert_eq!(Rig::arrivals(&events), [0]);
    rig.stream.connect(info(3));
    assert_eq!(rig.last_mask(), 1, "the real controller takes the slot");
    rig.feed(3, PadInput::Button(Button::South, true));
    rig.sent();
    rig.stream.disconnect(3);
    assert_eq!(rig.sent(), [InputEvent::Controller(neutral(0, 1))]);
}

#[test]
fn controllers_keep_their_slots_when_others_come_and_go() {
    let mut rig = Rig::new(OPTIONS, &[7, 8, 9]);
    assert_eq!(Rig::arrivals(&rig.sent()), [0, 1, 2]);
    rig.stream.disconnect(8);
    assert_eq!(rig.sent(), [InputEvent::Controller(neutral(1, 0b101))]);
    rig.feed(9, PadInput::Button(Button::South, true));
    assert!(rig.states().iter().any(|state| {
        state.controller_number == 2
            && state.button_flags == A
            && state.active_gamepad_mask == 0b101
    }));
    rig.stream.connect(info(8));
    assert_eq!(Rig::arrivals(&rig.sent()), [1]);
}

#[test]
fn a_controller_reported_twice_is_announced_once() {
    let mut rig = Rig::playing();
    rig.stream.connect(info(0));
    assert!(rig.sent().is_empty());
}

#[test]
fn the_next_controller_takes_over_when_only_one_is_allowed() {
    let single = PadOptions {
        multiple: false,
        ..OPTIONS
    };
    let mut rig = Rig::new(single, &[4, 5]);
    assert_eq!(Rig::arrivals(&rig.sent()), [0]);
    rig.feed(5, PadInput::Button(Button::South, true));
    assert!(rig.sent().is_empty());
    rig.stream.disconnect(4);
    assert!(
        rig.states()
            .iter()
            .all(|state| { (state.controller_number, state.active_gamepad_mask) == (0, 1) })
    );
    rig.feed(5, PadInput::Button(Button::East, true));
    assert_eq!(rig.flags(), [B]);
}

#[test]
fn a_seventeenth_controller_waits_for_a_free_slot() {
    let connected: Vec<_> = (0..17).collect();
    let mut rig = Rig::new(OPTIONS, &connected);
    assert_eq!(Rig::arrivals(&rig.sent()).len(), 16);
    rig.stream.disconnect(5);
    let events = rig.sent();
    assert_eq!(Rig::arrivals(&events), [5]);
}

#[test]
fn a_returning_player_learns_which_controllers_are_attached() {
    let queue = RuntimeCommandQueue::new();
    let mut rig = Rig::on(Arc::clone(&queue), OPTIONS, &[0, 1]);
    rig.press(&[Button::South]);
    rig.sent();
    let focus = |active| {
        let mut focus = queue.gamepad_focus.lock().unwrap();
        focus.update(active, None);
    };
    focus(false);
    rig.wait(4);
    rig.stream.disconnect(1);
    rig.press(&[Button::East]);
    assert!(rig.sent().is_empty(), "another player has the input");
    focus(true);
    rig.wait(4);
    let events = rig.sent();
    assert_eq!(Rig::arrivals(&events), [0]);
    assert!(events.contains(&InputEvent::Controller(neutral(0, 1))));
    assert!(events.contains(&InputEvent::Controller(neutral(1, 1))));
}

#[test]
fn losing_the_input_ends_mouse_mode() {
    let queue = RuntimeCommandQueue::new();
    let mut rig = Rig::on(Arc::clone(&queue), OPTIONS, &[0]);
    rig.long_press();
    for active in [false, true] {
        queue.gamepad_focus.lock().unwrap().update(active, None);
    }
    rig.wait(4);
    rig.sent();
    rig.press(&[Button::South]);
    assert_eq!(rig.flags(), [A]);
}

#[test]
fn a_waiting_player_receives_nothing_until_it_gets_the_input() {
    let queue = RuntimeCommandQueue::for_stream(InputStart::Window, false);
    let mut rig = Rig::on(queue, OPTIONS, &[0]);
    rig.press(&LEAVE);
    rig.long_press();
    rig.wait(8);
    assert!(rig.sent().is_empty());
    assert_eq!(rig.stream.queue.take_shortcut(), None);
}

#[test]
fn the_controllers_belong_to_a_stream_only_while_it_has_the_input() {
    let queue = RuntimeCommandQueue::for_stream(InputStart::Window, false);
    let rig = Rig::on(Arc::clone(&queue), OPTIONS, &[0]);
    assert!(!rig.stream.has_input());
    for active in [true, false] {
        queue.gamepad_focus.lock().unwrap().update(active, None);
        assert_eq!(rig.stream.has_input(), active);
    }
}

#[test]
fn battery_reports_are_sent_only_on_change() {
    let mut rig = Rig::playing();
    rig.stream.set_battery(0, (0x02, 80));
    assert!(rig.sent().is_empty());
    rig.stream.set_battery(0, (0x02, 79));
    rig.stream.set_battery(0, (0x02, 79));
    assert_eq!(
        rig.sent(),
        [InputEvent::ControllerBattery(ControllerBatteryEvent {
            controller_number: 0,
            battery_state: 0x02,
            battery_percentage: 79,
        })]
    );
}

#[test]
fn rumble_plays_only_for_the_player_with_the_input() {
    let queue = RuntimeCommandQueue::new();
    let rig = Rig::on(Arc::clone(&queue), OPTIONS, &[6, 7]);
    assert!(queue.record_rumble(&NativeEvent::Rumble {
        controller_number: 1,
        low_frequency: 900,
        high_frequency: 30,
    }));
    let playing = MotorLevels {
        strong: 900,
        weak: 30,
    };
    assert_eq!(rig.stream.rumble(7), playing);
    assert_eq!(rig.stream.rumble(6), MotorLevels::default());
    queue.gamepad_focus.lock().unwrap().update(false, None);
    assert_eq!(rig.stream.rumble(7), MotorLevels::default());
    queue.gamepad_focus.lock().unwrap().update(true, None);
    assert_eq!(rig.stream.rumble(7), MotorLevels::default());
}

#[test]
fn a_controller_does_not_inherit_the_rumble_of_the_one_before() {
    let queue = RuntimeCommandQueue::new();
    let mut rig = Rig::on(Arc::clone(&queue), OPTIONS, &[0]);
    queue.record_rumble(&NativeEvent::Rumble {
        controller_number: 0,
        low_frequency: 900,
        high_frequency: 30,
    });
    rig.stream.disconnect(0);
    rig.stream.connect(info(1));
    assert_eq!(rig.stream.rumble(1), MotorLevels::default());
}

#[test]
fn rumble_is_promised_only_by_controllers_that_have_it() {
    assert_eq!(capabilities(true), 0x43);
    assert_eq!(capabilities(false), 0x41);
}

#[test]
fn controller_names_select_the_matching_layout() {
    for (name, expected) in [
        ("Xbox Wireless Controller", TYPE_XBOX),
        ("DualSense Wireless Controller", TYPE_PLAYSTATION),
        ("PS4 Controller", TYPE_PLAYSTATION),
        ("Nintendo Switch Pro Controller", TYPE_NINTENDO),
        ("Generic USB Joystick", TYPE_XBOX),
    ] {
        assert_eq!(controller_type(name), expected, "{name}");
    }
}
