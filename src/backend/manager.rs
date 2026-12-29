use std::{
    collections::{HashMap, HashSet},
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    config::{AppConfig, HostCertificateError, HostRecord},
    discovery::{
        DiscoveryError, DiscoveryService, Host, HostAvailability, HostId, HostPlatform,
        advertised_address, availability_from_state, canonical_endpoint,
    },
    protocol::StreamSettings,
};

use super::{
    AddressError, HostAddress, HttpError, LaunchOptions, LibraryCache, MoonlightApp,
    MoonlightHttpClient, PairingAttempt, PairingClient, PairingError, PairingResult, PairingStatus,
    RemoteInputSecrets, ServerInfo, WakeOnLanError, wake_on_lan,
};

mod scan;
mod sessions;

use scan::{POLL_PROBE_BUDGET, distinct_routes, probe_routes};
pub use sessions::LaunchResult;

#[derive(Debug, thiserror::Error)]
pub enum HostManagerError {
    #[error("{0}")]
    Address(#[from] AddressError),
    #[error("{0}")]
    Discovery(#[from] DiscoveryError),
    #[error("{0}")]
    Http(HttpError),
    #[error("The connection check failed: {0}")]
    Latency(#[from] std::io::Error),
    #[error("Pairing failed. {0}")]
    Pairing(#[from] PairingError),
    #[error("No saved computer matches '{0}'. Use 'marslight list' to see saved computers.")]
    UnknownComputer(String),
    #[error(
        "Several computers are named '{name}'. Use one of these addresses instead: {addresses}."
    )]
    AmbiguousName { name: String, addresses: String },
    #[error(
        "Port 47990 is Sunshine's settings page. Enter the address without a port, or with the port Sunshine uses for streaming."
    )]
    SettingsPagePort,
    #[error("Pair this computer before browsing apps or starting a stream.")]
    NotPaired,
    #[error("The computer no longer accepts this pairing. Pair it again to restore access.")]
    PairingRevoked,
    #[error(
        "Another computer answers at its last known address. If it was reinstalled or has a new address, add it again."
    )]
    AddressTaken,
    #[error(
        "Revoke this client in Sunshine on the host, then use Forget to clear the local pairing."
    )]
    SunshineUnpairUnsupported,
    #[error("The host is already running another app (ID {0}). Quit it before starting a new one.")]
    OtherAppRunning(u32),
    #[error(
        "The host is no longer running the selected app (ID {0}). Refresh the connection and try again."
    )]
    RunningAppChanged(u32),
    #[error(
        "The host is busy but did not identify the running app. Check the connection and try again."
    )]
    BusyUnknown,
    #[cfg(feature = "native-core")]
    #[error("{0}")]
    Media(#[from] crate::streaming::MediaNegotiationError),
    #[error("{0}")]
    WakeOnLan(#[from] WakeOnLanError),
    #[error(
        "No Wake-on-LAN address saved. Turn on the computer and check its LAN connection to learn its MAC address."
    )]
    MissingWakeAddress,
    #[error("The saved certificate of this computer is damaged: {0}. Pair it again.")]
    Certificate(#[from] HostCertificateError),
}

/// Only a paired client can be told that it is unauthorized. Public requests
/// arrive as [`DiscoveryError`] instead.
impl From<HttpError> for HostManagerError {
    fn from(error: HttpError) -> Self {
        if error.is_unauthorized() {
            Self::PairingRevoked
        } else {
            Self::Http(error)
        }
    }
}

impl HostManagerError {
    /// The computer answered, but the saved pairing is of no use there.
    pub fn needs_pairing(&self) -> bool {
        matches!(
            self,
            Self::PairingRevoked | Self::Http(HttpError::CertificateChanged)
        )
    }
}

/// Repeated checks reuse a paired computer's parsed keys and its worker
/// thread. Launch and resume never do: they open a client of their own.
#[derive(Clone, Default)]
struct ClientCache(Arc<Mutex<HashMap<String, MoonlightHttpClient>>>);

impl std::fmt::Debug for ClientCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientCache")
    }
}

/// Coordinates persistent host records with network-facing backend clients.
/// GPUI entities can call this type from a worker task and publish the
/// resulting snapshots back to the UI.
#[derive(Debug, Clone)]
pub struct HostManager {
    config: AppConfig,
    /// The profile as last read or written. The difference to `config` still
    /// has to be saved.
    saved: AppConfig,
    discovery: DiscoveryService,
    identity: Option<super::ClientIdentity>,
    last_pairing: Option<Host>,
    clients: ClientCache,
    profile: Option<PathBuf>,
    save_warning: Option<String>,
}

impl HostManager {
    pub fn new(config: AppConfig) -> Self {
        Self {
            saved: config.clone(),
            config,
            discovery: DiscoveryService::new(),
            identity: None,
            last_pairing: None,
            clients: ClientCache::default(),
            // Unit tests must never write to the profile of whoever runs them.
            profile: if cfg!(test) {
                None
            } else {
                AppConfig::default_path()
            },
            save_warning: None,
        }
    }

    pub fn with_identity(mut self, identity: super::ClientIdentity) -> Self {
        self.identity = Some(identity);
        self
    }

    pub fn set_identity(&mut self, identity: super::ClientIdentity) {
        self.identity = Some(identity);
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Change the profile and save only that change.
    pub fn edit_config(&mut self, change: impl FnOnce(&mut AppConfig)) {
        let before = self.config.clone();
        change(&mut self.config);
        self.save_changes(&before);
    }

    /// A copy for work in the background. It never writes the profile, so a
    /// result that nobody waits for any more leaves no trace.
    pub fn background(&self) -> Self {
        Self {
            profile: None,
            ..self.clone()
        }
    }

    /// Take over what a background worker learned. `base` is the profile the
    /// worker started from. Changes made here since then stay.
    pub fn absorb(&mut self, base: &AppConfig, worker: Self) {
        self.edit_config(|config| config.merge_changes(base, &worker.config));
        self.identity = worker.identity.or(self.identity.take());
        self.last_pairing = worker.last_pairing;
        self.save_warning = worker.save_warning.or(self.save_warning.take());
    }

    /// A profile that could not be saved is worth a message, not a failure.
    /// The change still applies here and is saved together with the next one.
    pub fn take_save_warning(&mut self) -> Option<String> {
        self.save_warning.take()
    }

    fn save_changes(&mut self, before: &AppConfig) {
        if self.config == *before {
            return;
        }
        let Some(path) = &self.profile else {
            return;
        };
        let nothing = AppConfig::default();
        let result = AppConfig::update(path, |profile| {
            // Without a file this is the only copy of the whole profile.
            let base = if path.exists() { &self.saved } else { &nothing };
            profile.merge_changes(base, &self.config);
        });
        match result {
            Ok(saved) => {
                self.saved = saved.clone();
                self.config = saved;
            }
            Err(error) => {
                self.save_warning = Some(format!("Your changes could not be saved: {error}."));
            }
        }
    }

    /// The saved app list and covers of one computer.
    pub fn library_cache(&self, host: &Host) -> LibraryCache {
        self.cache_for(host.uuid.as_deref().unwrap_or(&host.address))
    }

    fn cache_for(&self, identity: &str) -> LibraryCache {
        let root = self
            .profile
            .as_ref()
            .and_then(|_| AppConfig::cache_directory());
        LibraryCache::new(root.as_deref(), identity)
    }

    pub fn stored_hosts(&self) -> Vec<Host> {
        self.config
            .hosts
            .iter()
            .filter(|record| self.is_listed(record))
            .map(|record| Host {
                id: HostId::for_host(record.uuid.as_deref(), &record.address),
                name: if record.name.trim().is_empty() {
                    record.address.clone()
                } else {
                    record.name.clone()
                },
                address: record.address.clone(),
                https_port: record.https_port,
                uuid: record.uuid.clone(),
                platform: record.platform,
                availability: HostAvailability::Offline,
                current_game: None,
                latency_ms: None,
                paired: self.has_pairing(record),
                mac_address: record.mac_address.clone(),
                nvidia_server_software: record.nvidia_server_software,
                sunshine: record.sunshine,
            })
            .collect()
    }

    /// Whether the computer turned down a pairing that is still saved here.
    pub fn refused_pairing(&self, host: &Host) -> bool {
        !host.paired
            && host.availability != HostAvailability::Offline
            && self.config.hosts.iter().any(|record| {
                let same = match &host.uuid {
                    Some(uuid) => record.has_uuid(uuid),
                    None => record.address == host.address,
                };
                same && self.has_pairing(record)
            })
    }

    fn has_pairing(&self, record: &HostRecord) -> bool {
        record.paired
            && record.server_cert.is_some()
            && self
                .identity
                .as_ref()
                .is_some_and(super::ClientIdentity::is_complete)
    }

    /// Another computer can take over the only address of a paired one. It
    /// stays in the list, where it can be woken and found again. A reinstalled
    /// computer has a new UUID but usually its old name, and is listed once.
    fn is_listed(&self, record: &HostRecord) -> bool {
        if !record.address.trim().is_empty() {
            return !self.redundant_advertisement(record);
        }
        record.uuid.is_some()
            && record.server_cert.is_some()
            && !self
                .config
                .hosts
                .iter()
                .any(|other| !other.address.is_empty() && same_name(&other.name, &record.name))
    }

    // A computer that reports no ID is saved once for each address it answers
    // at. As soon as one record of that name is paired or has an ID, the others
    // only repeat it. Keep probing their addresses but hide them.
    fn redundant_advertisement(&self, record: &HostRecord) -> bool {
        if record.uuid.is_some()
            || record.server_cert.is_some()
            || record.mac_address.is_some()
            || record.https_port.is_none()
        {
            return false;
        }
        let Ok(route) = record.address.parse::<HostAddress>() else {
            return false;
        };
        // A link-local IPv6 address without an interface scope cannot be used
        // for HTTP.
        if route
            .host()
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_unicast_link_local())
        {
            return true;
        }
        self.config.hosts.iter().any(|other| {
            other.name.eq_ignore_ascii_case(&record.name)
                && (other.uuid.is_some() || other.server_cert.is_some())
                && other
                    .address
                    .parse::<HostAddress>()
                    .is_ok_and(|address| address.ports().http == route.ports().http)
        })
    }

    /// Find the route of the saved computer a command names: by address, then
    /// by name, then by UUID.
    fn saved_route(&self, query: &str) -> Result<Option<String>, HostManagerError> {
        if self.config.host_by_address(query).is_some() {
            return Ok(Some(canonical_endpoint(query)));
        }
        Ok(self
            .saved_by_name(query)?
            .map(|record| record.address.clone()))
    }

    /// Find a saved computer by name, then by UUID. An address with a port
    /// names one service, so it never matches a name.
    fn saved_by_name(&self, query: &str) -> Result<Option<&HostRecord>, HostManagerError> {
        let listed = || {
            self.config
                .hosts
                .iter()
                .filter(|record| self.is_listed(record))
        };
        let mut named: Vec<_> = listed()
            .filter(|record| !query.contains(':') && same_name(&record.name, query))
            .collect();
        if named.len() > 1 {
            let addresses: Vec<_> = named.iter().map(|record| &record.address[..]).collect();
            return Err(HostManagerError::AmbiguousName {
                name: query.trim().to_owned(),
                addresses: addresses.join(", "),
            });
        }
        Ok(named
            .pop()
            .or_else(|| listed().find(|record| record.has_uuid(query.trim()))))
    }

    /// Reach the computer a command names. An address means whoever answers
    /// there. A name means one computer, on any address it is saved under.
    pub fn connect(&mut self, query: &str) -> Result<Host, HostManagerError> {
        if self.config.host_by_address(query).is_some() {
            return self.probe(&canonical_endpoint(query));
        }
        let Some(record) = self.saved_by_name(query)? else {
            return match query.parse::<HostAddress>() {
                Ok(_) => self.add(query),
                Err(_) if !query.contains("://") => {
                    Err(HostManagerError::UnknownComputer(query.to_owned()))
                }
                Err(error) => Err(error.into()),
            };
        };
        let mut host = self.find(record)?;
        self.remember(&mut host);
        Ok(host)
    }

    /// Look for one saved computer. Someone else may answer at its addresses,
    /// so the UUID decides.
    fn find(&self, record: &HostRecord) -> Result<Host, HostManagerError> {
        if record.address.is_empty() {
            return Err(HostManagerError::AddressTaken);
        }
        let same = |host: &Host| host.uuid.as_deref().is_some_and(|id| record.has_uuid(id));
        let error = match self.probe_route(&record.address.parse()?, REQUEST_TIMEOUT) {
            Ok(host) if record.uuid.is_none() || same(&host) => return Ok(host),
            Ok(_) => HostManagerError::AddressTaken,
            Err(HostManagerError::PairingRevoked) => return Err(HostManagerError::PairingRevoked),
            Err(error) => error,
        };
        let former = distinct_routes(record.alternate_addresses.iter(), &mut HashSet::new());
        probe_routes(&former, POLL_PROBE_BUDGET, &|address, budget| {
            self.probe_route(address, budget)
        })
        .hosts
        .into_iter()
        .find(same)
        .ok_or(error)
    }

    /// Reach the paired computer a command names. A name that only the network
    /// knows can still lead to a computer saved under its number.
    pub fn connect_paired(&mut self, query: &str) -> Result<Host, HostManagerError> {
        if self.saved_route(query)?.is_some() {
            let host = self.connect(query)?;
            return if host.paired {
                Ok(host)
            } else {
                Err(HostManagerError::NotPaired)
            };
        }
        let address: HostAddress = query
            .parse()
            .map_err(|_| HostManagerError::UnknownComputer(query.to_owned()))?;
        let mut host = self.probe_endpoint(&address, REQUEST_TIMEOUT)?;
        let paired = host.uuid.as_deref().is_some_and(|uuid| {
            self.config
                .hosts
                .iter()
                .any(|record| record.has_uuid(uuid) && self.has_pairing(record))
        });
        if !paired {
            return Err(HostManagerError::NotPaired);
        }
        self.remember(&mut host);
        Ok(host)
    }

    /// The address for a command to a paired computer. A saved address is used
    /// as it is. Only a name or a new address needs a request to find one.
    pub fn paired_route(&mut self, query: &str) -> Result<String, HostManagerError> {
        if self.config.host_by_address(query).is_some() {
            return Ok(canonical_endpoint(query));
        }
        Ok(self.connect_paired(query)?.address)
    }

    /// The saved computer that uses this address as its main one.
    pub fn saved_id(&self, address: &str) -> Option<HostId> {
        self.config
            .host_by_primary_address(&canonical_endpoint(address))
            .map(|record| HostId::for_host(record.uuid.as_deref(), &record.address))
    }

    /// The address to pair with: that of a saved computer, or the one given.
    pub fn address_of(&self, query: &str) -> Result<String, HostManagerError> {
        match self.saved_route(query)? {
            Some(route) if route.is_empty() => Err(HostManagerError::AddressTaken),
            Some(route) => Ok(route),
            None => Ok(query.to_owned()),
        }
    }

    /// Wake a saved computer. This only sends packets. Whether they arrived
    /// shows once the computer answers a later scan.
    pub fn wake(&self, query: &str) -> Result<(), HostManagerError> {
        let (mac, routes) = self.wake_plan(query)?;
        Ok(wake_on_lan(mac, &routes)?)
    }

    fn wake_plan(&self, query: &str) -> Result<(&str, Vec<HostAddress>), HostManagerError> {
        let record = match self.config.host_by_address(query) {
            Some(record) => Some(record),
            None => self.saved_by_name(query)?,
        }
        .ok_or_else(|| HostManagerError::UnknownComputer(query.to_owned()))?;
        let mac = record
            .mac_address
            .as_deref()
            .filter(|value| crate::discovery::usable_mac(value))
            .ok_or(HostManagerError::MissingWakeAddress)?;
        let routes = std::iter::once(&record.address)
            .chain(&record.alternate_addresses)
            .filter_map(|route| route.parse().ok())
            .collect();
        Ok((mac, routes))
    }

    pub fn unpair(&mut self, address: &str) -> Result<(), HostManagerError> {
        if self
            .config
            .host_by_address(address)
            .is_some_and(|record| record.sunshine)
        {
            return Err(HostManagerError::SunshineUnpairUnsupported);
        }
        self.http_client(address.parse()?)?.unpair()?;
        self.last_pairing = None;
        self.edit_config(|config| {
            if let Some(record) = config.host_by_address_mut(address) {
                record.paired = false;
                record.server_cert = None;
            }
        });
        Ok(())
    }

    /// Forget a computer, its pairing and its cached library.
    pub fn remove_host(&mut self, identity: &str) -> Option<HostRecord> {
        let mut removed = None;
        self.edit_config(|config| removed = config.remove_host(identity));
        if removed.is_some() {
            self.last_pairing = None;
            self.cache_for(identity).remove();
        }
        removed
    }

    /// Pair using the version and HTTPS port advertised by the selected endpoint.
    pub fn pair_host(
        &mut self,
        address: &str,
        pin: &str,
        identity: super::ClientIdentity,
    ) -> Result<PairingResult, HostManagerError> {
        self.pair_host_cancellable(address, pin, identity, &PairingAttempt::default())
    }

    pub fn pair_host_cancellable(
        &mut self,
        address: &str,
        pin: &str,
        identity: super::ClientIdentity,
        attempt: &PairingAttempt,
    ) -> Result<PairingResult, HostManagerError> {
        attempt.checkpoint()?;
        let parsed: HostAddress = address.parse()?;
        // A reinstalled host may have a new certificate. This explicit pairing
        // flow starts from its public endpoint, independent of stored trust.
        let info = MoonlightHttpClient::new(parsed.clone())?
            .with_unique_id(identity.unique_id.clone())
            .server_info()
            .map_err(|error| match parsed.is_settings_page() {
                true => HostManagerError::SettingsPagePort,
                false => error.into(),
            })?;
        let version = info
            .app_version
            .as_deref()
            .or(info.gfe_version.as_deref())
            .unwrap_or("7.0.0");
        let pairing_address = advertised_https_address(&parsed, info.https_port)?;
        let result = PairingClient::new(pairing_address, version, pin, identity)?
            .pair_cancellable(attempt)?;
        let before = self.config.clone();
        self.record_pairing(Host::from_server_info(&parsed, info, None), &result);
        self.save_changes(&before);
        Ok(result)
    }

    fn record_pairing(&mut self, mut host: Host, result: &PairingResult) {
        self.identity = Some(result.identity.clone());
        self.remember_host(&mut host, Some(&result.server_certificate_der));
        self.config.last_host = Some(host.address.clone());
        self.last_pairing = Some(host);
    }

    /// Return the live snapshot from a successful handshake without another
    /// network round-trip or an untrusted public PairStatus overwrite.
    pub fn paired_host(&self, address: &str) -> Option<Host> {
        let endpoint = canonical_endpoint(address);
        self.last_pairing
            .as_ref()
            .filter(|host| host.address == endpoint)
            .cloned()
    }

    fn http_client(&self, address: HostAddress) -> Result<MoonlightHttpClient, HostManagerError> {
        // Distinct HTTP ports on the same machine can be independent Sunshine
        // instances. Never borrow another service's certificate or HTTPS port.
        let record = self
            .config
            .host_by_address(&advertised_address(&address))
            .filter(|record| self.has_pairing(record))
            .ok_or(HostManagerError::NotPaired)?;
        let address = advertised_https_address(&address, record.https_port)?;
        let (certificate, identity) = self.credentials(record)?;
        Ok(MoonlightHttpClient::authenticated(
            address,
            REQUEST_TIMEOUT,
            &certificate,
            identity,
        )?)
    }

    fn credentials(
        &self,
        record: &HostRecord,
    ) -> Result<(Vec<u8>, &super::ClientIdentity), HostManagerError> {
        let certificate = record
            .server_certificate_der()?
            .ok_or(HostManagerError::NotPaired)?;
        let identity = self.identity.as_ref().ok_or(HostManagerError::NotPaired)?;
        Ok((certificate, identity))
    }

    fn shared_client(
        &self,
        address: HostAddress,
        record: &HostRecord,
    ) -> Result<MoonlightHttpClient, HostManagerError> {
        let (certificate, identity) = self.credentials(record)?;
        let key = advertised_address(&address);
        let clients = || {
            self.clients
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(client) = clients().get(&key)
            && client.uses(&address, &certificate, identity)
        {
            return Ok(client.clone());
        }
        let client =
            MoonlightHttpClient::authenticated(address, REQUEST_TIMEOUT, &certificate, identity)?;
        // Take replaced clients out of the map before they close their threads.
        let mut stale: Vec<_> = clients()
            .extract_if(|route, _| *route == key || self.config.host_by_address(route).is_none())
            .collect();
        stale.clear();
        clients().insert(key, client.clone());
        Ok(client)
    }
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

fn same_name(name: &str, query: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.to_lowercase() == query.trim().to_lowercase()
}

fn advertised_https_address(
    address: &HostAddress,
    https_port: Option<u16>,
) -> Result<HostAddress, AddressError> {
    let Some(https_port) = https_port else {
        return Ok(address.clone());
    };
    let mut ports = address.ports();
    ports.https = https_port;
    HostAddress::with_ports(address.host().to_owned(), ports)
}

#[cfg(test)]
mod tests;
