//! An AppImage is one file that the user put somewhere. A new version is
//! downloaded beside it, because only a rename on one file system replaces it
//! in a single step, and has to start here before it does.

use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt, chown},
    path::{Path, PathBuf},
    time::Duration,
};

use super::{UpdateError, Version, folder::PART, program::version_of};

/// The folder can be the desktop, so the file is hidden and says whose it is.
const DOWNLOAD: &str = ".marslight-update";
/// No download lives this long without a change to its file.
const ABANDONED: Duration = Duration::from_secs(60 * 60);
/// An old handheld needs a few seconds to mount and start an AppImage.
pub(super) const PATIENCE: Duration = Duration::from_secs(30);
/// `ENOEXEC`: the file is no program for this processor.
const NOT_EXECUTABLE: i32 = 8;

/// Where a download of the new `image` begins its name.
pub(super) fn beside(image: &Path) -> PathBuf {
    image.with_file_name(DOWNLOAD)
}

/// Remove what a crash or a power cut left beside `image`. Other programs keep
/// their unfinished downloads there too, and another copy can be busy with its
/// own.
pub(super) fn remove_abandoned(image: &Path) {
    let files = image.parent().and_then(|folder| fs::read_dir(folder).ok());
    for file in files.into_iter().flatten().flatten() {
        let name = file.file_name();
        let name = name.to_string_lossy();
        let own = name
            .strip_prefix(DOWNLOAD)
            .is_some_and(|rest| rest.starts_with('.') && rest.ends_with(PART));
        let old = || {
            let changed = file.metadata().and_then(|file| file.modified());
            changed.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > ABANDONED))
        };
        if own && old() {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// Give the `new` image the owner and the permissions of the `old` one and start
/// it once. It comes from the project, but this computer can still be too old
/// for it.
pub(super) fn try_out(
    new: &Path,
    old: &Path,
    version: Version,
    environment: &[(OsString, OsString)],
    patience: Duration,
) -> Result<(), UpdateError> {
    let old = fs::metadata(old).map_err(|_| UpdateError::Moved)?;
    // With "sudo", the file would belong to root and could be closed to the user.
    // Nobody else can give a file away, and nobody else needs to.
    let _ = chown(new, Some(old.uid()), Some(old.gid()));
    let mode = old.permissions().mode() & 0o777 | 0o500;
    fs::set_permissions(new, PermissionsExt::from_mode(mode))
        .map_err(|error| UpdateError::saving(new, &error))?;
    match version_of(new, environment, patience) {
        Ok(Some(answer)) if answer == version => Ok(()),
        Ok(answer) => {
            crate::log!("Update: {version} answered {answer:?} instead of its version");
            Err(UpdateError::DoesNotStart(version))
        }
        Err(error) => {
            crate::log!("Update: {version} could not be started: {error}");
            // Too little memory, for instance, says nothing about the image.
            let lasting = matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
            ) || error.raw_os_error() == Some(NOT_EXECUTABLE);
            Err(if lasting {
                UpdateError::DoesNotStart(version)
            } else {
                UpdateError::saving(new, &error)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::test_release::script;
    use std::{process::Command, time::SystemTime};

    #[test]
    fn a_new_image_gets_owner_and_permissions_of_the_old_one_and_has_to_start() {
        let folder = tempfile::tempdir().unwrap();
        let (old, new) = (folder.path().join("old"), folder.path().join("new"));
        // Only root can change the owner. Others can still choose among their
        // groups, if they are in more than one.
        let groups = Command::new("id").arg("-G").output().unwrap().stdout;
        let groups = String::from_utf8(groups).unwrap();
        let group = groups.split_whitespace().next_back().unwrap();
        script(&old, "");
        let _ = chown(&old, None, Some(group.parse().unwrap()));
        let version: Version = "0.2.0".parse().unwrap();
        for (text, mode, expected) in [
            ("echo marslight 0.2.0", 0o755, Ok(())),
            ("echo marslight 0.2.0", 0o700, Ok(())),
            // Someone starts it with `sh` or a loader.
            ("echo marslight 0.2.0", 0o644, Ok(())),
            (
                "echo marslight 0.1.0",
                0o755,
                Err(UpdateError::DoesNotStart(version)),
            ),
            ("exit 1", 0o755, Err(UpdateError::DoesNotStart(version))),
        ] {
            script(&old, "echo marslight 0.1.0");
            fs::set_permissions(&old, PermissionsExt::from_mode(mode)).unwrap();
            script(&new, text);
            fs::set_permissions(&new, PermissionsExt::from_mode(0o600)).unwrap();
            let result = try_out(&new, &old, version, &[], Duration::from_secs(5));
            assert_eq!(result, expected, "{text}");
            let given = fs::metadata(&new).unwrap();
            assert_eq!(given.permissions().mode() & 0o777, mode | 0o500);
            assert_eq!(given.gid(), fs::metadata(&old).unwrap().gid());
        }
        fs::write(&new, [0; 64]).unwrap();
        let result = try_out(&new, &old, version, &[], Duration::from_secs(5));
        assert_eq!(result, Err(UpdateError::DoesNotStart(version)));
        fs::remove_file(&old).unwrap();
        let result = try_out(&new, &old, version, &[], Duration::from_secs(5));
        assert_eq!(result, Err(UpdateError::Moved));
    }

    #[test]
    fn only_own_downloads_that_nobody_continues_are_removed() {
        let folder = tempfile::tempdir().unwrap();
        let image = folder.path().join("Marslight.AppImage");
        let hour = Duration::from_secs(60 * 60);
        for (name, age, stays) in [
            (".marslight-update.0123456789abcdef.part", 2 * hour, false),
            (".marslight-update.1123456789abcdef.part", hour / 2, true),
            (".marslight-update-notes.part", 2 * hour, true),
            ("film.part", 2 * hour, true),
            ("Marslight.AppImage", 2 * hour, true),
        ] {
            let path = folder.path().join(name);
            let file = fs::File::create(&path).unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
            remove_abandoned(&image);
            assert_eq!(path.exists(), stays, "{name}");
        }
        assert!(beside(&image).starts_with(folder.path()));
    }
}
