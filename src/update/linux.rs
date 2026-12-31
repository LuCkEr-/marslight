//! What an update does under Linux with the two kinds of packages.

use std::{
    ffi::{OsString, c_int},
    fs,
    os::unix::process::CommandExt,
    path::Path,
    process::Command,
};

use super::{
    Cancel, Newer, Next, Shared, UpdateError, Updater, Version, appimage, deb,
    folder::State,
    manifest::Package,
    package::Download,
    program::{self, Fingerprint},
};

unsafe extern "C" {
    fn fcntl(file: c_int, command: c_int, ...) -> c_int;
}

/// The runtime of an AppImage keeps its mount for as long as the program in it
/// has a certain pipe open. The next program would inherit the pipe and with it
/// the old image.
fn pass_no_files_on() {
    const F_SETFD: c_int = 2;
    const FD_CLOEXEC: c_int = 1;
    let files = fs::read_dir("/proc/self/fd");
    for file in files.into_iter().flatten().flatten() {
        let number = file.file_name();
        if let Some(number) = number.to_str().and_then(|name| name.parse().ok())
            && number > 2
        {
            // SAFETY: takes three numbers and only marks the file, so it stays
            // open for whoever still uses it. It fails if it was just closed.
            unsafe { fcntl(number, F_SETFD, FD_CLOEXEC) };
        }
    }
}

impl Updater {
    fn environment(&self) -> Vec<(OsString, OsString)> {
        program::environment(self.0.mount.as_deref())
    }

    /// Another copy or the package manager was faster, so only this process is
    /// still the old version.
    pub(super) fn is_replaced_by(&self, version: Version) -> bool {
        let program = &self.0.installation.program;
        let now = Fingerprint::of(program);
        if now.is_none() || now == self.0.fingerprint {
            return false;
        }
        program::version_of(program, &self.environment(), appimage::PATIENCE)
            .is_ok_and(|found| found.is_some_and(|found| found >= version))
    }

    pub(super) fn replace_image(
        &self,
        version: Version,
        package: &Package,
        progress: &mut dyn FnMut(u8),
        cancel: &Cancel,
    ) -> Result<Next, UpdateError> {
        let Shared {
            installation,
            folder,
            source,
            ..
        } = &*self.0;
        let image = &installation.program;
        if !image.exists() {
            return Err(UpdateError::Moved);
        }
        // Only the window calls `start`, which does this as well.
        appimage::remove_abandoned(image);
        let beside = appimage::beside(image);
        let download = Download::new(source, version, package, &beside, cancel, progress)?;
        let environment = self.environment();
        let started = appimage::try_out(
            download.path(),
            image,
            version,
            &environment,
            appimage::PATIENCE,
        );
        if let Err(UpdateError::DoesNotStart(_)) = started {
            let _ = folder.change_state(|state| state.rejected = Some(version));
        }
        started?;
        if cancel.is_cancelled() {
            return Err(UpdateError::Cancelled);
        }
        // The update works without this note. Only the news of it needs it.
        let _ = self.begin(version);
        download.move_to(image).map_err(|error| {
            let _ = folder.change_state(State::reported);
            UpdateError::saving(image, &error)
        })?;
        crate::log!("Update: the AppImage is now {version}");
        Ok(Next::Restart)
    }

    pub(super) fn install_deb(&self, pkexec: &Path) -> Result<Next, UpdateError> {
        let folder = &self.0.folder;
        let _lock = folder.lock()?;
        let Newer { version, package } = self.newer()?.ok_or(UpdateError::NothingToInstall)?;
        if self.is_replaced_by(version) {
            return Ok(Next::Restart);
        }
        self.open_package(&package?)?;
        self.save_manifest()?;
        let before = folder.state();
        let _ = self.begin(version);
        crate::log!("Update: installing the package of {version}");
        match deb::install(pkexec, folder.path()) {
            Ok(()) => Ok(Next::Restart),
            Err(error) => {
                let _ = folder.change_state(|state| {
                    if error.is_cancelled() {
                        *state = before;
                    } else {
                        // The interface shows the error right away.
                        state.reported();
                    }
                });
                Err(error)
            }
        }
    }

    /// Become the new version. The process stays the same one, so a launcher
    /// such as Steam does not think that Marslight has ended.
    pub(super) fn restart(&self) {
        let program = &self.0.installation.program;
        crate::log!("Update: restarting");
        crate::logging::flush();
        pass_no_files_on();
        let error = Command::new(program)
            .env_clear()
            .envs(self.environment())
            .exec();
        crate::log!("Update: Marslight could not be started again: {error}");
    }
}
