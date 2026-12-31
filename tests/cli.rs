use std::{
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use marslight::{
    backend::{ClientIdentity, FileIdentityStore, generate_unique_id, valid_unique_id},
    config::{AppConfig, HostRecord},
};
use tempfile::tempdir;

/// The program in a folder of its own, with a profile for each place it can
/// look in. None of them is that of whoever runs the tests.
struct Installed {
    sandbox: tempfile::TempDir,
    program: PathBuf,
}

impl Installed {
    fn at(place: &str) -> Self {
        let exe = Path::new(env!("CARGO_BIN_EXE_marslight"));
        // A link needs the same filesystem and saves copying a debug binary.
        let sandbox = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let folder = sandbox.path().join(place);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join(exe.file_name().unwrap());
        std::fs::hard_link(exe, &program).unwrap();
        for (name, profile) in [("portable", "portable"), ("normal", "normal/marslight")] {
            let mut config = AppConfig::default();
            config.upsert_host(HostRecord::new(name, name));
            config
                .save(sandbox.path().join(profile).join("config.toml"))
                .unwrap();
        }
        Self { sandbox, program }
    }

    fn list(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .arg("list")
            .env_remove("MARSLIGHT_CONFIG_DIR")
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env("APPDATA", self.sandbox.path().join("normal"))
            .env("XDG_CONFIG_HOME", self.sandbox.path().join("normal"));
        command
    }
}

/// What a command printed, and its warnings.
fn printed(command: &mut Command) -> (String, String) {
    let output = command.output().unwrap();
    assert!(output.status.success());
    let text = |bytes| String::from_utf8(bytes).unwrap().trim().to_owned();
    (text(output.stdout), text(output.stderr))
}

const PORTABLE: &str = "portable\tportable\tunpaired";
const NORMAL: &str = "normal\tnormal\tunpaired";

#[test]
fn portable_profile_follows_the_executable_unless_explicitly_overridden() {
    let installed = Installed::at("");
    let mut list = installed.list();
    assert_eq!(printed(&mut list), (PORTABLE.into(), String::new()));
    // Finding out whether it can be written leaves nothing behind.
    let portable = installed.sandbox.path().join("portable");
    let left: Vec<_> = std::fs::read_dir(&portable)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["config.toml"]);

    list.env(
        "MARSLIGHT_CONFIG_DIR",
        installed.sandbox.path().join("fresh"),
    );
    assert_eq!(printed(&mut list).0, "No saved hosts.");

    std::fs::remove_dir_all(portable).unwrap();
    assert_eq!(
        printed(&mut installed.list()),
        (NORMAL.into(), String::new())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_appimage_uses_the_portable_profile_beside_itself() {
    let installed = Installed::at("image/usr/bin");
    let folder = installed.sandbox.path();
    let image = folder.join("Marslight.AppImage");
    // The runtime does not resolve links in the place of its mount.
    std::os::unix::fs::symlink(folder.join("image"), folder.join("mount")).unwrap();
    for mount in ["image", "mount"] {
        let mut list = installed.list();
        list.env("APPIMAGE", &image)
            .env("APPDIR", folder.join(mount));
        assert_eq!(printed(&mut list), (PORTABLE.into(), String::new()));
    }
    // A terminal in another AppImage passes its own variables on.
    let mut list = installed.list();
    list.env("APPIMAGE", &image)
        .env("APPDIR", folder.join("normal"));
    assert_eq!(printed(&mut list), (NORMAL.into(), String::new()));
}

#[test]
fn a_portable_folder_that_cannot_be_written_gives_way_to_the_normal_profile() {
    let installed = Installed::at("");
    let portable = installed.sandbox.path().join("portable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&portable, PermissionsExt::from_mode(0o555)).unwrap();
        if std::fs::write(portable.join("probe"), "").is_ok() {
            eprintln!("skipped: root can write everywhere");
            return;
        }
    }
    #[cfg(windows)]
    {
        // Nobody may add files, but the ones inside can still be deleted.
        let denied = Command::new("icacls")
            .arg(&portable)
            .args(["/deny", "*S-1-1-0:(WD)"])
            .output()
            .unwrap();
        assert!(denied.status.success());
    }
    let (hosts, warning) = printed(&mut installed.list());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&portable, PermissionsExt::from_mode(0o755)).unwrap();
    }
    assert_eq!(hosts, NORMAL);
    // Cargo and Windows disagree about the slashes.
    let slashes = |text: &str| text.replace('\\', "/");
    for folder in [portable, installed.sandbox.path().join("normal")] {
        let folder = slashes(&folder.to_string_lossy());
        assert!(slashes(&warning).contains(&folder), "{warning}");
    }
}

#[cfg(windows)]
#[test]
fn the_executable_asks_windows_not_to_open_a_console_for_shortcuts() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_marslight")).unwrap();
    let policy = b">detached</consoleAllocationPolicy>";
    assert!(exe.windows(policy.len()).any(|bytes| bytes == policy));
    // Terminals must still wait for the commands, which needs the console
    // subsystem (3) in the optional header.
    let header = u32::from_le_bytes(exe[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(exe[header..header + 4], *b"PE\0\0");
    let subsystem = header + 24 + 68;
    assert_eq!(exe[subsystem..subsystem + 2], [3, 0]);
}

#[test]
fn list_uses_the_identity_in_the_selected_profile() {
    let profile = tempdir().unwrap();
    let identity = ClientIdentity::generate(generate_unique_id()).unwrap();
    let mut config = AppConfig::default();
    let mut host = HostRecord::new("Studio", "studio.local");
    host.paired = true;
    host.set_server_certificate_der(&identity.certificate_der().unwrap());
    config.upsert_host(host);
    config.save(profile.path().join("config.toml")).unwrap();
    let list = || {
        let output = Command::new(env!("CARGO_BIN_EXE_marslight"))
            .env("MARSLIGHT_CONFIG_DIR", profile.path())
            .arg("list")
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    assert_eq!(list(), "Studio\tstudio.local\tunpaired");
    FileIdentityStore::new(profile.path().join("identity.toml"))
        .save(&identity)
        .unwrap();
    assert_eq!(list(), "Studio\tstudio.local\tpaired");
}

#[test]
fn interrupted_pairing_keeps_the_client_key_for_the_next_attempt() {
    let profile = tempdir().unwrap();
    let store = FileIdentityStore::new(profile.path().join("identity.toml"));
    // A previous client version wrote an invalid ID beside a valid key.
    let previous = ClientIdentity::generate("invalid").unwrap();
    store.save(&previous).unwrap();
    // Sample the identity at the first network connection, then cut the
    // connection before the host can send a server certificate.
    let (mut child, connection) = start_request(profile.path(), "pair", "0000");
    let persisted = store.load().unwrap().unwrap();
    drop(connection);
    assert!(!child.wait().unwrap().success());
    assert!(valid_unique_id(&persisted.unique_id));
    assert!(persisted.private_key_pem == previous.private_key_pem);
    assert!(!profile.path().join("config.toml").exists());
}

#[cfg(video_player)]
#[test]
fn numeric_stream_id_still_probes_the_host_and_requires_local_pairing() {
    use std::io::{BufRead, BufReader, Write};

    let profile = tempdir().unwrap();
    let (child, mut connection) = start_request(profile.path(), "stream", "17");
    let mut lines = BufReader::new(&connection).lines();
    assert!(
        lines
            .next()
            .unwrap()
            .unwrap()
            .starts_with("GET /serverinfo")
    );
    for line in lines {
        if line.unwrap().is_empty() {
            break;
        }
    }
    // A public endpoint's PairStatus alone cannot authorize an app launch.
    let body =
        r#"<root status_code="200"><PairStatus>1</PairStatus><hostname>Studio</hostname></root>"#;
    write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    drop(connection);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("Pair this computer"), "{error}");
}

#[test]
fn a_command_explains_itself_before_it_looks_for_a_computer() {
    let profile = tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_marslight"))
            .env("MARSLIGHT_CONFIG_DIR", profile.path())
            .args(args)
            .output()
            .unwrap()
    };
    for command in ["list", "apps", "pair", "wake", "stream"] {
        let output = run(&[command, "--help"]);
        assert_eq!(output.status.code(), Some(0), "{command}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("Usage"));
    }
    for (args, code) in [
        (
            &["stream", "studio", "Desktop", "--packet-size", "100"][..],
            2,
        ),
        (&["wake", "--now"], 2),
        (&["wake", "studio"], 1),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(output.stderr.starts_with(b"marslight: "), "{args:?}");
    }
}

#[test]
fn a_copy_that_nobody_packaged_does_not_update_itself() {
    if option_env!("MARSLIGHT_PACKAGE").is_some() {
        return;
    }
    let profile = tempdir().unwrap();
    for (args, reason) in [
        (&["update"][..], "releases"),
        (&["update", "--check"], "releases"),
        (&["install-update", "/tmp"], "package manager"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_marslight"))
            .env("MARSLIGHT_CONFIG_DIR", profile.path())
            // Nothing listens there, so an attempt would show in the message.
            .env("MARSLIGHT_UPDATE_URL", "http://127.0.0.1:9")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.starts_with("marslight: "), "{error}");
        assert!(error.contains(reason), "{error}");
    }
    assert_eq!(std::fs::read_dir(profile.path()).unwrap().count(), 0);
}

fn start_request(profile: &Path, command: &str, value: &str) -> (Child, TcpStream) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_marslight"))
        .env("MARSLIGHT_CONFIG_DIR", profile)
        .args([command, &server.local_addr().unwrap().to_string(), value])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let (connection, _) = loop {
        match server.accept() {
            Ok(connection) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if child.try_wait().unwrap().is_some() || Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{command} command did not contact the test host");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("test host failed to accept connection: {error}"),
        }
    };
    connection.set_nonblocking(false).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    (child, connection)
}
