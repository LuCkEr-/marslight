//! The update folder: the signed update information, the package it names and
//! what became of earlier updates. Other programs of the user can write there
//! too, so whoever uses a file from it checks it first.

use std::{
    fs::{self, File, TryLockError},
    io::{self, Read},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Tried, UpdateError, Version, manifest::MAX_MANIFEST_BYTES};
use crate::config::write_private_file;

const MANIFEST: &str = "update.toml";
const STATE: &str = "state.toml";
const LOCK: &str = "lock";
const RUNNING: &str = "running";
/// The ending of a download that is not complete.
pub(super) const PART: &str = ".part";

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
/// Something is wrong with this version on this computer after so many tries.
const MAX_ATTEMPTS: u32 = 2;

#[derive(Debug, Clone)]
pub(super) struct Folder(PathBuf);

/// A lock on one of the files. Closing the file is not enough to release it:
/// under Linux a program that another thread starts has a copy of the file for
/// a moment, and with it the lock.
#[derive(Debug)]
pub(super) struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// What this copy knows from earlier runs. Copies in different places share the
/// folder, for example the installed one and one from the zip.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct State {
    /// The last finished check, in seconds since 1970.
    pub checked: u64,
    /// The version that was handed to an installer last, and how often.
    attempted: Option<Version>,
    attempts: u32,
    /// The program that should have become that version.
    program: String,
    /// Nobody has told the user yet how the last attempt ended.
    pending: bool,
    /// A version that did not start on this computer.
    pub rejected: Option<Version>,
}

/// How the last update ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// This program is the new version.
    Updated(Version),
    /// This program is still the old one.
    Failed(Version),
}

impl State {
    pub fn begin(&mut self, version: Version, program: &Path) {
        let program = program.to_string_lossy().into_owned();
        if self.attempted != Some(version) || self.program != program {
            self.attempts = 0;
        }
        self.attempted = Some(version);
        self.attempts = self.attempts.saturating_add(1);
        self.program = program;
        self.pending = true;
    }

    /// The failure has already been shown.
    #[cfg(target_os = "linux")]
    pub fn reported(&mut self) {
        self.pending = false;
    }

    /// Call once when `program` starts, which is version `current`.
    pub fn news(&mut self, current: Version, program: &Path) -> Option<News> {
        if self.rejected.is_some_and(|version| version <= current) {
            self.rejected = None;
        }
        let version = self
            .attempted
            .filter(|_| self.program == program.to_string_lossy())?;
        if version > current {
            return std::mem::take(&mut self.pending).then_some(News::Failed(version));
        }
        *self = Self {
            checked: self.checked,
            rejected: self.rejected,
            ..Self::default()
        };
        // An even newer one was installed by hand.
        (version == current).then_some(News::Updated(version))
    }

    pub fn tried(&self, version: Version, program: &Path) -> Tried {
        if self.rejected == Some(version) {
            Tried::DoesNotStart
        } else if self.attempted == Some(version)
            && self.program == program.to_string_lossy()
            && self.attempts >= MAX_ATTEMPTS
        {
            Tried::Failed
        } else {
            Tried::NotYet
        }
    }
}

/// Whether to look for a new version again: a day after the last check, or an
/// hour after something failed since. A time in the future comes from a clock
/// that was set back, so it says nothing.
pub(super) fn is_due(checked: u64, failed: Option<u64>, now: u64) -> bool {
    let older = |time: u64, age: u64| now.checked_sub(time).is_none_or(|passed| passed >= age);
    match failed.filter(|failed| *failed >= checked) {
        Some(failed) => older(failed, HOUR),
        None => older(checked, DAY),
    }
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

impl Folder {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn manifest(&self) -> Option<Vec<u8>> {
        read_small(File::open(self.file(MANIFEST)).ok()?).ok()
    }

    pub fn save_manifest(&self, manifest: &[u8]) -> Result<(), UpdateError> {
        if self.manifest().as_deref() == Some(manifest) {
            return Ok(());
        }
        let file = self.file(MANIFEST);
        write_private_file(&file, manifest).map_err(|error| UpdateError::saving(&file, &error))
    }

    /// A file that cannot be read says nothing about earlier updates.
    pub fn state(&self) -> State {
        File::open(self.file(STATE))
            .and_then(read_small)
            .ok()
            .and_then(|bytes| toml::from_str(std::str::from_utf8(&bytes).ok()?).ok())
            .unwrap_or_default()
    }

    /// Another copy may have written in the meantime, so read it again first.
    pub fn change_state<T>(&self, change: impl FnOnce(&mut State) -> T) -> io::Result<T> {
        let before = self.state();
        let mut state = before.clone();
        let result = change(&mut state);
        if state != before {
            let contents = toml::to_string(&state).map_err(io::Error::other)?;
            write_private_file(&self.file(STATE), contents.as_bytes())?;
        }
        Ok(result)
    }

    /// Only one copy checks, downloads or installs at a time. A folder without
    /// locks, or one that cannot be written, does not stop an update.
    pub fn lock(&self) -> Result<Option<Held>, UpdateError> {
        let Ok(file) = self.open_lock(LOCK) else {
            return Ok(None);
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(Held(file))),
            Err(TryLockError::WouldBlock) => Err(UpdateError::Busy),
            Err(TryLockError::Error(_)) => Ok(None),
        }
    }

    /// A check or a download that was just cancelled needs a moment to end.
    pub fn lock_soon(&self) -> Result<Option<Held>, UpdateError> {
        for _ in 0..20 {
            match self.lock() {
                Err(UpdateError::Busy) => thread::sleep(Duration::from_millis(50)),
                lock => return lock,
            }
        }
        self.lock()
    }

    /// Tells the other copies that this one is open, until the file is dropped.
    /// Busy for the moment in which another one makes sure that it is alone.
    pub fn announce(&self) -> Result<Option<Held>, UpdateError> {
        let Ok(file) = self.open_lock(RUNNING) else {
            return Ok(None);
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(Some(Held(file))),
            Err(TryLockError::WouldBlock) => Err(UpdateError::Busy),
            Err(TryLockError::Error(_)) => Ok(None),
        }
    }

    /// Whether no other copy is open. As long as the returned file is held, none
    /// can announce itself. The own announcement has to be dropped before.
    pub fn alone(&self) -> Result<Option<Held>, UpdateError> {
        let Ok(file) = self.open_lock(RUNNING) else {
            return Ok(None);
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(Held(file))),
            Err(TryLockError::WouldBlock) => Err(UpdateError::OtherCopyOpen),
            Err(TryLockError::Error(_)) => Ok(None),
        }
    }

    fn open_lock(&self, name: &str) -> io::Result<File> {
        fs::create_dir_all(&self.0)?;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.file(name))
    }

    /// Remove every package but one. Call only with the lock.
    pub fn remove_packages(&self, extension: &str, keep: Option<&str>) {
        for file in fs::read_dir(&self.0).into_iter().flatten().flatten() {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if (name.ends_with(PART) || name.ends_with(extension)) && Some(&*name) != keep {
                // The setup program that has just started this version can still
                // be running. The next start removes it then.
                let _ = fs::remove_file(file.path());
            }
        }
    }
}

/// The files that Marslight writes are far smaller than this.
pub(super) fn read_small(file: File) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        text.parse().unwrap()
    }

    fn folder() -> (tempfile::TempDir, Folder) {
        let directory = tempfile::tempdir().unwrap();
        let folder = Folder::new(directory.path().join("update"));
        (directory, folder)
    }

    #[test]
    fn a_check_is_due_once_a_day_and_an_hour_after_a_failure() {
        let now = 1_800_000_000;
        for (checked, failed, due) in [
            (0, None, true),
            (now, None, false),
            (now - DAY + 1, None, false),
            (now - DAY, None, true),
            (0, Some(now), false),
            (0, Some(now - HOUR + 1), false),
            (0, Some(now - HOUR), true),
            // The check went well, but the download did not.
            (now, Some(now), false),
            (now - HOUR, Some(now - HOUR), true),
            // Another copy has looked since.
            (now - 60, Some(now - DAY), false),
            // The clock was set back.
            (now + 1, None, true),
            (0, Some(now + 1), true),
            (u64::MAX, Some(u64::MAX), true),
        ] {
            assert_eq!(is_due(checked, failed, now), due, "{checked} {failed:?}");
        }
    }

    #[test]
    fn the_next_start_tells_once_how_an_update_ended() {
        let program = Path::new("/apps/Marslight");
        let (old, new, newer) = (version("0.1.0"), version("0.2.0"), version("0.3.0"));
        let mut state = State {
            checked: 5,
            ..State::default()
        };
        assert_eq!(state.news(old, program), None);
        state.begin(new, program);
        for expected in [Some(News::Failed(new)), None, None] {
            assert_eq!(state.news(old, program), expected);
        }
        state.begin(new, program);
        assert_eq!(state.news(new, program), Some(News::Updated(new)));
        assert_eq!(
            state,
            State {
                checked: 5,
                ..State::default()
            }
        );
        state.begin(new, program);
        assert_eq!(state.news(newer, program), None, "updated by hand");
        assert_eq!(state.attempted, None);

        // The setup waited until the old version was closed again.
        state.begin(new, program);
        assert_eq!(state.news(old, program), Some(News::Failed(new)));
        assert_eq!(state.news(new, program), Some(News::Updated(new)));

        #[cfg(target_os = "linux")]
        {
            state.begin(new, program);
            state.reported();
            assert_eq!(state.news(old, program), None, "already shown");
        }
    }

    #[test]
    fn a_version_that_failed_twice_is_not_installed_by_itself_any_more() {
        let program = Path::new("/apps/Marslight");
        let (old, new, newer) = (version("0.1.0"), version("0.2.0"), version("0.3.0"));
        let mut state = State::default();
        for expected in [Tried::NotYet, Tried::Failed, Tried::Failed] {
            state.begin(new, program);
            state.news(old, program);
            assert_eq!(state.tried(new, program), expected);
        }
        assert_eq!(state.tried(newer, program), Tried::NotYet);
        state.begin(newer, program);
        assert_eq!(state.attempts, 1);

        state.rejected = Some(new);
        assert_eq!(state.tried(new, program), Tried::DoesNotStart);
        state.news(old, program);
        assert_eq!(state.rejected, Some(new));
        state.news(new, program);
        assert_eq!(state.rejected, None, "it starts after all");
    }

    #[test]
    fn a_copy_in_another_place_is_not_blamed_for_an_update_of_this_one() {
        let (installed, portable) = (Path::new("/apps/Marslight"), Path::new("/stick/Marslight"));
        let (old, new) = (version("0.1.0"), version("0.2.0"));
        let mut state = State::default();
        for _ in 0..2 {
            state.begin(new, installed);
        }
        assert_eq!(state.news(old, portable), None);
        assert_eq!(state.tried(new, portable), Tried::NotYet);
        assert_eq!(state.tried(new, installed), Tried::Failed);
        assert_eq!(state.news(new, installed), Some(News::Updated(new)));
    }

    #[test]
    fn the_state_survives_a_restart_and_damage_to_it_is_forgotten() {
        let (_directory, folder) = folder();
        assert_eq!(folder.state(), State::default());
        folder
            .change_state(|state| {
                state.checked = 1_800_000_000;
                state.rejected = Some(version("0.2.0"));
                state.begin(version("0.3.0"), Path::new("C:\\Größe\\marslight.exe"));
            })
            .unwrap();
        let state = folder.state();
        assert_eq!(state.checked, 1_800_000_000);
        assert_eq!(state.rejected, Some(version("0.2.0")));
        assert_eq!(state.attempted, Some(version("0.3.0")));
        for damage in [
            &b"checked = ["[..],
            b"checked = \"now\"",
            b"checked = -1",
            b"attempted = \"newest\"",
            &[0xff],
            &vec![b'#'; 100_000],
        ] {
            fs::write(folder.file(STATE), damage).unwrap();
            assert_eq!(folder.state(), State::default());
        }
        // A field from a later version does no harm.
        fs::write(folder.file(STATE), "checked = 7\nmood = \"good\"").unwrap();
        assert_eq!(folder.state().checked, 7);
    }

    #[test]
    fn only_one_copy_updates_at_a_time() {
        let (_directory, folder) = folder();
        let held = folder.lock().unwrap();
        assert!(held.is_some());
        assert_eq!(folder.lock().unwrap_err(), UpdateError::Busy);
        // A program that was started meanwhile still has the file open.
        let inherited = held.as_ref().unwrap().0.try_clone().unwrap();
        drop(held);
        assert!(folder.lock().is_ok());
        drop(inherited);
    }

    #[test]
    fn a_copy_is_alone_only_when_no_other_one_has_announced_itself() {
        let (_directory, folder) = folder();
        let first = folder.announce().unwrap();
        let second = folder.announce().unwrap();
        assert!(first.is_some() && second.is_some());
        drop(first);
        assert_eq!(folder.alone().unwrap_err(), UpdateError::OtherCopyOpen);
        drop(second);
        let alone = folder.alone().unwrap();
        assert!(alone.is_some());
        assert_eq!(folder.announce().unwrap_err(), UpdateError::Busy);
        drop(alone);
        assert!(folder.announce().unwrap().is_some());
    }

    #[test]
    fn a_folder_that_cannot_exist_stops_neither_a_check_nor_the_locks() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("file");
        fs::write(&file, "").unwrap();
        let folder = Folder::new(file.join("update"));
        assert!(folder.lock().unwrap().is_none());
        assert!(folder.alone().unwrap().is_none());
        assert!(folder.announce().unwrap().is_none());
        assert!(folder.manifest().is_none());
        assert!(folder.save_manifest(b"text").is_err());
        assert!(folder.change_state(|state| state.checked = 1).is_err());
        folder.remove_packages(".exe", None);
    }

    #[test]
    fn old_packages_and_unfinished_downloads_are_removed() {
        let (_directory, folder) = folder();
        fs::create_dir(folder.path()).unwrap();
        for name in [
            "marslight-0.2.0.exe",
            "marslight-0.3.0.exe",
            "marslight-0.3.0.exe.0123.part",
            "setup.log",
        ] {
            fs::write(folder.file(name), name).unwrap();
        }
        folder.save_manifest(b"signed").unwrap();
        folder.remove_packages(".exe", Some("marslight-0.3.0.exe"));
        let mut left: Vec<_> = fs::read_dir(folder.path())
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["marslight-0.3.0.exe", "setup.log", MANIFEST]);
        folder.remove_packages(".exe", None);
        assert!(!folder.file("marslight-0.3.0.exe").exists());
    }
}
