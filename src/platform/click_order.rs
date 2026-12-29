//! Keeps a click behind the keys and wheel steps that came before it.
//!
//! A captured mouse sends its events from whoever reads the device, while keys
//! and the wheel wait until the window handles them. With a busy window, a
//! click would overtake the Ctrl key that belongs to it. So the reader also
//! notes when keys move, and a click waits until the window has handled every
//! step that was noted before it.

use super::InputSink;
use crate::input::InputEvent;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// After this long the window hangs, or another program took the key.
const PATIENCE: Duration = Duration::from_millis(250);

/// Input is stamped with milliseconds that wrap after 49 days.
pub(super) fn is_later(time: u32, than: u32) -> bool {
    time.wrapping_sub(than) as i32 > 0
}

/// One key edge or one step of the wheel. Clocks are coarse, so steps with the
/// same time are told apart by counting them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Step {
    time: u32,
    number: u32,
}

impl Step {
    fn is_after(self, other: Self) -> bool {
        if self.time == other.time {
            self.number > other.number
        } else {
            is_later(self.time, other.time)
        }
    }

    fn is_done(self, handled: Option<Self>) -> bool {
        handled.is_some_and(|handled| !self.is_after(handled))
    }

    /// The step after `last`. Two sources may report slightly out of order,
    /// which must not turn the clock back.
    fn following(last: Option<Self>, time: u32) -> Self {
        match last {
            Some(last) if last.time == time => Self {
                time,
                number: last.number.saturating_add(1),
            },
            Some(last) if is_later(last.time, time) => last,
            _ => Self { time, number: 1 },
        }
    }
}

struct Waiting {
    /// What the window has to handle first.
    behind: Step,
    since: Instant,
    event: InputEvent,
}

struct State {
    /// The newest step of the devices, and the newest one that the window has
    /// handled.
    noted: Option<Step>,
    handled: Option<Step>,
    /// A click that has to wait, and all that the mouse did after it.
    waiting: VecDeque<Waiting>,
    send: InputSink,
}

impl State {
    fn send_ready(&mut self) {
        let handled = self.handled;
        while let Some(next) = self
            .waiting
            .pop_front_if(|next| next.behind.is_done(handled))
        {
            (self.send)(next.event);
        }
    }

    fn send_overdue(&mut self) {
        if self
            .waiting
            .front()
            .is_some_and(|first| first.since.elapsed() >= PATIENCE)
        {
            for next in self.waiting.drain(..) {
                (self.send)(next.event);
            }
        }
    }
}

/// Shared by the reader of the mouse and the window.
#[derive(Clone)]
pub(super) struct ClickOrder(Arc<Mutex<State>>);

impl ClickOrder {
    pub fn new(send: InputSink) -> Self {
        Self(Arc::new(Mutex::new(State {
            noted: None,
            handled: None,
            waiting: VecDeque::new(),
            send,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// A device reported a key edge or a wheel step, which reaches the stream
    /// through the window. Leave out repeats of a held key.
    pub fn note_step(&self, time: u32) {
        let mut state = self.lock();
        state.noted = Some(Step::following(state.noted, time));
    }

    /// Sends an event of the mouse, or keeps it until its turn.
    pub fn send(&self, event: InputEvent) {
        let mut state = self.lock();
        state.send_overdue();
        let behind = match (&event, state.waiting.back()) {
            // Motion after a waiting click must not change where it lands.
            (InputEvent::MouseMove { .. }, last) => last.map(|last| last.behind),
            (_, Some(_)) => state.noted,
            (_, None) => state.noted.filter(|noted| !noted.is_done(state.handled)),
        };
        match behind {
            Some(behind) => state.waiting.push_back(Waiting {
                behind,
                since: Instant::now(),
                event,
            }),
            None => (state.send)(event),
        }
    }

    /// The window has passed on the key or wheel step of this time.
    pub fn step_handled(&self, time: u32) {
        let mut state = self.lock();
        state.handled = Some(Step::following(state.handled, time));
        state.send_ready();
    }

    /// The window got its own copy of a click. Whatever came before that has
    /// either been handled or went to another program.
    pub fn click_handled(&self, time: u32) {
        let mut state = self.lock();
        let handled = Step { time, number: 0 };
        if state.handled.is_none_or(|last| handled.is_after(last)) {
            state.handled = Some(handled);
        }
        state.send_ready();
    }

    pub fn send_overdue(&self) {
        self.lock().send_overdue();
    }

    /// The capture is over. A press that left now would stay without a release.
    pub fn discard(&self) {
        self.lock().waiting.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{super::device_motion::tests::recorded, *};
    use crate::input::{ButtonAction::*, MouseButton::*};

    const PRESS: InputEvent = InputEvent::MouseButton {
        button: Left,
        action: Press,
    };
    const RELEASE: InputEvent = InputEvent::MouseButton {
        button: Left,
        action: Release,
    };
    const MOVE: InputEvent = InputEvent::MouseMove {
        delta_x: 1,
        delta_y: 0,
    };

    /// The clicks go into the returned list. A test adds the keys itself.
    fn order() -> (ClickOrder, Arc<Mutex<Vec<InputEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let order = ClickOrder::new(Box::new(move |event| sink.lock().unwrap().push(event)));
        (order, events)
    }

    fn sent(events: &Mutex<Vec<InputEvent>>) -> Vec<InputEvent> {
        std::mem::take(&mut events.lock().unwrap())
    }

    #[test]
    fn a_click_waits_for_the_key_that_was_pressed_before_it() {
        let (order, events) = order();
        order.note_step(100);
        order.send(MOVE);
        order.send(PRESS);
        order.send(MOVE);
        // Only what comes after the click waits with it.
        assert_eq!(sent(&events), [MOVE]);
        order.step_handled(100);
        assert_eq!(sent(&events), [PRESS, MOVE]);
        order.send(RELEASE);
        assert_eq!(sent(&events), [RELEASE]);
    }

    #[test]
    fn a_window_that_keeps_up_never_delays_a_click() {
        let (order, events) = order();
        order.send(PRESS);
        order.note_step(100);
        order.step_handled(100);
        order.send(RELEASE);
        // The window can also be faster than the reader of the device.
        order.step_handled(110);
        order.note_step(110);
        order.send(PRESS);
        assert_eq!(sent(&events), [PRESS, RELEASE, PRESS]);
    }

    #[test]
    fn a_click_leaves_between_the_keys_around_it() {
        let (order, events) = order();
        order.note_step(100);
        order.send(PRESS);
        order.note_step(120);
        order.send(RELEASE);
        order.step_handled(100);
        assert_eq!(sent(&events), [PRESS]);
        order.step_handled(120);
        assert_eq!(sent(&events), [RELEASE]);
    }

    #[test]
    fn keys_within_one_tick_of_the_clock_are_told_apart() {
        let (order, events) = order();
        order.note_step(100);
        order.note_step(100);
        order.send(PRESS);
        order.step_handled(100);
        assert_eq!(sent(&events), []);
        order.step_handled(100);
        assert_eq!(sent(&events), [PRESS]);
    }

    #[test]
    fn a_key_that_another_program_took_does_not_hold_up_the_click() {
        let (order, events) = order();
        order.note_step(100);
        order.send(PRESS);
        order.click_handled(105);
        assert_eq!(sent(&events), [PRESS]);
        // An older copy of a click says nothing about a newer key.
        order.note_step(120);
        order.send(RELEASE);
        order.click_handled(110);
        assert_eq!(sent(&events), []);
        order.click_handled(125);
        assert_eq!(sent(&events), [RELEASE]);
    }

    #[test]
    fn a_window_that_hangs_delays_a_click_only_for_a_moment() {
        let (order, events) = order();
        order.note_step(100);
        order.send(PRESS);
        order.send_overdue();
        assert_eq!(sent(&events), []);
        std::thread::sleep(PATIENCE);
        order.send_overdue();
        assert_eq!(sent(&events), [PRESS]);
        order.send(PRESS);
        std::thread::sleep(PATIENCE);
        // The reader does not need the window to notice.
        order.send(MOVE);
        assert_eq!(sent(&events), [PRESS, MOVE]);
    }

    #[test]
    fn the_order_survives_the_wrap_of_the_clock() {
        let (order, events) = order();
        order.note_step(u32::MAX);
        order.step_handled(u32::MAX);
        order.note_step(5);
        order.send(PRESS);
        assert_eq!(sent(&events), []);
        order.step_handled(5);
        assert_eq!(sent(&events), [PRESS]);
    }

    #[test]
    fn a_late_report_of_an_older_step_changes_nothing() {
        let (order, events) = order();
        order.note_step(120);
        order.note_step(100);
        order.send(PRESS);
        order.step_handled(100);
        assert_eq!(sent(&events), []);
        order.step_handled(120);
        assert_eq!(sent(&events), [PRESS]);
    }

    #[test]
    fn a_click_that_waits_when_the_capture_ends_is_never_sent() {
        let (mut mouse, events) = recorded();
        let order = mouse.order();
        mouse.window_step(100);
        mouse.button(Left, Press);
        drop(mouse);
        order.step_handled(100);
        order.click_handled(200);
        assert_eq!(sent(&events), []);
    }
}
