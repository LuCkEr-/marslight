//! Requests to a paired computer: its apps, and starting and quitting them.

use super::*;

const SESSION_END_PATIENCE: Duration = Duration::from_secs(5);
const SESSION_END_PAUSE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct LaunchResult {
    /// Where to connect the stream.
    pub host: String,
    pub session_url: String,
    pub server_info: ServerInfo,
    pub secrets: RemoteInputSecrets,
}

enum StreamIntent {
    LaunchOrResume,
    ResumeOnly,
}

impl HostManager {
    pub fn measure_latency_us(&self, address: &str) -> Result<u32, HostManagerError> {
        let address: HostAddress = address.parse()?;
        let sockets = (address.host(), address.ports().http).to_socket_addrs()?;
        let mut last_error =
            std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "no host address");
        let deadline = Instant::now() + Duration::from_millis(750);
        for socket in sockets {
            let started = Instant::now();
            let remaining = deadline.saturating_duration_since(started);
            if remaining.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(&socket, remaining) {
                Ok(_) => {
                    return Ok(u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX));
                }
                Err(error) => last_error = error,
            }
        }
        Err(last_error.into())
    }

    pub fn apps(&self, address: &str) -> Result<Vec<MoonlightApp>, HostManagerError> {
        Ok(self.http_client(address.parse()?)?.app_list()?)
    }

    /// Open one client for a series of requests to a paired computer.
    pub fn paired_client(&self, address: &str) -> Result<MoonlightHttpClient, HostManagerError> {
        self.http_client(address.parse()?)
    }

    pub fn launch_stream(
        &self,
        address: &str,
        app_id: u32,
        settings: StreamSettings,
        secrets: RemoteInputSecrets,
    ) -> Result<LaunchResult, HostManagerError> {
        self.start_stream(
            address,
            app_id,
            settings,
            secrets,
            StreamIntent::LaunchOrResume,
        )
    }

    /// Resume the chosen app only if it is still running. A stale selection
    /// must never start a fresh copy or resume a different app.
    pub fn resume_stream(
        &self,
        address: &str,
        app_id: u32,
        settings: StreamSettings,
        secrets: RemoteInputSecrets,
    ) -> Result<LaunchResult, HostManagerError> {
        self.start_stream(address, app_id, settings, secrets, StreamIntent::ResumeOnly)
    }

    fn start_stream(
        &self,
        address: &str,
        app_id: u32,
        settings: StreamSettings,
        secrets: RemoteInputSecrets,
        intent: StreamIntent,
    ) -> Result<LaunchResult, HostManagerError> {
        let address: HostAddress = address.parse()?;
        let preview = crate::streaming::is_loopback_host(address.host());
        // Finding controllers takes a moment the first time. Let it overlap
        // with the request below.
        let gamepads = GamepadCount::start(!preview && settings.enable_gamepad);
        let server_info = self.http_client(address.clone())?.server_info()?;
        let resume = match intent {
            StreamIntent::LaunchOrResume => should_resume(&server_info, app_id)?,
            StreamIntent::ResumeOnly => {
                require_running(&server_info, app_id)?;
                true
            }
        };
        #[cfg(feature = "native-core")]
        let settings = StreamSettings {
            // This request makes the host switch its display to HDR.
            hdr: crate::streaming::negotiate_native_media(settings, server_info.codec_support)?.hdr,
            ..settings
        };
        let options = launch_options(
            app_id,
            settings,
            secrets,
            server_info.nvidia_server_software,
            preview,
            gamepads.finish(),
        );
        let client = self.control_client(address, &server_info)?;
        let session = if resume {
            client.resume_app(options)?
        } else {
            client.launch_app(options)?
        };
        Ok(LaunchResult {
            host: session.host,
            session_url: session.url,
            server_info,
            secrets,
        })
    }

    fn control_client(
        &self,
        address: HostAddress,
        server_info: &ServerInfo,
    ) -> Result<MoonlightHttpClient, HostManagerError> {
        // Sunshine requests the client certificate again for launch/resume.
        // Using a resumed TLS session here can fail with an internal TLS alert
        // before the launch request even reaches the host.
        let mut client = self.http_client(address)?;
        if let Some(https_port) = server_info.https_port {
            client.set_https_port(https_port);
        }
        Ok(client)
    }

    /// The GameStream cancel endpoint has no app ID parameter. Check the
    /// authenticated host immediately before sending the user's command.
    pub fn quit_running(
        &self,
        address: &str,
        expected_app_id: u32,
    ) -> Result<(), HostManagerError> {
        let address: HostAddress = address.parse()?;
        let info = self.http_client(address.clone())?.server_info()?;
        require_running(&info, expected_app_id)?;
        Ok(self.control_client(address, &info)?.cancel()?)
    }

    /// Quit the app whose stream has just ended here. Older versions of
    /// Sunshine refuse that with status 503 until they have taken their side
    /// of the session down, which can be a moment after ours.
    pub fn quit_left_behind(&self, address: &str, app_id: u32) -> Result<(), HostManagerError> {
        self.quit_within(SESSION_END_PATIENCE, address, app_id)
    }

    pub(super) fn quit_within(
        &self,
        patience: Duration,
        address: &str,
        app_id: u32,
    ) -> Result<(), HostManagerError> {
        let deadline = Instant::now() + patience;
        loop {
            match self.quit_running(address, app_id) {
                Err(HostManagerError::Http(HttpError::HostStatus { code: 503, .. }))
                    if Instant::now() < deadline =>
                {
                    std::thread::sleep(SESSION_END_PAUSE);
                }
                result => return result,
            }
        }
    }

    pub fn quit(&self, address: &str) -> Result<(), HostManagerError> {
        Ok(self.http_client(address.parse()?)?.cancel()?)
    }
}

fn should_resume(info: &ServerInfo, app_id: u32) -> Result<bool, HostManagerError> {
    if info.pairing == PairingStatus::NotPaired {
        return Err(HostManagerError::PairingRevoked);
    }
    if availability_from_state(info.state.as_deref(), info.current_game) != HostAvailability::Busy {
        return Ok(false);
    }
    match info.current_game {
        Some(0) | None => Err(HostManagerError::BusyUnknown),
        Some(current) if current == app_id => Ok(true),
        Some(other) => Err(HostManagerError::OtherAppRunning(other)),
    }
}

fn require_running(info: &ServerInfo, expected_app_id: u32) -> Result<(), HostManagerError> {
    match should_resume(info, expected_app_id) {
        Ok(true) => Ok(()),
        Ok(false) | Err(HostManagerError::OtherAppRunning(_)) => {
            Err(HostManagerError::RunningAppChanged(expected_app_id))
        }
        Err(error) => Err(error),
    }
}

fn launch_options(
    app_id: u32,
    settings: StreamSettings,
    secrets: RemoteInputSecrets,
    gfe_server: bool,
    preview: bool,
    gamepads: usize,
) -> LaunchOptions {
    // In same-machine preview the input and audio devices stay attached
    // directly to the host. Do not synthesize a second virtual controller.
    let controller_mask = if preview {
        0
    } else {
        controller_mask(settings, gamepads)
    };
    LaunchOptions {
        app_id,
        settings,
        secrets,
        play_audio_on_host: preview || settings.play_audio_on_host,
        controller_mask,
        persist_gamepads: !preview && settings.enable_gamepad && settings.persist_gamepads,
        gfe_server,
    }
}

/// The controllers the host should expect, one bit for each. Hosts use it to
/// prepare before the game starts, so it must not promise absent controllers.
fn controller_mask(settings: StreamSettings, gamepads: usize) -> u32 {
    if !settings.enable_gamepad {
        return 0;
    }
    let slots = if settings.multi_controller { 16 } else { 1 };
    let attached = (1 << gamepads.min(slots)) - 1;
    attached | u32::from(settings.persist_gamepads)
}

/// The number of controllers attached to this computer, found on the thread
/// that reads them.
struct GamepadCount(Option<std::sync::mpsc::Receiver<usize>>);

impl GamepadCount {
    fn start(wanted: bool) -> Self {
        #[cfg(feature = "gamepad-input")]
        if wanted {
            return Self(Some(crate::native_runtime::count_gamepads()));
        }
        let _ = wanted;
        Self(None)
    }

    /// A launch must not hang on a broken driver. Controllers found later are
    /// announced during the stream.
    fn finish(self) -> usize {
        self.0
            .and_then(|count| count.recv_timeout(Duration::from_millis(500)).ok())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_and_resume_require_a_saved_pairing() {
        let manager = HostManager::new(AppConfig::default());
        assert!(matches!(
            manager.quit_running("studio.local", 42),
            Err(HostManagerError::NotPaired)
        ));
        assert!(matches!(
            manager.resume_stream(
                "studio.local",
                42,
                StreamSettings::default(),
                RemoteInputSecrets::random()
            ),
            Err(HostManagerError::NotPaired)
        ));
    }

    #[test]
    fn existing_session_actions_fail_closed_on_stale_or_missing_app_ids() {
        let mut info = ServerInfo::from_xml(
            "<root><state>SUNSHINE_SERVER_FREE</state><currentgame>42</currentgame></root>",
        )
        .unwrap();
        assert!(matches!(
            require_running(&info, 42),
            Err(HostManagerError::RunningAppChanged(42))
        ));
        info.state = Some("SUNSHINE_SERVER_BUSY".into());
        assert!(matches!(
            require_running(&info, 0),
            Err(HostManagerError::BusyUnknown)
        ));
        info.current_game = None;
        assert!(matches!(
            require_running(&info, 42),
            Err(HostManagerError::BusyUnknown)
        ));
        info.current_game = Some(71);
        assert!(matches!(
            require_running(&info, 42),
            Err(HostManagerError::RunningAppChanged(42))
        ));
        assert!(require_running(&info, 71).is_ok());
        info.pairing = PairingStatus::NotPaired;
        assert!(matches!(
            require_running(&info, 71),
            Err(HostManagerError::PairingRevoked)
        ));
    }

    #[test]
    fn an_active_app_can_only_be_resumed_by_its_id() {
        let mut info = ServerInfo::from_xml(
            "<root><state>SUNSHINE_SERVER_FREE</state><currentgame>42</currentgame></root>",
        )
        .unwrap();
        assert!(!should_resume(&info, 42).unwrap());
        info.state = Some("SUNSHINE_SERVER_BUSY".into());
        assert!(matches!(
            should_resume(&info, 42),
            Err(HostManagerError::BusyUnknown)
        ));
        info.current_game = None;
        assert!(matches!(
            should_resume(&info, 42),
            Err(HostManagerError::BusyUnknown)
        ));
        info.current_game = Some(42);
        assert!(should_resume(&info, 42).unwrap());
        assert!(matches!(
            should_resume(&info, 71),
            Err(HostManagerError::OtherAppRunning(42))
        ));
    }

    #[test]
    fn preview_keeps_audio_local_and_disables_virtual_gamepads_only_on_the_same_pc() {
        let settings = StreamSettings {
            play_audio_on_host: false,
            persist_gamepads: true,
            ..StreamSettings::default()
        };
        let secrets = RemoteInputSecrets::random();
        let preview = launch_options(1, settings, secrets, false, true, 2);
        assert!(preview.play_audio_on_host);
        assert_eq!(preview.controller_mask, 0);
        assert!(!preview.persist_gamepads);
        let remote = launch_options(1, settings, secrets, false, false, 2);
        assert!(!remote.play_audio_on_host);
        assert_eq!(remote.controller_mask, 0b11);
        assert!(remote.persist_gamepads);
    }

    #[test]
    fn controller_mask_respects_gamepad_preferences() {
        let mask = |enable_gamepad, multi_controller, persist_gamepads, attached| {
            let settings = StreamSettings {
                enable_gamepad,
                multi_controller,
                persist_gamepads,
                ..StreamSettings::default()
            };
            controller_mask(settings, attached)
        };
        assert_eq!(mask(false, true, true, 3), 0);
        assert_eq!(mask(true, false, false, 3), 1);
        assert_eq!(mask(true, true, false, 3), 0b111);
        assert_eq!(mask(true, true, false, 40), 0xffff);
        // Only a kept slot stands for a controller that is not there.
        for multiple in [false, true] {
            assert_eq!(mask(true, multiple, false, 0), 0);
            assert_eq!(mask(true, multiple, true, 0), 1);
        }
    }
}
