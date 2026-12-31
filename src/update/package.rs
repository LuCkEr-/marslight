//! The file of a new version: how it gets here, and the check right before
//! somebody uses it.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use sha2::{Digest, Sha256};

use super::{Cancel, UpdateError, Version, folder::PART, manifest::Package, source::Source};

/// A download that is not in its place yet. It is removed unless `move_to`
/// succeeds, however the update ends.
#[derive(Debug)]
pub(super) struct Download(PathBuf);

impl Download {
    /// `beside` has a name of its own for every download, so a second copy of
    /// Marslight never writes into the same file. `progress` gets percent.
    pub fn new(
        source: &Source,
        version: Version,
        package: &Package,
        beside: &Path,
        cancel: &Cancel,
        progress: &mut dyn FnMut(u8),
    ) -> Result<Self, UpdateError> {
        let mut name = beside.as_os_str().to_owned();
        name.push(format!(".{:016x}{PART}", rand::random::<u64>()));
        let download = Self(name.into());
        let failed = |error: io::Error| UpdateError::saving(&download.0, &error);

        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&download.0).map_err(failed)?;
        let (mut received, mut shown) = (0, 0);
        progress(0);
        source.package(version, package, cancel, &mut |bytes| {
            file.write_all(bytes).map_err(failed)?;
            received += bytes.len() as u64;
            let percent = (received * 100 / package.size).min(100) as u8;
            if percent != shown {
                shown = percent;
                progress(percent);
            }
            Ok(())
        })?;
        // The old version is only replaced by something that survives a power
        // cut.
        file.sync_all().map_err(failed)?;
        drop(file);
        check(&mut open(&download.0).map_err(failed)?, package)?;
        Ok(download)
    }

    #[cfg(target_os = "linux")]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Afterwards nothing is left under the old name for `drop` to remove.
    pub fn move_to(self, place: &Path) -> io::Result<()> {
        // A virus scanner can hold on to a new program for a moment.
        for _ in 0..20 {
            match fs::rename(&self.0, place) {
                Err(error) if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied => {
                    thread::sleep(Duration::from_millis(100));
                }
                result => return result,
            }
        }
        fs::rename(&self.0, place)
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Open a package to check and then use it. Under Windows nobody can change,
/// rename or delete the file until it is closed.
pub(super) fn open(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

/// Whether a program runs from this file. Windows lets nobody write to it then.
pub(super) fn is_running(program: &Path) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    let opened = fs::OpenOptions::new().write(true).open(program);
    opened.is_err_and(|error| error.raw_os_error() == Some(SHARING_VIOLATION))
}

/// Whether this is the file that the signed update information describes.
pub(super) fn check(file: &mut impl Read, package: &Package) -> Result<(), UpdateError> {
    match copy_checked(file, &mut io::sink(), package) {
        Ok(true) => Ok(()),
        Ok(false) => Err(UpdateError::Damaged),
        Err(error) => {
            crate::log!("Update: the package cannot be read: {error}");
            Err(UpdateError::Damaged)
        }
    }
}

/// Copy a package and tell whether the copy is what the update information
/// describes. Reads at most one byte too many, whatever the source is.
pub(super) fn copy_checked(
    from: &mut impl Read,
    to: &mut impl Write,
    package: &Package,
) -> io::Result<bool> {
    let mut hash = Sha256::new();
    let mut from = from.take(package.size + 1);
    let mut copied = 0;
    let mut chunk = vec![0; 128 * 1024];
    loop {
        let read = match from.read(&mut chunk) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if read == 0 {
            break;
        }
        hash.update(&chunk[..read]);
        to.write_all(&chunk[..read])?;
        copied += read as u64;
    }
    Ok(copied == package.size && hash.finalize()[..] == package.sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::test_release::{Answer, Server};

    fn package(contents: &[u8]) -> Package {
        Package {
            file: "marslight.exe".into(),
            size: contents.len() as u64,
            sha256: Sha256::digest(contents).into(),
        }
    }

    #[test]
    fn only_the_described_file_passes() {
        let expected = package(b"new version");
        for (contents, passes) in [
            (&b"new version"[..], true),
            (b"new versiom", false),
            (b"new versio", false),
            (b"new version!", false),
            (b"", false),
        ] {
            assert_eq!(check(&mut &contents[..], &expected).is_ok(), passes);
        }
        // A file that never ends is not read to its end.
        assert_eq!(
            check(&mut io::repeat(0), &expected),
            Err(UpdateError::Damaged)
        );
    }

    #[test]
    fn a_download_leaves_nothing_behind_unless_it_is_complete() {
        let good = vec![7; 200_000];
        let mut swapped = good.clone();
        swapped[100_000] = 8;
        for (answer, expected) in [
            (Answer::Body(good.clone()), None),
            (Answer::Body(swapped), Some(UpdateError::Damaged)),
            (Answer::Body(good[1..].to_vec()), Some(UpdateError::Damaged)),
            (
                Answer::Truncated(good[..70_000].to_vec(), good.len()),
                Some(UpdateError::Interrupted),
            ),
        ] {
            let server = Server::start(move |_| answer.clone());
            let folder = tempfile::tempdir().unwrap();
            let place = folder.path().join("Größe 1.exe");
            let mut percent = Vec::new();
            let result = Download::new(
                &Source::at(&server.url),
                "0.2.0".parse().unwrap(),
                &package(&good),
                &place,
                &Cancel::default(),
                &mut |value| percent.push(value),
            );
            assert!(percent.is_sorted() && percent[0] == 0, "{percent:?}");
            match result {
                Ok(download) => {
                    assert_eq!(expected, None);
                    assert_eq!(percent.last(), Some(&100));
                    fs::write(&place, "old version").unwrap();
                    download.move_to(&place).unwrap();
                    assert_eq!(fs::read(&place).unwrap(), good);
                    fs::remove_file(&place).unwrap();
                }
                Err(error) => assert_eq!(Some(error), expected),
            }
            assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn a_place_that_cannot_be_written_is_named() {
        let server = Server::start(|_| Answer::Status(500));
        let folder = tempfile::tempdir().unwrap();
        let result = Download::new(
            &Source::at(&server.url),
            "0.2.0".parse().unwrap(),
            &package(b"new"),
            &folder.path().join("missing").join("marslight.exe"),
            &Cancel::default(),
            &mut |_| {},
        );
        let text = result.unwrap_err().to_string();
        assert!(text.contains("missing"), "{text}");
        assert!(server.requests().is_empty(), "nothing to download for");
    }

    #[cfg(windows)]
    #[test]
    fn a_program_that_runs_is_told_from_one_that_does_not() {
        let program = std::env::current_exe().unwrap();
        assert!(is_running(&program));
        let folder = tempfile::tempdir().unwrap();
        let copy = folder.path().join("copy.exe");
        assert!(!is_running(&copy), "there is none");
        fs::copy(program, &copy).unwrap();
        assert!(!is_running(&copy));
    }

    #[cfg(windows)]
    #[test]
    fn nobody_can_exchange_a_package_between_its_check_and_its_start() {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().join("marslight.exe");
        fs::write(&place, "new").unwrap();
        let held = open(&place).unwrap();
        assert!(fs::write(&place, "other").is_err());
        assert!(fs::remove_file(&place).is_err());
        assert!(fs::rename(&place, folder.path().join("away.exe")).is_err());
        assert!(fs::rename(folder.path(), folder.path().with_extension("away")).is_err());
        assert_eq!(fs::read(&place).unwrap(), b"new");
        drop(held);
        fs::write(&place, "other").unwrap();
        // Someone who can still write into it could do so after the check.
        let writer = fs::OpenOptions::new().append(true).open(&place).unwrap();
        assert!(open(&place).is_err());
        drop(writer);
    }
}
