//! A small support log for the windowed client.
//!
//! Callers only format a line and try to queue it. One background thread owns
//! the file, so a slow disk can never delay a frame, an input event or a
//! streaming callback. Nothing is written until [`init`], which keeps the
//! terminal commands and tests free of side effects.
//!
//! Never log keys, PINs, certificates or session URLs. The writer removes the
//! part of any URL that could carry them as a second line of defence.

use std::{
    cell::Cell,
    fmt,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod toolkit;

const FILE_NAME: &str = "marslight.log";
const PREVIOUS_FILE_NAME: &str = "marslight.old.log";
/// Two files of this size hold many sessions and still attach to a report.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_LINE_CHARS: usize = 2_000;
const QUEUE_CAPACITY: usize = 1_024;
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

static LOG: OnceLock<Log> = OnceLock::new();

thread_local! {
    static STREAM: Cell<u64> = const { Cell::new(0) };
}

/// Record one line, tagged with the stream this thread works for.
#[macro_export]
macro_rules! log {
    ($($message:tt)*) => {
        $crate::logging::write($crate::logging::thread_stream(), format_args!($($message)*))
    };
}

struct Line {
    at: SystemTime,
    stream: u64,
    text: String,
}

enum Message {
    Line(Line),
    Flush(mpsc::SyncSender<()>),
}

struct Log {
    queue: mpsc::SyncSender<Message>,
    dropped: Arc<AtomicU64>,
}

impl Log {
    fn start(directory: PathBuf, max_bytes: u64) -> io::Result<Self> {
        let (queue, messages) = mpsc::sync_channel(QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let missed = Arc::clone(&dropped);
        thread::Builder::new()
            .name("marslight-log".into())
            .spawn(move || {
                // Without a writable directory the receiver closes and every
                // later line is discarded. Logging must never stop the app.
                if let Ok(file) = LogFile::open(&directory, max_bytes) {
                    write_messages(file, messages, &missed);
                }
            })?;
        Ok(Self { queue, dropped })
    }

    fn push(&self, line: Line) {
        if let Err(mpsc::TrySendError::Full(_)) = self.queue.try_send(Message::Line(line)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let (done, finished) = mpsc::sync_channel(1);
        let mut request = Message::Flush(done);
        while let Err(mpsc::TrySendError::Full(unsent)) = self.queue.try_send(request) {
            if Instant::now() >= deadline {
                return;
            }
            request = unsent;
            thread::sleep(Duration::from_millis(5));
        }
        let _ = finished.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

/// The log lives in its own folder. The profile directory also holds the
/// pairing identity, which nobody should attach to a bug report by accident.
pub fn directory(config_path: &Path) -> PathBuf {
    config_path.with_file_name("logs")
}

/// Start writing to `directory`. Later calls keep the first log.
pub fn init(directory: PathBuf) {
    let Ok(log) = Log::start(directory, MAX_FILE_BYTES) else {
        return;
    };
    if LOG.set(log).is_err() {
        return;
    }
    crate::log!(
        "Marslight {} on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        crate::log!("{panic}");
        // A panic on the interface thread ends the process.
        if thread::current().name() == Some("main") {
            flush();
        }
        previous(panic);
    }));
    toolkit::listen();
}

/// Tag every later `log!` line from this thread with its stream.
pub fn set_thread_stream(stream: u64) {
    STREAM.set(stream);
}

pub fn thread_stream() -> u64 {
    // A thread can still log while its locals are being destroyed.
    STREAM.try_with(Cell::get).unwrap_or(0)
}

/// Queue one line without waiting. Stream 0 means the application itself.
pub fn write(stream: u64, message: fmt::Arguments<'_>) {
    if let Some(log) = LOG.get() {
        log.push(Line {
            at: SystemTime::now(),
            stream,
            text: fmt::format(message),
        });
    }
}

/// Give the writer a moment to finish before the process exits.
pub fn flush() {
    if let Some(log) = LOG.get() {
        log.flush(FLUSH_TIMEOUT);
    }
}

fn write_messages(mut file: LogFile, messages: mpsc::Receiver<Message>, dropped: &AtomicU64) {
    let mut last = Repeated::default();
    for message in messages {
        match message {
            Message::Line(line) => {
                let missed = dropped.swap(0, Ordering::Relaxed);
                if missed > 0 {
                    file.append(&format_line(&Line {
                        at: line.at,
                        stream: 0,
                        text: format!("{missed} messages were dropped here to avoid a delay"),
                    }));
                }
                if last.repeats(&line) {
                    continue;
                }
                last.end(&mut file);
                file.append(&format_line(&line));
                last.line = Some(line);
            }
            Message::Flush(done) => {
                last.end(&mut file);
                let _ = done.try_send(());
            }
        }
    }
    last.end(&mut file);
}

/// While it waits for a keyframe, common-c reports every single frame. Such a
/// run would push everything useful out of the file, so only count it.
#[derive(Default)]
struct Repeated {
    line: Option<Line>,
    times: u64,
}

impl Repeated {
    fn repeats(&mut self, line: &Line) -> bool {
        let Some(last) = &mut self.line else {
            return false;
        };
        let same = last.stream == line.stream && last.text == line.text;
        if same {
            last.at = line.at;
            self.times += 1;
        }
        same
    }

    fn end(&mut self, file: &mut LogFile) {
        let times = std::mem::take(&mut self.times);
        if let Some(last) = self.line.take().filter(|_| times > 0) {
            file.append(&format_line(&Line {
                text: format!("{} (repeated {times}x)", last.text),
                ..last
            }));
        }
    }
}

struct LogFile {
    path: PathBuf,
    file: File,
    max_bytes: u64,
}

impl LogFile {
    fn open(directory: &Path, max_bytes: u64) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let path = directory.join(FILE_NAME);
        let file = open_private(&path)?;
        Ok(Self {
            path,
            file,
            max_bytes,
        })
    }

    fn append(&mut self, line: &str) {
        if !self.has_room(line) && self.rotate(line).is_err() {
            return;
        }
        // One write per line keeps lines whole if a second client is open.
        let _ = self.file.write_all(line.as_bytes());
    }

    /// A second client adds to the same file, so ask for its real size.
    fn has_room(&self, line: &str) -> bool {
        self.file
            .metadata()
            .is_ok_and(|file| file.len() == 0 || file.len() + line.len() as u64 <= self.max_bytes)
    }

    fn rotate(&mut self, line: &str) -> io::Result<()> {
        // A second client can find the same file full at the same time. The
        // lock lies beside the folder, which should hold nothing but logs.
        // Without one, a rare lost line still beats having no log.
        let _lock = self.path.parent().map(crate::config::lock_profile);
        // If the other client was first, go on in the file it started.
        self.file = open_private(&self.path)?;
        if self.has_room(line) {
            return Ok(());
        }
        if fs::rename(&self.path, self.path.with_file_name(PREVIOUS_FILE_NAME)).is_err() {
            // Something holds the previous file. The size limit still wins.
            File::create(&self.path)?;
        }
        self.file = open_private(&self.path)?;
        Ok(())
    }
}

fn open_private(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn format_line(line: &Line) -> String {
    let stream = match line.stream {
        0 => String::new(),
        stream => format!("[stream {stream}] "),
    };
    format!(
        "{} {stream}{}\n",
        timestamp(line.at),
        printable(&without_urls(&line.text))
    )
}

fn printable(text: &str) -> String {
    text.trim()
        .chars()
        .map(|character| match character {
            character if character.is_control() => ' ',
            character => character,
        })
        .take(MAX_LINE_CHARS)
        .collect()
}

/// Keep the scheme so the reader knows a URL was there. Hosts put session
/// keys in query strings, and some errors quote the whole request.
fn without_urls(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("://") {
        let (before, url) = rest.split_at(start + 3);
        clean.push_str(before);
        clean.push_str("[removed]");
        let end = url
            .find(|character: char| character.is_whitespace() || "\"'<>)".contains(character))
            .unwrap_or(url.len());
        rest = &url[end..];
    }
    clean.push_str(rest);
    clean
}

/// UTC in ISO 8601, so lines compare directly with the host's log.
fn timestamp(at: SystemTime) -> String {
    let elapsed = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = elapsed.as_secs();
    let (year, month, day) = civil_date(seconds / 86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        seconds / 3_600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        elapsed.subsec_millis()
    )
}

/// Days since 1970-01-01 to a Gregorian date, counted from March so that the
/// leap day is the last day of the year.
fn civil_date(days: u64) -> (u64, u64, u64) {
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        Line {
            at: UNIX_EPOCH,
            stream: 0,
            text: text.into(),
        }
    }

    #[test]
    fn timestamps_are_utc_across_leap_days_and_centuries() {
        for (seconds, expected) in [
            (0, "1970-01-01T00:00:00.007Z"),
            (951_782_399, "2000-02-28T23:59:59.007Z"),
            (951_782_400, "2000-02-29T00:00:00.007Z"),
            (1_709_251_199, "2024-02-29T23:59:59.007Z"),
            (1_735_689_599, "2024-12-31T23:59:59.007Z"),
            (4_107_542_400, "2100-03-01T00:00:00.007Z"),
        ] {
            let at = UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_millis(7);
            assert_eq!(timestamp(at), expected);
        }
    }

    #[test]
    fn urls_never_reach_the_file_with_their_host_or_query() {
        for (text, expected) in [
            (
                "error for url (https://10.0.0.5:47984/launch?rikey=ABCD&rikeyid=1): timed out",
                "error for url (https://[removed]): timed out",
            ),
            (
                "rtsp://10.0.0.5:48010 then rtspenc://host/a?b=c",
                "rtsp://[removed] then rtspenc://[removed]",
            ),
            ("no address here", "no address here"),
        ] {
            assert_eq!(without_urls(text), expected);
        }
    }

    #[test]
    fn every_message_stays_on_one_line_with_its_stream() {
        let formatted = format_line(&Line {
            stream: 3,
            ..line("first\r\nsecond\u{1b}[31m\n")
        });
        assert_eq!(
            formatted,
            "1970-01-01T00:00:00.000Z [stream 3] first  second [31m\n"
        );
        assert!(format_line(&line(&"x".repeat(10_000))).len() < MAX_LINE_CHARS + 64);
    }

    #[test]
    fn a_full_queue_drops_and_counts_instead_of_blocking() {
        let (queue, messages) = mpsc::sync_channel(2);
        let log = Log {
            queue,
            dropped: Arc::default(),
        };
        for text in ["one", "two", "three", "four", "five"] {
            log.push(line(text));
        }
        log.flush(Duration::ZERO);
        assert_eq!(log.dropped.load(Ordering::Relaxed), 3);

        let directory = tempfile::tempdir().unwrap();
        let file = LogFile::open(directory.path(), MAX_FILE_BYTES).unwrap();
        let Log { queue, dropped } = log;
        drop(queue);
        write_messages(file, messages, &dropped);
        let written = fs::read_to_string(directory.path().join(FILE_NAME)).unwrap();
        assert_eq!(written.lines().count(), 3);
        assert!(written.contains("3 messages were dropped"));
        assert!(written.contains("two") && !written.contains("three"));
    }

    #[test]
    fn a_message_that_repeats_for_every_frame_takes_two_lines() {
        let directory = tempfile::tempdir().unwrap();
        let logs = directory.path().join("logs");
        let (queue, messages) = mpsc::sync_channel(QUEUE_CAPACITY);
        let send = |text: &str, times: usize| {
            for _ in 0..times {
                queue.try_send(Message::Line(line(text))).unwrap();
            }
        };
        send("waiting", 500);
        send("video is back", 1);
        send("waiting", 2);
        let (done, _finished) = mpsc::sync_channel(1);
        queue.try_send(Message::Flush(done)).unwrap();
        send("waiting", 1);
        drop(queue);
        let file = LogFile::open(&logs, MAX_FILE_BYTES).unwrap();
        write_messages(file, messages, &AtomicU64::new(0));
        let log = fs::read_to_string(logs.join(FILE_NAME)).unwrap();
        let lines: Vec<_> = log
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .collect();
        assert_eq!(
            lines,
            [
                "waiting",
                "waiting (repeated 499x)",
                "video is back",
                "waiting",
                "waiting (repeated 1x)",
                "waiting",
            ]
        );
    }

    #[test]
    fn rotation_bounds_the_log_and_keeps_the_newest_lines() {
        let directory = tempfile::tempdir().unwrap();
        let logs = directory.path().join("logs");
        let limit = 4_096;
        // A second start appends to the first log instead of replacing it.
        for part in 0..2 {
            let log = Log::start(logs.clone(), limit).unwrap();
            for index in 0..100 {
                log.push(line(&format!("part {part} line {index}")));
            }
            log.flush(Duration::from_secs(10));
        }
        let read = |name: &str| fs::read_to_string(logs.join(name)).unwrap();
        let (current, previous) = (read(FILE_NAME), read(PREVIOUS_FILE_NAME));
        assert!(current.len() as u64 <= limit && previous.len() as u64 <= limit);
        assert!(current.ends_with("part 1 line 99\n"));
        assert!(previous.contains("part 0 line 99\n") || previous.contains("part 1"));
        assert_eq!(fs::read_dir(&logs).unwrap().count(), 2);
    }

    #[test]
    fn two_running_clients_keep_the_newest_lines_of_both() {
        let directory = tempfile::tempdir().unwrap();
        let logs = directory.path().join("logs");
        let limit = 4_096;
        let mut clients = ["A", "B"].map(|name| (name, LogFile::open(&logs, limit).unwrap()));
        let mut written = String::new();
        for index in 0..1_200 {
            // One of them writes three times as much as the other.
            let (name, file) = &mut clients[usize::from(index % 4 == 0)];
            let line = format!("{name} {index:04}\n");
            file.append(&line);
            written.push_str(&line);
            let current = fs::read_to_string(logs.join(FILE_NAME)).unwrap();
            let previous = fs::read_to_string(logs.join(PREVIOUS_FILE_NAME)).unwrap_or_default();
            assert!(current.len() as u64 <= limit && previous.len() as u64 <= limit);
            let kept = previous.clone() + &current;
            assert!(written.ends_with(&kept), "after line {index}");
            // Only a full file makes room for the next one.
            assert!(kept.len() == written.len() || (previous.len() + line.len()) as u64 > limit);
        }
    }

    #[test]
    fn clients_that_find_the_log_full_together_rotate_it_once() {
        let directory = tempfile::tempdir().unwrap();
        let logs = directory.path().join("logs");
        let limit = 4_096;
        let mut clients = [(); 4].map(|()| LogFile::open(&logs, limit).unwrap());
        for _ in 0..200 {
            fs::write(logs.join(FILE_NAME), "x".repeat(limit as usize)).unwrap();
            let together = std::sync::Barrier::new(clients.len());
            thread::scope(|scope| {
                for file in &mut clients {
                    scope.spawn(|| {
                        together.wait();
                        file.append("line\n");
                    });
                }
            });
            // A second rename would replace the full file with a new one.
            let previous = fs::metadata(logs.join(PREVIOUS_FILE_NAME)).unwrap();
            assert_eq!(previous.len(), limit);
            let current = fs::read_to_string(logs.join(FILE_NAME)).unwrap();
            assert_eq!(current, "line\n".repeat(clients.len()));
        }
    }

    #[test]
    fn an_unusable_directory_discards_lines_without_failing() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let log = Log::start(file.path().join("logs"), MAX_FILE_BYTES).unwrap();
        for _ in 0..QUEUE_CAPACITY * 2 {
            log.push(line("nowhere to go"));
        }
        log.flush(Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn the_log_is_readable_only_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let log = LogFile::open(directory.path(), MAX_FILE_BYTES).unwrap();
        assert_eq!(
            log.file.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
