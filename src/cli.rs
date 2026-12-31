//! The command line: its switches and the tasks that need no window.

use std::{ffi::OsString, fmt, path::PathBuf};

use crate::{
    backend::{FileIdentityStore, HostManager, HostManagerError},
    config::AppConfig,
    protocol::{
        AudioConfiguration, BITRATES, FRAME_RATES, OutOfRange, StreamSettings, VideoCodec,
        check_bitrate, check_frame_rate, check_resolution,
    },
};

const ALL_PORT_FLAGS: u32 = 0xFFFF_FFFF;
const HOST: &str = "a computer name or address";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Version,
    List,
    Apps {
        address: String,
        csv: bool,
    },
    Stream(StreamRequest),
    Pair {
        address: String,
        pin: String,
    },
    Quit {
        address: String,
    },
    Unpair {
        address: String,
    },
    Wake {
        address: String,
    },
    TestPorts {
        server: String,
        reference_port: u16,
        port_flags: u32,
    },
    Update {
        only_check: bool,
    },
    /// Not in the help. Marslight starts itself with it as root to install a
    /// package, see `update/deb.rs`.
    InstallUpdate {
        folder: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliParseError(String);

impl fmt::Display for CliParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CliParseError {}

pub fn parse_args<I, S>(args: I) -> Result<Option<CliCommand>, CliParseError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    if args
        .iter()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        return Ok(Some(CliCommand::Help));
    }
    let mut args = args.into_iter();
    let _program = args.next();
    let Some(command) = args.next() else {
        return Ok(None);
    };
    let command = command
        .into_string()
        .map_err(|_| CliParseError("command contains invalid Unicode".into()))?;
    let command = match command.as_str() {
        "help" => {
            reject_extra_args(&mut args, "help")?;
            CliCommand::Help
        }
        "--version" | "-V" | "version" => {
            reject_extra_args(&mut args, "version")?;
            CliCommand::Version
        }
        "--list" | "list" => {
            reject_extra_args(&mut args, "list")?;
            CliCommand::List
        }
        "apps" | "list-apps" => {
            let first = required_arg(&mut args, command.as_str(), HOST)?;
            let (address, mut csv) = if first == "--csv" {
                (host_argument(&mut args, command.as_str())?, true)
            } else {
                (accept_host(first, command.as_str())?, false)
            };
            if let Some(value) = args.next() {
                let value = value
                    .into_string()
                    .map_err(|_| CliParseError("apps option contains invalid Unicode".into()))?;
                if value == "--csv" && !csv {
                    csv = true;
                } else {
                    return Err(CliParseError(format!(
                        "{command} received unexpected argument '{value}'"
                    )));
                }
            }
            reject_extra_args(&mut args, command.as_str())?;
            CliCommand::Apps { address, csv }
        }
        "stream" => {
            let address = host_argument(&mut args, "stream")?;
            let app = required_arg(&mut args, "stream", "an app name or ID")?;
            let options = StreamOptions::parse(args)?;
            CliCommand::Stream(StreamRequest {
                address,
                app,
                options,
            })
        }
        "pair" => {
            let address = host_argument(&mut args, "pair")?;
            let pin = required_arg(&mut args, "pair", "a four-digit PIN")?;
            crate::backend::validate_pin(&pin).map_err(|error| CliParseError(error.to_string()))?;
            reject_extra_args(&mut args, "pair")?;
            CliCommand::Pair { address, pin }
        }
        "quit" => CliCommand::Quit {
            address: one_argument(&mut args, "quit")?,
        },
        "unpair" => CliCommand::Unpair {
            address: one_argument(&mut args, "unpair")?,
        },
        "wake" => CliCommand::Wake {
            address: one_argument(&mut args, "wake")?,
        },
        "test-ports" => {
            let server = required_arg(&mut args, "test-ports", "a test server")?;
            let reference_port = parse_u16_arg(&mut args, "test-ports", "a reference port")?;
            let port_flags = match args.next() {
                Some(value) => parse_u32_value(value, "test-ports", "port flags")?,
                None => ALL_PORT_FLAGS,
            };
            reject_extra_args(&mut args, "test-ports")?;
            CliCommand::TestPorts {
                server,
                reference_port,
                port_flags,
            }
        }
        "update" => {
            let only_check = match args.next() {
                None => false,
                Some(option) if option == "--check" => true,
                Some(option) => {
                    return Err(CliParseError(format!(
                        "update received unexpected argument '{}'",
                        option.display()
                    )));
                }
            };
            reject_extra_args(&mut args, "update")?;
            CliCommand::Update { only_check }
        }
        "install-update" => {
            let folder = args
                .next()
                .ok_or_else(|| CliParseError("install-update requires a folder".into()))?;
            reject_extra_args(&mut args, "install-update")?;
            CliCommand::InstallUpdate {
                folder: folder.into(),
            }
        }
        other => {
            return Err(CliParseError(format!(
                "unknown command '{other}'. Use --help for usage"
            )));
        }
    };
    Ok(Some(command))
}

/// Stream options from the command line. They apply on top of the saved
/// preferences for one stream and are never saved themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamOptions(Vec<OsString>);

impl StreamOptions {
    fn parse(args: impl Iterator<Item = OsString>) -> Result<Self, CliParseError> {
        let options = Self(args.collect());
        options.apply(StreamSettings::default())?;
        Ok(options)
    }

    pub fn apply(&self, saved: StreamSettings) -> Result<StreamSettings, CliParseError> {
        parse_stream_settings(&mut self.0.iter().cloned(), saved)
    }
}

/// A stream asked for by name. The computer has not been contacted yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequest {
    pub address: String,
    pub app: String,
    pub options: StreamOptions,
}

impl StreamRequest {
    /// Find the computer and the app. This waits for the network.
    #[cfg(feature = "native-core")]
    pub fn resolve(&self, manager: &mut HostManager) -> Result<StreamTarget, String> {
        require_player()?;
        let settings = self
            .options
            .apply(manager.config().stream)
            .map_err(|error| error.to_string())?;
        let host = manager
            .connect_paired(&self.address)
            .map_err(|error| error.to_string())?;
        let apps = manager
            .apps(&host.address)
            .map_err(|error| error.to_string())?;
        StreamTarget::resolve(host, apps, &self.app, settings)
    }

    #[cfg(not(feature = "native-core"))]
    pub fn resolve(&self, _manager: &mut HostManager) -> Result<StreamTarget, String> {
        Err("stream requires the native-core feature".into())
    }
}

#[cfg(feature = "native-core")]
fn require_player() -> Result<(), String> {
    if cfg!(video_player) {
        Ok(())
    } else {
        Err("Streaming needs a video decoder. Rebuild with the default features.".into())
    }
}

/// Validated input to the desktop launch path. Only the desktop starts a
/// session, so command-line launches retain the same video, input and cleanup.
#[derive(Debug, Clone)]
pub struct StreamTarget {
    pub host: crate::discovery::Host,
    pub app: crate::backend::MoonlightApp,
    pub settings: StreamSettings,
}

#[cfg(feature = "native-core")]
impl StreamTarget {
    fn resolve(
        host: crate::discovery::Host,
        apps: Vec<crate::backend::MoonlightApp>,
        query: &str,
        settings: StreamSettings,
    ) -> Result<Self, String> {
        // Some games have a number for a name. An ID still comes first,
        // because it is the only way to choose between equal names.
        let id = query
            .parse::<u32>()
            .ok()
            .filter(|id| apps.iter().any(|app| app.id == *id));
        let name = query.trim().to_lowercase();
        let mut matches = apps.into_iter().filter(|app| match id {
            Some(id) => app.id == id,
            None => app.name.trim().to_lowercase() == name,
        });
        let app = matches.next().ok_or_else(|| {
            format!(
                "No app '{query}' found on {}. Use 'marslight apps {} --csv' to list names and IDs.",
                host.name, host.address
            )
        })?;
        if matches.next().is_some() {
            return Err(format!(
                "Multiple apps match '{query}' on {}. Specify a unique app ID.",
                host.name
            ));
        }
        Ok(Self {
            host,
            app,
            settings,
        })
    }
}

pub fn run(command: CliCommand) -> Result<Option<StreamTarget>, String> {
    match command {
        CliCommand::Help => println!("{}", help()),
        CliCommand::Version => println!("marslight {}", env!("CARGO_PKG_VERSION")),
        CliCommand::List => list()?,
        CliCommand::Apps { address, csv } => apps(&address, csv)?,
        CliCommand::Stream(request) => {
            // Report a build without a player before touching the profile.
            #[cfg(feature = "native-core")]
            require_player()?;
            let mut manager = host_manager()?;
            let target = request.resolve(&mut manager)?;
            print_save_warning(&mut manager);
            return Ok(Some(target));
        }
        CliCommand::Pair { address, pin } => pair(&address, &pin)?,
        CliCommand::Quit { address } => {
            with_paired_host(&address, |manager, route| manager.quit(route))?;
            println!("Quit request sent to {address}");
        }
        CliCommand::Unpair { address } => {
            with_paired_host(&address, |manager, route| manager.unpair(route))?;
            println!("Unpaired from {address}");
        }
        CliCommand::Wake { address } => {
            host_manager()?
                .wake(&address)
                .map_err(|error| error.to_string())?;
            println!("Wake-on-LAN packets sent to {address}. Starting up can take a minute.");
        }
        CliCommand::TestPorts {
            server,
            reference_port,
            port_flags,
        } => test_ports(&server, reference_port, port_flags)?,
        CliCommand::Update { only_check } => crate::update::run(only_check)?,
        CliCommand::InstallUpdate { folder } => crate::update::install_update(&folder)?,
    }
    Ok(None)
}

/// Finds a paired computer by name or address and sends it one request.
fn with_paired_host<T>(
    query: &str,
    request: impl FnOnce(&mut HostManager, &str) -> Result<T, HostManagerError>,
) -> Result<T, String> {
    let mut manager = host_manager()?;
    let answer = manager
        .paired_route(query)
        .and_then(|route| request(&mut manager, &route))
        .map_err(|error| error.to_string())?;
    print_save_warning(&mut manager);
    Ok(answer)
}

fn list() -> Result<(), String> {
    let hosts = host_manager()?.stored_hosts();
    if hosts.is_empty() {
        println!("No saved hosts.");
    }
    for host in hosts {
        let state = if host.paired { "paired" } else { "unpaired" };
        println!("{}\t{}\t{state}", host.name, host.address);
    }
    Ok(())
}

fn apps(address: &str, csv: bool) -> Result<(), String> {
    let apps = with_paired_host(address, |manager, route| manager.apps(route))?;
    if !csv {
        for app in apps {
            println!("{}", app.name);
        }
        return Ok(());
    }
    println!("Name, ID, HDR Support, App Collection Game, Hidden, Direct Launch, Boxart URL");
    for app in apps {
        println!(
            "\"{}\",{},{},{},{},{},\"\"",
            csv_escape(&app.name),
            app.id,
            app.hdr_supported,
            app.is_app_collector_game,
            app.hidden,
            app.direct_launch,
        );
    }
    Ok(())
}

fn pair(address: &str, pin: &str) -> Result<(), String> {
    let mut manager = HostManager::new(load_config()?);
    let identity = identity_store()?
        .load_or_create()
        .map_err(|error| error.to_string())?;
    manager
        .address_of(address)
        .and_then(|endpoint| manager.pair_host(&endpoint, pin, identity))
        .map_err(|error| error.to_string())?;
    // Without its certificate in the profile the pairing is lost.
    if let Some(warning) = manager.take_save_warning() {
        return Err(format!(
            "{address} accepted the pairing. {warning} Pair again once that is fixed."
        ));
    }
    println!("Paired with {address}");
    Ok(())
}

#[cfg(feature = "native-core")]
fn test_ports(server: &str, reference_port: u16, port_flags: u32) -> Result<(), String> {
    let result = crate::test_client_connectivity(server, reference_port, port_flags)
        .map_err(|error| error.to_string())?;
    println!("{}", port_report(result)?);
    Ok(())
}

#[cfg(not(feature = "native-core"))]
fn test_ports(_server: &str, _reference_port: u16, _port_flags: u32) -> Result<(), String> {
    Err("test-ports requires the native-core feature".into())
}

/// Blocked ports are a failure, so that a script can act on the exit code.
#[cfg(feature = "native-core")]
fn port_report(result: crate::ConnectivityTestResult) -> Result<&'static str, String> {
    match result {
        crate::ConnectivityTestResult::Passed => Ok("All requested GameStream ports passed"),
        crate::ConnectivityTestResult::Failed { port_flags } => {
            Err(format!("GameStream ports failed: 0x{port_flags:08x}"))
        }
    }
}

/// The command itself succeeded, so the exit code must not change.
fn print_save_warning(manager: &mut HostManager) {
    if let Some(warning) = manager.take_save_warning() {
        eprintln!("marslight: {warning}");
    }
}

fn load_config() -> Result<AppConfig, String> {
    if let Some(warning) = AppConfig::portable_warning() {
        eprintln!("marslight: {warning}");
    }
    let Some(path) = AppConfig::default_path() else {
        return Ok(AppConfig::default());
    };
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    AppConfig::load(path).map_err(|error| error.to_string())
}

fn identity_store() -> Result<FileIdentityStore, String> {
    let path: PathBuf = FileIdentityStore::default_path()
        .ok_or_else(|| "could not determine the identity storage path".to_string())?;
    Ok(FileIdentityStore::new(path))
}

fn host_manager() -> Result<HostManager, String> {
    let mut manager = HostManager::new(load_config()?);
    if let Some(mut identity) = load_identity()? {
        identity.ensure_unique_id();
        manager.set_identity(identity);
    }
    Ok(manager)
}

fn load_identity() -> Result<Option<crate::backend::ClientIdentity>, String> {
    let Some(path) = FileIdentityStore::default_path() else {
        return Ok(None);
    };
    let store = FileIdentityStore::new(path);
    store.load().map_err(|error| error.to_string())
}

fn required_arg<I>(args: &mut I, command: &str, name: &str) -> Result<String, CliParseError>
where
    I: Iterator<Item = OsString>,
{
    let Some(value) = args.next() else {
        return Err(CliParseError(format!("{command} requires {name}")));
    };
    let value = value
        .into_string()
        .map_err(|_| CliParseError(format!("{name} contains invalid Unicode")))?;
    if value.trim().is_empty() {
        return Err(CliParseError(format!("{command} requires {name}")));
    }
    Ok(value)
}

fn one_argument<I>(args: &mut I, command: &str) -> Result<String, CliParseError>
where
    I: Iterator<Item = OsString>,
{
    let value = host_argument(args, command)?;
    reject_extra_args(args, command)?;
    Ok(value)
}

fn host_argument<I>(args: &mut I, command: &str) -> Result<String, CliParseError>
where
    I: Iterator<Item = OsString>,
{
    accept_host(required_arg(args, command, HOST)?, command)
}

/// No address starts with a dash, but an option in the wrong place does.
fn accept_host(value: String, command: &str) -> Result<String, CliParseError> {
    if value.starts_with('-') {
        return Err(CliParseError(format!(
            "{command} requires {HOST} before '{value}'"
        )));
    }
    Ok(value)
}

fn parse_u16_arg<I>(args: &mut I, command: &str, name: &str) -> Result<u16, CliParseError>
where
    I: Iterator<Item = OsString>,
{
    let value = required_arg(args, command, name)?;
    value
        .parse::<u16>()
        .map_err(|_| CliParseError(format!("{command} requires {name} between 0 and 65535")))
}

fn parse_u32_value(value: OsString, command: &str, name: &str) -> Result<u32, CliParseError> {
    let value = value
        .into_string()
        .map_err(|_| CliParseError(format!("{name} contains invalid Unicode")))?;
    value
        .parse::<u32>()
        .or_else(|_| u32::from_str_radix(value.trim_start_matches("0x"), 16))
        .map_err(|_| CliParseError(format!("{command} requires numeric {name}")))
}

/// A stream option that is on or off. `--no-` in front of its name turns it off.
struct Switch {
    name: &'static str,
    help: &'static str,
    setting: fn(&mut StreamSettings) -> &mut bool,
}

/// The parser and the help both read this list, so neither can miss a switch.
const SWITCHES: &[Switch] = &[
    Switch {
        name: "fullscreen",
        help: "Start in full screen, or --windowed",
        setting: |s| &mut s.start_fullscreen,
    },
    Switch {
        name: "auto-bitrate",
        help: "Choose the bitrate to match the picture",
        setting: |s| &mut s.auto_adjust_bitrate,
    },
    Switch {
        name: "hdr",
        help: "Ask the host for HDR",
        setting: |s| &mut s.hdr,
    },
    Switch {
        name: "yuv444",
        help: "Ask for full colour resolution (4:4:4)",
        setting: |s| &mut s.enable_yuv444,
    },
    Switch {
        name: "hardware-decoding",
        help: "Decode on the graphics card if it can",
        setting: |s| &mut s.hardware_acceleration,
    },
    Switch {
        name: "game-optimization",
        help: "Let the host adjust its game settings",
        setting: |s| &mut s.game_optimizations,
    },
    Switch {
        name: "keyboard",
        help: "Send the keyboard",
        setting: |s| &mut s.enable_keyboard,
    },
    Switch {
        name: "system-shortcuts",
        help: "Send shortcuts such as Alt+Tab too",
        setting: |s| &mut s.system_shortcuts,
    },
    Switch {
        name: "capture-mouse",
        help: "Capture the mouse in full screen",
        setting: |s| &mut s.capture_in_fullscreen,
    },
    Switch {
        name: "absolute-mouse",
        help: "Send pointer positions instead of movements",
        setting: |s| &mut s.absolute_mouse_mode,
    },
    Switch {
        name: "mouse-buttons-swap",
        help: "Swap the left and right mouse buttons",
        setting: |s| &mut s.swap_mouse_buttons,
    },
    Switch {
        name: "reverse-scroll-direction",
        help: "Reverse the scroll direction",
        setting: |s| &mut s.reverse_scroll,
    },
    Switch {
        name: "gamepad",
        help: "Send controllers",
        setting: |s| &mut s.enable_gamepad,
    },
    Switch {
        name: "multi-controller",
        help: "Give each controller its own player number",
        setting: |s| &mut s.multi_controller,
    },
    Switch {
        name: "persist-gamepads",
        help: "Keep one controller connected on the host",
        setting: |s| &mut s.persist_gamepads,
    },
    Switch {
        name: "background-gamepad",
        help: "Send controllers without focus (not on Windows)",
        setting: |s| &mut s.background_gamepad,
    },
    Switch {
        name: "gamepad-mouse",
        help: "Hold Start to move the pointer with a controller",
        setting: |s| &mut s.gamepad_mouse,
    },
    Switch {
        name: "swap-gamepad-buttons",
        help: "Swap A with B and X with Y",
        setting: |s| &mut s.swap_face_buttons,
    },
    Switch {
        name: "keep-awake",
        help: "Keep this computer awake while streaming",
        setting: |s| &mut s.keep_awake,
    },
    Switch {
        name: "performance-overlay",
        help: "Show the stream diagnostics",
        setting: |s| &mut s.show_stats,
    },
    Switch {
        name: "quit-after",
        help: "Quit the app on the host when you leave the stream",
        setting: |s| &mut s.quit_host_app,
    },
    Switch {
        name: "exit-after",
        help: "Exit Marslight when its last stream ends",
        setting: |s| &mut s.exit_after_stream,
    },
];

fn parse_stream_settings<I>(
    args: &mut I,
    mut settings: StreamSettings,
) -> Result<StreamSettings, CliParseError>
where
    I: Iterator<Item = OsString>,
{
    while let Some(raw) = args.next() {
        let option = raw
            .into_string()
            .map_err(|_| CliParseError("stream option contains invalid Unicode".into()))?;
        match option.as_str() {
            "--720" => set_resolution(&mut settings, 1280, 720),
            "--1080" => set_resolution(&mut settings, 1920, 1080),
            "--1440" => set_resolution(&mut settings, 2560, 1440),
            "--4k" | "--4K" => set_resolution(&mut settings, 3840, 2160),
            "--resolution" => {
                let value = required_arg(args, "stream", "a resolution")?;
                let (width, height) = parse_resolution(&option, &value)?;
                set_resolution(&mut settings, width, height);
            }
            "--fps" => {
                let value = required_arg(args, "stream", "a frame rate")?;
                settings.fps = check_frame_rate(parse_stream_number(&value, "FPS")?)
                    .map_err(|error| out_of_range(&option, &value, error))?;
            }
            "--bitrate" => {
                let value = required_arg(args, "stream", "a bitrate in Kbps")?;
                let kbps: u32 = parse_stream_number(&value, "bitrate")?;
                settings.bitrate_mbps = check_bitrate(kbps.div_ceil(1_000))
                    .map_err(|error| out_of_range(&option, &value, error))?;
                settings.auto_adjust_bitrate = false;
            }
            "--packet-size" => {
                let value = required_arg(args, "stream", "a packet size")?;
                settings.packet_size = parse_stream_number(&value, "packet size")?;
                // Smaller packets leave no room for a useful amount of video.
                if !matches!(settings.packet_size, 0 | 1024..) {
                    return Err(CliParseError(
                        "stream packet size must be 0 for automatic or at least 1024".into(),
                    ));
                }
            }
            "--codec" | "--video-codec" => {
                let value = required_arg(args, "stream", "a video codec")?;
                settings.codec = parse_video_codec(&value)?;
            }
            "--audio" | "--audio-config" => {
                let value = required_arg(args, "stream", "an audio configuration")?;
                settings.audio = parse_audio_configuration(&value)?;
            }
            "--local-audio" => settings.play_audio_on_host = false,
            "--audio-on-host" => settings.play_audio_on_host = true,
            "--windowed" => settings.start_fullscreen = false,
            other => {
                let (name, on) = match other.strip_prefix("--no-") {
                    Some(name) => (Some(name), false),
                    None => (other.strip_prefix("--"), true),
                };
                let Some(switch) = SWITCHES.iter().find(|switch| Some(switch.name) == name) else {
                    return Err(CliParseError(format!(
                        "stream received unknown option '{other}'"
                    )));
                };
                *(switch.setting)(&mut settings) = on;
            }
        }
    }
    if settings.auto_adjust_bitrate {
        settings.bitrate_mbps = crate::protocol::default_bitrate_mbps_for_profile(
            settings.width,
            settings.height,
            settings.fps,
            settings.enable_yuv444,
        );
    }
    Ok(settings)
}

fn set_resolution(settings: &mut StreamSettings, width: u16, height: u16) {
    settings.width = width;
    settings.height = height;
    if settings.auto_adjust_bitrate {
        settings.bitrate_mbps = crate::protocol::default_bitrate_mbps_for_profile(
            width,
            height,
            settings.fps,
            settings.enable_yuv444,
        );
    }
}

fn parse_resolution(option: &str, value: &str) -> Result<(u16, u16), CliParseError> {
    let (width, height) = value
        .split_once('x')
        .or_else(|| value.split_once('X'))
        .ok_or_else(|| CliParseError("stream resolution must use WIDTHxHEIGHT".into()))?;
    let width = parse_stream_number(width, "resolution width")?;
    let height = parse_stream_number(height, "resolution height")?;
    check_resolution(width, height).map_err(|error| out_of_range(option, value, error))
}

fn out_of_range(option: &str, value: &str, error: OutOfRange) -> CliParseError {
    CliParseError(format!("{option} {value} is not possible. {error}"))
}

fn parse_stream_number<T: std::str::FromStr>(value: &str, name: &str) -> Result<T, CliParseError> {
    value
        .parse()
        .map_err(|_| CliParseError(format!("stream {name} must be numeric")))
}

fn parse_video_codec(value: &str) -> Result<VideoCodec, CliParseError> {
    match value.to_ascii_lowercase().as_str() {
        "auto" => Ok(VideoCodec::Auto),
        "h264" | "h.264" => Ok(VideoCodec::H264),
        "hevc" | "h265" | "h.265" => Ok(VideoCodec::Hevc),
        "av1" => Ok(VideoCodec::Av1),
        _ => Err(CliParseError(format!("unsupported video codec '{value}'"))),
    }
}

fn parse_audio_configuration(value: &str) -> Result<AudioConfiguration, CliParseError> {
    match value.to_ascii_lowercase().as_str() {
        "stereo" | "2" => Ok(AudioConfiguration::Stereo),
        "5.1" | "5.1-surround" => Ok(AudioConfiguration::Surround51),
        "7.1" | "7.1-surround" => Ok(AudioConfiguration::Surround71),
        _ => Err(CliParseError(format!(
            "unsupported audio configuration '{value}'"
        ))),
    }
}

fn reject_extra_args<I>(args: &mut I, command: &str) -> Result<(), CliParseError>
where
    I: Iterator<Item = OsString>,
{
    if args.next().is_some() {
        return Err(CliParseError(format!(
            "{command} received unexpected arguments"
        )));
    }
    Ok(())
}

fn csv_escape(value: &str) -> String {
    value.replace('"', "\"\"")
}

fn help() -> String {
    let (least_fps, most_fps) = FRAME_RATES.into_inner();
    let most_kbps = u32::from(*BITRATES.end()) * 1_000;
    let switches: String = SWITCHES
        .iter()
        .map(|switch| format!("  --{:<26}{}\n", switch.name, switch.help))
        .collect();
    format!(
        "Marslight GameStream client

Usage
  marslight                 Open the desktop client
  marslight list            List saved computers
  marslight apps HOST       List the apps of a paired computer
  marslight apps HOST --csv List apps and IDs as CSV
  marslight stream HOST APP [OPTIONS]
                            Stream an app by ID or name
  marslight pair HOST PIN   Pair, then enter the same four digits on the host
  marslight quit HOST       Quit the running app
  marslight unpair HOST     Remove this client from a GeForce Experience host
  marslight wake HOST       Wake a sleeping computer
  marslight test-ports SERVER REFERENCE_PORT [FLAGS]
                            Test whether a firewall blocks the ports
  marslight update          Install the newest version of Marslight
  marslight update --check  Only say whether there is a newer version
  marslight --version       Print the client version

HOST is the name, address or unique ID of a saved computer, or the address of
any other computer.

Stream options
  Without options a stream uses your saved preferences. Options apply to this
  stream only.

  --720, --1080, --1440, --4k or --resolution WIDTHxHEIGHT
  --fps FPS                   Frame rate between {least_fps} and {most_fps}
  --bitrate KBPS              Up to {most_kbps}, rounded up to whole Mbps
  --packet-size BYTES         At least 1024, or 0 to choose automatically
  --codec auto|h264|hevc|av1
  --audio stereo|5.1|7.1
  --local-audio               Play sound here, or --audio-on-host

  These are on or off. Put no- in front to turn one off, as in --no-gamepad.

{switches}
Exit codes
  0  Success
  1  The command failed
  2  The command line is not valid"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Option<CliCommand>, CliParseError> {
        parse_args(arguments.iter().copied())
    }

    #[test]
    fn no_arguments_open_the_gui() {
        assert_eq!(parse(&["marslight"]).unwrap(), None);
    }

    #[test]
    fn every_switch_is_listed_and_changes_only_its_own_setting() {
        let help = help();
        assert!(help.lines().all(|line| line.len() <= 80), "{help}");
        for (index, switch) in SWITCHES.iter().enumerate() {
            assert!(help.contains(&format!("  --{} ", switch.name)));
            for on in [true, false] {
                let option = format!("--{}{}", if on { "" } else { "no-" }, switch.name);
                let mut before = StreamSettings::default();
                for switch in SWITCHES {
                    *(switch.setting)(&mut before) = !on;
                }
                let mut options = std::iter::once(OsString::from(&option));
                let mut after = parse_stream_settings(&mut options, before).unwrap();
                for (other, switch) in SWITCHES.iter().enumerate() {
                    let expected = if other == index { on } else { !on };
                    assert_eq!(*(switch.setting)(&mut after), expected, "{option}");
                }
            }
        }
    }

    #[test]
    fn quitting_the_app_and_exiting_marslight_are_separate_choices() {
        for (options, app, exit) in [
            (&[][..], false, false),
            (&["--quit-after"], true, false),
            (&["--exit-after"], false, true),
            (&["--exit-after", "--quit-after"], true, true),
        ] {
            let mut options = options.iter().map(OsString::from);
            let settings = StreamSettings::default();
            let settings = parse_stream_settings(&mut options, settings).unwrap();
            assert_eq!(
                (settings.quit_host_app, settings.exit_after_stream),
                (app, exit)
            );
        }
    }

    #[test]
    fn informational_commands_finish_without_a_stream_target() {
        assert!(run(CliCommand::Version).unwrap().is_none());
    }

    #[cfg(feature = "native-core")]
    #[test]
    fn blocked_ports_fail_the_port_test() {
        use crate::ConnectivityTestResult::{Failed, Passed};
        assert!(port_report(Passed).is_ok());
        let error = port_report(Failed { port_flags: 0x100 }).unwrap_err();
        assert!(error.contains("0x00000100"), "{error}");
    }

    #[cfg(all(feature = "native-core", not(video_player)))]
    #[test]
    fn decoderless_client_reports_unavailable_playback_before_probe() {
        let command = parse(&["marslight", "stream", "localhost:bad", "17"])
            .unwrap()
            .unwrap();
        assert!(run(command).unwrap_err().contains("decoder"));
    }

    #[cfg(feature = "native-core")]
    #[test]
    fn stream_resolves_current_host_and_app_metadata_for_the_desktop() {
        let host = crate::discovery::Host::from_server_info(
            &"studio.local:48000".parse().unwrap(),
            crate::backend::ServerInfo::from_xml(
                "<root><PairStatus>1</PairStatus><hostname>Studio</hostname></root>",
            )
            .unwrap(),
            Some(3),
        );
        let apps = crate::backend::MoonlightApp::from_xml(
            "<root>
                <App><ID>15</ID><AppTitle>TV</AppTitle></App>
                <App><ID>17</ID><AppTitle>Desktop</AppTitle><IsHdrSupported>1</IsHdrSupported></App>
                <App><ID>18</ID><AppTitle>tv</AppTitle></App>
                <App><ID>19</ID><AppTitle>2048</AppTitle></App>
                <App><ID>20</ID><AppTitle>18</AppTitle></App>
            </root>",
        )
        .unwrap();
        let settings = StreamSettings {
            fps: 90,
            ..StreamSettings::default()
        };
        let resolve = |query| StreamTarget::resolve(host.clone(), apps.clone(), query, settings);
        for query in ["17", "desktop"] {
            let target = resolve(query).unwrap();
            assert_eq!(target.app, apps[1]);
            assert_eq!(target.host, host);
            assert_eq!(target.settings, settings);
        }
        assert_eq!(resolve("2048").unwrap().app.id, 19);
        assert_eq!(resolve("18").unwrap().app.id, 18);
        assert!(resolve("99").is_err());
        assert!(resolve("missing").is_err());
        assert!(resolve("tv").unwrap_err().contains("ID"));
    }

    #[test]
    fn parses_host_commands() {
        assert_eq!(
            parse(&["marslight", "pair", "pc.local", "1234"]).unwrap(),
            Some(CliCommand::Pair {
                address: "pc.local".into(),
                pin: "1234".into(),
            })
        );
        assert_eq!(
            parse(&["marslight", "quit", "pc.local"]).unwrap(),
            Some(CliCommand::Quit {
                address: "pc.local".into()
            })
        );
        assert_eq!(
            parse(&["marslight", "--list"]).unwrap(),
            Some(CliCommand::List)
        );
        assert_eq!(
            parse(&["marslight", "apps", "pc.local", "--csv"]).unwrap(),
            Some(CliCommand::Apps {
                address: "pc.local".into(),
                csv: true,
            })
        );
        assert_eq!(
            parse(&["marslight", "list-apps", "--csv", "pc.local"]).unwrap(),
            Some(CliCommand::Apps {
                address: "pc.local".into(),
                csv: true,
            })
        );
        let Some(CliCommand::Stream(StreamRequest {
            address,
            app,
            options,
        })) = parse(&[
            "marslight",
            "stream",
            "pc.local",
            "Steam",
            "--4k",
            "--fps",
            "120",
            "--bitrate",
            "80000",
            "--codec",
            "hevc",
            "--no-gamepad",
            "--no-game-optimization",
        ])
        .unwrap()
        else {
            panic!("expected stream command");
        };
        assert_eq!(address, "pc.local");
        assert_eq!(app, "Steam");
        let settings = options.apply(StreamSettings::default()).unwrap();
        assert_eq!(
            (settings.width, settings.height, settings.fps),
            (3840, 2160, 120)
        );
        assert_eq!(settings.bitrate_mbps, 80);
        assert_eq!(settings.codec, VideoCodec::Hevc);
        assert!(!settings.enable_gamepad);
        assert!(!settings.game_optimizations);
        assert_eq!(
            parse(&[
                "marslight",
                "test-ports",
                "loopback.example",
                "443",
                "0x100"
            ])
            .unwrap(),
            Some(CliCommand::TestPorts {
                server: "loopback.example".into(),
                reference_port: 443,
                port_flags: 0x100,
            })
        );
    }

    fn stream_settings(options: &[&str], saved: StreamSettings) -> StreamSettings {
        let command = [&["marslight", "stream", "pc.local", "Steam"], options].concat();
        let Some(CliCommand::Stream(request)) = parse(&command).unwrap() else {
            panic!("expected stream command");
        };
        request.options.apply(saved).unwrap()
    }

    #[test]
    fn stream_options_apply_on_top_of_the_saved_preferences() {
        let saved = StreamSettings {
            hdr: true,
            absolute_mouse_mode: true,
            hardware_acceleration: false,
            codec: VideoCodec::Hevc,
            fps: 120,
            ..StreamSettings::default()
        };
        assert_eq!(
            stream_settings(
                &["--auto-bitrate"],
                StreamSettings {
                    auto_adjust_bitrate: false,
                    ..saved
                }
            )
            .bitrate_mbps,
            crate::protocol::default_bitrate_mbps(1920, 1080, 120)
        );
        let changed = stream_settings(
            &["--1440", "--hardware-decoding", "--fullscreen", "--no-hdr"],
            saved,
        );
        assert_eq!(
            changed,
            StreamSettings {
                width: 2560,
                height: 1440,
                bitrate_mbps: crate::protocol::default_bitrate_mbps(2560, 1440, 120),
                hardware_acceleration: true,
                start_fullscreen: true,
                hdr: false,
                ..saved
            }
        );
        let windowed = stream_settings(&["--windowed", "--no-hardware-decoding"], changed);
        assert!(!windowed.start_fullscreen && !windowed.hardware_acceleration);
    }

    #[test]
    fn a_bitrate_the_user_set_survives_a_new_resolution() {
        let saved = StreamSettings {
            bitrate_mbps: 150,
            auto_adjust_bitrate: false,
            ..StreamSettings::default()
        };
        assert_eq!(stream_settings(&["--720"], saved).bitrate_mbps, 150);
        for options in [
            ["--bitrate", "12000", "--4k"],
            ["--4k", "--bitrate", "12000"],
        ] {
            let settings = stream_settings(&options, StreamSettings::default());
            assert_eq!(settings.bitrate_mbps, 12);
        }
    }

    #[test]
    fn a_bitrate_is_rounded_up_to_whole_megabits_as_the_help_says() {
        assert!(help().contains("rounded up to whole Mbps"));
        for (kbps, mbps) in [("1", 1), ("500", 1), ("1500", 2), ("20000", 20)] {
            let settings = stream_settings(&["--bitrate", kbps], StreamSettings::default());
            assert_eq!(settings.bitrate_mbps, mbps, "{kbps}");
        }
    }

    #[test]
    fn packet_sizes_must_be_automatic_or_useful() {
        for size in ["0", "1024", "1392", "9000"] {
            let settings = stream_settings(&["--packet-size", size], StreamSettings::default());
            assert_eq!(settings.packet_size.to_string(), size);
        }
        for size in ["1", "1023", "65536", "-1", "big"] {
            let command = ["marslight", "stream", "pc", "Steam", "--packet-size", size];
            assert!(parse(&command).is_err(), "{size}");
        }
    }

    #[test]
    fn every_command_explains_itself() {
        for command in [
            "list", "apps", "stream", "pair", "quit", "unpair", "wake", "update", "help",
        ] {
            for help in ["--help", "-h"] {
                assert_eq!(
                    parse(&["marslight", command, help]).unwrap(),
                    Some(CliCommand::Help)
                );
            }
        }
        assert_eq!(
            parse(&["marslight", "stream", "pc", "Steam", "--4k", "--help"]).unwrap(),
            Some(CliCommand::Help)
        );
    }

    #[test]
    fn update_takes_one_option_and_its_root_command_one_folder() {
        for (options, only_check) in [(&["update"][..], false), (&["update", "--check"], true)] {
            let command = parse(&[&["marslight"], options].concat()).unwrap();
            assert_eq!(command, Some(CliCommand::Update { only_check }));
        }
        assert_eq!(
            parse(&["marslight", "install-update", "/home/me/a b"]).unwrap(),
            Some(CliCommand::InstallUpdate {
                folder: "/home/me/a b".into()
            })
        );
        for wrong in [
            &["update", "--force"][..],
            &["update", "0.2.0"],
            &["update", "--check", "--check"],
            &["install-update"],
            &["install-update", "/a", "/b"],
        ] {
            assert!(
                parse(&[&["marslight"], wrong].concat()).is_err(),
                "{wrong:?}"
            );
        }
        // Nobody should find it and wonder.
        assert!(!help().contains("install-update"));
    }

    #[test]
    fn an_option_in_place_of_the_computer_is_explained() {
        for command in ["stream", "pair", "quit", "unpair", "wake", "apps"] {
            let error = parse(&["marslight", command, "--4k", "pc.local"]).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("{command} requires a computer name or address before '--4k'")
            );
        }
        assert_eq!(
            parse(&["marslight", "stream", "pc.local"])
                .unwrap_err()
                .to_string(),
            "stream requires an app name or ID"
        );
    }

    #[test]
    fn rejects_missing_or_extra_arguments() {
        assert!(parse(&["marslight", "pair", "pc.local"]).is_err());
        assert!(parse(&["marslight", "pair", "pc.local", "12a4"]).is_err());
        assert!(parse(&["marslight", "pair", "pc.local", "1234", "extra"]).is_err());
        assert!(parse(&["marslight", "quit"]).is_err());
        assert!(parse(&["marslight", "list", "extra"]).is_err());
        assert!(parse(&["marslight", "apps"]).is_err());
        assert!(parse(&["marslight", "apps", "pc.local", "--bad"]).is_err());
        assert!(parse(&["marslight", "apps", "pc.local", "--csv", "--csv"]).is_err());
        assert!(parse(&["marslight", "stream", "pc.local"]).is_err());
        assert!(parse(&["marslight", "stream", "pc.local", "Steam", "--fps", "0"]).is_err());
        assert!(
            parse(&[
                "marslight",
                "stream",
                "pc.local",
                "Steam",
                "--codec",
                "unknown"
            ])
            .is_err()
        );
        assert!(parse(&["marslight", "unknown"]).is_err());
    }

    #[test]
    fn escapes_csv_quotes() {
        assert_eq!(csv_escape("A \"quoted\" app"), "A \"\"quoted\"\" app");
    }
}
