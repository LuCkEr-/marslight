//! One reader serves the controllers of every stream. A change of ownership
//! invalidates both queued input and events still in flight on the reader.
use super::{NativeRuntimeCommand, RuntimeCommandQueue};
use std::time::SystemTime;

#[derive(Clone, Copy)]
pub(super) struct GamepadFocus {
    preference: bool,
    allowed: bool,
    since: Option<SystemTime>,
    revision: u64,
}

impl GamepadFocus {
    pub(super) fn new(active: bool, preference: bool) -> Self {
        Self {
            preference,
            allowed: active,
            since: active.then_some(SystemTime::UNIX_EPOCH),
            revision: 0,
        }
    }

    /// Return true only if this player just lost the controller.
    pub(super) fn update(&mut self, active: bool, allowed: Option<bool>) -> bool {
        if let Some(allowed) = allowed {
            self.allowed = allowed;
        }
        let enabled = active || (self.preference && self.allowed);
        if enabled == self.since.is_some() {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        self.since = enabled.then(SystemTime::now);
        !enabled
    }
}

pub(super) struct GamepadSender<'a> {
    queue: &'a RuntimeCommandQueue,
    focus: GamepadFocus,
}

impl RuntimeCommandQueue {
    pub(super) fn gamepad_sender(&self) -> GamepadSender<'_> {
        GamepadSender {
            queue: self,
            focus: *self.gamepad_focus.lock().expect("gamepad focus"),
        }
    }
}

impl GamepadSender<'_> {
    pub(super) fn enabled(&self) -> bool {
        self.focus.since.is_some()
    }

    pub(super) fn revision(&self) -> u64 {
        self.focus.revision
    }

    /// Whether an event of this time came after the player got the controller.
    /// Events carry the time of day. If the focus began in the future, the
    /// clock was set back, and waiting for it would block the controller.
    pub(super) fn accepts(&self, time: SystemTime) -> bool {
        self.focus
            .since
            .is_some_and(|since| time >= since || since > SystemTime::now())
    }

    pub(super) fn send(&self, command: NativeRuntimeCommand) -> bool {
        // Commit under the same lock as focus changes. No hardware calls
        // run while it is held. A revoke either cancels this queued event
        // or happens first and rejects the stale producer here.
        let current = self.queue.gamepad_focus.lock().expect("gamepad focus");
        self.enabled() && self.revision() == current.revision && self.queue.push(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_controller_works_on_after_the_clock_is_set_back() {
        let queue = RuntimeCommandQueue::new();
        let accepts = |since, time| {
            let mut focus = GamepadFocus::new(true, false);
            focus.since = Some(since);
            let sender = GamepadSender {
                queue: &queue,
                focus,
            };
            sender.accepts(time)
        };
        let now = SystemTime::now();
        let hour = Duration::from_secs(3600);
        assert!(accepts(now + hour, now));
        // With a sound clock, input from before the focus stays out.
        assert!(!accepts(now - hour, now - 2 * hour));
        assert!(accepts(now - hour, now));
    }
}
