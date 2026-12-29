//! Hold the playback queue at the depth this network needs, and no deeper.
//!
//! The figure that matters is the margin: what is still queued right after
//! a device callback. Its low point over a while is audio that no late
//! packet ever needed, so it is pure delay and can go. A stall leaves such
//! an excess behind, and so does a host whose sound clock runs fast. A slow
//! host clock eats the margin instead, and it is topped up before it runs
//! out. All lengths are in frames at the device rate.

/// Wait this long for a calmer network before dropping an excess.
const CALM_SECONDS: usize = 2;
/// A shortage this soon after a trim counts against that trim. The queue
/// then stays as deep as it is for this long, to learn how deep the margin
/// falls from time to time. Otherwise a stall that repeats every few seconds
/// would gap every time.
const WARY_SECONDS: usize = 60;
/// How poor a match a trim accepts at first.
const TOLERANCE: f32 = 0.05;

/// Two milliseconds. A shorter cut would need several joins to matter.
pub(super) fn shortest_splice(rate: usize) -> usize {
    rate.div_ceil(500)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    None,
    /// Drop about this many frames, in one or several splices.
    Shorten(usize),
    Lengthen,
}

pub(super) struct Latency {
    rate: usize,
    /// Smallest margin since `watched` frames ago.
    least: usize,
    watched: usize,
    /// The range of `least` over the last calm periods, and their number.
    lowest: usize,
    highest: usize,
    periods: usize,
    /// How far the margin fell below its usual low point in the last minute.
    /// A trim leaves that much in place. None while a mistake is recent.
    reserve: Option<usize>,
    /// Frames still to drop.
    excess: usize,
    short: bool,
    /// Frames dropped lately, and the time since the last of them.
    trimmed: usize,
    since_trim: usize,
    /// Frames the device asked for in vain since the queue ran dry.
    missing: usize,
    /// Frames until the next splice may follow the last one.
    rest: usize,
    tolerance: f32,
}

impl Latency {
    pub(super) fn new(rate: u32) -> Self {
        let rate = rate as usize;
        Self {
            rate,
            least: usize::MAX,
            watched: 0,
            lowest: usize::MAX,
            highest: 0,
            periods: 0,
            reserve: Some(0),
            excess: 0,
            short: false,
            trimmed: 0,
            since_trim: WARY_SECONDS * rate,
            missing: 0,
            rest: 0,
            tolerance: TOLERANCE,
        }
    }

    /// Forget the current margin after a gap, a mute or a hard cut, but not
    /// what the network has taught us.
    pub(super) fn restart(&mut self) {
        self.watch_anew();
        self.excess = 0;
        self.short = false;
        self.missing = 0;
    }

    fn watch_anew(&mut self) {
        self.least = usize::MAX;
        self.watched = 0;
        self.lowest = usize::MAX;
        self.highest = 0;
        self.periods = 0;
    }

    pub(super) fn starved(&mut self, frames: usize) {
        self.missing += frames;
        self.since_trim = self.since_trim.saturating_add(frames);
    }

    /// Playback resumes after a gap. Audio comes in packets and goes in
    /// callbacks, so the gap can seem longer than it had to be by `grain`.
    pub(super) fn refilled(&mut self, grain: usize) {
        // A much longer gap would have happened without the trim as well.
        if self.missing <= self.trimmed + grain {
            self.blame_recent_trim();
        }
        self.restart();
    }

    fn blame_recent_trim(&mut self) {
        if self.since_trim < WARY_SECONDS * self.rate {
            self.reserve = None;
        }
    }

    /// Record a callback that played `frames` and left `margin` queued.
    pub(super) fn played(&mut self, frames: usize, margin: usize, packet: usize) {
        if self.short {
            // It was close, but the queue did not run dry.
            self.blame_recent_trim();
        }
        self.since_trim = self.since_trim.saturating_add(frames);
        self.rest = self.rest.saturating_sub(frames);
        // Audio arrives in whole packets. As the clocks slide past each
        // other, the margin falls by one packet at once.
        self.short = margin < packet;
        let keep = 2 * packet;
        self.excess = self.excess.min(margin.saturating_sub(keep));
        self.least = self.least.min(margin);
        self.watched += frames;
        if self.watched >= CALM_SECONDS * self.rate {
            self.calm_period_over(keep, packet);
        }
    }

    fn calm_period_over(&mut self, keep: usize, packet: usize) {
        let least = self.least;
        self.least = usize::MAX;
        self.watched = 0;
        self.lowest = self.lowest.min(least);
        self.highest = self.highest.max(least);
        self.periods += 1;
        if self.periods == WARY_SECONDS / CALM_SECONDS {
            // What a trimmed queue survives needs no reserve.
            let dip = self.highest - self.lowest;
            self.reserve = Some(if dip > packet { dip } else { 0 });
            self.watch_anew();
        }
        // Another packet of slack keeps trims and top-ups apart.
        if let Some(reserve) = self.reserve
            && least >= keep + reserve + packet
        {
            self.excess = least - keep - reserve;
            self.tolerance = TOLERANCE;
        }
    }

    pub(super) fn wanted(&self) -> Change {
        if self.rest > 0 {
            Change::None
        } else if self.short {
            Change::Lengthen
        } else if self.excess > 0 {
            Change::Shorten(self.excess)
        } else {
            Change::None
        }
    }

    /// Prefer a clean join, but settle for less as time passes.
    pub(super) fn accepts(&mut self, mismatch: f32) -> bool {
        let accepted = mismatch <= self.tolerance;
        self.tolerance *= 1.1;
        accepted
    }

    pub(super) fn shortened(&mut self, frames: usize) {
        self.excess = self.excess.saturating_sub(frames);
        if self.excess < shortest_splice(self.rate) {
            self.excess = 0;
        }
        if self.since_trim >= WARY_SECONDS * self.rate {
            self.trimmed = 0;
        }
        self.trimmed += frames;
        self.since_trim = 0;
        self.spliced();
    }

    pub(super) fn lengthened(&mut self) {
        self.spliced();
    }

    fn spliced(&mut self) {
        self.rest = self.rate / 10;
        self.tolerance = TOLERANCE;
        self.watch_anew();
    }
}
