//! Brings the problems that GPUI and its Linux renderer report into the log.
//!
//! They go to the `log` crate and to nobody else, so without this a window that
//! stays black leaves no trace. A renderer can report the same problem for
//! every frame, from the thread that draws. Such a flood costs next to nothing
//! and cannot push the rest out of the file.

use log::{Level, Metadata, Record};
use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Anything below a warning is of no use to a reader of the log.
const LEAST: Level = Level::Warn;
/// How often the same message is written.
const REPEATS: u32 = 3;
/// How many different messages from one place in the source are written. Some
/// name a number that is always different.
const PER_PLACE: u32 = 100;

static TOOLKIT: Toolkit = Toolkit {
    counts: Mutex::new(BTreeMap::new()),
};

pub(super) fn listen() {
    if log::set_logger(&TOOLKIT).is_ok() {
        log::set_max_level(LEAST.to_level_filter());
    }
}

struct Toolkit {
    /// How many texts came from each place and how often each text was seen,
    /// by their hashes.
    counts: Mutex<BTreeMap<u64, u32>>,
}

impl log::Log for Toolkit {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= LEAST
    }

    fn log(&self, record: &Record<'_>) {
        if let Some(line) = self.line(record) {
            crate::log!("{line}");
        }
    }

    fn flush(&self) {}
}

impl Toolkit {
    fn line(&self, record: &Record<'_>) -> Option<String> {
        // GPUI passes the errors it ignores to the logger directly, so the
        // maximum level does not stop those that are only for information.
        if record.level() > LEAST || !is_from_toolkit(record) {
            return None;
        }
        let place = hash(&(record.file(), record.line()));
        if self.counts().get(&place) >= Some(&PER_PLACE) {
            return None;
        }
        let text = record.args().to_string();
        let times = self.count(hash(&(place, &text)));
        // Repeats do not count for the place. An error in every frame must not
        // hide the next one.
        let last = times == 1 && self.count(place) == PER_PLACE;
        let end = match times {
            _ if last => " (later messages from here are left out)",
            ..REPEATS => "",
            REPEATS => " (not reported again)",
            _ => return None,
        };
        let file = in_crate(record.file().unwrap_or(record.target()));
        let line = record.line().unwrap_or_default();
        Some(format!("{file}:{line}: {text}{end}"))
    }

    /// Returns how often this was seen, this time included.
    fn count(&self, what: u64) -> u32 {
        let mut counts = self.counts();
        let count = counts.entry(what).or_default();
        *count = count.saturating_add(1);
        *count
    }

    fn counts(&self) -> MutexGuard<'_, BTreeMap<u64, u32>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn hash(what: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    what.hash(&mut hasher);
    hasher.finish()
}

/// Other crates report what they cannot do as well. Marslight asks them itself
/// and knows what the user may see of it. An error that GPUI ignores comes
/// without a target, because its sources are not where that code expects them.
fn is_from_toolkit(record: &Record<'_>) -> bool {
    let target = record.target();
    target == "gpui"
        || target.starts_with("gpui::")
        || target.starts_with("blade_")
        || (target.is_empty()
            && record
                .file()
                .is_some_and(|file| file.contains("gpui-0.2.2")))
}

/// The path from the folder of the crate on. What comes before it belongs to
/// the computer that built the program.
fn in_crate(file: &str) -> String {
    let file = file.replace('\\', "/");
    let sources = file.rfind("/src/").unwrap_or_default();
    let start = file[..sources].rfind('/').map_or(0, |slash| slash + 1);
    file[start..].into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: &str = "/home/me/marslight/vendor/gpui-0.2.2/src/window.rs";

    fn toolkit() -> Toolkit {
        Toolkit {
            counts: Mutex::default(),
        }
    }

    fn report(toolkit: &Toolkit, level: Level, target: &str, file: &str, text: &str) -> String {
        let line = toolkit.line(
            &Record::builder()
                .level(level)
                .target(target)
                .file(Some(file))
                .line(Some(7))
                .args(format_args!("{text}"))
                .build(),
        );
        line.unwrap_or_default()
    }

    #[test]
    fn only_problems_of_the_toolkit_are_written_with_their_place() {
        const BLADE: &str =
            "/home/me/.cargo/registry/src/index/blade-graphics-0.6.0/src/hal/mod.rs";
        for (level, target, file, expected) in [
            (
                Level::Error,
                "gpui::window",
                WINDOW,
                "gpui-0.2.2/src/window.rs:7: lost",
            ),
            // What `.log_err()` makes of an error in the vendored copy.
            (Level::Error, "", WINDOW, "gpui-0.2.2/src/window.rs:7: lost"),
            (
                Level::Warn,
                "",
                r"C:\me\vendor\gpui-0.2.2\src\platform\windows\events.rs",
                "gpui-0.2.2/src/platform/windows/events.rs:7: lost",
            ),
            (
                Level::Warn,
                "blade_graphics::hal",
                BLADE,
                "blade-graphics-0.6.0/src/hal/mod.rs:7: lost",
            ),
            (Level::Info, "", WINDOW, ""),
            (Level::Info, "blade_graphics::hal", BLADE, ""),
            (Level::Error, "", "/home/me/other/src/lib.rs", ""),
            (Level::Error, "gpui_component::input", "src/input.rs", ""),
            (Level::Error, "rustls::client", "src/client.rs", ""),
        ] {
            let written = report(&toolkit(), level, target, file, "lost");
            assert_eq!(written, expected, "{level} {target} {file}");
        }
    }

    #[test]
    fn errors_that_take_turns_in_every_frame_take_a_few_lines() {
        let toolkit = toolkit();
        let mut written = Vec::new();
        for _ in 0..100 {
            for text in ["lost", "busy"] {
                written.push(report(&toolkit, Level::Error, "", WINDOW, text));
            }
        }
        written.retain(|line| !line.is_empty());
        let (lost, busy) = (
            "gpui-0.2.2/src/window.rs:7: lost",
            "gpui-0.2.2/src/window.rs:7: busy",
        );
        let last = [lost, busy].map(|line| format!("{line} (not reported again)"));
        assert_eq!(written, [lost, busy, lost, busy, &last[0], &last[1]]);
    }

    #[test]
    fn an_error_in_every_frame_does_not_hide_the_next_one() {
        let toolkit = toolkit();
        for _ in 0..10_000 {
            report(&toolkit, Level::Error, "", WINDOW, "lost");
        }
        assert_eq!(
            report(&toolkit, Level::Error, "", WINDOW, "busy"),
            "gpui-0.2.2/src/window.rs:7: busy"
        );
    }

    #[test]
    fn a_flood_of_different_messages_ends_without_being_read() {
        struct Text<'a>(&'a std::cell::Cell<u32>);
        impl std::fmt::Display for Text<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.set(self.0.get() + 1);
                write!(f, "error {}", self.0.get())
            }
        }
        let toolkit = toolkit();
        let read = std::cell::Cell::new(0);
        let written = (0..10_000).filter_map(|_| {
            let mut record = Record::builder();
            record.level(Level::Error).target("gpui").file(Some(WINDOW));
            toolkit.line(&record.args(format_args!("{}", Text(&read))).build())
        });
        let written: Vec<_> = written.collect();
        assert_eq!(written.len(), PER_PLACE as usize);
        assert_eq!(read.get(), PER_PLACE);
        let last = written.last().unwrap();
        assert!(last.ends_with(" (later messages from here are left out)"));
        let elsewhere = report(&toolkit, Level::Error, "gpui", "src/other.rs", "lost");
        assert!(!elsewhere.is_empty(), "another place still counts");
    }
}
