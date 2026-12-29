//! Pointer control from a controller: sticks become motion, A and B click.

use std::time::{Duration, Instant};

use super::pads::{A, B};
use crate::input::{ButtonAction, ControllerEvent, InputEvent, MouseButton};

/// Holding Start this long, with nothing else touched, switches the mode.
pub(super) const LONG_PRESS: Duration = Duration::from_millis(750);

const STEP: Duration = Duration::from_millis(8);
/// A stalled reader must not turn into a pointer jump.
const LONGEST_STEP: Duration = Duration::from_millis(50);

/// Sticks are sent raw to games, so the mode needs its own dead zone.
const DEAD_ZONE: f32 = 0.15;
/// Pixels per second at full deflection.
const POINTER_SPEED: f32 = 1500.0;
/// Wheel units per second at full deflection. One notch is 120 units.
const SCROLL_SPEED: f32 = 1200.0;

const CLICKS: [(i32, MouseButton); 2] = [(A, MouseButton::Left), (B, MouseButton::Right)];

pub(super) struct PadMouse {
    stepped: Instant,
    motion: Motion,
    held: Vec<MouseButton>,
}

impl PadMouse {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            stepped: now,
            motion: Motion::default(),
            held: Vec::new(),
        }
    }

    pub(super) fn step(
        &mut self,
        pad: &ControllerEvent,
        now: Instant,
    ) -> impl Iterator<Item = InputEvent> + use<> {
        let elapsed = now.saturating_duration_since(self.stepped);
        let mut events = [None, None, None];
        if elapsed >= STEP {
            self.stepped = now;
            events = self.motion.step(
                (pad.left_stick_x, pad.left_stick_y),
                (pad.right_stick_x, pad.right_stick_y),
                elapsed.min(LONGEST_STEP),
            );
        }
        events.into_iter().flatten()
    }

    /// Turn face button changes into clicks. A button already down when the
    /// mode began has no press here, so its release is not sent either.
    pub(super) fn click(&mut self, before: i32, after: i32) -> Vec<InputEvent> {
        let mut events = Vec::new();
        for (flag, button) in CLICKS {
            let action = match (before & flag != 0, after & flag != 0) {
                (false, true) => ButtonAction::Press,
                (true, false) if self.held.contains(&button) => ButtonAction::Release,
                _ => continue,
            };
            self.held.retain(|held| *held != button);
            if action == ButtonAction::Press {
                self.held.push(button);
            }
            events.push(InputEvent::MouseButton { button, action });
        }
        events
    }

    /// Releases owed to the host when the mode ends.
    pub(super) fn release(self) -> impl Iterator<Item = InputEvent> {
        self.held.into_iter().map(|button| InputEvent::MouseButton {
            button,
            action: ButtonAction::Release,
        })
    }
}

pub(super) fn sticks_at_rest(pad: &ControllerEvent) -> bool {
    [
        (pad.left_stick_x, pad.left_stick_y),
        (pad.right_stick_x, pad.right_stick_y),
    ]
    .into_iter()
    .all(|stick| response(stick) == (0.0, 0.0))
}

/// Fractions left over from earlier steps, so slow motion is not rounded away.
#[derive(Default)]
struct Motion {
    pointer: (f32, f32),
    scroll: (f32, f32),
}

impl Motion {
    fn step(
        &mut self,
        left: (i16, i16),
        right: (i16, i16),
        elapsed: Duration,
    ) -> [Option<InputEvent>; 3] {
        let seconds = elapsed.as_secs_f32();
        let (x, y) = response(left);
        // Sticks report up as positive, but the pointer's Y axis points down.
        let delta_x = advance(&mut self.pointer.0, x * POINTER_SPEED * seconds);
        let delta_y = advance(&mut self.pointer.1, -y * POINTER_SPEED * seconds);
        let (x, y) = response(right);
        let across = advance(&mut self.scroll.0, x * SCROLL_SPEED * seconds);
        let up = advance(&mut self.scroll.1, y * SCROLL_SPEED * seconds);
        [
            (delta_x != 0 || delta_y != 0).then_some(InputEvent::MouseMove { delta_x, delta_y }),
            (up != 0).then_some(InputEvent::HighResScroll { amount: up }),
            (across != 0).then_some(InputEvent::HighResHorizontalScroll { amount: across }),
        ]
    }
}

fn advance(remainder: &mut f32, amount: f32) -> i16 {
    let total = *remainder + amount;
    let whole = total.trunc();
    *remainder = total - whole;
    whole as i16
}

/// Stick deflection as a fraction of full speed. The dead zone is radial and
/// the cubic curve leaves room for precise aiming near the center.
fn response((x, y): (i16, i16)) -> (f32, f32) {
    let (x, y) = (f32::from(x) / 32767.0, f32::from(y) / 32767.0);
    let length = x.hypot(y);
    if length <= DEAD_ZONE {
        return (0.0, 0.0);
    }
    let speed = ((length.min(1.0) - DEAD_ZONE) / (1.0 - DEAD_ZONE)).powi(3);
    (x / length * speed, y / length * speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: i16 = i16::MAX;

    /// Pointer and wheel travel over one second, stepped at the given rate.
    fn travel(left: (i16, i16), right: (i16, i16), step_ms: u64) -> (i32, i32, i32, i32) {
        let mut motion = Motion::default();
        let mut total = (0, 0, 0, 0);
        for _ in 0..1000 / step_ms {
            for event in motion
                .step(left, right, Duration::from_millis(step_ms))
                .into_iter()
                .flatten()
            {
                match event {
                    InputEvent::MouseMove { delta_x, delta_y } => {
                        total.0 += i32::from(delta_x);
                        total.1 += i32::from(delta_y);
                    }
                    InputEvent::HighResHorizontalScroll { amount } => total.2 += i32::from(amount),
                    InputEvent::HighResScroll { amount } => total.3 += i32::from(amount),
                    event => panic!("unexpected {event:?}"),
                }
            }
        }
        total
    }

    fn close(actual: i32, expected: i32) {
        assert!(
            (actual - expected).abs() <= 2,
            "{actual} is not near {expected}"
        );
    }

    #[test]
    fn a_held_stick_keeps_moving_in_the_direction_it_points() {
        for (stick, x, y) in [
            ((FULL, 0), 1500, 0),
            ((-FULL, 0), -1500, 0),
            ((0, FULL), 0, -1500),
            ((0, -FULL), 0, 1500),
        ] {
            let (moved_x, moved_y, ..) = travel(stick, (0, 0), 8);
            close(moved_x, x);
            close(moved_y, y);
        }
    }

    #[test]
    fn the_right_stick_scrolls_ten_notches_a_second() {
        let (x, y, across, up) = travel((0, 0), (0, FULL), 8);
        assert_eq!((x, y, across), (0, 0, 0));
        close(up, 1200);
        let (.., across, up) = travel((0, 0), (-FULL, 0), 8);
        close(across, -1200);
        assert_eq!(up, 0);
    }

    #[test]
    fn speed_does_not_depend_on_the_step_rate_or_lose_slow_motion() {
        // About a fifth of a pixel per step at 8 ms.
        let slow = (12_000, 0);
        let (reference, ..) = travel(slow, (0, 0), 50);
        assert!(reference > 10, "{reference}");
        for step_ms in [4, 8, 20] {
            close(travel(slow, (0, 0), step_ms).0, reference);
        }
    }

    #[test]
    fn stick_drift_stays_inside_the_dead_zone() {
        for drift in [(0, 0), (3_000, -3_000), (4_900, 0)] {
            assert_eq!(travel(drift, drift, 8), (0, 0, 0, 0), "{drift:?}");
        }
    }

    #[test]
    fn a_square_gate_corner_is_no_faster_than_a_straight_push() {
        let (x, y, ..) = travel((FULL, FULL), (0, 0), 8);
        close((x * x + y * y).isqrt(), 1500);
    }

    #[test]
    fn a_stalled_reader_does_not_throw_the_pointer() {
        let start = Instant::now();
        let mut mouse = PadMouse::new(start);
        let pad = ControllerEvent {
            left_stick_x: FULL,
            ..super::super::pads::neutral(0, 1)
        };
        let events: Vec<_> = mouse.step(&pad, start + Duration::from_secs(10)).collect();
        assert_eq!(
            events,
            [InputEvent::MouseMove {
                delta_x: 75,
                delta_y: 0
            }]
        );
    }

    #[test]
    fn only_buttons_pressed_in_the_mode_are_released() {
        let button = |button, action| InputEvent::MouseButton { button, action };
        let mut mouse = PadMouse::new(Instant::now());
        // A was already down when the mode began.
        assert!(mouse.click(A, 0).is_empty());
        assert_eq!(
            mouse.click(0, A | B),
            [
                button(MouseButton::Left, ButtonAction::Press),
                button(MouseButton::Right, ButtonAction::Press)
            ]
        );
        assert_eq!(
            mouse.click(A | B, B),
            [button(MouseButton::Left, ButtonAction::Release)]
        );
        assert_eq!(
            mouse.release().collect::<Vec<_>>(),
            [button(MouseButton::Right, ButtonAction::Release)]
        );
    }
}
