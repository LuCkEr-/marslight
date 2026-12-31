//! Whole updates against a server on loopback that has its own key.

use std::fs;

use super::{
    test_release::{Answer, Server, Signer},
    *,
};

/// The kind that downloads into the update folder on this system.
const NAME: &str = if cfg!(windows) {
    "windows"
} else {
    "deb-ubuntu24.04"
};
const FILE: &str = if cfg!(windows) {
    "marslight-0.2.0-windows-x86_64-setup.exe"
} else {
    "marslight_0.2.0-1.ubuntu24.04_amd64.deb"
};

struct Project {
    directory: tempfile::TempDir,
    signer: Signer,
    server: Server,
    /// What the server offers: the update information and the package.
    offer: Arc<Mutex<(Vec<u8>, Answer)>>,
}

impl Project {
    fn new() -> Self {
        let offer = Arc::new(Mutex::new((Vec::new(), Answer::Status(404))));
        let served = Arc::clone(&offer);
        let server = Server::start(move |path| {
            let (manifest, package) = lock(&served).clone();
            if path.ends_with("/update.toml") {
                Answer::Body(manifest)
            } else {
                package
            }
        });
        Self {
            directory: tempfile::Builder::new()
                .prefix("Größe 1 ")
                .tempdir()
                .unwrap(),
            signer: Signer::new(),
            server,
            offer,
        }
    }

    /// A project that offers a new version for copies of the kind `NAME`.
    fn with_release() -> Self {
        let project = Self::new();
        project.release("0.2.0", NAME, FILE, b"package");
        project
    }

    fn release(&self, version: &str, kind: &str, file: &str, package: &[u8]) {
        let manifest = self.signer.release(version, kind, file, package);
        *lock(&self.offer) = (manifest, Answer::Body(package.to_vec()));
    }

    fn answer_with(&self, answer: Answer) {
        lock(&self.offer).1 = answer;
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// A copy of version 0.1.0, or of another one.
    fn copy_of(&self, version: &str, kind: Kind, name: &str, program: PathBuf) -> Updater {
        let folder = Folder::new(self.path("update"));
        Updater(Arc::new(Shared {
            current: version.parse().unwrap(),
            memory: Mutex::new(Memory {
                running: folder.announce().unwrap(),
                ..Memory::default()
            }),
            folder,
            source: Source::at(&self.server.url),
            keys: self.signer.keys(),
            #[cfg(target_os = "linux")]
            mount: None,
            #[cfg(target_os = "linux")]
            fingerprint: program::Fingerprint::of(&program),
            installation: Installation {
                kind,
                name: name.into(),
                program,
                obstacle: None,
            },
        }))
    }

    fn copy(&self) -> Updater {
        self.version("0.1.0")
    }

    fn version(&self, version: &str) -> Updater {
        let kind = if cfg!(windows) {
            Kind::Windows
        } else {
            Kind::Deb
        };
        self.copy_of(version, kind, NAME, self.path("marslight"))
    }

    /// How many packages were downloaded.
    fn downloads(&self) -> usize {
        let requests = self.server.requests();
        requests
            .iter()
            .filter(|request| request.starts_with("GET /download/"))
            .count()
    }
}

fn check(updater: &Updater) -> Result<Option<Release>, UpdateError> {
    updater.check(&Cancel::default())
}

fn prepare(updater: &Updater) -> Result<Next, UpdateError> {
    updater.prepare(&mut |_| {}, &Cancel::default())
}

const READY: Next = if cfg!(windows) {
    Next::Close
} else {
    Next::Install
};

#[test]
fn only_a_newer_version_is_offered() {
    let project = Project::with_release();
    let new = "0.2.0".parse().unwrap();
    for (current, found) in [("0.1.0", true), ("0.2.0", false), ("0.10.0", false)] {
        let copy = project.version(current);
        assert!(copy.check_is_due() || current != "0.1.0");
        let expected = found.then_some(Release {
            version: new,
            size: Some(7),
            tried: Tried::NotYet,
        });
        assert_eq!(check(&copy), Ok(expected), "{current}");
        assert!(!copy.check_is_due());
        assert!(copy.last_check().unwrap().elapsed().unwrap() < Duration::from_secs(60));
        let result = prepare(&copy);
        assert_eq!(result.is_ok(), found, "{current}: {result:?}");
    }
    assert_eq!(project.downloads(), 1);
}

#[test]
fn a_failed_check_changes_nothing_and_is_repeated_later() {
    let project = Project::with_release();
    let copy = project.copy();
    let good = lock(&project.offer).0.clone();
    let stranger = Signer::new().release("0.3.0", NAME, FILE, b"package");
    for (manifest, expected) in [
        (stranger, UpdateError::NotSigned),
        (Vec::new(), UpdateError::NotSigned),
        (
            project.signer.sign("version = \"new\""),
            UpdateError::Unreadable,
        ),
    ] {
        lock(&project.offer).0 = manifest;
        assert_eq!(check(&copy), Err(expected));
        assert_eq!(copy.last_check(), None);
        assert!(!copy.check_is_due(), "not again right away");
        assert_eq!(copy.start().release, None);
    }
    assert!(project.copy().check_is_due(), "but at the next start");

    lock(&project.offer).0 = good;
    assert!(check(&copy).unwrap().is_some());
    assert!(!copy.check_is_due());
}

/// Otherwise it would say that it is up to date, for ever.
#[test]
fn a_version_without_a_package_for_this_copy_is_reported_all_the_same() {
    let project = Project::new();
    project.release("0.2.0", "windows-arm", "marslight.exe", b"package");
    let copy = project.copy();
    let version = "0.2.0".parse().unwrap();
    let expected = Release {
        version,
        size: None,
        tried: Tried::NotYet,
    };
    assert_eq!(check(&copy), Ok(Some(expected)));
    for copy in [&copy, &project.copy()] {
        let start = copy.start();
        assert_eq!((start.release, start.next), (Some(expected), None));
        assert_eq!(prepare(copy), Err(UpdateError::NoPackage(version)));
    }
    assert_eq!(project.downloads(), 0);
}

#[test]
fn a_cancelled_check_does_not_count_as_a_failure() {
    let project = Project::with_release();
    let copy = project.copy();
    let cancel = Cancel::default();
    cancel.cancel();
    assert_eq!(copy.check(&cancel), Err(UpdateError::Cancelled));
    assert!(copy.check_is_due());
}

#[test]
fn a_package_is_downloaded_once_and_found_again_at_the_next_start() {
    let project = Project::with_release();
    let copy = project.copy();
    assert_eq!(copy.start(), Start::default());
    assert_eq!(prepare(&copy), Err(UpdateError::NothingToInstall));
    let release = check(&copy).unwrap();
    let next = project.copy().start();
    assert_eq!((next.release, next.next), (release, None));
    for expected in [&[0, 100][..], &[]] {
        let mut percents = Vec::new();
        let next = copy.prepare(&mut |percent| percents.push(percent), &Cancel::default());
        assert_eq!((next, &percents[..]), (Ok(READY), expected));
    }
    let next = project.copy().start();
    assert_eq!((next.release, next.next), (release, Some(READY)));
    assert_eq!(prepare(&project.copy()), Ok(READY));
    assert_eq!(project.downloads(), 1);

    // Someone else wrote into the folder.
    let package = project.path("update").join(FILE);
    fs::write(&package, "packagf").unwrap();
    assert_eq!(project.copy().start().next, None);
    assert_eq!(prepare(&copy), Ok(READY));
    assert_eq!(fs::read(&package).unwrap(), b"package");
    assert_eq!(project.downloads(), 2);

    // The new version has no use for it any more.
    assert_eq!(project.version("0.2.0").start(), Start::default());
    assert!(!package.exists());
}

#[test]
fn a_download_that_fails_or_is_cancelled_leaves_the_old_state() {
    let project = Project::with_release();
    let copy = project.copy();
    let release = check(&copy).unwrap();
    let hour = 60 * 60;
    for (answer, expected, soon) in [
        // Not again before the next daily check.
        (
            Answer::Body(b"packagf".to_vec()),
            UpdateError::Damaged,
            false,
        ),
        (
            Answer::Body(b"packag".to_vec()),
            UpdateError::Damaged,
            false,
        ),
        (
            Answer::Body(b"package!".to_vec()),
            UpdateError::Damaged,
            false,
        ),
        (
            Answer::Truncated(b"pack".to_vec(), 7),
            UpdateError::Interrupted,
            true,
        ),
        (Answer::Status(404), UpdateError::NotFound, true),
    ] {
        project.answer_with(answer);
        assert_eq!(prepare(&copy), Err(expected));
        assert!(!copy.check_is_due());
        let failed = copy.memory().failed;
        let later = folder::now() + hour;
        assert_eq!(folder::is_due(copy.checked(), failed, later), soon);
        let start = project.copy().start();
        assert_eq!((start.release, start.next), (release, None));
    }

    project.answer_with(Answer::Stalled(b"pack".to_vec(), 7));
    let cancel = Cancel::default();
    thread::scope(|scope| {
        scope.spawn(|| {
            while project.downloads() < 6 {
                thread::sleep(Duration::from_millis(5));
            }
            // Meanwhile another window leaves it alone.
            assert_eq!(check(&project.copy()), Err(UpdateError::Busy));
            assert_eq!(prepare(&project.copy()), Err(UpdateError::Busy));
            assert_eq!(project.copy().start().release, release);
            cancel.cancel();
        });
        let result = copy.prepare(&mut |_| {}, &cancel);
        assert_eq!(result, Err(UpdateError::Cancelled));
    });
    let left = fs::read_dir(project.path("update")).unwrap();
    for file in left {
        let name = file.unwrap().file_name().into_string().unwrap();
        assert!(!name.contains("marslight"), "{name}");
    }
    project.answer_with(Answer::Body(b"package".to_vec()));
    assert_eq!(prepare(&copy), Ok(READY));
}

/// A virus scanner can take a new program away, for example.
#[test]
fn a_package_that_cannot_be_kept_is_not_downloaded_every_hour() {
    let project = Project::with_release();
    let copy = project.copy();
    check(&copy).unwrap();
    // Something else is in its place and cannot be replaced.
    fs::create_dir(project.path("update").join(FILE)).unwrap();
    let error = prepare(&copy).unwrap_err();
    assert!(matches!(error, UpdateError::NotSaved { .. }), "{error:?}");
    assert_eq!(project.downloads(), 1);
    let (failed, later) = (copy.memory().failed, folder::now() + 60 * 60);
    assert!(!folder::is_due(copy.checked(), failed, later));
}

/// `main` ends the process right after `finish`, whatever its threads do.
#[test]
fn a_download_that_was_cancelled_leaves_nothing_behind_when_marslight_closes() {
    let project = Project::with_release();
    project.answer_with(Answer::Stalled(b"pack".to_vec(), 7));
    let copy = project.copy();
    check(&copy).unwrap();
    let cancel = Cancel::default();
    thread::scope(|scope| {
        scope.spawn(|| copy.prepare(&mut |_| {}, &cancel));
        while project.downloads() == 0 {
            thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        copy.at_exit(AtExit::Nothing);
        finish();
        for file in fs::read_dir(project.path("update")).unwrap() {
            let name = file.unwrap().file_name().into_string().unwrap();
            assert!(!name.contains("marslight"), "{name}");
        }
    });
}

#[test]
fn a_restart_needs_the_program_where_it_was() {
    let project = Project::new();
    let copy = project.copy();
    assert!(!copy.is_in_place());
    fs::write(project.path("marslight"), "program").unwrap();
    assert!(copy.is_in_place());
}

#[test]
fn a_copy_that_cannot_replace_itself_only_tells_about_new_versions() {
    let project = Project::with_release();
    let mut copy = project.copy();
    let reason = "It may not change its folder.";
    Arc::get_mut(&mut copy.0).unwrap().installation.obstacle = Some(reason.into());
    assert_eq!(copy.obstacle(), Some(reason));
    assert!(check(&copy).unwrap().is_some());
    let expected = UpdateError::CannotUpdate(reason.into());
    assert_eq!(prepare(&copy), Err(expected));
    assert!(copy.install().is_err());
    assert_eq!(project.downloads(), 0);
}

#[test]
fn a_check_works_without_a_folder_to_write_in() {
    let project = Project::with_release();
    fs::write(project.path("update"), "no folder").unwrap();
    let copy = project.copy();
    assert_eq!(copy.start(), Start::default());
    assert!(copy.check_is_due());
    assert!(check(&copy).unwrap().is_some());
    assert!(!copy.check_is_due());
    let error = prepare(&copy).unwrap_err();
    assert!(matches!(error, UpdateError::NotSaved { .. }), "{error:?}");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::update::test_release::script;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn offer_image(project: &Project, version: &str, text: &str) {
        let contents = format!("#!/bin/sh\n{text}\n");
        let file = format!("marslight-{version}-x86_64.AppImage");
        project.release(version, "appimage", &file, contents.as_bytes());
    }

    fn image(project: &Project) -> PathBuf {
        let folder = project.path("Meine Programme");
        fs::create_dir_all(&folder).unwrap();
        let image = folder.join("Marslight.AppImage");
        script(&image, "echo marslight 0.1.0");
        image
    }

    fn copy_of(project: &Project, version: &str, image: &Path) -> Updater {
        project.copy_of(version, Kind::AppImage, "appimage", image.into())
    }

    fn files_beside(image: &Path) -> usize {
        fs::read_dir(image.parent().unwrap()).unwrap().count()
    }

    #[test]
    fn an_appimage_is_replaced_in_its_place() {
        let project = Project::new();
        let image = image(&project);
        fs::set_permissions(&image, PermissionsExt::from_mode(0o750)).unwrap();
        // As `Updater::new` does, the link has been resolved.
        let link = project.path("link");
        symlink(&image, &link).unwrap();
        let copy = copy_of(&project, "0.1.0", &link.canonicalize().unwrap());
        offer_image(&project, "0.2.0", "echo marslight 0.2.0");
        check(&copy).unwrap();
        assert_eq!(prepare(&copy), Ok(Next::Restart));
        let contents = fs::read_to_string(&image).unwrap();
        assert!(contents.contains("0.2.0"));
        assert!(link.is_symlink());
        let mode = fs::metadata(&image).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750);
        assert_eq!(files_beside(&image), 1);

        // This copy is still the old one, and so is another open window.
        assert_eq!(prepare(&copy), Ok(Next::Restart));
        assert_eq!(project.downloads(), 1);
        offer_image(&project, "0.3.0", "echo marslight 0.3.0");
        check(&copy).unwrap();
        assert_eq!(prepare(&copy), Ok(Next::Restart));
        assert_eq!(project.downloads(), 2);

        let start = copy_of(&project, "0.3.0", &image).start();
        let news = News::Updated("0.3.0".parse().unwrap());
        assert_eq!(start.news, Some(news));
        assert_eq!(copy_of(&project, "0.3.0", &image).start().news, None);
    }

    #[test]
    fn an_appimage_that_does_not_start_here_is_not_downloaded_by_itself_again() {
        let project = Project::new();
        let image = image(&project);
        let old = fs::read(&image).unwrap();
        let copy = copy_of(&project, "0.1.0", &image);
        offer_image(&project, "0.2.0", "exit 1");
        assert_eq!(check(&copy).unwrap().unwrap().tried, Tried::NotYet);
        let version = "0.2.0".parse().unwrap();
        assert_eq!(prepare(&copy), Err(UpdateError::DoesNotStart(version)));
        assert_eq!(fs::read(&image).unwrap(), old);
        assert_eq!(files_beside(&image), 1);
        for copy in [&copy, &copy_of(&project, "0.1.0", &image)] {
            let release = copy.start().release.unwrap();
            assert_eq!(release.tried, Tried::DoesNotStart);
            assert_eq!(check(copy).unwrap(), Some(release));
        }
        assert_eq!(copy.start().news, None);
        offer_image(&project, "0.2.1", "echo marslight 0.2.1");
        assert_eq!(check(&copy).unwrap().unwrap().tried, Tried::NotYet);
        assert_eq!(prepare(&copy), Ok(Next::Restart));
    }

    #[test]
    fn an_appimage_is_updated_even_if_nothing_can_be_noted() {
        let project = Project::new();
        fs::write(project.path("update"), "no folder").unwrap();
        let image = image(&project);
        let copy = copy_of(&project, "0.1.0", &image);
        offer_image(&project, "0.2.0", "echo marslight 0.2.0");
        check(&copy).unwrap();
        assert_eq!(prepare(&copy), Ok(Next::Restart));
        assert!(fs::read_to_string(&image).unwrap().contains("0.2.0"));
    }

    #[test]
    fn an_appimage_that_was_moved_does_not_come_back() {
        let project = Project::new();
        let image = image(&project);
        let copy = copy_of(&project, "0.1.0", &image);
        offer_image(&project, "0.2.0", "echo marslight 0.2.0");
        check(&copy).unwrap();
        fs::rename(&image, project.path("elsewhere")).unwrap();
        assert_eq!(prepare(&copy), Err(UpdateError::Moved));
        assert_eq!(files_beside(&image), 0);
        assert_eq!(project.downloads(), 0);
    }

    #[test]
    fn an_update_removes_what_an_interrupted_one_left() {
        let project = Project::new();
        let image = image(&project);
        let left = image.with_file_name(".marslight-update.0123456789abcdef.part");
        let yesterday = std::time::SystemTime::now() - Duration::from_secs(24 * 60 * 60);
        let file = fs::File::create(&left).unwrap();
        file.set_modified(yesterday).unwrap();
        // "marslight update" does not call `start`, which removes it as well.
        let copy = copy_of(&project, "0.1.0", &image);
        offer_image(&project, "0.2.0", "echo marslight 0.2.0");
        check(&copy).unwrap();
        assert_eq!(prepare(&copy), Ok(Next::Restart));
        assert_eq!(files_beside(&image), 1);
    }

    /// The test starts itself again, and that process becomes the new version.
    #[test]
    fn a_restart_becomes_the_new_version_and_passes_nothing_on() {
        const IMAGE: &str = "MARSLIGHT_TEST_IMAGE";
        let project = Project::new();
        if let Some(image) = std::env::var_os(IMAGE) {
            let mut copy = copy_of(&project, "0.1.0", Path::new(&image));
            Arc::get_mut(&mut copy.0).unwrap().mount = std::env::var_os("APPDIR");
            copy.at_exit(AtExit::Nothing);
            finish();
            copy.at_exit(AtExit::Restart);
            finish();
            unreachable!("this process is another program now");
        }
        let image = image(&project);
        script(
            &image,
            "echo \"new $# $$ ${APPDIR-none} $KEPT\"; ls -l /proc/$$/fd | grep -c deleted",
        );
        // A file that a program inherits, as from the runtime of an AppImage.
        let pipe = "exec 9<\"$1\"; rm \"$1\"; shift; exec \"$@\"";
        let inherited = project.path("inherited");
        fs::write(&inherited, "").unwrap();
        let name = "update::tests::linux::a_restart_becomes_the_new_version_and_passes_nothing_on";
        let child = std::process::Command::new("sh")
            .args(["-c", pipe, "sh"])
            .arg(&inherited)
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(IMAGE, &image)
            .env("APPDIR", "/tmp/.mount_old")
            .env("KEPT", "kept")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let expected = format!("new 0 {} none kept\n0\n", child.id());
        let output = child.wait_with_output().unwrap();
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(printed.ends_with(&expected), "{printed} {expected}");
    }

    #[test]
    fn a_package_is_installed_after_the_password() {
        let project = Project::with_release();
        let pkexec = project.path("pkexec");
        let failed = Some(News::Failed("0.2.0".parse().unwrap()));
        let copy = project.copy();
        check(&copy).unwrap();
        assert!(copy.install_deb(&pkexec).is_err(), "nothing to install yet");
        assert_eq!(prepare(&copy), Ok(Next::Install));

        // Changing one's mind is not a failure.
        script(&pkexec, "exit 126");
        for _ in 0..3 {
            let result = copy.install_deb(&pkexec);
            assert_eq!(result, Err(UpdateError::Cancelled));
        }
        let start = copy.start();
        assert_eq!((start.news, start.next), (None, Some(Next::Install)));
        assert_eq!(start.release.unwrap().tried, Tried::NotYet);

        script(&pkexec, "exit 1");
        for tried in [Tried::NotYet, Tried::Failed] {
            let error = copy.install_deb(&pkexec).unwrap_err();
            assert!(matches!(error, UpdateError::ByHand { .. }));
            let start = copy.start();
            assert_eq!(start.news, None, "the error was shown already");
            assert_eq!(start.release.unwrap().tried, tried);
        }

        // Root sees the folder as it was when the user clicked.
        let seen = project.path("seen");
        script(&pkexec, &format!("cat \"$3\"/{FILE} >'{}'", seen.display()));
        assert_eq!(copy.install_deb(&pkexec), Ok(Next::Restart));
        assert_eq!(fs::read(&seen).unwrap(), b"package");
        assert_eq!(copy.start().news, failed, "not started again yet");
        let news = project.version("0.2.0").start().news;
        assert_eq!(news, Some(News::Updated("0.2.0".parse().unwrap())));
    }

    #[test]
    fn a_program_that_the_package_manager_replaced_only_has_to_start_again() {
        let project = Project::with_release();
        let program = project.path("marslight");
        script(&program, "echo marslight 0.1.0");
        let copy = project.copy();
        check(&copy).unwrap();
        // Like dpkg. A file that is deleted and written again at once can look
        // the same, with the number and the time of the old one.
        let new = project.path("marslight.dpkg-new");
        script(&new, "echo marslight 0.2.0");
        fs::rename(&new, &program).unwrap();
        assert_eq!(prepare(&copy), Ok(Next::Restart));
        assert_eq!(copy.install_deb(Path::new("/missing")), Ok(Next::Restart));
        assert_eq!(project.downloads(), 0);
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    fn offer_setup(project: &Project, contents: &[u8]) -> Updater {
        project.release("0.2.0", NAME, FILE, contents);
        let copy = project.copy();
        check(&copy).unwrap();
        assert_eq!(prepare(&copy), Ok(Next::Close));
        copy
    }

    #[test]
    fn the_setup_starts_only_when_no_other_copy_is_open() {
        let project = Project::new();
        // A program that ends at once, whatever its arguments are.
        let system = std::env::var_os("SystemRoot").unwrap();
        let program = Path::new(&system).join("System32").join("hostname.exe");
        let copy = offer_setup(&project, &fs::read(program).unwrap());
        assert!(!copy.other_copy_is_open());
        let other = project.copy();
        assert!(copy.other_copy_is_open());
        assert_eq!(copy.start_setup(true), Err(UpdateError::OtherCopyOpen));
        assert_eq!(copy.start().news, None, "nothing was tried");
        drop(other);
        assert_eq!(copy.start_setup(false), Ok(()));
        drop(copy);
        let version = "0.2.0".parse().unwrap();
        let start = project.copy().start();
        assert_eq!(start.news, Some(News::Failed(version)));
        let start = project.version("0.2.0").start();
        assert_eq!(start.news, Some(News::Updated(version)));
    }

    #[test]
    fn a_setup_that_never_works_is_not_started_by_itself_for_ever() {
        let project = Project::new();
        for tried in [Tried::NotYet, Tried::Failed] {
            let copy = offer_setup(&project, b"no program");
            let error = copy.start_setup(false).unwrap_err();
            assert!(matches!(error, UpdateError::SetupNotStarted(_)));
            drop(copy);
            let start = project.copy().start();
            let version = "0.2.0".parse().unwrap();
            assert_eq!(start.news, Some(News::Failed(version)));
            assert_eq!(start.release.unwrap().tried, tried);
        }
    }

    #[test]
    fn a_setup_that_was_exchanged_after_the_download_is_not_started() {
        let project = Project::new();
        let copy = offer_setup(&project, b"no program");
        fs::write(project.path("update").join(FILE), "other text").unwrap();
        assert_eq!(copy.start_setup(false), Err(UpdateError::Damaged));
        assert_eq!(copy.start().news, None, "nobody has asked for it");
        assert_eq!(copy.start_setup(true), Err(UpdateError::Damaged));
        let version = "0.2.0".parse().unwrap();
        assert_eq!(copy.start().news, Some(News::Failed(version)));
    }

    #[test]
    fn a_setup_that_is_still_waiting_has_neither_failed_nor_to_be_started_again() {
        let project = Project::new();
        offer_setup(&project, b"no program")
            .start_setup(false)
            .unwrap_err();
        // Nobody can write to it, as if it was running.
        let setup = package::open(&project.path("update").join(FILE)).unwrap();
        let copy = project.copy();
        let start = copy.start();
        assert_eq!((start.news, start.next), (None, Some(Next::Close)));
        assert_eq!(copy.start_setup(false), Ok(()));
        drop((copy, setup));
        let start = project.copy().start();
        let version = "0.2.0".parse().unwrap();
        assert_eq!(start.news, Some(News::Failed(version)), "it has given up");
        assert_eq!(start.release.unwrap().tried, Tried::NotYet);
    }
}
