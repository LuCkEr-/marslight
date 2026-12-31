//! Finds a new version of Marslight, downloads it and puts it in the place of
//! this one. The interface and the command line decide when.
//!
//! A copy from one of the packages has an [`Updater`]. Its functions wait for
//! the network, the disk or another program, so call them from a thread of
//! their own:
//!
//! 1. [`Updater::start`] once, for what earlier runs left behind.
//! 2. [`Updater::check`] when [`Updater::check_is_due`], or when the user asks.
//! 3. [`Updater::prepare`] downloads what was found and returns what is
//!    [`Next`]. An AppImage has been replaced by then.
//! 4. [`Updater::install`] if that is next.
//! 5. [`Updater::at_exit`] says what [`finish`] does at the end of `main`.
//!
//! Whoever controls the network or the download page can keep updates away, but
//! cannot install anything: `update/manifest.rs` checks the signature of the
//! project, and every package is checked against it again right before its use.

#[cfg(target_os = "linux")]
mod appimage;
mod command;
#[cfg(target_os = "linux")]
mod deb;
mod error;
mod folder;
mod installation;
#[cfg(target_os = "linux")]
mod linux;
mod manifest;
mod package;
#[cfg(target_os = "linux")]
mod program;
#[cfg(windows)]
mod setup;
mod source;
#[cfg(test)]
mod test_release;
#[cfg(test)]
mod tests;
mod version;

use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) use command::{install_update, run};
pub use error::UpdateError;
pub use folder::News;
pub use installation::Kind;
pub use source::{download_page, release_page};
pub use version::Version;

use crate::config::{AppConfig, appimage, refuses_files};
use folder::{Folder, Held};
use installation::Installation;
use manifest::{Keys, Manifest, Package};
use package::Download;
use source::Source;

/// Stops a check or a download within a moment. An installation that has begun
/// is not stopped.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// A version that is newer than this program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Bytes to download. Missing if this version has no package that fits
    /// this copy, so that only the download page can help.
    pub size: Option<u64>,
    pub tried: Tried,
}

/// What earlier attempts to install a version came to. Only one that was not
/// tried yet may be downloaded or installed without a click. The user can try
/// the others again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tried {
    /// Or only once, which can have been bad luck.
    NotYet,
    Failed,
    /// It was downloaded, but does not run on this computer.
    DoesNotStart,
}

/// What is left to do once a version has been downloaded and checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// It is in place. Marslight only has to start again.
    Restart,
    /// It is installed when Marslight closes. Pass [`AtExit::Restart`] or
    /// [`AtExit::Install`] to [`Updater::at_exit`].
    Close,
    /// [`Updater::install`] asks for the password.
    Install,
}

/// What happens once the last window has closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtExit {
    Nothing,
    /// Put the new version in place, if that has not happened yet.
    Install,
    /// The same, and then open Marslight again.
    Restart,
}

/// What earlier runs left behind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Start {
    pub news: Option<News>,
    /// A new version that is known already.
    pub release: Option<Release>,
    /// Set if its package is here too.
    pub next: Option<Next>,
}

/// Clones share everything.
#[derive(Debug, Clone)]
pub struct Updater(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    current: Version,
    installation: Installation,
    folder: Folder,
    source: Source,
    keys: Keys,
    /// The mount of the AppImage around this program.
    #[cfg(target_os = "linux")]
    mount: Option<std::ffi::OsString>,
    /// The program file as this process found it.
    #[cfg(target_os = "linux")]
    fingerprint: Option<program::Fingerprint>,
    memory: Mutex<Memory>,
}

/// A version that is newer than this program, and its package for this copy.
struct Newer {
    version: Version,
    package: Result<Package, UpdateError>,
}

/// The update folder can be read-only, so this counts as well.
#[derive(Debug, Default)]
struct Memory {
    /// The signed update information of the last check.
    manifest: Option<Vec<u8>>,
    checked: u64,
    failed: Option<u64>,
    /// Tells the other copies that this one is open.
    running: Option<Held>,
}

static AT_EXIT: Mutex<Option<(Updater, AtExit)>> = Mutex::new(None);

impl Updater {
    /// `None` for a program that did not come in a package. Nothing can update
    /// that one. Call this early and keep the result, because it also tells
    /// other copies that this one is open.
    pub fn new() -> Option<Self> {
        let name = option_env!("MARSLIGHT_PACKAGE")?;
        let program = std::env::current_exe().ok()?;
        #[cfg(windows)]
        let program = setup::real_program(program);
        let image = appimage(&program).map(|image| image.canonicalize().unwrap_or(image));
        #[cfg(target_os = "linux")]
        let mount = image.is_some().then(|| std::env::var_os("APPDIR"));
        let writable = |folder: &Path| !refuses_files(folder);
        let installation = Installation::new(name, program, image, writable)?;
        // Other programs get this path and run in another folder.
        let folder = std::path::absolute(AppConfig::update_directory()?).ok()?;
        let folder = Folder::new(folder);
        Some(Self(Arc::new(Shared {
            current: env!("CARGO_PKG_VERSION").parse().ok()?,
            memory: Mutex::new(Memory {
                running: folder.announce().ok().flatten(),
                ..Memory::default()
            }),
            folder,
            source: Source::from_environment(),
            keys: Keys::built_in(),
            #[cfg(target_os = "linux")]
            mount: mount.flatten(),
            #[cfg(target_os = "linux")]
            fingerprint: program::Fingerprint::of(&installation.program),
            installation,
        })))
    }

    /// The version of this program.
    pub fn current(&self) -> Version {
        self.0.current
    }

    pub fn kind(&self) -> Kind {
        self.0.installation.kind
    }

    /// Why this copy can only tell about new versions, if that is so.
    pub fn obstacle(&self) -> Option<&str> {
        self.0.installation.obstacle.as_deref()
    }

    /// Call once per run, before anything else.
    pub fn start(&self) -> Start {
        let Shared {
            installation,
            folder,
            ..
        } = &*self.0;
        // Another copy may have looked around at the wrong moment.
        for _ in 0..20 {
            if self.memory().running.is_some() {
                break;
            }
            match folder.announce() {
                Err(_) => thread::sleep(Duration::from_millis(50)),
                Ok(running) => {
                    self.memory().running = running;
                    break;
                }
            }
        }
        let newer = self.newer().ok().flatten();
        let package = newer.as_ref().and_then(|newer| newer.package.as_ref().ok());
        // Then nobody can tell yet how it ends.
        let news = if package.is_some_and(|package| self.is_being_installed(package)) {
            None
        } else {
            // News that cannot be crossed out would come back at every start.
            folder
                .change_state(|state| state.news(self.0.current, &installation.program))
                .ok()
                .flatten()
        };
        if let Some(news) = news {
            crate::log!("Update: {news:?}");
        }
        if let Ok(_lock) = folder.lock() {
            let keep = package.map(|package| package.file.as_str());
            folder.remove_packages(installation.kind.extension(), keep);
            #[cfg(target_os = "linux")]
            if installation.kind == Kind::AppImage {
                appimage::remove_abandoned(&installation.program);
            }
        }
        let ready = package.is_some_and(|package| self.open_package(package).is_ok());
        Start {
            news,
            release: newer.as_ref().map(|newer| self.release(newer)),
            next: (ready && self.obstacle().is_none())
                .then(|| self.after_download())
                .flatten(),
        }
    }

    /// Whether it is time to look for a new version without being asked. That is
    /// also so an hour after a download has failed. Reads one small file.
    pub fn check_is_due(&self) -> bool {
        let failed = self.memory().failed;
        folder::is_due(self.checked(), failed, folder::now())
    }

    /// When a check last succeeded, in this copy or in another one.
    pub fn last_check(&self) -> Option<SystemTime> {
        let checked = Some(self.checked()).filter(|time| *time > 0)?;
        UNIX_EPOCH.checked_add(Duration::from_secs(checked))
    }

    fn checked(&self) -> u64 {
        let times = [self.memory().checked, self.0.folder.state().checked];
        // The clock was set back if one lies in the future.
        let past = times.into_iter().filter(|time| *time <= folder::now());
        past.max().unwrap_or(0)
    }

    /// Look for a new version now. `None` means that this is the newest one.
    pub fn check(&self, cancel: &Cancel) -> Result<Option<Release>, UpdateError> {
        let folder = &self.0.folder;
        let _lock = folder.lock()?;
        let result = self.0.source.manifest(cancel).and_then(|file| {
            Manifest::open(&file, &self.0.keys)?;
            Ok(file)
        });
        let file = match result {
            Ok(file) => file,
            Err(error) => {
                if !error.is_cancelled() {
                    self.memory().failed = Some(folder::now());
                }
                return Err(error);
            }
        };
        {
            let mut memory = self.memory();
            memory.failed = None;
            memory.checked = folder::now();
        }
        let _ = folder.change_state(|state| state.checked = folder::now());
        self.memory().manifest = Some(file);
        // Kept even if this copy is new enough, because an older one in another
        // place may share the folder.
        let _ = self.save_manifest();
        Ok(self.newer()?.map(|newer| self.release(&newer)))
    }

    /// Download the version that was found last and check it. `progress` gets
    /// whole percents, starting with 0. If the package is here already, it gets
    /// nothing and this takes a moment.
    pub fn prepare(
        &self,
        progress: &mut dyn FnMut(u8),
        cancel: &Cancel,
    ) -> Result<Next, UpdateError> {
        if let Some(obstacle) = self.obstacle() {
            return Err(UpdateError::CannotUpdate(obstacle.to_owned()));
        }
        let result = self.download(progress, cancel);
        if result.as_ref().is_err_and(UpdateError::may_pass) {
            self.memory().failed = Some(folder::now());
        }
        result
    }

    fn download(&self, progress: &mut dyn FnMut(u8), cancel: &Cancel) -> Result<Next, UpdateError> {
        let folder = &self.0.folder;
        let _lock = folder.lock()?;
        let Newer { version, package } = self.newer()?.ok_or(UpdateError::NothingToInstall)?;
        let package = package?;
        #[cfg(target_os = "linux")]
        if self.is_replaced_by(version) {
            return Ok(Next::Restart);
        }
        crate::log!("Update: preparing {version}");
        #[cfg(target_os = "linux")]
        if self.kind() == Kind::AppImage {
            return self.replace_image(version, &package, progress, cancel);
        }
        let next = self.after_download().ok_or(UpdateError::NothingToInstall)?;
        self.save_manifest()?;
        if self.open_package(&package).is_err() {
            folder.remove_packages(self.kind().extension(), None);
            let place = folder.file(&package.file);
            Download::new(&self.0.source, version, &package, &place, cancel, progress)?
                .move_to(&place)
                .map_err(|error| UpdateError::saving(&place, &error))?;
        }
        Ok(next)
    }

    /// Whether the setup program that an earlier run has started is still at
    /// work. It waits if Marslight was opened again right away. One that has
    /// just opened Marslight itself gets a moment to end.
    fn is_being_installed(&self, package: &Package) -> bool {
        let place = self.0.folder.file(&package.file);
        cfg!(windows)
            && (0..20).all(|_| {
                let running = package::is_running(&place);
                if running {
                    thread::sleep(Duration::from_millis(100));
                }
                running
            })
    }

    /// What follows a download into the update folder.
    fn after_download(&self) -> Option<Next> {
        match self.kind() {
            Kind::Windows if cfg!(windows) => Some(Next::Close),
            Kind::Deb if cfg!(target_os = "linux") => Some(Next::Install),
            _ => None,
        }
    }

    /// Let the package manager install what was prepared. The system asks for
    /// the password meanwhile. [`UpdateError::Cancelled`] means that the user
    /// did not want to enter it.
    pub fn install(&self) -> Result<Next, UpdateError> {
        #[cfg(target_os = "linux")]
        if self.kind() == Kind::Deb && self.obstacle().is_none() {
            return self.install_deb(Path::new("pkexec"));
        }
        Err(UpdateError::NothingToInstall)
    }

    /// Whether another copy of Marslight is open. Windows cannot replace the
    /// program until that one is closed too.
    pub fn other_copy_is_open(&self) -> bool {
        cfg!(windows) && {
            let mut memory = self.memory();
            memory.running = None;
            let other = self.0.folder.alone().is_err();
            memory.running = self.0.folder.announce().ok().flatten();
            other
        }
    }

    /// Whether the program file is still where a restart looks for it.
    pub fn is_in_place(&self) -> bool {
        self.0.installation.program.exists()
    }

    /// Choose what [`finish`] does. The last call counts, so a change of mind
    /// is possible until then.
    pub fn at_exit(&self, plan: AtExit) {
        *lock(&AT_EXIT) = Some((self.clone(), plan));
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        lock(&self.0.memory)
    }

    /// What was found last, if it is newer than this program. Checks the
    /// signature each time.
    fn newer(&self) -> Result<Option<Newer>, UpdateError> {
        let file = self.memory().manifest.clone();
        let Some(file) = file.or_else(|| self.0.folder.manifest()) else {
            return Ok(None);
        };
        let manifest = Manifest::open(&file, &self.0.keys)?;
        if manifest.version <= self.0.current {
            return Ok(None);
        }
        let Installation { kind, name, .. } = &self.0.installation;
        Ok(Some(Newer {
            version: manifest.version,
            package: manifest.package(name, kind.extension()),
        }))
    }

    fn release(&self, newer: &Newer) -> Release {
        let program = &self.0.installation.program;
        let version = newer.version;
        Release {
            version,
            size: newer.package.as_ref().ok().map(|package| package.size),
            tried: self.0.folder.state().tried(version, program),
        }
    }

    /// The next start reads it from the folder, and so does the command that
    /// runs as root. Another copy may have found a newer one in the meantime.
    fn save_manifest(&self) -> Result<(), UpdateError> {
        let file = self.memory().manifest.clone();
        file.map_or(Ok(()), |file| self.0.folder.save_manifest(&file))
    }

    /// The package in the update folder, if it is the right one. Under Windows
    /// it stays that until the file is closed.
    fn open_package(&self, package: &Package) -> Result<(PathBuf, File), UpdateError> {
        let path = self.0.folder.file(&package.file);
        let mut file = package::open(&path).map_err(|_| UpdateError::Damaged)?;
        package::check(&mut file, package)?;
        Ok((path, file))
    }

    /// Write down that `version` is about to be installed.
    fn begin(&self, version: Version) -> Result<(), UpdateError> {
        let Shared {
            installation,
            folder,
            ..
        } = &*self.0;
        folder
            .change_state(|state| state.begin(version, &installation.program))
            .map_err(|error| UpdateError::saving(&folder.file("state.toml"), &error))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Everything in there is complete after each assignment.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The end of `main`, once every window has closed. Does what was chosen with
/// [`Updater::at_exit`]. After a restart under Linux it does not return.
pub fn finish() {
    let Some((updater, plan)) = lock(&AT_EXIT).take() else {
        return;
    };
    // This process ends with all its threads, and a download that was cancelled
    // just now still has to remove its file.
    drop(updater.0.folder.lock_soon());
    if plan == AtExit::Nothing {
        return;
    }
    #[cfg(windows)]
    updater.finish(plan == AtExit::Restart);
    #[cfg(target_os = "linux")]
    if plan == AtExit::Restart {
        updater.restart();
    }
}
