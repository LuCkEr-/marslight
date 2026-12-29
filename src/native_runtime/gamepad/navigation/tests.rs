use std::collections::HashMap;

use super::{NavKey::*, *};

/// Controllers with a clock the test moves by hand. Both are at rest and long
/// connected unless the test says otherwise.
struct Rig {
    navigator: Navigator,
    held: Vec<(usize, Button)>,
    sticks: HashMap<usize, (f32, f32)>,
    now: Instant,
    steps: Vec<NavKey>,
}

impl Rig {
    fn new() -> Self {
        Self::holding(&[], (0., 0.))
    }

    /// The pages begin to listen while the first controller is in use.
    fn holding(buttons: &[Button], stick: (f32, f32)) -> Self {
        let now = Instant::now();
        let mut rig = Self {
            navigator: Navigator::new(now, false, []),
            held: buttons.iter().map(|button| (0, *button)).collect(),
            sticks: HashMap::from([(0, stick)]),
            now,
            steps: Vec::new(),
        };
        rig.navigator = Navigator::new(now, false, [rig.reading(0), rig.reading(1)]);
        rig
    }

    fn reading(&self, id: usize) -> Reading {
        Reading {
            id,
            stick: self.sticks.get(&id).copied().unwrap_or_default(),
            buttons_up: self.held.iter().all(|(pad, _)| *pad != id),
        }
    }

    fn feed(&mut self, id: usize, input: PadInput) {
        let reading = self.reading(id);
        let step = self.navigator.input(input, reading, self.now);
        self.steps.extend(step);
    }

    fn press_on(&mut self, id: usize, button: Button) {
        self.held.push((id, button));
        self.feed(id, PadInput::Button(button, true));
    }

    fn release_on(&mut self, id: usize, button: Button) {
        self.held.retain(|held| *held != (id, button));
        self.feed(id, PadInput::Button(button, false));
    }

    fn press(&mut self, button: Button) {
        self.press_on(0, button);
    }

    fn release(&mut self, button: Button) {
        self.release_on(0, button);
    }

    /// The two axes of a stick arrive one after the other.
    fn push(&mut self, (x, y): (f32, f32)) {
        self.sticks.entry(0).or_default().0 = x;
        self.feed(0, PadInput::Axis(Axis::LeftStickX, x));
        self.sticks.entry(0).or_default().1 = y;
        self.feed(0, PadInput::Axis(Axis::LeftStickY, y));
    }

    fn wait(&mut self, milliseconds: u64) {
        self.now += Duration::from_millis(milliseconds);
        self.steps.extend(self.navigator.repeat(self.now));
    }

    fn steps(&mut self) -> Vec<NavKey> {
        std::mem::take(&mut self.steps)
    }
}

#[test]
fn every_button_steps_once_and_only_directions_repeat() {
    for (button, swapped, step, repeats) in [
        (Button::DPadUp, false, Some(Up), true),
        (Button::DPadDown, false, Some(Down), true),
        (Button::DPadLeft, false, Some(Left), true),
        (Button::DPadRight, false, Some(Right), true),
        (Button::South, false, Some(Activate), false),
        (Button::East, false, Some(Back), false),
        (Button::South, true, Some(Back), false),
        (Button::East, true, Some(Activate), false),
        (Button::LeftTrigger, false, Some(PreviousTab), false),
        (Button::RightTrigger, false, Some(NextTab), false),
        (Button::North, false, None, false),
        (Button::West, true, None, false),
        (Button::Start, false, None, false),
        (Button::RightTrigger2, false, None, false),
    ] {
        let mut rig = Rig::new();
        rig.navigator.swap_face_buttons = swapped;
        rig.press(button);
        assert_eq!(rig.steps(), Vec::from_iter(step), "{button:?}");
        rig.wait(1000);
        assert_eq!(rig.steps().len(), usize::from(repeats), "{button:?}");
        rig.release(button);
        rig.wait(1000);
        assert_eq!(rig.steps(), [], "{button:?}");
    }
}

#[test]
fn a_held_direction_repeats_after_a_delay_at_a_steady_rate() {
    let mut rig = Rig::new();
    rig.press(Button::DPadDown);
    let mut times = Vec::new();
    for elapsed in (10..=720).step_by(10) {
        rig.steps();
        rig.wait(10);
        if !rig.steps().is_empty() {
            times.push(elapsed);
        }
    }
    assert_eq!(times, [400, 500, 600, 700]);
    // A reader that slept through several repeats does not make up for them.
    rig.wait(5000);
    rig.wait(10);
    assert_eq!(rig.steps(), [Down]);
}

#[test]
fn a_newer_press_ends_the_repeat_before_it() {
    let mut rig = Rig::new();
    rig.press(Button::DPadDown);
    rig.press(Button::DPadRight);
    rig.wait(400);
    assert_eq!(rig.steps(), [Down, Right, Right]);
    rig.release(Button::DPadRight);
    rig.wait(1000);
    assert_eq!(rig.steps(), []);
    // A page that opens with this press does not scroll by itself.
    rig.release(Button::DPadDown);
    rig.press(Button::DPadDown);
    rig.press(Button::South);
    rig.wait(1000);
    assert_eq!(rig.steps(), [Down, Activate]);
}

#[test]
fn the_stick_steps_once_for_each_push() {
    type Case<'a> = (&'a [(f32, f32)], &'a [NavKey]);
    let cases: [Case; 9] = [
        (&[(0., 1.)], &[Up]),
        (&[(0., -1.)], &[Down]),
        (&[(-1., 0.)], &[Left]),
        (&[(1., 0.)], &[Right]),
        // Too little to mean anything.
        (&[(0.2, -0.2), (0.6, 0.), (0., 0.59)], &[]),
        // Trembling around either limit is still the same push.
        (&[(0., -0.7), (0., -0.5), (0., -0.7), (0., -0.41)], &[Down]),
        (&[(0., -0.7), (0., -0.4), (0., -0.7)], &[Down, Down]),
        // A push that is not quite straight keeps its direction.
        (&[(0.1, -0.8), (0.75, -0.7)], &[Down]),
        // Rolling around the edge steps without a stop in the middle.
        (&[(0., -1.), (0.95, -0.3), (0., 1.)], &[Down, Right, Up]),
    ];
    for (positions, steps) in cases {
        let mut rig = Rig::new();
        for position in positions {
            rig.push(*position);
        }
        assert_eq!(rig.steps(), steps, "{positions:?}");
    }
}

#[test]
fn a_pushed_stick_repeats_until_it_is_let_go() {
    let mut rig = Rig::new();
    rig.push((0., -0.9));
    rig.wait(400);
    // Movement within the push must not restart the delay.
    rig.push((0.1, -1.));
    rig.wait(100);
    assert_eq!(rig.steps(), [Down, Down, Down]);
    rig.push((0., 0.));
    rig.wait(1000);
    assert_eq!(rig.steps(), []);
}

#[test]
fn what_was_held_when_the_page_appeared_has_to_be_let_go_first() {
    let leave = [
        Button::Start,
        Button::Select,
        Button::LeftTrigger,
        Button::RightTrigger,
    ];
    let cases: [&[Button]; 5] = [
        &leave,
        &[Button::South],
        &[Button::DPadDown],
        // Buttons without a meaning on a page count as well.
        &[Button::RightTrigger2],
        &[Button::North, Button::East],
    ];
    for held in cases {
        let mut rig = Rig::holding(held, (0., 0.));
        rig.wait(1000);
        // Playing on after the game is gone does nothing here.
        let other = [Button::South, Button::DPadUp]
            .into_iter()
            .find(|button| !held.contains(button))
            .unwrap();
        rig.press(other);
        rig.wait(1000);
        for button in held {
            rig.release(*button);
        }
        rig.wait(1000);
        rig.release(other);
        assert_eq!(rig.steps(), [], "{held:?}");
        rig.press(Button::South);
        assert_eq!(rig.steps(), [Activate], "{held:?}");
    }

    let mut rig = Rig::holding(&[], (0., 1.));
    rig.press(Button::South);
    rig.release(Button::South);
    rig.push((0., 0.5));
    rig.push((0., 0.9));
    assert_eq!(rig.steps(), []);
    rig.push((0., 0.));
    rig.push((0., 0.9));
    assert_eq!(rig.steps(), [Up]);
}

#[test]
fn a_held_button_that_is_reported_late_does_not_count() {
    let mut rig = Rig::new();
    rig.navigator.since += SETTLE;
    rig.wait(100);
    rig.press(Button::South);
    rig.wait(100);
    // Still the same grip on the controller.
    rig.press(Button::DPadDown);
    rig.release(Button::DPadDown);
    rig.release(Button::South);
    assert_eq!(rig.steps(), []);
    rig.press(Button::South);
    assert_eq!(rig.steps(), [Activate]);
}

#[test]
fn a_controller_that_shows_up_twice_steps_once() {
    let mut rig = Rig::new();
    for id in [0, 1] {
        rig.press_on(id, Button::DPadDown);
    }
    rig.release_on(0, Button::DPadDown);
    rig.wait(400);
    rig.release_on(1, Button::DPadDown);
    rig.wait(1000);
    assert_eq!(rig.steps(), [Down, Down]);
}

#[test]
fn a_controller_with_a_stuck_button_does_not_block_another() {
    let mut rig = Rig::holding(&[Button::Start], (0., 0.));
    rig.press_on(0, Button::South);
    assert_eq!(rig.steps(), []);
    rig.press_on(1, Button::South);
    assert_eq!(rig.steps(), [Activate]);
}

#[test]
fn repeats_wait_for_a_page_that_is_slow_to_draw() {
    let (sender, keys) = smol::channel::bounded(QUEUE);
    let mut pages = Pages::new(sender, false);
    let mut rig = Rig::new();
    rig.press(Button::DPadDown);
    pages.navigator = Some(rig.navigator);
    for tick in 4..40 {
        pages.tick(rig.now + Duration::from_millis(tick * 100));
    }
    assert_eq!(keys.try_recv(), Ok(Down));
    assert!(keys.is_empty());
    drop(keys);
    assert!(!pages.open());
}

#[test]
fn the_reader_sleeps_until_the_next_repeat_and_no_longer_than_usual() {
    let idle = Duration::from_millis(100);
    let mut pages = Pages::new(smol::channel::bounded(QUEUE).0, false);
    let mut rig = Rig::new();
    assert_eq!(pages.wait(rig.now, idle), idle);
    rig.press(Button::DPadDown);
    let now = rig.now;
    pages.navigator = Some(rig.navigator);
    for (elapsed, wait) in [(0, 100), (350, 50), (400, 0), (900, 0)] {
        let wait = Duration::from_millis(wait);
        assert_eq!(pages.wait(now + Duration::from_millis(elapsed), idle), wait);
    }
}

#[test]
fn only_the_newest_window_gets_the_controllers() {
    let first = navigation_keys(false);
    let second = navigation_keys(true);
    // Without controller support in this system both end at once.
    if super::super::count_gamepads()
        .recv_timeout(Duration::from_secs(5))
        .is_ok()
    {
        assert!(first.is_closed());
        assert!(!second.is_closed());
    }
}
