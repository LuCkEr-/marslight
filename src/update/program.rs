//! The program file under Linux: whether it is still the one that runs, and how
//! to start another version of it.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::Version;

/// Enough to notice that a file is not the same any more. Another copy or the
/// package manager can put a new version in the place of a running one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fingerprint([i64; 5]);

impl Fingerprint {
    pub fn of(file: &Path) -> Option<Self> {
        let file = fs::metadata(file).ok()?;
        Some(Self([
            file.dev() as i64,
            file.ino() as i64,
            file.size() as i64,
            file.mtime(),
            file.mtime_nsec(),
        ]))
    }
}

/// What a program outside of the AppImage may know. The variables of this image
/// would make the next one look for its libraries here.
pub(super) fn environment(image: Option<&OsStr>) -> Vec<(OsString, OsString)> {
    let variables = std::env::vars_os();
    match image {
        Some(mount) => for_the_next_image(variables, mount),
        None => variables.collect(),
    }
}

fn for_the_next_image(
    variables: impl Iterator<Item = (OsString, OsString)>,
    mount: &OsStr,
) -> Vec<(OsString, OsString)> {
    const OF_THE_IMAGE: [&str; 4] = ["APPDIR", "APPIMAGE", "ARGV0", "OWD"];
    let mount = Path::new(mount);
    let mut left: Vec<_> = variables
        .filter(|(name, _)| OF_THE_IMAGE.iter().all(|other| name != other))
        .filter_map(|(name, value)| {
            let inside = |path: &&[u8]| Path::new(OsStr::from_bytes(path)).starts_with(mount);
            let paths = || value.as_bytes().split(|byte| *byte == b':');
            if !paths().any(|path| inside(&path)) {
                return Some((name, value));
            }
            let rest: Vec<_> = paths().filter(|path| !inside(path)).collect();
            (!rest.is_empty()).then(|| (name, OsString::from_vec(rest.join(&b':'))))
        })
        .collect();
    // This image was started with --appimage-extract-and-run, usually because
    // nothing here can mount it. So the next one has to unpack itself as well.
    let folder = mount.file_name().unwrap_or_default();
    if folder.as_bytes().starts_with(b"appimage_extracted_") {
        left.push(("APPIMAGE_EXTRACT_AND_RUN".into(), "1".into()));
    }
    left
}

/// Start a program with `--version` and return what it says it is. `None` if it
/// does not start, says something else or takes longer than `patience`.
pub(super) fn version_of(
    program: &Path,
    environment: &[(OsString, OsString)],
    patience: Duration,
) -> io::Result<Option<Version>> {
    let deadline = Instant::now() + patience;
    let mut child = start(program, environment, deadline)?;
    let output = child.stdout.take();
    let (sender, answer) = mpsc::sync_channel(1);
    // The program can leave others behind that keep its output open, so this
    // must not wait for the end of it.
    let reader = thread::Builder::new().spawn(move || {
        // Without a helper to mount it, an AppImage started by root says so
        // here first, and then mounts itself.
        let answer = output.and_then(|output| {
            let mut lines = BufReader::new(output.take(4096)).lines();
            lines.find_map(|line| line.ok()?.strip_prefix("marslight ")?.parse().ok())
        });
        let _ = sender.send(answer);
    });
    let left = |deadline: Instant| deadline.saturating_duration_since(Instant::now());
    let version = match reader {
        Ok(_) => answer.recv_timeout(left(deadline)).unwrap_or_default(),
        Err(_) => None,
    };
    let finished = loop {
        match child.try_wait()? {
            Some(status) => break status.success(),
            None if left(deadline).is_zero() => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    };
    Ok(version.filter(|_| finished))
}

fn start(
    program: &Path,
    environment: &[(OsString, OsString)],
    deadline: Instant,
) -> io::Result<Child> {
    loop {
        let child = Command::new(program)
            .arg("--version")
            .env_clear()
            .envs(environment.iter().map(|(name, value)| (name, value)))
            // AppImageLauncher would ask the user what to do with this file.
            .env("APPIMAGELAUNCHER_DISABLE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match child {
            // Another thread that starts a program at this moment has a copy of
            // the handle that wrote the file, until its program runs.
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::test_release::script;

    #[test]
    fn nothing_of_the_old_image_reaches_the_new_one() {
        let mount = "/tmp/.mount_MarsAb";
        let variables = [
            ("APPDIR", mount),
            ("APPIMAGE", "/home/me/Marslight.AppImage"),
            ("ARGV0", "./Marslight.AppImage"),
            ("OWD", "/home/me"),
            ("HOME", "/home/me"),
            ("EMPTY", ""),
            ("LD_LIBRARY_PATH", "/tmp/.mount_MarsAb/usr/lib:/opt/lib:"),
            ("LIBVA_DRIVERS_PATH", "/tmp/.mount_MarsAb/usr/lib/dri"),
            ("PATH", "/usr/bin:/bin"),
            ("OTHER_IMAGE", "/tmp/.mount_MarsAbc/usr/lib"),
        ];
        let left = for_the_next_image(
            variables
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
            OsStr::new(mount),
        );
        let expected = [
            ("HOME", "/home/me"),
            ("EMPTY", ""),
            ("LD_LIBRARY_PATH", "/opt/lib:"),
            ("PATH", "/usr/bin:/bin"),
            ("OTHER_IMAGE", "/tmp/.mount_MarsAbc/usr/lib"),
        ];
        assert_eq!(
            left,
            expected.map(|(name, value)| (name.into(), value.into()))
        );
    }

    #[test]
    fn an_image_that_unpacked_itself_starts_the_next_one_in_the_same_way() {
        let mount = "/tmp/appimage_extracted_0123456789abcdef";
        let variables = [
            ("APPDIR", mount),
            (
                "LD_LIBRARY_PATH",
                "/tmp/appimage_extracted_0123456789abcdef/usr/lib",
            ),
            ("HOME", "/home/me"),
        ];
        let left = for_the_next_image(
            variables
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
            OsStr::new(mount),
        );
        let expected = [("HOME", "/home/me"), ("APPIMAGE_EXTRACT_AND_RUN", "1")];
        assert_eq!(
            left,
            expected.map(|(name, value)| (name.into(), value.into()))
        );
    }

    #[test]
    fn a_program_is_asked_for_its_version_with_a_time_limit() {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("Größe 1");
        let new: Version = "0.2.0".parse().unwrap();
        for (text, expected) in [
            ("echo marslight 0.2.0", Some(new)),
            // An AppImage leaves a process behind that has the output open.
            ("sleep 20 & echo marslight 0.2.0", Some(new)),
            // Its runtime found no fusermount and could do without.
            (
                "echo 'Error: No suitable fusermount binary found'; echo marslight 0.2.0",
                Some(new),
            ),
            ("echo marslight 0.2.0; exit 1", None),
            ("echo marslight 0.2.0; kill -SEGV $$", None),
            ("echo 0.2.0", None),
            ("echo marslight new", None),
            ("echo 'cannot mount' >&2; exit 127", None),
            ("exec yes marslight", None),
            ("exec sleep 20", None),
            ("echo marslight 0.2.0; exec sleep 20", None),
            (
                "[ \"$1\" = --version ] && echo \"marslight $NEXT\"",
                Some(new),
            ),
            // Nobody has heard of the file that is tried here, so nothing may
            // ask about it.
            (
                "[ \"$APPIMAGELAUNCHER_DISABLE\" = 1 ] && echo marslight 0.2.0",
                Some(new),
            ),
        ] {
            script(&program, text);
            let began = Instant::now();
            let environment = [("NEXT".into(), "0.2.0".into())];
            let version = version_of(&program, &environment, Duration::from_secs(2));
            assert_eq!(version.unwrap(), expected, "{text}");
            assert!(began.elapsed() < Duration::from_secs(10), "{text}");
        }
        fs::write(&program, "no program").unwrap();
        assert!(version_of(&program, &[], Duration::from_secs(2)).is_err());
    }

    #[test]
    fn a_new_file_in_the_same_place_is_noticed() {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("marslight");
        assert_eq!(Fingerprint::of(&program), None);
        fs::write(&program, "one").unwrap();
        let before = Fingerprint::of(&program);
        assert_eq!(Fingerprint::of(&program), before);
        fs::write(folder.path().join("next"), "two").unwrap();
        fs::rename(folder.path().join("next"), &program).unwrap();
        assert_ne!(Fingerprint::of(&program), before);
    }
}
