use std::{
    collections::{BTreeMap, HashSet, hash_map::DefaultHasher},
    fmt,
    hash::{Hash, Hasher},
    net::IpAddr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use mdns_sd::{Receiver, ResolvedService, ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};

use crate::backend::{
    HostAddress, HttpError, MoonlightHttpClient, MoonlightPorts, PairingStatus, ServerInfo,
};

pub const MOONLIGHT_SERVICE_TYPE: &str = "_nvstream._tcp.local.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HostId(pub u64);

impl HostId {
    pub fn for_host(uuid: Option<&str>, address: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        match uuid {
            Some(uuid) => uuid.to_ascii_lowercase().hash(&mut hasher),
            None => canonical_endpoint(address).hash(&mut hasher),
        }
        Self(hasher.finish())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostPlatform {
    Windows,
    Linux,
    #[default]
    Unknown,
}

impl HostPlatform {
    pub fn from_server_info(value: Option<&str>) -> Self {
        let normalized = value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .replace(['_', '-'], " ");
        if normalized.contains("windows") || normalized == "win" {
            Self::Windows
        } else if normalized.contains("linux")
            || normalized.contains("steam deck")
            || normalized.contains("steamos")
            || normalized.contains("ubuntu")
            || normalized.contains("debian")
            || normalized.contains("fedora")
            || normalized.contains("arch")
        {
            Self::Linux
        } else {
            Self::Unknown
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostAvailability {
    Online,
    Busy,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub id: HostId,
    pub name: String,
    pub address: String,
    pub https_port: Option<u16>,
    pub uuid: Option<String>,
    pub platform: HostPlatform,
    pub availability: HostAvailability,
    /// Application currently eligible for resume. Offline and idle hosts
    /// never carry an app ID from an earlier connection.
    #[serde(default)]
    pub current_game: Option<u32>,
    pub latency_ms: Option<u16>,
    pub paired: bool,
    /// MAC address advertised by the host, used to wake an offline machine.
    pub mac_address: Option<String>,
    pub nvidia_server_software: bool,
    #[serde(default)]
    pub sunshine: bool,
}

impl Host {
    pub fn software_label(&self) -> &'static str {
        if self.sunshine {
            "Sunshine"
        } else if self.nvidia_server_software {
            "NVIDIA GameStream"
        } else {
            "GameStream"
        }
    }

    /// A computer that is off can lose its only address to another one.
    pub fn address_label(&self) -> &str {
        if self.address.is_empty() {
            "Address unknown"
        } else {
            &self.address
        }
    }

    pub(crate) fn from_server_info(
        address: &HostAddress,
        info: ServerInfo,
        latency_ms: Option<u16>,
    ) -> Self {
        let endpoint = advertised_address(address);
        let sunshine = info.is_sunshine();
        let availability = availability_from_state(info.state.as_deref(), info.current_game);
        Self {
            id: HostId::for_host(info.uuid.as_deref(), &endpoint),
            name: info.hostname.unwrap_or_else(|| address.host().to_string()),
            address: endpoint,
            https_port: info.https_port,
            uuid: info.uuid,
            platform: HostPlatform::from_server_info(info.platform.as_deref()),
            availability,
            current_game: info
                .current_game
                .filter(|id| *id != 0 && availability == HostAvailability::Busy),
            latency_ms,
            paired: info.pairing == PairingStatus::Paired,
            mac_address: info.mac_address.filter(|mac| usable_mac(mac)),
            nvidia_server_software: info.nvidia_server_software,
            sunshine,
        }
    }

    pub fn can_connect(&self) -> bool {
        self.paired
            && match self.availability {
                HostAvailability::Online => true,
                HostAvailability::Busy => self.current_game.is_some_and(|id| id != 0),
                HostAvailability::Offline => false,
            }
    }
}

/// Clones share one mDNS browse. It starts with the first scan and ends with
/// the last clone, so later scans know every computer announced since then.
#[derive(Debug, Clone, Default)]
pub struct DiscoveryService {
    browse: Arc<Mutex<Option<Browse>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("{0}")]
    Client(#[from] HttpError),
    #[error("The local network could not be searched: {0}.")]
    Mdns(String),
}

impl From<mdns_sd::Error> for DiscoveryError {
    fn from(error: mdns_sd::Error) -> Self {
        Self::Mdns(error.to_string())
    }
}

impl DiscoveryService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask one address for its GameStream `/serverinfo`.
    pub fn probe_with_timeout(
        &self,
        address: &HostAddress,
        timeout: Duration,
    ) -> Result<Host, DiscoveryError> {
        let client = MoonlightHttpClient::new_with_timeout(address.clone(), timeout)?;
        let started = Instant::now();
        let info = client.server_info()?;
        Ok(Host::from_server_info(
            address,
            info,
            u16::try_from(started.elapsed().as_millis()).ok(),
        ))
    }

    /// List the GameStream hosts advertised through the standard Moonlight
    /// `_nvstream._tcp` service. With a `wait`, ask the network again and
    /// collect answers for that long. Without one, return what is known now.
    pub fn discover(&self, wait: Duration) -> Result<Vec<Host>, DiscoveryError> {
        // Whoever listens for answers makes the firewall of Windows ask.
        if std::env::var_os("MARSLIGHT_NO_DISCOVERY").is_some_and(|set| !set.is_empty()) {
            return Ok(Vec::new());
        }
        let mut browse = self.browse.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(active) = browse.as_mut()
            && (active.ended || !wait.is_zero())
            && active.restart().is_err()
        {
            *browse = None;
        }
        let browse = match browse.as_mut() {
            Some(active) => active,
            None => browse.insert(Browse::start()?),
        };
        browse.collect(Instant::now() + wait);
        let mut seen = HashSet::new();
        Ok(browse
            .announced
            .values()
            .flatten()
            .filter(|host| seen.insert(&host.address))
            .cloned()
            .collect())
    }
}

struct Browse {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
    ended: bool,
    announced: BTreeMap<String, Vec<Host>>,
}

impl Browse {
    fn start() -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new()?;
        Ok(Self {
            events: daemon.browse(MOONLIGHT_SERVICE_TYPE)?,
            daemon,
            ended: false,
            announced: BTreeMap::new(),
        })
    }

    /// Browsing again sends a new query and repeats every cached service.
    fn restart(&mut self) -> Result<(), DiscoveryError> {
        self.events = self.daemon.browse(MOONLIGHT_SERVICE_TYPE)?;
        self.ended = false;
        self.announced.clear();
        Ok(())
    }

    fn collect(&mut self, deadline: Instant) {
        while let Ok(event) = self
            .events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            note(&mut self.announced, event);
        }
        // The daemon drops a subscriber that falls too far behind.
        self.ended = self.events.is_disconnected();
    }
}

impl Drop for Browse {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

impl fmt::Debug for Browse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Browse")
            .field("announced", &self.announced)
            .finish_non_exhaustive()
    }
}

fn note(announced: &mut BTreeMap<String, Vec<Host>>, event: ServiceEvent) {
    match event {
        ServiceEvent::ServiceResolved(service) => {
            announced.insert(service.get_fullname().to_owned(), announced_hosts(&service));
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            announced.remove(&fullname);
        }
        _ => {}
    }
}

fn announced_hosts(service: &ResolvedService) -> Vec<Host> {
    let port = service.get_port();
    let ports = if port == 0 {
        MoonlightPorts::default()
    } else {
        MoonlightPorts {
            http: port,
            https: port.saturating_sub(5),
            ..MoonlightPorts::default()
        }
    };
    let name = mdns_sd::instance_name_unescaped(service.get_fullname());
    let mut addresses: Vec<_> = service
        .get_addresses()
        .iter()
        .map(|address| address.to_ip_addr())
        .filter(|address| !matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local()))
        .collect();
    addresses.sort_unstable();
    addresses
        .into_iter()
        .filter_map(|address| HostAddress::with_ports(address.to_string(), ports).ok())
        .map(|address| {
            let address = advertised_address(&address);
            Host {
                id: HostId::for_host(None, &address),
                name: name.clone(),
                address,
                https_port: Some(ports.https),
                uuid: None,
                platform: HostPlatform::Unknown,
                availability: HostAvailability::Online,
                current_game: None,
                latency_ms: None,
                paired: false,
                mac_address: None,
                nvidia_server_software: false,
                sunshine: false,
            }
        })
        .collect()
}

pub(crate) fn canonical_endpoint(value: &str) -> String {
    value
        .parse::<HostAddress>()
        .map(|address| advertised_address(&address))
        .unwrap_or_else(|_| value.trim().to_ascii_lowercase())
}

pub(crate) fn usable_mac(mac: &str) -> bool {
    crate::backend::magic_packet(mac)
        .is_ok_and(|packet| packet[6..12] != [0; 6] && packet[6..12] != [0xff; 6])
}

pub(crate) fn advertised_address(address: &HostAddress) -> String {
    let default_port = MoonlightPorts::default().http;
    let host = address
        .host()
        .parse::<IpAddr>()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| address.host().to_ascii_lowercase());
    if address.ports().http == default_port {
        return host.to_owned();
    }
    if host
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_ipv6())
    {
        format!("[{host}]:{}", address.ports().http)
    } else {
        format!("{host}:{}", address.ports().http)
    }
}

pub(crate) fn availability_from_state(
    state: Option<&str>,
    current_game: Option<u32>,
) -> HostAvailability {
    let state_is_busy = state
        .map(str::to_ascii_uppercase)
        .is_some_and(|state| state.ends_with("_SERVER_BUSY"));
    let state_is_known = state.is_some();
    if state_is_busy || (!state_is_known && current_game.is_some_and(|game| game != 0)) {
        HostAvailability::Busy
    } else {
        HostAvailability::Online
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_serverinfo_preserves_endpoint_and_reports_busy_sunshine() {
        let address: HostAddress = "Tower.local:48000".parse().unwrap();
        let info = ServerInfo::from_xml("<root><uniqueid>host-uuid</uniqueid><hostname>Tower</hostname><Platform>Linux</Platform><state>SUNSHINE_SERVER_BUSY</state><currentgame>42</currentgame><HttpsPort>49000</HttpsPort></root>").unwrap();
        let host = Host::from_server_info(&address, info, Some(1));
        assert_eq!(host.address, "tower.local:48000");
        assert_eq!(host.https_port, Some(49000));
        assert_eq!(host.name, "Tower");
        assert_eq!(host.platform, HostPlatform::Linux);
        assert_eq!(host.software_label(), "Sunshine");
        assert_eq!(host.availability, HostAvailability::Busy);
        assert_eq!(host.current_game, Some(42));
    }

    #[test]
    fn announcements_are_known_until_the_computer_withdraws_them() {
        let service = |port| {
            mdns_sd::ServiceInfo::new(
                MOONLIGHT_SERVICE_TYPE,
                "Tower",
                "tower.local.",
                &[
                    IpAddr::from([192, 168, 1, 9]),
                    IpAddr::from([192, 168, 1, 2]),
                ][..],
                port,
                None,
            )
            .unwrap()
            .as_resolved_service()
        };
        let mut announced = BTreeMap::new();
        note(
            &mut announced,
            ServiceEvent::ServiceResolved(Box::new(service(47_989))),
        );
        let fullname = announced.keys().next().unwrap().clone();
        let hosts = &announced[&fullname];
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].name, "Tower");
        assert_eq!(hosts[0].address, "192.168.1.2");
        // The same computer on another port replaces its old endpoints.
        note(
            &mut announced,
            ServiceEvent::ServiceResolved(Box::new(service(48_000))),
        );
        assert_eq!(announced.len(), 1);
        assert_eq!(announced[&fullname][0].address, "192.168.1.2:48000");
        note(
            &mut announced,
            ServiceEvent::ServiceRemoved(MOONLIGHT_SERVICE_TYPE.into(), fullname),
        );
        assert!(announced.is_empty());
    }

    #[test]
    fn stale_game_id_is_hidden_when_host_reports_idle() {
        let address: HostAddress = "tower.local".parse().unwrap();
        let info = ServerInfo::from_xml(
            "<root><state>SUNSHINE_SERVER_FREE</state><currentgame>42</currentgame></root>",
        )
        .unwrap();
        let host = Host::from_server_info(&address, info, None);
        assert_eq!(host.current_game, None);
    }

    #[test]
    fn a_paired_busy_host_with_a_running_app_can_be_resumed() {
        let address: HostAddress = "studio.local".parse().unwrap();
        let info = ServerInfo::from_xml("<root><state>SUNSHINE_SERVER_BUSY</state><currentgame>42</currentgame><PairStatus>1</PairStatus></root>").unwrap();
        let mut host = Host::from_server_info(&address, info, None);
        assert!(host.can_connect());
        host.paired = false;
        assert!(!host.can_connect());
        host.paired = true;
        host.current_game = None;
        assert!(!host.can_connect());
    }

    #[test]
    fn normalizes_server_platform_names_without_guessing_unknown_hosts() {
        assert_eq!(
            HostPlatform::from_server_info(Some("Microsoft Windows")),
            HostPlatform::Windows
        );
        assert_eq!(
            HostPlatform::from_server_info(Some("SteamOS")),
            HostPlatform::Linux
        );
        assert_eq!(
            HostPlatform::from_server_info(Some("Sunshine")),
            HostPlatform::Unknown
        );
    }

    #[test]
    fn advertised_addresses_keep_non_default_service_ports() {
        let address = HostAddress::with_ports(
            "2001:db8::42",
            MoonlightPorts {
                http: 48_000,
                https: 47_995,
                rtsp: 48_010,
            },
        )
        .expect("valid address");
        assert_eq!(advertised_address(&address), "[2001:db8::42]:48000");
    }

    #[test]
    fn busy_server_state_is_recognized() {
        assert_eq!(
            availability_from_state(Some("NV_SERVER_BUSY"), Some(42)),
            HostAvailability::Busy
        );
        assert_eq!(
            availability_from_state(Some("NV_READY"), Some(42)),
            HostAvailability::Online
        );
        assert_eq!(
            availability_from_state(None, Some(42)),
            HostAvailability::Busy
        );
        assert_eq!(
            availability_from_state(None, Some(0)),
            HostAvailability::Online
        );
    }
}
