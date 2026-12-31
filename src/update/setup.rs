//! Under Windows nothing can replace a program while it runs. So the setup
//! program of the new version starts when this one ends, waits until the file
//! is free and starts Marslight again if the user wants that.

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use super::{Newer, UpdateError, Updater, folder::Folder, package};

/// Inno Setup removes a program with this file, so it exists only where the
/// setup program has installed one.
const UNINSTALLER: &str = "unins000.dat";

impl Updater {
    /// The end of `main`.
    pub(super) fn finish(&self, relaunch: bool) {
        if windows_is_shutting_down() {
            return;
        }
        let Err(error) = self.start_setup(relaunch) else {
            return;
        };
        crate::log!("Update: {error}");
        // The user expects a window to come back.
        if relaunch && let Err(error) = start_again(&self.0.installation.program) {
            crate::log!("Update: Marslight could not be started again: {error}");
        }
    }

    /// Start the setup program, which waits until this process has ended.
    pub(super) fn start_setup(&self, relaunch: bool) -> Result<(), UpdateError> {
        let folder = &self.0.folder;
        let _lock = folder.lock_soon()?;
        self.memory().running = None;
        let alone = folder.alone()?;
        let Newer { version, package } = self.newer()?.ok_or(UpdateError::NothingToInstall)?;
        let package = package?;
        if !relaunch && package::is_running(&folder.file(&package.file)) {
            // It has waited since an earlier run and goes on now.
            return Ok(());
        }
        // Held until the setup has started, so it is the file that was checked.
        let checked = self.open_package(&package);
        // Without the note a setup that always fails would start each time. And
        // whoever sees the old version come back wants to know why.
        if checked.is_ok() || relaunch {
            self.begin(version)?;
        }
        let (setup, _held) = checked?;
        crate::log!("Update: starting the setup of {version}");
        start(&setup, &self.0.installation.program, folder, relaunch)
            .map_err(|error| UpdateError::SetupNotStarted(error.to_string()))?;
        // Until this process has ended, no other copy counts as open.
        self.memory().running = alone;
        Ok(())
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetSystemMetrics(index: i32) -> i32;
}

/// Windows ends every program soon, also one in the middle of an installation.
fn windows_is_shutting_down() -> bool {
    const SM_SHUTTINGDOWN: i32 = 0x2000;
    // SAFETY: takes a number and only reads the state of the session.
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// Where the program file really is. A link to it can be anywhere.
pub(super) fn real_program(program: PathBuf) -> PathBuf {
    let linked = program
        .symlink_metadata()
        .is_ok_and(|file| file.is_symlink());
    let target = linked.then(|| program.canonicalize().ok()).flatten();
    without_prefix(target.unwrap_or(program))
}

/// `\\?\` in front of a path means the same to Windows, but not to every
/// program that gets it as text.
fn without_prefix(path: PathBuf) -> PathBuf {
    let Some(rest) = path.to_str().and_then(|path| path.strip_prefix(r"\\?\")) else {
        return path;
    };
    match rest.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}").into(),
        None if rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        None => path,
    }
}

fn arguments(
    program_folder: &Path,
    log: Option<&Path>,
    installed: bool,
    relaunch: bool,
) -> Vec<OsString> {
    let with = |option: &str, path: &Path| {
        let mut argument = OsString::from(option);
        argument.push(path);
        argument
    };
    let mut arguments: Vec<OsString> = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"]
        .map(Into::into)
        .into();
    arguments.push(with("/DIR=", program_folder));
    arguments.extend(log.map(|log| with("/LOG=", log)));
    let place = if installed { "installed" } else { "portable" };
    arguments.push(format!("/update={place}").into());
    if relaunch {
        arguments.push("/relaunch=1".into());
    }
    arguments
}

/// Start the setup program that will replace `program`.
fn start(setup: &Path, program: &Path, folder: &Folder, relaunch: bool) -> io::Result<()> {
    let place = program.parent().unwrap_or(program);
    let installed = place.join(UNINSTALLER).exists();
    let log = folder.file("setup.log");
    // The setup gives up at once if it cannot write there, for example because
    // an earlier one is still at work.
    let log = File::create(&log).is_ok().then_some(log);
    start_alone(
        Command::new(setup)
            .args(arguments(place, log.as_deref(), installed, relaunch))
            // Not the folder that it has to change.
            .current_dir(folder.path()),
    )
}

/// The old version again, because the new one could not be installed.
fn start_again(program: &Path) -> io::Result<()> {
    start_alone(&mut Command::new(program))
}

/// Start something that goes on without this program and its terminal.
fn start_alone(command: &mut Command) -> io::Result<()> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const ACCESS_DENIED: i32 = 5;
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Some launchers put a program into a job and end everything in it when the
    // program ends. Others do not let anything leave it.
    let started = command
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
    match started {
        Err(error) if error.raw_os_error() == Some(ACCESS_DENIED) => {
            command.creation_flags(flags).spawn()
        }
        started => started,
    }
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_learns_where_the_program_is_and_what_to_do_then() {
        let (program, log) = (
            Path::new(r"D:\Spiele (alt)\Größe\Marslight"),
            Path::new(r"C:\Users\Jörg O\update\setup.log"),
        );
        let with_log = r"/LOG=C:\Users\Jörg O\update\setup.log";
        let always = [
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/SP-",
            r"/DIR=D:\Spiele (alt)\Größe\Marslight",
            with_log,
        ];
        for (installed, relaunch, rest) in [
            (true, false, &["/update=installed"][..]),
            (true, true, &["/update=installed", "/relaunch=1"]),
            (false, true, &["/update=portable", "/relaunch=1"]),
        ] {
            let expected = [&always[..], rest].concat();
            let found = arguments(program, Some(log), installed, relaunch);
            assert_eq!(found, expected);
        }
        let found = arguments(program, None, true, false);
        assert!(!found.contains(&with_log.into()), "{found:?}");
    }

    #[test]
    fn a_path_is_passed_on_in_its_common_form() {
        for (path, expected) in [
            (r"C:\apps\marslight.exe", r"C:\apps\marslight.exe"),
            (r"\\?\C:\apps\marslight.exe", r"C:\apps\marslight.exe"),
            (
                r"\\?\UNC\nas\apps\marslight.exe",
                r"\\nas\apps\marslight.exe",
            ),
            (r"\\nas\apps\marslight.exe", r"\\nas\apps\marslight.exe"),
            (
                r"\\?\Volume{0123}\marslight.exe",
                r"\\?\Volume{0123}\marslight.exe",
            ),
        ] {
            assert_eq!(without_prefix(path.into()), Path::new(expected));
        }
        let program = std::env::current_exe().unwrap();
        assert_eq!(real_program(program.clone()), without_prefix(program));
    }

    #[test]
    fn a_shutdown_is_not_seen_while_there_is_none() {
        assert!(!windows_is_shutting_down());
    }
}
