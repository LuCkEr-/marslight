//! The package of a distribution belongs to its package manager, which only
//! root may use. `pkexec` asks for the password and starts Marslight as root
//! with one hidden command. That command does the rest.
//!
//! Anyone can call the command, with any folder and while they change what is
//! in it. So it takes nothing from there but bytes: the update information
//! counts once it is signed by the key in this program, and the package once a
//! copy that nobody else can reach has the right hash.

use std::{
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use super::{
    UpdateError, Version,
    folder::read_small,
    installation::{Kind, PACKAGED_PROGRAM},
    manifest::{Keys, Manifest},
    package::copy_checked,
};

/// The rule in `packaging/linux` allows exactly this command.
pub(crate) const ROOT_COMMAND: &str = "install-update";

// From `fcntl.h`. ARM and PowerPC have their own number for the first.
const O_NOFOLLOW: i32 = if cfg!(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc64"
)) {
    0o100_000
} else {
    0o400_000
};
const O_NONBLOCK: i32 = 0o4_000;

/// Ask for the password and install what is in `folder`. If that is not
/// possible, the advice is the same command and not `apt`, which would install
/// whatever somebody has put into the folder.
pub(super) fn install(pkexec: &Path, folder: &Path) -> Result<(), UpdateError> {
    let by_hand = |reason| UpdateError::ByHand {
        reason,
        command: format!("sudo {PACKAGED_PROGRAM} {ROOT_COMMAND} {}", quoted(folder)),
    };
    let output = Command::new(pkexec)
        .args([PACKAGED_PROGRAM, ROOT_COMMAND])
        .arg(folder)
        .stdin(Stdio::null())
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            crate::log!("Update: pkexec does not start: {error}");
            return Err(by_hand("This system cannot ask for your password here."));
        }
    };
    for text in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(text);
        let lines: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
        // The end of the output says what went wrong.
        for line in &lines[lines.len().saturating_sub(20)..] {
            crate::log!("Update: {line}");
        }
    }
    match output.status.code() {
        Some(0) => Ok(()),
        // The two codes of pkexec itself, from its manual.
        Some(126) => Err(UpdateError::Cancelled),
        Some(127) => Err(by_hand("The system did not allow the update.")),
        _ => Err(by_hand("The system could not install the update.")),
    }
}

/// For a shell. The user name in the path can contain anything.
fn quoted(path: &Path) -> String {
    let path = path.to_string_lossy();
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    if path.chars().all(plain) {
        path.into_owned()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// What the command relies on. All of it belongs to root or to this program.
pub(super) struct Root {
    /// The kind of package this program came in.
    pub kind: String,
    pub current: Version,
    pub keys: Keys,
    /// A folder in which only root can create anything. Not `/tmp`, and never
    /// one that a variable names.
    pub scratch: PathBuf,
    pub apt: PathBuf,
}

impl Root {
    pub fn new(kind: &str, current: Version) -> Self {
        Self {
            kind: kind.to_owned(),
            current,
            keys: Keys::built_in(),
            scratch: "/run".into(),
            apt: "/usr/bin/apt-get".into(),
        }
    }

    pub fn install(&self, folder: &Path) -> Result<Version, UpdateError> {
        // The current folder belongs to the caller as well.
        if !folder.is_absolute() {
            return Err(UpdateError::NotFound);
        }
        let manifest = open_untrusted(&folder.join("update.toml"))
            .and_then(read_small)
            .map_err(|_| UpdateError::NotFound)?;
        let manifest = Manifest::open(&manifest, &self.keys)?;
        if manifest.version <= self.current {
            return Err(UpdateError::NothingToInstall);
        }
        let package = manifest.package(&self.kind, Kind::Deb.extension())?;
        let mut from =
            open_untrusted(&folder.join(&package.file)).map_err(|_| UpdateError::Damaged)?;

        let private = PrivateFolder::new(&self.scratch)?;
        let copy = private.0.join("marslight.deb");
        let failed = |error: io::Error| UpdateError::saving(&copy, &error);
        let mut to = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&copy)
            .map_err(failed)?;
        if !copy_checked(&mut from, &mut to, &package).map_err(failed)? {
            return Err(UpdateError::Damaged);
        }
        drop(to);
        self.run_apt(&copy)?;
        Ok(manifest.version)
    }

    /// If dpkg stops halfway, nothing can be installed on this computer any more.
    /// It stops when nobody reads its output or when Ctrl+C reaches it, and
    /// whoever waits for this command can end at any time. So the output goes to
    /// a file first, and a terminal does not reach another process group.
    fn run_apt(&self, package: &Path) -> Result<(), UpdateError> {
        let log = package.with_file_name("apt.log");
        let unsaved = |error: io::Error| UpdateError::saving(&log, &error);
        let output = File::create(&log).map_err(unsaved)?;
        let status = Command::new(&self.apt)
            .arg("install")
            // Nobody is there to answer. An update that wants to remove other
            // packages is one to look at, so it stops instead.
            .args(["--yes", "--no-remove"])
            .args(["-o", "DPkg::Lock::Timeout=120"])
            // Keep what an administrator changed, also in files that only a
            // later version brings.
            .args(["-o", "Dpkg::Options::=--force-confdef"])
            .args(["-o", "Dpkg::Options::=--force-confold"])
            .args(["-o", "Dpkg::Use-Pty=0"])
            .arg(package)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("HOME", "/root")
            .env("LC_ALL", "C.UTF-8")
            .env("DEBIAN_FRONTEND", "noninteractive")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(output.try_clone().map_err(unsaved)?)
            .stderr(output)
            .process_group(0)
            .status()
            .map_err(|error| UpdateError::PackageManager(error.to_string()))?;
        let _ = fs::read(&log).and_then(|text| io::stderr().write_all(&text));
        if status.success() {
            Ok(())
        } else {
            Err(UpdateError::PackageManager(status.to_string()))
        }
    }
}

/// Open a file that someone else controls. A link could lead to any file, and
/// opening a pipe or a device can wait for ever or do something by itself.
fn open_untrusted(path: &Path) -> io::Result<File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Removed again however the installation ends.
struct PrivateFolder(PathBuf);

impl PrivateFolder {
    fn new(parent: &Path) -> Result<Self, UpdateError> {
        let path = parent.join(format!("marslight-update-{:016x}", rand::random::<u64>()));
        // Fails if anything has that name already.
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|error| UpdateError::saving(&path, &error))?;
        Ok(Self(path))
    }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::test_release::{Signer, script};
    use std::os::unix::fs::symlink;

    const KIND: &str = "deb-ubuntu24.04";
    const FILE: &str = "marslight_0.2.0-1.ubuntu24.04_amd64.deb";

    /// A folder as the user's copy leaves it, and a stand-in for apt-get that
    /// writes down how it was called.
    struct Fixture {
        directory: tempfile::TempDir,
        signer: Signer,
        root: Root,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path();
            for folder in ["update", "run"] {
                fs::create_dir(path.join(folder)).unwrap();
            }
            let signer = Signer::new();
            let root = Root {
                kind: KIND.into(),
                current: "0.1.0".parse().unwrap(),
                keys: signer.keys(),
                scratch: path.join("run"),
                apt: path.join("apt-get"),
            };
            let log = path.join("log");
            script(
                &root.apt,
                &format!(
                    "for last; do :; done\nexec >'{}'\necho \"$@\"\npwd\nenv | LC_ALL=C sort\n\
                     stat -c %a \"$last\" \"${{last%/*}}\"\ncat \"$last\"",
                    log.display()
                ),
            );
            let fixture = Self {
                directory,
                signer,
                root,
            };
            fixture.release("0.2.0", KIND);
            fs::write(fixture.folder().join(FILE), "package").unwrap();
            fixture
        }

        fn folder(&self) -> PathBuf {
            self.directory.path().join("update")
        }

        fn release(&self, version: &str, kind: &str) {
            let manifest = self.signer.release(version, kind, FILE, b"package");
            fs::write(self.folder().join("update.toml"), manifest).unwrap();
        }

        /// How apt-get was called, if it was.
        fn log(&self) -> Option<String> {
            fs::read_to_string(self.directory.path().join("log")).ok()
        }

        fn refuses(&self, folder: &Path, case: &str) -> UpdateError {
            let error = self.root.install(folder).expect_err(case);
            assert_eq!(self.log(), None, "{case}");
            let left = fs::read_dir(&self.root.scratch).unwrap().count();
            assert_eq!(left, 0, "{case}");
            error
        }
    }

    #[test]
    fn a_newer_signed_package_is_installed_from_a_private_copy() {
        let fixture = Fixture::new();
        let version = fixture.root.install(&fixture.folder()).unwrap();
        assert_eq!(version.to_string(), "0.2.0");
        let log = fixture.log().unwrap();
        let mut lines = log.lines();
        let command = lines.next().unwrap();
        assert!(command.starts_with("install --yes --no-remove "));
        let copy = Path::new(command.split(' ').next_back().unwrap());
        assert!(copy.starts_with(&fixture.root.scratch), "{command}");
        assert_eq!(lines.next(), Some("/"));
        // Nothing of the environment of the caller, which has a HOME too.
        let variables: Vec<_> = lines
            .by_ref()
            .take_while(|line| line.contains('='))
            .collect();
        assert!(variables.contains(&"HOME=/root"));
        assert!(variables.contains(&"DEBIAN_FRONTEND=noninteractive"));
        assert!(!log.contains("CARGO"), "{log}");
        assert!(log.ends_with("600\n700\npackage"), "{log}");
        assert_eq!(fs::read_dir(&fixture.root.scratch).unwrap().count(), 0);
    }

    #[test]
    fn the_package_manager_does_not_depend_on_whoever_waits_for_it() {
        let fixture = Fixture::new();
        let log = fixture.directory.path().join("log");
        // The fifth number is the process group.
        let text = "(readlink /proc/$$/fd/1 /proc/$$/fd/2; cut -d' ' -f5 /proc/$$/stat; echo $$)";
        script(&fixture.root.apt, &format!("{text} >'{}'", log.display()));
        fixture.root.install(&fixture.folder()).unwrap();
        let log = fixture.log().unwrap();
        let [output, errors, group, process] = log.lines().collect::<Vec<_>>()[..] else {
            panic!("{log}");
        };
        assert!(
            Path::new(output).starts_with(&fixture.root.scratch),
            "{log}"
        );
        assert_eq!(errors, output);
        assert_eq!(group, process);
    }

    #[test]
    fn root_installs_nothing_that_is_not_signed_newer_and_of_its_own_kind() {
        let fixture = Fixture::new();
        let folder = fixture.folder();
        for (version, kind, expected) in [
            ("0.1.0", KIND, UpdateError::NothingToInstall),
            ("0.0.9", KIND, UpdateError::NothingToInstall),
            (
                "0.2.0",
                "deb-ubuntu22.04",
                UpdateError::NoPackage("0.2.0".parse().unwrap()),
            ),
        ] {
            fixture.release(version, kind);
            assert_eq!(fixture.refuses(&folder, version), expected);
        }
        let stranger = Signer::new().release("0.2.0", KIND, FILE, b"package");
        fs::write(folder.join("update.toml"), stranger).unwrap();
        assert_eq!(fixture.refuses(&folder, "stranger"), UpdateError::NotSigned);
        fs::write(folder.join("update.toml"), vec![b'#'; 1 << 20]).unwrap();
        assert_eq!(fixture.refuses(&folder, "large"), UpdateError::NotFound);

        fixture.release("0.2.0", KIND);
        for contents in ["packagf", "packag", "package!", ""] {
            fs::write(folder.join(FILE), contents).unwrap();
            assert_eq!(fixture.refuses(&folder, contents), UpdateError::Damaged);
        }
    }

    #[test]
    fn root_follows_no_link_and_opens_no_pipe() {
        let fixture = Fixture::new();
        let folder = fixture.folder();
        for name in ["update.toml", FILE] {
            let (file, away) = (folder.join(name), fixture.directory.path().join("away"));
            fs::rename(&file, &away).unwrap();
            fixture.refuses(&folder, "missing");
            symlink(&away, &file).unwrap();
            fixture.refuses(&folder, "a link to the right file");
            fs::remove_file(&file).unwrap();
            fs::create_dir(&file).unwrap();
            fixture.refuses(&folder, "a folder");
            fs::remove_dir(&file).unwrap();
            // Would wait for ever for someone who writes into it.
            let made = Command::new("mkfifo").arg(&file).status().unwrap();
            assert!(made.success());
            fixture.refuses(&folder, "a pipe");
            fs::remove_file(&file).unwrap();
            fs::rename(&away, &file).unwrap();
        }
        fixture.refuses(Path::new("update"), "relative");
        fixture.refuses(Path::new(""), "empty");
        fixture.refuses(Path::new("/dev"), "devices");
        assert!(fixture.root.install(&folder).is_ok());
    }

    #[test]
    fn a_failed_package_manager_is_reported_and_leaves_no_copy() {
        let fixture = Fixture::new();
        script(&fixture.root.apt, "exit 100");
        let error = fixture.refuses(&fixture.folder(), "exit code");
        assert!(matches!(error, UpdateError::PackageManager(_)));
        assert!(error.to_string().contains("100"));
        fs::remove_file(&fixture.root.apt).unwrap();
        let error = fixture.refuses(&fixture.folder(), "no apt-get");
        assert!(matches!(error, UpdateError::PackageManager(_)));
    }

    #[test]
    fn the_answer_of_pkexec_is_translated() {
        let directory = tempfile::tempdir().unwrap();
        let pkexec = directory.path().join("pkexec");
        let folder = Path::new("/home/Jörg O'Neil/.cache/marslight/update");
        let log = directory.path().join("log");
        let run = |code: &str| {
            script(
                &pkexec,
                &format!("echo \"$@\" >'{}'\nexit {code}", log.display()),
            );
            install(&pkexec, folder)
        };
        assert_eq!(run("0"), Ok(()));
        assert_eq!(
            fs::read_to_string(&log).unwrap().trim_end(),
            format!("{PACKAGED_PROGRAM} {ROOT_COMMAND} {}", folder.display())
        );
        assert_eq!(run("126"), Err(UpdateError::Cancelled));
        for code in ["127", "1", "100"] {
            let text = run(code).unwrap_err().to_string();
            let folder = r"'/home/Jörg O'\''Neil/.cache/marslight/update'";
            let command = format!("run: sudo /usr/bin/marslight install-update {folder}");
            assert!(text.ends_with(&command), "{text}");
        }
        fs::remove_file(&pkexec).unwrap();
        let error = install(&pkexec, Path::new("/home/me/update")).unwrap_err();
        let text = error.to_string();
        assert!(text.ends_with("install-update /home/me/update"), "{text}");
    }
}
