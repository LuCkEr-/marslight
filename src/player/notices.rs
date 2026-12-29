//! Messages over a running stream. A hint answers something the user just did
//! and leaves on its own. Everything else is a state, mostly a failure, and
//! stays until it is over or dismissed.

use crate::players::BRIEF;
use std::time::{Duration, Instant};

/// Distinct messages remembered per stream. Decoder errors can contain
/// changing numbers, and a broken stream must not fill the log with them.
const MAX_REPORTS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    Audio,
    Video,
    Network,
    Typing,
    /// How to capture the mouse, or why it is not captured.
    Capture,
    Hint,
}

impl Source {
    fn is_hint(self) -> bool {
        matches!(self, Self::Capture | Self::Hint)
    }

    /// The stream does not react as long as this lasts. Even in full screen
    /// nothing is more important than why.
    fn holds_up(self) -> bool {
        matches!(self, Self::Video | Self::Typing)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Notice {
    pub source: Source,
    pub text: String,
    /// How long someone could read it.
    shown: Duration,
    dismissed: bool,
}

impl Notice {
    pub fn can_dismiss(&self) -> bool {
        !self.source.is_hint()
    }

    fn is_recent(&self) -> bool {
        self.shown < BRIEF
    }
}

const POINTER_HIDDEN: &str =
    "Local pointer hidden over the video. Ctrl + Alt + Shift + C shows it.";

#[derive(Default)]
pub(super) struct PlayerNotices {
    items: Vec<Notice>,
    /// The last time that the stream was on screen, if it still was then.
    seen: Option<Instant>,
    reported: Vec<String>,
}

impl PlayerNotices {
    /// Repeating a hint keeps it up. Returns whether it is new.
    pub fn hint(&mut self, source: Source, text: &str) -> bool {
        let repeated = self
            .items
            .iter_mut()
            .find(|notice| notice.source == source && notice.text == text);
        if let Some(notice) = repeated {
            notice.shown = Duration::ZERO;
            return false;
        }
        self.set(source, Some(text));
        true
    }

    /// Say how to get a hidden local pointer back, until it is back.
    pub fn local_pointer(&mut self, hidden: bool) {
        self.set(Source::Hint, hidden.then_some(POINTER_HIDDEN));
    }

    /// Follow the current state of one source. The time and a dismissal
    /// belong to the message, so an unchanged state keeps both.
    pub fn set(&mut self, source: Source, text: Option<&str>) {
        let current = self.items.iter().find(|notice| notice.source == source);
        if current.map(|notice| notice.text.as_str()) == text {
            return;
        }
        self.items.retain(|notice| notice.source != source);
        if let Some(text) = text {
            self.items.push(Notice {
                source,
                text: text.to_owned(),
                shown: Duration::ZERO,
                dismissed: false,
            });
            self.items.sort_by_key(|notice| notice.source);
        }
    }

    /// Call often, also while the stream is not on screen. Nobody can read a
    /// message then, so its time stands still. Returns whether the visible
    /// messages changed with time.
    pub fn tick(&mut self, now: Instant, on_screen: bool) -> bool {
        let passed = self.seen.map_or(Duration::ZERO, |seen| now - seen);
        self.seen = on_screen.then_some(now);
        let mut changed = false;
        for notice in &mut self.items {
            let recent = notice.is_recent();
            notice.shown = notice.shown.saturating_add(passed);
            changed |= recent != notice.is_recent();
        }
        self.items
            .retain(|notice| notice.is_recent() || !notice.source.is_hint());
        changed
    }

    /// Whether the time of the messages passes.
    #[cfg(all(test, target_os = "linux"))]
    pub fn are_read(&self) -> bool {
        self.seen.is_some()
    }

    pub fn dismiss(&mut self, source: Source) {
        if let Some(notice) = self.items.iter_mut().find(|item| item.source == source) {
            notice.dismissed = true;
        }
    }

    pub fn visible(&self, fullscreen: bool) -> impl Iterator<Item = &Notice> {
        self.items.iter().filter(move |notice| {
            !notice.dismissed && (!fullscreen || notice.is_recent() || notice.source.holds_up())
        })
    }

    /// Whether `message` is new for this stream. Some host requests repeat
    /// many times a second and deserve one line in the log.
    pub fn first_report(&mut self, message: &str) -> bool {
        let first = self.reported.len() < MAX_REPORTS
            && !self.reported.iter().any(|known| known == message);
        if first {
            self.reported.push(message.to_owned());
        }
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(notices: &PlayerNotices, fullscreen: bool) -> Vec<&str> {
        notices
            .visible(fullscreen)
            .map(|notice| notice.text.as_str())
            .collect()
    }

    /// Lets time pass in front of the stream, or away from it.
    fn wait(notices: &mut PlayerNotices, time: Duration, on_screen: bool) -> bool {
        let start = notices.seen.unwrap_or_else(Instant::now);
        let began = notices.tick(start, on_screen);
        notices.tick(start + time, on_screen) || began
    }

    #[test]
    fn hints_leave_after_a_moment_and_repeats_keep_them_up() {
        let mut notices = PlayerNotices::default();
        assert!(notices.hint(Source::Hint, "Move the pointer"));
        assert!(!wait(&mut notices, BRIEF / 2, true));
        assert!(!notices.hint(Source::Hint, "Move the pointer"));
        assert!(!wait(&mut notices, BRIEF / 2, true));
        assert_eq!(texts(&notices, false), ["Move the pointer"]);
        assert!(wait(&mut notices, BRIEF / 2, true));
        assert!(texts(&notices, false).is_empty());
        assert!(!wait(&mut notices, BRIEF, true));
        // A different hint replaces the previous one at once.
        notices.hint(Source::Hint, "First");
        notices.hint(Source::Hint, "Second");
        assert_eq!(texts(&notices, false), ["Second"]);
    }

    #[test]
    fn a_message_waits_for_someone_who_can_read_it() {
        let mut notices = PlayerNotices::default();
        let both = ["Audio unavailable", "The rest was not typed"];
        notices.hint(Source::Hint, both[1]);
        notices.set(Source::Audio, Some(both[0]));
        assert!(!wait(&mut notices, BRIEF * 10, false));
        assert_eq!(texts(&notices, true), both);
        // A look that was too short does not count as read.
        assert!(!wait(&mut notices, BRIEF / 2, true));
        assert!(!wait(&mut notices, BRIEF * 10, false));
        assert_eq!(texts(&notices, true), both);
        assert!(wait(&mut notices, BRIEF, true));
        assert!(texts(&notices, true).is_empty());
        assert_eq!(texts(&notices, false), both[..1]);
    }

    #[test]
    fn a_hint_about_the_mouse_leaves_the_other_messages_alone() {
        let mut notices = PlayerNotices::default();
        notices.hint(Source::Hint, "The rest was not typed");
        notices.hint(Source::Capture, "Move the pointer");
        assert_eq!(
            texts(&notices, true),
            ["Move the pointer", "The rest was not typed"]
        );
        notices.set(Source::Capture, None);
        assert_eq!(texts(&notices, true), ["The rest was not typed"]);
        assert!(!notices.visible(true).any(Notice::can_dismiss));
    }

    #[test]
    fn showing_the_local_pointer_again_removes_the_hint_that_it_is_hidden() {
        let mut notices = PlayerNotices::default();
        notices.local_pointer(true);
        assert_eq!(texts(&notices, true), [POINTER_HIDDEN]);
        wait(&mut notices, BRIEF / 2, true);
        notices.local_pointer(false);
        assert!(texts(&notices, true).is_empty());
        // Hiding it once more explains it for the full time.
        notices.local_pointer(true);
        assert!(!wait(&mut notices, BRIEF / 2, true));
        assert_eq!(texts(&notices, true), [POINTER_HIDDEN]);
    }

    #[test]
    fn failures_stay_in_a_window_but_only_briefly_cover_a_full_screen() {
        let mut notices = PlayerNotices::default();
        notices.set(Source::Network, Some("Slow connection"));
        notices.set(Source::Audio, Some("Audio unavailable"));
        let both = ["Audio unavailable", "Slow connection"];
        assert_eq!(texts(&notices, true), both);
        for time in [BRIEF, BRIEF * 100] {
            // An unchanged state must not restart the time.
            notices.set(Source::Audio, Some("Audio unavailable"));
            wait(&mut notices, time, true);
            assert_eq!(texts(&notices, false), both);
            assert!(texts(&notices, true).is_empty());
        }
        notices.set(Source::Audio, None);
        assert_eq!(texts(&notices, false), ["Slow connection"]);
    }

    #[test]
    fn full_screen_says_why_the_stream_does_not_react_until_it_does() {
        let mut notices = PlayerNotices::default();
        notices.set(Source::Typing, Some("Keys and clicks wait"));
        notices.set(Source::Video, Some("The video stopped"));
        wait(&mut notices, BRIEF * 4, true);
        for fullscreen in [true, false] {
            assert_eq!(
                texts(&notices, fullscreen),
                ["The video stopped", "Keys and clicks wait"]
            );
        }
        notices.set(Source::Typing, None);
        notices.set(Source::Video, None);
        assert!(texts(&notices, true).is_empty());
    }

    #[test]
    fn a_dismissed_failure_returns_only_when_it_happens_again() {
        let mut notices = PlayerNotices::default();
        notices.set(Source::Audio, Some("Audio unavailable"));
        assert!(notices.visible(false).all(Notice::can_dismiss));
        notices.dismiss(Source::Audio);
        notices.set(Source::Audio, Some("Audio unavailable"));
        assert!(texts(&notices, false).is_empty());
        notices.set(Source::Audio, None);
        notices.set(Source::Audio, Some("Audio unavailable"));
        assert_eq!(texts(&notices, false), ["Audio unavailable"]);
    }

    #[test]
    fn repeated_host_requests_are_reported_once_per_stream() {
        let mut notices = PlayerNotices::default();
        assert!(notices.first_report("Controller 0 has no LED"));
        assert!(!notices.first_report("Controller 0 has no LED"));
        assert!(notices.first_report("Controller 1 has no LED"));
        assert!(PlayerNotices::default().first_report("Controller 0 has no LED"));
        let logged = (0..1_000)
            .filter(|frame| notices.first_report(&format!("Frame {frame} is damaged")))
            .count();
        assert_eq!(logged, MAX_REPORTS - 2);
    }
}
