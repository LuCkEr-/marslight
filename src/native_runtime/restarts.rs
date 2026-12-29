//! Which parts of a stream may start again after a panic, and how often.

use std::time::{Duration, Instant};

/// Give up on something that stops this often within the window.
const LIMIT: usize = 3;
const WINDOW: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Restarts {
    stops: Vec<Instant>,
}

impl Restarts {
    /// Counts a stop. False once starting again has stopped being a remedy.
    pub(super) fn allowed(&mut self, now: Instant) -> bool {
        self.stops
            .retain(|at| now.saturating_duration_since(*at) < WINDOW);
        self.stops.push(now);
        self.stops.len() < LIMIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn something_that_stopped_may_start_again_after_a_quiet_period() {
        let mut restarts = Restarts::default();
        let start = Instant::now();
        for (seconds, expected) in [(0, true), (10, true), (31, true), (39, false)] {
            assert_eq!(
                restarts.allowed(start + Duration::from_secs(seconds)),
                expected,
                "after {seconds} s"
            );
        }
    }
}
