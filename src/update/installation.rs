//! How this copy of Marslight came to this computer, and whether it can replace
//! itself.

use std::path::{Path, PathBuf};

/// Where the package from `packaging/linux/deb.sh` puts the program. The rule
/// that lets it ask for a password names the same path.
pub(super) const PACKAGED_PROGRAM: &str = "/usr/bin/marslight";
/// How `packaging/windows/setup.iss` calls it.
const WINDOWS_PROGRAM: &str = "marslight.exe";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The setup program or the zip. Both are updated by the setup program.
    Windows,
    AppImage,
    /// A package for one release of Debian or Ubuntu.
    Deb,
}

impl Kind {
    /// The packaging scripts name the kind while they build. A program from
    /// anywhere else has no kind, and nothing could update it.
    fn of(name: &str) -> Option<Self> {
        match name {
            "windows" => Some(Self::Windows),
            "appimage" => Some(Self::AppImage),
            _ => name
                .strip_prefix("deb-")
                .filter(|system| !system.is_empty())
                .map(|_| Self::Deb),
        }
    }

    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Windows => ".exe",
            Self::AppImage => ".AppImage",
            Self::Deb => ".deb",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Installation {
    pub kind: Kind,
    /// The kind as the update information calls it.
    pub name: String,
    /// The file to replace: the program, or the AppImage it runs from.
    pub program: PathBuf,
    /// Why this copy only tells about new versions, if it does.
    pub obstacle: Option<String>,
}

impl Installation {
    /// `image` is the AppImage in which `program` runs. The name of the kind
    /// has to match reality, because a program can be copied out of its
    /// package.
    pub fn new(
        name: &str,
        program: PathBuf,
        image: Option<PathBuf>,
        writable: impl Fn(&Path) -> bool,
    ) -> Option<Self> {
        let kind = Kind::of(name)?;
        let own_folder = |file: &Path| {
            let folder = file.parent().unwrap_or(file);
            (!writable(folder)).then(|| {
                format!(
                    "Marslight cannot update itself, because it may not change its folder {}.",
                    folder.display()
                )
            })
        };
        // The setup program would leave this one as it is and put a second one
        // beside it.
        let other_name = |file: &Path| {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            (!name.eq_ignore_ascii_case(WINDOWS_PROGRAM)).then(|| {
                format!(
                    "Marslight cannot update itself, because its file is called {name}. Rename it to {WINDOWS_PROGRAM}."
                )
            })
        };
        let (program, obstacle) = match (kind, image) {
            (Kind::Windows, _) => {
                let obstacle = other_name(&program).or_else(|| own_folder(&program));
                (program, obstacle)
            }
            (Kind::AppImage, Some(image)) => {
                let obstacle = own_folder(&image);
                (image, obstacle)
            }
            (Kind::Deb, _) if program == Path::new(PACKAGED_PROGRAM) => (program, None),
            (Kind::AppImage, None) | (Kind::Deb, _) => (
                program,
                Some(
                    "Marslight cannot update itself, because this copy was taken out of its package."
                        .to_owned(),
                ),
            ),
        };
        Some(Self {
            kind,
            name: name.to_owned(),
            program,
            obstacle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_updates_itself_only_where_its_package_put_it() {
        let image = Some("/home/me/Marslight.AppImage");
        let mounted = "/tmp/.mount_Mars/usr/bin/marslight";
        for (name, program, image, writable, expected) in [
            // Not from a package.
            ("", PACKAGED_PROGRAM, None, true, None),
            ("flatpak", PACKAGED_PROGRAM, None, true, None),
            ("deb-", PACKAGED_PROGRAM, None, true, None),
            ("Windows", "C:/apps/marslight.exe", None, true, None),
            (
                "windows",
                "C:/apps/marslight.exe",
                None,
                true,
                Some((Kind::Windows, "C:/apps/marslight.exe", true)),
            ),
            (
                "windows",
                "C:/apps/marslight.exe",
                None,
                false,
                Some((Kind::Windows, "C:/apps/marslight.exe", false)),
            ),
            (
                "windows",
                "C:/apps/Marslight.EXE",
                None,
                true,
                Some((Kind::Windows, "C:/apps/Marslight.EXE", true)),
            ),
            (
                "windows",
                "C:/apps/marslight-0.1.0.exe",
                None,
                true,
                Some((Kind::Windows, "C:/apps/marslight-0.1.0.exe", false)),
            ),
            (
                "appimage",
                mounted,
                image,
                true,
                Some((Kind::AppImage, "/home/me/Marslight.AppImage", true)),
            ),
            (
                "appimage",
                mounted,
                image,
                false,
                Some((Kind::AppImage, "/home/me/Marslight.AppImage", false)),
            ),
            // Unpacked with --appimage-extract.
            (
                "appimage",
                "/home/me/marslight",
                None,
                true,
                Some((Kind::AppImage, "/home/me/marslight", false)),
            ),
            // The package manager writes there, not this program.
            (
                "deb-ubuntu24.04",
                PACKAGED_PROGRAM,
                None,
                false,
                Some((Kind::Deb, PACKAGED_PROGRAM, true)),
            ),
            (
                "deb-ubuntu24.04",
                "/home/me/marslight",
                None,
                true,
                Some((Kind::Deb, "/home/me/marslight", false)),
            ),
        ] {
            let found =
                Installation::new(name, program.into(), image.map(Into::into), |_| writable);
            assert_eq!(
                found.as_ref().map(|found| {
                    let place = found.program.to_str().unwrap();
                    (found.kind, place, found.obstacle.is_none())
                }),
                expected,
                "{name} {program}"
            );
        }
    }

    #[test]
    fn a_folder_that_cannot_be_changed_is_named() {
        let program = PathBuf::from("/apps/marslight.exe");
        let copy = Installation::new("windows", program, None, |folder| {
            assert_eq!(folder, Path::new("/apps"));
            false
        });
        assert!(copy.unwrap().obstacle.unwrap().contains("/apps"));
    }
}
