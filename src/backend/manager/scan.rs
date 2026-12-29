//! Finding computers and checking who answers at a saved address.

use super::*;

pub(super) const DISCOVERY_PROBE_BUDGET: Duration = Duration::from_millis(850);
pub(super) const POLL_PROBE_BUDGET: Duration = Duration::from_millis(2500);
pub(super) const MAX_PROBE_WORKERS: usize = 8;

/// What one scan learned about the network.
pub(super) struct Scan {
    pub(super) hosts: Vec<Host>,
    /// Routes where a computer answered but turned the saved pairing down.
    pub(super) refused: Vec<String>,
}

impl HostManager {
    /// Look for computers because someone asked, or because the client opened.
    pub fn discover(&mut self, wait: Duration) -> Result<Vec<Host>, HostManagerError> {
        self.scan(wait, DISCOVERY_PROBE_BUDGET, &HashSet::new(), true)
    }

    /// Check saved and announced computers again in the background. Nobody
    /// waits for this, so slow routes get more time. `skip` names computers
    /// to leave alone.
    pub fn poll(&mut self, skip: &HashSet<HostId>) -> Result<Vec<Host>, HostManagerError> {
        self.scan(Duration::ZERO, POLL_PROBE_BUDGET, skip, false)
    }

    fn scan(
        &mut self,
        wait: Duration,
        budget: Duration,
        skip: &HashSet<HostId>,
        thorough: bool,
    ) -> Result<Vec<Host>, HostManagerError> {
        let scan = self.collect_probes(
            budget,
            skip,
            thorough,
            || self.discovery.discover(wait),
            |address, budget| self.probe_route(address, budget),
        )?;
        Ok(self.finish_scan(scan))
    }

    pub(super) fn finish_scan(&mut self, scan: Scan) -> Vec<Host> {
        let before = self.config.clone();
        let mut hosts = self.merge_probes(scan.hosts);
        show_refusals(&mut hosts, &scan.refused);
        self.save_changes(&before);
        hosts
    }

    /// A `thorough` scan tries every announced address. Other scans leave out
    /// those of computers that already answered.
    pub(super) fn collect_probes(
        &self,
        budget: Duration,
        skip: &HashSet<HostId>,
        thorough: bool,
        discover: impl FnOnce() -> Result<Vec<Host>, DiscoveryError>,
        probe: impl Fn(&HostAddress, Duration) -> Result<Host, HostManagerError> + Sync,
    ) -> Result<Scan, HostManagerError> {
        let skipped = |record: &HostRecord| {
            skip.contains(&HostId::for_host(record.uuid.as_deref(), &record.address))
        };
        // Start known computers immediately. Waiting for mDNS first delays even
        // a reachable, directly configured computer by the entire browse time.
        let mut saved: Vec<_> = self
            .config
            .hosts
            .iter()
            .filter(|record| !self.redundant_advertisement(record) && !skipped(record))
            .collect();
        saved.sort_by_key(|record| {
            (
                !self.has_pairing(record),
                self.config.last_host.as_ref() != Some(&record.address),
            )
        });
        let mut seen: HashSet<_> = self
            .config
            .hosts
            .iter()
            .filter(|record| skipped(record))
            .flat_map(|record| std::iter::once(&record.address).chain(&record.alternate_addresses))
            .map(|route| canonical_endpoint(route))
            .collect();
        let primary = distinct_routes(saved.iter().map(|record| &record.address), &mut seen);
        let (mut scan, announcements) = std::thread::scope(|scope| {
            let saved = scope.spawn(|| probe_routes(&primary, budget, &probe));
            let announcements = discover();
            (
                saved.join().expect("saved-host discovery worker panicked"),
                announcements,
            )
        });
        let announcements = match announcements {
            Ok(hosts) => hosts,
            Err(error) if self.config.hosts.is_empty() => return Err(error.into()),
            Err(_) => Vec::new(),
        };

        // Avoid opening a connection on every interface of a PC already
        // reached. Keep alternatives for failover when its primary is down.
        // An address can move to another computer, which then announces it
        // under its own name.
        let online: HashSet<_> = scan.hosts.iter().map(|host| host.id).collect();
        for record in &saved {
            if online.contains(&HostId::for_host(record.uuid.as_deref(), &record.address)) {
                let taken = |route: &String| {
                    announcements.iter().any(|other| {
                        other.address == *route && !other.name.eq_ignore_ascii_case(&record.name)
                    })
                };
                seen.extend(
                    record
                        .alternate_addresses
                        .iter()
                        .map(|route| canonical_endpoint(route))
                        .filter(|route| !taken(route)),
                );
            }
        }
        // Many computers also announce the address of a virtual network that
        // only they can reach. Waiting for it would slow down every poll. The
        // announced name can differ from the one the computer reports.
        let answered = |name: &str| {
            scan.hosts.iter().any(|host| {
                host.name.eq_ignore_ascii_case(name)
                    || announcements
                        .iter()
                        .any(|other| other.name == name && other.address == host.address)
            })
        };
        let advertised = announcements
            .iter()
            .filter(|host| thorough || !answered(&host.name))
            .map(|host| &host.address);
        let alternate = saved.iter().flat_map(|record| &record.alternate_addresses);
        let repeated = self
            .config
            .hosts
            .iter()
            .filter(|record| self.redundant_advertisement(record))
            .filter(|record| {
                !scan
                    .hosts
                    .iter()
                    .any(|host| host.name.eq_ignore_ascii_case(&record.name))
            })
            .map(|record| &record.address);
        let secondary = distinct_routes(advertised.chain(alternate).chain(repeated), &mut seen);
        let later = probe_routes(&secondary, budget, &probe);
        scan.hosts.extend(later.hosts);
        scan.hosts.retain(|host| !skip.contains(&host.id));
        Ok(scan)
    }

    pub(super) fn merge_probes(&mut self, probes: Vec<Host>) -> Vec<Host> {
        let mut live = HashMap::new();
        for mut host in probes {
            if live.contains_key(&host.id) {
                if self
                    .config
                    .host_by_address(&host.address)
                    .is_some_and(|record| record.uuid.is_none() && record.server_cert.is_none())
                {
                    self.config.remove_host(&host.address);
                }
                if let Some(record) = self
                    .config
                    .host_by_address_or_uuid_mut(&host.address, host.uuid.as_deref())
                {
                    record.add_alternate(&host.address);
                    let identity = record.identity().to_owned();
                    self.config.release_alternate(&host.address, &identity);
                }
                continue;
            }
            self.remember_host(&mut host, None);
            live.insert(host.id, host);
        }
        let mut hosts = self.stored_hosts();
        for host in &mut hosts {
            if let Some(probed) = live.remove(&host.id) {
                *host = probed;
            }
        }
        hosts.extend(live.into_values());
        hosts.sort_by_key(|host| host.availability == HostAvailability::Offline);
        hosts
    }

    pub(super) fn remember_host(&mut self, host: &mut Host, certificate: Option<&[u8]>) {
        // A computer can be paired before it reports its ID. That can leave an
        // unpaired record with the ID for another of its addresses. Once the
        // connection has authenticated, consolidate the two records.
        let unnamed = self
            .config
            .host_by_primary_address(&host.address)
            .filter(|record| {
                host.uuid.is_some() && record.uuid.is_none() && self.has_pairing(record)
            })
            .cloned();
        let mut record = self
            .config
            .host_by_address_or_uuid_mut(&host.address, host.uuid.as_deref())
            .cloned()
            .unwrap_or_default();
        if record.server_cert.is_none()
            && let Some(previous) = unnamed
        {
            record.paired = previous.paired;
            record.server_cert = previous.server_cert;
            record.https_port = previous.https_port.or(record.https_port);
            record.mac_address = previous.mac_address.or(record.mac_address);
            let selected = self.config.last_host.as_ref() == Some(&previous.address);
            self.config.remove_host(&previous.address);
            if selected {
                self.config.last_host = Some(host.address.clone());
            }
        }
        let old_address = std::mem::replace(&mut record.address, host.address.clone());
        record
            .alternate_addresses
            .retain(|route| route != &host.address);
        record.add_alternate(&old_address);
        record.name = host.name.clone();
        record.uuid = host.uuid.clone().or(record.uuid);
        host.uuid = record.uuid.clone();
        host.id = HostId::for_host(record.uuid.as_deref(), &host.address);
        if host.platform == HostPlatform::Unknown {
            host.platform = record.platform;
        }
        record.platform = host.platform;
        record.sunshine = host.sunshine;
        record.nvidia_server_software = host.nvidia_server_software;
        host.mac_address = host.mac_address.take().or(record.mac_address);
        record.mac_address = host.mac_address.clone();
        host.https_port = host.https_port.or(record.https_port);
        record.https_port = host.https_port;

        // Public /serverinfo reports PairStatus=0 even after pairing and can
        // also claim PairStatus=1. Only a completed handshake establishes trust.
        if let Some(der) = certificate {
            record.paired = true;
            record.set_server_certificate_der(der);
        }
        host.paired = self.has_pairing(&record);
        self.config.upsert_host(record);
    }

    /// Check one saved computer.
    pub fn probe(&mut self, address: &str) -> Result<Host, HostManagerError> {
        let mut host = self.probe_endpoint(&address.parse()?, REQUEST_TIMEOUT)?;
        self.remember(&mut host);
        Ok(host)
    }

    /// Add the computer that answers at an address someone entered. Unlike a
    /// scan, this may hand a paired computer's old address to a new one.
    pub fn add(&mut self, address: &str) -> Result<Host, HostManagerError> {
        let address: HostAddress = address.parse()?;
        let mut host = match self.probe_endpoint(&address, REQUEST_TIMEOUT) {
            Err(HostManagerError::Http(HttpError::CertificateChanged)) => {
                let host = self.probe_replacement(&address, REQUEST_TIMEOUT)?;
                self.verify(&address, host, Instant::now() + REQUEST_TIMEOUT)?
            }
            Err(_) if address.is_settings_page() => {
                return Err(HostManagerError::SettingsPagePort);
            }
            result => result?,
        };
        self.remember(&mut host);
        Ok(host)
    }

    pub(super) fn remember(&mut self, host: &mut Host) {
        let before = self.config.clone();
        self.remember_host(host, None);
        self.save_changes(&before);
    }

    /// A paired computer's address presented another certificate. Ask who is
    /// there without showing this client's identity. The same computer needs a
    /// new pairing, and a different one is a new entry.
    fn probe_replacement(
        &self,
        address: &HostAddress,
        timeout: Duration,
    ) -> Result<Host, HostManagerError> {
        let host = self.discovery.probe_with_timeout(address, timeout)?;
        let known = self
            .config
            .host_by_primary_address(&host.address)
            .and_then(|record| record.uuid.as_deref());
        match (known, &host.uuid) {
            (Some(known), Some(uuid)) if !known.eq_ignore_ascii_case(uuid) => Ok(host),
            _ => Err(HttpError::CertificateChanged.into()),
        }
    }

    /// Check one address of a saved computer. Another paired computer may have
    /// taken it over, and proves it with its own certificate. Everyone else
    /// has to be added by address.
    pub(super) fn probe_route(
        &self,
        address: &HostAddress,
        timeout: Duration,
    ) -> Result<Host, HostManagerError> {
        let deadline = Instant::now() + timeout;
        let result = self.probe_endpoint(address, timeout);
        let changed = matches!(
            result,
            Err(HostManagerError::Http(HttpError::CertificateChanged))
        );
        let Some(owner) = self.paired_at(address).filter(|_| changed) else {
            return result;
        };
        let host = self.probe_replacement(address, time_left(deadline)? / 2)?;
        if self.claimed_pairing(&host).is_some() {
            return self
                .verify(address, host, deadline)
                .map_err(|_| HostManagerError::AddressTaken);
        }
        // A new installation has a new UUID as well, but rarely a new name.
        Err(if same_name(&owner.name, &host.name) {
            HttpError::CertificateChanged.into()
        } else {
            HostManagerError::AddressTaken
        })
    }

    pub(super) fn probe_endpoint(
        &self,
        address: &HostAddress,
        timeout: Duration,
    ) -> Result<Host, HostManagerError> {
        let deadline = Instant::now() + timeout;
        // An alternate only says where the computer once was. Another one may
        // have that address now, so treat it like any new route.
        if let Some(record) = self.paired_at(address) {
            return self.probe_pinned(address, record.https_port, record, deadline);
        }
        // An unpaired endpoint may retry over HTTPS. Both attempts together
        // must fit inside the budget for this route.
        let host = self.discovery.probe_with_timeout(address, timeout / 2)?;
        self.verify(address, host, deadline)
    }

    fn paired_at(&self, address: &HostAddress) -> Option<&HostRecord> {
        self.config
            .host_by_primary_address(&advertised_address(address))
            .filter(|record| self.has_pairing(record))
    }

    /// The paired computer a public reply claims to come from. A reply without
    /// a UUID still claims an address that computer once had.
    fn claimed_pairing(&self, host: &Host) -> Option<&HostRecord> {
        let record = match &host.uuid {
            Some(uuid) => self
                .config
                .hosts
                .iter()
                .find(|record| record.has_uuid(uuid)),
            None => self.config.host_by_address(&host.address),
        };
        record.filter(|record| self.has_pairing(record))
    }

    /// Anyone can claim to be a paired computer. Check the saved certificate
    /// before the claim changes anything.
    fn verify(
        &self,
        address: &HostAddress,
        host: Host,
        deadline: Instant,
    ) -> Result<Host, HostManagerError> {
        let Some(record) = self.claimed_pairing(&host) else {
            return Ok(host);
        };
        let https_port = host.https_port.or(record.https_port);
        self.probe_pinned(address, https_port, record, deadline)
    }

    fn probe_pinned(
        &self,
        address: &HostAddress,
        https_port: Option<u16>,
        record: &HostRecord,
        deadline: Instant,
    ) -> Result<Host, HostManagerError> {
        let client = self
            .shared_client(advertised_https_address(address, https_port)?, record)?
            .with_timeout(time_left(deadline)?);
        let started = Instant::now();
        let mut info = client.server_info()?;
        if info.pairing == PairingStatus::NotPaired {
            return Err(HostManagerError::PairingRevoked);
        }
        info.uuid = info.uuid.or_else(|| record.uuid.clone());
        Ok(Host::from_server_info(
            address,
            info,
            u16::try_from(started.elapsed().as_millis()).ok(),
        ))
    }
}

pub(super) fn time_left(deadline: Instant) -> Result<Duration, HttpError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(HttpError::TimedOut);
    }
    Ok(left)
}

/// A computer that turned the pairing down is there and can be paired again.
/// The saved certificate stays, because access can come back on the host.
fn show_refusals(hosts: &mut [Host], refused: &[String]) {
    for host in hosts {
        if host.availability == HostAvailability::Offline && refused.contains(&host.address) {
            host.availability = HostAvailability::Online;
            host.paired = false;
        }
    }
}

pub(super) fn distinct_routes<'a>(
    routes: impl Iterator<Item = &'a String>,
    seen: &mut HashSet<String>,
) -> Vec<HostAddress> {
    routes
        .filter_map(|address| address.parse::<HostAddress>().ok())
        .filter(|address| {
            !address
                .host()
                .parse::<std::net::Ipv6Addr>()
                .is_ok_and(|ip| ip.is_unicast_link_local())
        })
        .filter(|address| seen.insert(advertised_address(address)))
        .collect()
}

/// Keep all workers busy even while one route is slow. Budget each request
/// from the remaining time and preserve input priority when collecting results.
pub(super) fn probe_routes(
    routes: &[HostAddress],
    budget: Duration,
    probe: &(impl Fn(&HostAddress, Duration) -> Result<Host, HostManagerError> + Sync),
) -> Scan {
    let deadline = Instant::now() + budget;
    let next = AtomicUsize::new(0);
    let mut results = Vec::new();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..routes.len().min(MAX_PROBE_WORKERS))
            .map(|_| {
                scope.spawn(|| {
                    let mut completed = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(address) = routes.get(index) else {
                            break;
                        };
                        let waves = (routes.len() - index).div_ceil(MAX_PROBE_WORKERS);
                        let timeout =
                            deadline.saturating_duration_since(Instant::now()) / waves as u32;
                        if timeout.is_zero() {
                            break;
                        }
                        completed.push((index, probe(address, timeout)));
                    }
                    completed
                })
            })
            .collect();
        for worker in workers {
            results.extend(worker.join().expect("host probe worker panicked"));
        }
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    let mut scan = Scan {
        hosts: Vec::new(),
        refused: Vec::new(),
    };
    for (index, result) in results {
        match result {
            Ok(host) => scan.hosts.push(host),
            Err(error) if error.needs_pairing() => {
                scan.refused.push(advertised_address(&routes[index]));
            }
            Err(_) => {}
        }
    }
    scan
}
