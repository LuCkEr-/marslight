//! Motion and buttons on their way from a captured device to the stream.

use super::{InputSink, click_order::ClickOrder};
use crate::input::{ButtonAction, InputEvent, MouseButton};

/// Turns fractional travel into the whole units the protocol carries. What
/// does not fill a unit is kept, so the sum sent equals the sum received.
#[derive(Debug, Default)]
pub struct WholeUnits(f64);

impl WholeUnits {
    pub fn add(&mut self, travel: f64) {
        // A NaN from a broken driver would otherwise stick forever.
        if travel.is_finite() {
            self.0 += travel;
        }
    }

    /// Whole units ready to send. Travel beyond one packet stays for the next.
    pub fn take(&mut self) -> i16 {
        // The cast truncates toward zero and saturates.
        let whole = self.0 as i16;
        self.0 -= f64::from(whole);
        whole
    }
}

/// The far end of a relative capture. Whoever reads the device calls this
/// directly, so events leave in the order the device produced them.
pub(super) struct DeviceMouse {
    x: WholeUnits,
    y: WholeUnits,
    order: ClickOrder,
}

impl DeviceMouse {
    pub fn new(send: InputSink) -> Self {
        Self {
            x: WholeUnits::default(),
            y: WholeUnits::default(),
            order: ClickOrder::new(send),
        }
    }

    /// The part that the window has to keep informed.
    pub fn order(&self) -> ClickOrder {
        self.order.clone()
    }

    /// A key or the wheel moved. The window sends those. Leave out repeats of
    /// a held key.
    pub fn window_step(&self, time: u32) {
        self.order.note_step(time);
    }

    pub fn moved(&mut self, x: f64, y: f64) {
        self.x.add(x);
        self.y.add(y);
        loop {
            let (delta_x, delta_y) = (self.x.take(), self.y.take());
            if (delta_x, delta_y) == (0, 0) {
                return;
            }
            self.order.send(InputEvent::MouseMove { delta_x, delta_y });
        }
    }

    pub fn button(&mut self, button: MouseButton, action: ButtonAction) {
        self.order.send(InputEvent::MouseButton { button, action });
    }
}

impl Drop for DeviceMouse {
    fn drop(&mut self) {
        self.order.discard();
    }
}

/// Tablets, virtual machines and remote desktops report where the pointer is
/// instead of how far it moved.
#[derive(Debug, Default)]
pub(super) struct LastPosition(Option<f64>);

impl LastPosition {
    /// The first report of a device is only a starting point.
    pub fn travel_to(&mut self, position: f64) -> f64 {
        self.0
            .replace(position)
            .map_or(0., |previous| position - previous)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A device mouse whose events can be read back.
    pub fn recorded() -> (DeviceMouse, Arc<Mutex<Vec<InputEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let mouse = DeviceMouse::new(Box::new(move |event| sink.lock().unwrap().push(event)));
        (mouse, events)
    }

    pub fn distance(events: &[InputEvent]) -> (i64, i64) {
        events.iter().fold((0, 0), |(x, y), event| match event {
            InputEvent::MouseMove { delta_x, delta_y } => {
                (x + i64::from(*delta_x), y + i64::from(*delta_y))
            }
            _ => (x, y),
        })
    }

    #[test]
    fn slow_motion_below_one_count_arrives_in_full() {
        let (mut mouse, events) = recorded();
        for _ in 0..4096 {
            mouse.moved(0.25, -0.375);
        }
        assert_eq!(distance(&events.lock().unwrap()), (1024, -1536));
    }

    #[test]
    fn every_prefix_of_a_movement_is_within_one_count_of_the_device() {
        let (mut mouse, events) = recorded();
        let mut moved = 0.;
        // Multiples of 1/256, like Wayland's fixed point, are exact in f64.
        for step in 0..10_000 {
            let delta = f64::from((step * 7919) % 1021 - 510) / 256.;
            mouse.moved(delta, -delta);
            moved += delta;
            let (x, y) = distance(&events.lock().unwrap());
            assert!((moved - x as f64).abs() < 1., "{moved} but sent {x}");
            assert_eq!(y, -x);
        }
    }

    #[test]
    fn a_movement_larger_than_one_packet_is_split_not_cut() {
        let (mut mouse, events) = recorded();
        mouse.moved(100_000., -70_000.5);
        mouse.moved(0., -0.5);
        let events = events.lock().unwrap();
        assert!(events.len() > 2);
        assert_eq!(distance(&events), (100_000, -70_001));
    }

    #[test]
    fn an_invalid_delta_does_not_stop_later_motion() {
        let (mut mouse, events) = recorded();
        mouse.moved(f64::NAN, f64::INFINITY);
        mouse.moved(3., 4.);
        assert_eq!(distance(&events.lock().unwrap()), (3, 4));
    }

    #[test]
    fn motion_before_a_click_is_sent_before_that_click() {
        let (mut mouse, events) = recorded();
        mouse.moved(2., 0.);
        mouse.button(MouseButton::Left, ButtonAction::Press);
        mouse.moved(5., 0.);
        assert!(matches!(
            events.lock().unwrap()[..],
            [
                InputEvent::MouseMove { delta_x: 2, .. },
                InputEvent::MouseButton { .. },
                InputEvent::MouseMove { delta_x: 5, .. }
            ]
        ));
    }

    #[test]
    fn a_position_only_moves_the_pointer_once_there_is_an_earlier_one() {
        let mut axis = LastPosition::default();
        let travel = [30_000., 30_010., 29_990.].map(|at| axis.travel_to(at));
        assert_eq!(travel, [0., 10., -20.]);
    }
}
