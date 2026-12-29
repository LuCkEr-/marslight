use super::{
    scan::{DISCOVERY_PROBE_BUDGET, MAX_PROBE_WORKERS},
    *,
};
use crate::backend::{
    ClientIdentity,
    test_host::{TestHost, client_identity, server_info},
};

fn test_identity() -> ClientIdentity {
    ClientIdentity {
        unique_id: "0123456789ABCDEF".into(),
        certificate_pem: "-----BEGIN CERTIFICATE-----".into(),
        private_key_pem: "-----BEGIN PRIVATE KEY-----".into(),
    }
}

fn public_host(address: &str, uuid: &str) -> Host {
    let info = ServerInfo::from_xml(&format!(
        "<root><hostname>Tower</hostname><uniqueid>{uuid}</uniqueid><PairStatus>0</PairStatus><appversion>7.1.431.-1</appversion><mac>00:00:00:00:00:00</mac></root>"
    )).unwrap();
    Host::from_server_info(&address.parse().unwrap(), info, Some(1))
}

/// A manager paired with a host that runs in this process.
fn paired_manager(host: &TestHost, uuid: &str) -> HostManager {
    let mut manager = HostManager::new(AppConfig::default()).with_identity(client_identity());
    let mut record = HostRecord::new(uuid, host.endpoint());
    record.uuid = Some(uuid.into());
    record.https_port = Some(host.https_port());
    record.paired = true;
    record.set_server_certificate_der(&host.certificate);
    manager.config.upsert_host(record);
    manager
}

/// Scan without touching the real network.
fn scan(manager: &mut HostManager, announced: Vec<Host>) -> Vec<Host> {
    let scan = manager
        .collect_probes(
            Duration::from_secs(8),
            &HashSet::new(),
            true,
            || Ok(announced),
            |address, budget| manager.probe_route(address, budget),
        )
        .unwrap();
    manager.finish_scan(scan)
}

const REVOKED: &str =
    "<root status_code=\"401\" status_message=\"The client is not authorized.\"/>";

#[test]
fn a_client_removed_on_the_host_can_pair_again_and_loses_nothing() {
    use std::sync::atomic::AtomicBool;
    let revoked = Arc::new(AtomicBool::new(true));
    let access = revoked.clone();
    let host = TestHost::start(move |secure, _| {
        if access.load(Ordering::Relaxed) {
            REVOKED.into()
        } else {
            server_info("one", secure)
        }
    });
    let mut manager = paired_manager(&host, "one");
    let saved = manager.config.clone();
    let address = host.endpoint();

    let hosts = scan(&mut manager, Vec::new());
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].availability, HostAvailability::Online);
    assert!(!hosts[0].paired, "the library must offer to pair");
    assert!(manager.refused_pairing(&hosts[0]), "and say why");
    assert_eq!(hosts[0].name, "one");
    for result in [
        manager.probe(&address).map(|_| ()),
        manager.apps(&address).map(|_| ()),
        manager.quit(&address),
        manager.quit_running(&address, 1),
        manager
            .launch_stream(
                &address,
                1,
                StreamSettings::default(),
                RemoteInputSecrets::random(),
            )
            .map(|_| ()),
    ] {
        assert!(matches!(result, Err(HostManagerError::PairingRevoked)));
    }
    assert_eq!(manager.config, saved, "the certificate must stay on disk");
    assert!(
        host.take_requests()
            .iter()
            .all(|request| !request.starts_with("http ")),
    );

    // The host can also enable the client again. No new PIN is needed.
    revoked.store(false, Ordering::Relaxed);
    let hosts = scan(&mut manager, Vec::new());
    assert!(hosts[0].paired);
    assert!(!manager.refused_pairing(&hosts[0]));
    assert!(manager.probe(&address).unwrap().paired);
}

#[test]
fn a_reinstalled_computer_is_offered_for_pairing_but_not_trusted() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let previous = TestHost::start(|_, _| String::new());
    let mut manager = paired_manager(&host, "one");
    manager.config.hosts[0].set_server_certificate_der(&previous.certificate);
    let saved = manager.config.clone();

    let hosts = scan(&mut manager, Vec::new());
    assert_eq!(hosts[0].availability, HostAvailability::Online);
    assert!(!hosts[0].paired);
    assert!(manager.refused_pairing(&hosts[0]));
    assert!(!manager.refused_pairing(&public_host("192.168.1.9", "new")));
    assert_eq!(
        host.take_requests(),
        ["http /serverinfo"],
        "a scan may only ask a computer that failed the pin who it is"
    );
    for result in [
        manager.probe(&host.endpoint()),
        manager.add(&host.endpoint()),
    ] {
        let error = result.unwrap_err();
        assert!(error.needs_pairing());
        assert!(matches!(
            error,
            HostManagerError::Http(HttpError::CertificateChanged)
        ));
    }
    assert_eq!(host.take_requests(), ["http /serverinfo"]);
    assert_eq!(manager.config, saved);
}

#[test]
fn only_adding_by_address_gives_a_paired_computers_address_to_another() {
    let newcomer = TestHost::start(|secure, _| server_info("two", secure));
    let previous = TestHost::start(|_, _| String::new());
    let mut manager = paired_manager(&newcomer, "one");
    manager.config.hosts[0].set_server_certificate_der(&previous.certificate);
    let hosts = scan(&mut manager, Vec::new());
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].uuid.as_deref(), Some("one"));

    let added = manager.add(&newcomer.endpoint()).unwrap();
    assert_eq!(added.uuid.as_deref(), Some("two"));
    assert!(!added.paired);
    assert!(
        manager.config.host("one").unwrap().server_cert.is_some(),
        "the paired computer can still be found elsewhere"
    );
    assert!(
        !newcomer
            .take_requests()
            .contains(&"client certificate".to_owned())
    );
}

#[test]
fn a_former_address_can_belong_to_a_new_computer() {
    let first = TestHost::start(|secure, _| server_info("one", secure));
    let second = TestHost::start(|secure, _| server_info("two", secure));
    let mut manager = paired_manager(&first, "one");
    manager.config.hosts[0].add_alternate(&second.endpoint());
    let mut announced = public_host(&second.endpoint(), "two");
    announced.name = "two".into();

    let mut hosts = scan(&mut manager, vec![announced]);
    hosts.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(hosts.len(), 2);
    assert!(hosts[0].paired && !hosts[1].paired);
    assert_eq!(hosts[1].address, second.endpoint());
    let record = manager.config.host("one").unwrap();
    assert!(record.alternate_addresses.is_empty());
    assert_eq!(
        record.server_certificate_der().unwrap(),
        Some(first.certificate.clone())
    );
    assert_eq!(second.take_requests(), ["http /serverinfo"]);

    // Typing the former address works as well.
    let mut manager = paired_manager(&first, "one");
    manager.config.hosts[0].add_alternate(&second.endpoint());
    let added = manager.add(&second.endpoint()).unwrap();
    assert_eq!(added.uuid.as_deref(), Some("two"));
    assert_eq!(manager.config.hosts.len(), 2);
}

#[test]
fn skipped_computers_are_neither_contacted_nor_marked_offline_elsewhere() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let manager = paired_manager(&host, "one");
    let skip = HashSet::from([manager.stored_hosts()[0].id]);
    let announced = public_host(&host.endpoint(), "one");
    let scan = manager
        .collect_probes(
            Duration::from_secs(8),
            &skip,
            true,
            || Ok(vec![announced]),
            |address, budget| manager.probe_endpoint(address, budget),
        )
        .unwrap();
    assert!(scan.hosts.is_empty() && scan.refused.is_empty());
    assert!(host.take_requests().is_empty());
}

#[test]
fn a_profile_that_cannot_be_saved_does_not_hide_a_working_computer() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let directory = tempfile::tempdir().unwrap();
    let blocked = directory.path().join("file");
    std::fs::write(&blocked, "").unwrap();
    let mut manager = HostManager::new(AppConfig::default());
    manager.profile = Some(blocked.join("config.toml"));
    let found = manager.probe(&host.endpoint()).unwrap();
    assert_eq!(found.availability, HostAvailability::Online);
    assert!(manager.take_save_warning().unwrap().contains("saved"));
    assert!(manager.take_save_warning().is_none());
    assert_eq!(manager.stored_hosts().len(), 1);
}

#[test]
fn a_check_that_learns_nothing_new_does_not_write_the_profile() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let mut manager = HostManager::new(AppConfig::default());
    manager.profile = Some(path.clone());
    manager.probe(&host.endpoint()).unwrap();
    std::fs::remove_file(&path).unwrap();
    manager.probe(&host.endpoint()).unwrap();
    assert!(!path.exists());
}

#[test]
fn work_finished_in_the_background_keeps_changes_made_meanwhile() {
    let mut manager = HostManager::new(AppConfig::default());
    for uuid in ["one", "two"] {
        let mut host = public_host(&format!("{uuid}.local"), uuid);
        manager.remember_host(&mut host, None);
    }
    let mut worker = manager.clone();
    let base = manager.config().clone();
    worker.record_pairing(
        public_host("two.local", "two"),
        &PairingResult {
            identity: test_identity(),
            server_certificate_der: vec![1],
        },
    );
    manager.edit_config(|config| config.stream.fps = 90);
    manager.remove_host("one").unwrap();
    manager.absorb(&base, worker);
    assert_eq!(manager.config.stream.fps, 90);
    let hosts = manager.stored_hosts();
    assert_eq!(hosts.len(), 1, "a forgotten computer came back");
    assert!(hosts[0].paired);
    assert!(manager.paired_host("two.local").is_some());
}

#[test]
fn a_command_finds_computers_by_address_then_name_then_uuid() {
    let mut manager = HostManager::new(AppConfig::default());
    for (name, address, uuid) in [
        ("Studio", "192.168.1.1", "aaa"),
        ("Spare", "192.168.1.2:48000", "bbb"),
        ("Twin", "192.168.1.3", "ccc"),
        ("twin", "192.168.1.4", "ddd"),
        ("192.168.1.1", "192.168.1.5", "eee"),
        ("aaa", "192.168.1.6", "fff"),
    ] {
        let mut record = HostRecord::new(name, address);
        record.uuid = Some(uuid.into());
        manager.config.upsert_host(record);
    }
    manager.config.hosts[0].add_alternate("studio.local");
    let route = |query| manager.saved_route(query).unwrap();
    for (query, expected) in [
        ("192.168.1.1", Some("192.168.1.1")),
        ("STUDIO.local", Some("studio.local")),
        ("studio", Some("192.168.1.1")),
        ("spare", Some("192.168.1.2:48000")),
        ("BBB", Some("192.168.1.2:48000")),
        ("aaa", Some("192.168.1.6")),
        ("spare:48000", None),
        ("192.168.1.2", None),
        ("missing", None),
    ] {
        assert_eq!(route(query).as_deref(), expected, "{query}");
    }
    let error = manager.saved_route("Twin").unwrap_err().to_string();
    assert!(error.contains("192.168.1.3, 192.168.1.4"), "{error}");
    assert!(matches!(
        manager.connect("Living Room"),
        Err(HostManagerError::UnknownComputer(_))
    ));
    assert!(matches!(
        manager.wake("missing"),
        Err(HostManagerError::UnknownComputer(_))
    ));
}

#[test]
fn a_named_computer_is_reached_on_any_saved_address() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let mut manager = paired_manager(&host, "one");
    // The host listens on one loopback address only.
    let stale = format!("127.0.0.2:{}", host.address.ports().http);
    manager.config.hosts[0].address = stale.clone();
    manager.config.hosts[0].alternate_addresses = vec![host.endpoint()];
    assert!(manager.connect(&stale).is_err(), "an address means itself");
    let found = manager.connect("one").unwrap();
    assert_eq!(found.address, host.endpoint());
    assert!(found.paired);
}

/// Save a second paired computer that nothing can reach at its address.
fn save_absent(manager: &mut HostManager, uuid: &str, address: &str) {
    let former = TestHost::start(|_, _| String::new());
    let mut record = HostRecord::new(uuid, address);
    record.uuid = Some(uuid.into());
    record.https_port = Some(9);
    record.paired = true;
    record.mac_address = Some("02:01:02:03:04:05".into());
    record.set_server_certificate_der(&former.certificate);
    manager.config.upsert_host(record);
}

#[test]
fn a_name_never_leads_to_the_computer_at_its_old_address() {
    let two = TestHost::start(|secure, _| server_info("two", secure));
    let mut manager = paired_manager(&two, "two");
    save_absent(&mut manager, "one", "127.0.0.2:9");
    let last = manager.config.hosts.last_mut().unwrap();
    last.alternate_addresses = vec![two.endpoint()];
    let saved = manager.config.clone();
    for query in ["one", "ONE"] {
        assert!(manager.connect(query).is_err());
        assert!(manager.connect_paired(query).is_err());
        assert!(manager.paired_route(query).is_err());
    }
    assert_eq!(manager.config, saved);

    // A computer nobody has added stays unknown as well.
    manager.config.remove_host("two").unwrap();
    let saved = manager.config.clone();
    assert!(!matches!(
        manager.connect_paired("one"),
        Ok(_) | Err(HostManagerError::NotPaired)
    ));
    assert_eq!(manager.config, saved);
}

#[test]
fn a_name_of_an_unpaired_computer_never_leads_to_another_one() {
    let two = TestHost::start(|secure, _| server_info("two", secure));
    let mut manager = HostManager::new(AppConfig::default());
    let mut record = HostRecord::new("one", two.endpoint());
    record.uuid = Some("one".into());
    manager.config.upsert_host(record);
    assert!(manager.connect("one").is_err());
    assert_eq!(manager.config.hosts.len(), 1);
    // The address itself names whoever is there.
    assert_eq!(manager.connect(&two.endpoint()).unwrap().name, "two");
}

#[test]
fn a_missing_computer_costs_one_wait_however_many_addresses_it_had() {
    let silent: Vec<_> = (0..4)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let address = |index: usize| silent[index].local_addr().unwrap().to_string();
    let mut manager = HostManager::new(AppConfig::default());
    let mut record = HostRecord::new("one", "127.0.0.2:9");
    record.uuid = Some("one".into());
    record.alternate_addresses = (0..4).map(address).collect();
    manager.config.upsert_host(record);
    let started = Instant::now();
    assert!(manager.connect("one").is_err());
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(12), "took {elapsed:?}");
    for listener in silent {
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_ok(), "an address was skipped");
    }
}

fn states(hosts: &[Host]) -> Vec<(&str, &str, HostAvailability, bool)> {
    let mut states: Vec<_> = hosts
        .iter()
        .map(|host| {
            (
                host.name.as_str(),
                host.address.as_str(),
                host.availability,
                host.paired,
            )
        })
        .collect();
    states.sort_by_key(|state| state.0);
    states
}

#[test]
fn a_paired_computer_is_found_at_an_address_that_belonged_to_another() {
    use HostAvailability::{Offline, Online};
    let two = TestHost::start(|secure, _| server_info("two", secure));
    let mut manager = paired_manager(&two, "two");
    manager.config.hosts[0].address = "127.0.0.3:9".into();
    save_absent(&mut manager, "one", &two.endpoint());
    manager.config.hosts[1].https_port = Some(two.https_port());
    let endpoint = two.endpoint();
    for _ in 0..2 {
        let hosts = scan(&mut manager, vec![public_host(&endpoint, "two")]);
        assert_eq!(
            states(&hosts),
            [("one", "", Offline, true), ("two", &endpoint, Online, true)]
        );
    }
    assert_eq!(manager.connect("two").unwrap().address, endpoint);
    // The absent computer can still be woken, and nothing else answers for it.
    assert!(manager.wake_plan("one").is_ok());
    assert!(matches!(
        manager.connect("one"),
        Err(HostManagerError::AddressTaken)
    ));
    assert!(matches!(
        manager.address_of("one"),
        Err(HostManagerError::AddressTaken)
    ));
}

#[test]
fn two_paired_computers_can_swap_addresses() {
    use std::sync::atomic::AtomicU16;
    let ports = Arc::new([AtomicU16::new(0), AtomicU16::new(0)]);
    let hosts = ["one", "two"].map(|uuid| {
        let ports = ports.clone();
        TestHost::start(move |secure, _| {
            let port = ports[usize::from(uuid == "two")].load(Ordering::Relaxed);
            let info = server_info(uuid, secure);
            info.replace("</root>", &format!("<HttpsPort>{port}</HttpsPort></root>"))
        })
    });
    let [one, two] = &hosts;
    for (port, host) in ports.iter().zip(&hosts) {
        port.store(host.https_port(), Ordering::Relaxed);
    }
    let mut manager = paired_manager(one, "one");
    let mut other = paired_manager(two, "two");
    manager.config.upsert_host(other.config.hosts.remove(0));
    for (record, host) in manager.config.hosts.iter_mut().zip([two, one]) {
        record.address = host.endpoint();
        record.https_port = Some(host.https_port());
    }
    let base = manager.config.clone();
    let mut worker = manager.background();
    let found = scan(&mut worker, Vec::new());
    manager.absorb(&base, worker);
    let [first, second] = [one.endpoint(), two.endpoint()];
    assert_eq!(
        states(&found),
        [
            ("one", &first[..], HostAvailability::Online, true),
            ("two", &second[..], HostAvailability::Online, true),
        ]
    );
    for (name, address) in [("one", first), ("two", second)] {
        assert!(manager.apps(&address).is_ok());
        assert_eq!(manager.connect(name).unwrap().address, address);
    }
}

#[test]
fn a_computer_reinstalled_under_a_new_uuid_is_paired_again_and_listed_once() {
    let host = TestHost::start(|secure, _| {
        server_info("one", secure).replace("<uniqueid>one", "<uniqueid>new")
    });
    let mut manager = HostManager::new(AppConfig::default()).with_identity(client_identity());
    save_absent(&mut manager, "one", &host.endpoint());
    manager.config.hosts[0].https_port = Some(host.https_port());
    let hosts = scan(&mut manager, Vec::new());
    assert_eq!(
        states(&hosts),
        [("one", &host.endpoint()[..], HostAvailability::Online, false)]
    );
    let info = manager
        .discovery
        .probe_with_timeout(&host.address, REQUEST_TIMEOUT)
        .unwrap();
    manager.record_pairing(
        info,
        &PairingResult {
            identity: client_identity(),
            server_certificate_der: host.certificate.clone(),
        },
    );
    let hosts = manager.stored_hosts();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].uuid.as_deref(), Some("new"));
    assert!(hosts[0].paired);
}

#[test]
fn an_absent_computer_is_offline_while_a_stranger_has_its_address() {
    let stranger = TestHost::start(|secure, _| server_info("two", secure));
    let mut manager = HostManager::new(AppConfig::default()).with_identity(client_identity());
    save_absent(&mut manager, "one", &stranger.endpoint());
    manager.config.hosts[0].https_port = Some(stranger.https_port());
    let saved = manager.config.clone();
    let hosts = scan(&mut manager, Vec::new());
    assert_eq!(
        states(&hosts),
        [(
            "one",
            &stranger.endpoint()[..],
            HostAvailability::Offline,
            true
        )]
    );
    assert!(matches!(
        manager.connect("one"),
        Err(HostManagerError::AddressTaken)
    ));
    assert_eq!(manager.config, saved);
    let requests = stranger.take_requests();
    assert!(requests.iter().all(|request| request == "http /serverinfo"));
}

#[test]
fn a_claim_to_be_another_paired_computer_needs_its_certificate() {
    let impostor = TestHost::start(|secure, _| server_info("two", secure));
    let mut manager = HostManager::new(AppConfig::default()).with_identity(client_identity());
    save_absent(&mut manager, "one", &impostor.endpoint());
    save_absent(&mut manager, "two", "127.0.0.3:9");
    for record in &mut manager.config.hosts {
        record.https_port = Some(impostor.https_port());
    }
    let saved = manager.config.clone();
    assert!(manager.add(&impostor.endpoint()).is_err());
    let hosts = scan(&mut manager, Vec::new());
    assert!(
        hosts
            .iter()
            .all(|host| host.availability == HostAvailability::Offline)
    );
    assert_eq!(manager.config, saved);
    assert!(
        !impostor
            .take_requests()
            .contains(&"client certificate".into())
    );
}

#[test]
fn a_poll_leaves_out_other_addresses_of_a_computer_that_answered() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let mut manager = paired_manager(&host, "one");
    let unreachable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    unreachable.set_nonblocking(true).unwrap();
    let announce = |name: &str, addresses: &[String]| -> Vec<Host> {
        let host = |address: &String| Host {
            name: name.into(),
            ..public_host(address, "one")
        };
        addresses.iter().map(host).collect()
    };
    let other = unreachable.local_addr().unwrap().to_string();
    let same_name = announce("ONE", std::slice::from_ref(&other));
    let same_address = announce("Living room", &[host.endpoint(), other]);
    let look = |manager: &HostManager, announced: &[Host], thorough| {
        let scan = manager
            .collect_probes(
                // Enough for a busy computer to answer itself.
                Duration::from_secs(2),
                &HashSet::new(),
                thorough,
                || Ok(announced.to_vec()),
                |address, budget| manager.probe_route(address, budget),
            )
            .unwrap();
        let mut attempts = 0;
        while unreachable.accept().is_ok() {
            attempts += 1;
        }
        (scan.hosts.len(), attempts > 0)
    };
    assert_eq!(look(&manager, &same_name, false), (1, false));
    assert_eq!(look(&manager, &same_address, false), (1, false));
    assert_eq!(look(&manager, &same_name, true), (1, true));
    // It may be the only way once the main address stops working.
    manager.config.hosts[0].address = "127.0.0.2:9".into();
    assert_eq!(look(&manager, &same_name, false), (0, true));
}

#[test]
fn a_device_without_a_uuid_cannot_take_over_a_paired_computer() {
    let device = TestHost::start(|_, _| {
        "<root status_code=\"200\"><hostname>Device</hostname><appversion>7.1.431.-1</appversion></root>".into()
    });
    let mut manager = HostManager::new(AppConfig::default()).with_identity(client_identity());
    save_absent(&mut manager, "one", "127.0.0.2:9");
    manager.config.hosts[0].https_port = Some(device.https_port());
    manager.config.hosts[0].alternate_addresses = vec![device.endpoint()];
    let saved = manager.config.clone();
    let hosts = scan(&mut manager, Vec::new());
    assert_eq!(
        states(&hosts),
        [("one", "127.0.0.2:9", HostAvailability::Offline, true)]
    );
    assert!(manager.connect("one").is_err());
    assert!(manager.add(&device.endpoint()).is_err());
    assert_eq!(manager.config, saved);
    assert!(
        !device
            .take_requests()
            .contains(&"client certificate".into())
    );
}

#[test]
fn a_change_that_could_not_be_saved_is_saved_with_the_next_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let mut manager = HostManager::new(AppConfig::default());
    manager.profile = Some(path.clone());
    for uuid in ["one", "two"] {
        let mut host = public_host(&format!("{uuid}.local"), uuid);
        manager.remember(&mut host);
    }
    assert!(manager.take_save_warning().is_none());

    // Nothing can be saved while a folder is in the way of the lock file.
    let lock = path.with_extension("lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    manager.remove_host("one").unwrap();
    assert!(manager.take_save_warning().is_some());
    let mut worker = manager.clone();
    let before = worker.config.clone();
    worker.record_pairing(
        public_host("two.local", "two"),
        &PairingResult {
            identity: test_identity(),
            server_certificate_der: vec![1],
        },
    );
    worker.save_changes(&before);
    assert!(worker.take_save_warning().is_some());
    std::fs::remove_dir(&lock).unwrap();

    // Another process saves something in between.
    AppConfig::update(&path, |saved| saved.stream.fps = 90).unwrap();
    worker.edit_config(|config| config.stream.hdr = true);
    assert!(worker.take_save_warning().is_none());
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved, worker.config);
    assert_eq!(saved.hosts.len(), 1, "a forgotten computer came back");
    assert!(saved.hosts[0].server_cert.is_some(), "a pairing was lost");
    assert!(saved.stream.hdr);
    assert_eq!(saved.stream.fps, 90);
}

#[test]
fn a_profile_that_disappeared_is_written_again_in_full() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let mut manager = HostManager::new(AppConfig::default());
    manager.profile = Some(path.clone());
    for uuid in ["one", "two"] {
        let mut host = public_host(&format!("{uuid}.local"), uuid);
        manager.remember(&mut host);
    }
    manager.edit_config(|config| config.stream.hdr = true);
    std::fs::remove_file(&path).unwrap();
    manager.edit_config(|config| config.stream.fps = 90);
    assert_eq!(manager.stored_hosts().len(), 2);
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved, manager.config);
    assert_eq!(saved.hosts.len(), 2);
    assert!(saved.stream.hdr);
    assert_eq!(saved.stream.fps, 90);
}

#[test]
fn an_unsaved_address_leads_to_the_computer_with_its_uuid() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let mut manager = paired_manager(&host, "one");
    manager.config.hosts[0].address = "one.invalid".into();
    let found = manager.connect_paired(&host.endpoint()).unwrap();
    assert_eq!(found.address, host.endpoint());
    assert!(found.paired);
    host.take_requests();
    assert_eq!(
        manager.paired_route(&host.endpoint()).unwrap(),
        host.endpoint()
    );
    assert!(
        host.take_requests().is_empty(),
        "a saved address needs no check"
    );
    assert_eq!(manager.config.hosts.len(), 1);

    let stranger = TestHost::start(|secure, _| server_info("two", secure));
    assert!(matches!(
        manager.connect_paired(&stranger.endpoint()),
        Err(HostManagerError::NotPaired)
    ));
    assert_eq!(manager.config.hosts.len(), 1);
}

#[test]
fn the_settings_page_port_is_explained_when_nothing_else_answers_there() {
    // The name does not resolve, so this never leaves the computer.
    let mut manager = HostManager::new(AppConfig::default());
    assert!(matches!(
        manager.add(&format!("{}.invalid:47990", "a".repeat(64))),
        Err(HostManagerError::SettingsPagePort)
    ));
}

#[test]
fn a_shared_client_follows_the_saved_pairing() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let mut manager = paired_manager(&host, "one");
    manager.probe(&host.endpoint()).unwrap();
    manager.probe(&host.endpoint()).unwrap();
    assert_eq!(manager.clients.0.lock().unwrap().len(), 1);
    let other = TestHost::start(|_, _| String::new());
    manager.config.hosts[0].set_server_certificate_der(&other.certificate);
    assert!(manager.probe(&host.endpoint()).is_err());
}

#[test]
fn stored_host_without_client_material_is_not_ready_to_stream() {
    let mut record = HostRecord::new("Old client", "tower.local");
    record.paired = true;
    let mut config = AppConfig::default();
    config.upsert_host(record);
    assert!(!HostManager::new(config).stored_hosts()[0].paired);
}

#[test]
fn stale_mdns_entries_do_not_hide_distinct_paired_hosts() {
    let mut config = AppConfig::default();
    for endpoint in ["192.168.1.12", "fe80::13", "192.168.1.14"] {
        let mut record = HostRecord::new("Tower", endpoint);
        record.https_port = Some(47984);
        if !endpoint.contains(':') {
            record.paired = true;
            record.uuid = Some(endpoint.to_owned());
            record.set_server_certificate_der(&[1, 2]);
        }
        config.upsert_host(record);
    }
    let hosts = HostManager::new(config)
        .with_identity(test_identity())
        .stored_hosts();
    assert_eq!(hosts.len(), 2);
    assert!(hosts.iter().all(|host| host.paired));
}

#[test]
fn authenticated_legacy_route_can_join_a_discovered_uuid_without_losing_its_pin() {
    let mut manager = HostManager::new(AppConfig::default()).with_identity(test_identity());
    let mut legacy = HostRecord::new("Tower", "127.0.0.1:48000");
    legacy.set_server_certificate_der(&[9]);
    legacy.paired = true;
    manager.config.upsert_host(legacy);
    let other = "192.168.1.3:48000";
    let mut discovered = public_host(other, "known-id");
    manager.remember_host(&mut discovered, None);
    let hosts = manager.merge_probes(vec![public_host("127.0.0.1:48000", "known-id"), discovered]);
    assert_eq!(hosts.len(), 1);
    assert!(hosts[0].paired);
    assert_eq!(manager.config.hosts.len(), 1);
    let record = manager.config.host_by_address(other).unwrap();
    assert_eq!(record.server_certificate_der().unwrap().unwrap(), [9]);
    assert_eq!(record.address, "127.0.0.1:48000");
}

#[test]
fn a_computer_without_an_id_is_listed_once_it_is_paired() {
    let mut manager = HostManager::new(AppConfig::default()).with_identity(test_identity());
    let answer = |address: &str| Host {
        uuid: None,
        https_port: Some(47984),
        ..public_host(address, "")
    };
    let answers = ["192.168.1.12", "192.168.1.13"].map(answer);
    // Nothing says yet that these are the same computer.
    assert_eq!(manager.merge_probes(answers.to_vec()).len(), 2);
    manager.remember_host(&mut answers[0].clone(), Some(&[9]));
    let hosts = manager.stored_hosts();
    assert_eq!(hosts.len(), 1);
    assert!(hosts[0].paired);
    assert_eq!(hosts[0].address, "192.168.1.12");
    assert_eq!(manager.config.hosts.len(), 2);
}

#[test]
fn resolving_multiple_old_interface_rows_keeps_one_removable_computer() {
    let mut manager = HostManager::new(AppConfig::default());
    for endpoint in ["192.168.1.12", "192.168.1.13", "fe80::13"] {
        let mut record = HostRecord::new("Tower", endpoint);
        record.https_port = Some(47984);
        manager.config.upsert_host(record);
    }
    let hosts = manager.merge_probes(vec![
        public_host("192.168.1.12", "known-id"),
        public_host("192.168.1.13", "known-id"),
    ]);
    assert_eq!(hosts.len(), 1);
    manager.config.remove_host("known-id").unwrap();
    assert!(manager.stored_hosts().is_empty());
}

#[test]
fn sunshine_and_nvidia_are_distinguished_without_guessing_an_os() {
    let host = public_host("tower.local", "host-uuid");
    assert_eq!(host.software_label(), "Sunshine");
    assert_eq!(host.platform, crate::discovery::HostPlatform::Unknown);
    assert!(host.mac_address.is_none());
}

#[test]
fn waking_a_saved_sunshine_host_requires_a_real_mac_address() {
    let mut manager = HostManager::new(AppConfig::default());
    let mut host = public_host("tower.local", "host-uuid");
    manager.remember_host(&mut host, None);
    assert!(matches!(
        manager.wake("tower.local"),
        Err(HostManagerError::MissingWakeAddress)
    ));
    host.mac_address = Some("02:01:02:03:04:05".into());
    manager.remember_host(&mut host, None);
    manager.config.hosts[0].add_alternate("192.168.1.2:47989");
    for query in ["tower.local", "TOWER", "host-uuid", "192.168.1.2"] {
        let (mac, routes) = manager.wake_plan(query).unwrap();
        assert_eq!(mac, "02:01:02:03:04:05");
        assert_eq!(routes.len(), 2);
    }
    assert!(matches!(
        manager.wake("tower.local:48000"),
        Err(HostManagerError::UnknownComputer(_))
    ));
}

#[test]
fn unpaired_secondary_service_never_uses_another_instances_port_or_certificate() {
    let mut primary = HostRecord::new("Main", "tower.local");
    primary.https_port = Some(48003);
    primary.paired = true;
    primary.set_server_certificate_der(&[1]);
    let mut config = AppConfig::default();
    config.upsert_host(primary);
    let manager = HostManager::new(config).with_identity(test_identity());
    assert!(matches!(
        manager.http_client("tower.local:48000".parse().unwrap()),
        Err(HostManagerError::NotPaired)
    ));
}

#[test]
fn public_discovery_preserves_a_pairing_after_a_change_of_address() {
    let mut manager = HostManager::new(AppConfig::default()).with_identity(test_identity());
    let mut original = public_host("tower.local:48000", "Tower-UUID");
    original.https_port = Some(48123);
    manager.remember_host(&mut original, Some(&[1, 2, 3]));
    manager.config.last_host = Some(original.address.clone());
    let hosts = manager.merge_probes(vec![
        public_host("192.168.1.1:48000", "tower-uuid"),
        public_host("[2001:db8::1]:48000", "tower-uuid"),
    ]);
    assert_eq!(hosts.len(), 1);
    let current = &hosts[0];
    assert!(current.paired);
    assert_eq!(current.id, original.id);
    assert_eq!(manager.config.last_host.as_ref(), Some(&current.address));
    let stored = manager.config.host_by_address(&current.address).unwrap();
    assert_eq!(stored.https_port, Some(48123));
    assert_eq!(
        stored.alternate_addresses,
        ["tower.local:48000", "[2001:db8::1]:48000"]
    );
    assert_eq!(stored.server_certificate_der().unwrap().unwrap(), [1, 2, 3]);
    let restarted = HostManager::new(manager.config).with_identity(test_identity());
    assert!(restarted.stored_hosts()[0].paired);
    assert_eq!(restarted.stored_hosts()[0].id, current.id);
}

#[test]
fn untrusted_public_pair_status_cannot_create_a_pairing() {
    let mut manager = HostManager::new(AppConfig::default()).with_identity(test_identity());
    let mut host = public_host("tower.local", "host-uuid");
    host.paired = true;
    manager.remember_host(&mut host, None);
    assert!(!host.paired);
    assert!(!manager.stored_hosts()[0].paired);
}

#[test]
fn a_successful_pair_selects_only_the_correct_custom_port_and_preserves_a_second_instance() {
    let mut manager = HostManager::new(AppConfig::default());
    let mut original = public_host("tower.local", "first");
    manager.remember_host(&mut original, None);
    let mut paired = public_host("tower.local:48000", "second");
    paired.https_port = Some(48123);
    manager.record_pairing(
        paired,
        &PairingResult {
            identity: test_identity(),
            server_certificate_der: vec![1, 2, 3],
        },
    );
    assert!(manager.paired_host("tower.local").is_none());
    let snapshot = manager.paired_host("TOWER.LOCAL:48000").unwrap();
    assert!(snapshot.paired);
    assert_eq!(snapshot.https_port, Some(48123));
    assert_eq!(manager.config.last_host.as_ref(), Some(&snapshot.address));
    assert_eq!(manager.stored_hosts().len(), 2);
    assert!(!manager.stored_hosts()[0].paired);
    assert!(manager.stored_hosts()[1].paired);
    assert!(matches!(
        manager.unpair(&snapshot.address),
        Err(HostManagerError::SunshineUnpairUnsupported)
    ));
    assert!(manager.stored_hosts()[1].paired);
}

#[test]
fn a_stored_pin_never_falls_back_to_public_http_during_a_connection_test() {
    let host = TestHost::start(|secure, _| server_info("one", secure));
    let previous = TestHost::start(|_, _| String::new());
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut manager = paired_manager(&host, "one");
    let check = |manager: &HostManager, seconds| {
        let endpoint = host.endpoint().parse().unwrap();
        manager.probe_endpoint(&endpoint, Duration::from_secs(seconds))
    };
    // A busy computer can take a while to answer itself.
    assert!(check(&manager, 10).is_ok());
    host.take_requests();

    manager.config.hosts[0].https_port = Some(silent.local_addr().unwrap().port());
    assert!(matches!(
        check(&manager, 1),
        Err(HostManagerError::Http(HttpError::TimedOut))
    ));
    manager.config.hosts[0].https_port = Some(host.https_port());
    manager.config.hosts[0].set_server_certificate_der(&previous.certificate);
    assert!(matches!(
        check(&manager, 10),
        Err(HostManagerError::Http(HttpError::CertificateChanged))
    ));
    assert!(
        host.take_requests().is_empty(),
        "a saved endpoint was probed over cleartext"
    );
    assert!(manager.stored_hosts()[0].paired);
}

#[test]
fn saved_hosts_probe_in_parallel_with_discovery_and_skip_redundant_routes() {
    let mut manager = HostManager::new(AppConfig::default());
    let mut host = public_host("tower.local", "known-id");
    manager.remember_host(&mut host, None);
    manager.config.hosts[0].add_alternate("192.168.1.1");
    let (sent, received) = std::sync::mpsc::channel();
    let probes = manager
        .collect_probes(
            DISCOVERY_PROBE_BUDGET,
            &HashSet::new(),
            true,
            || {
                assert_eq!(
                    received.recv_timeout(Duration::from_secs(2)).unwrap(),
                    "tower.local"
                );
                Ok(vec![host.clone(), public_host("192.168.1.1", "known-id")])
            },
            |address, _| {
                sent.send(advertised_address(address)).unwrap();
                Ok(host.clone())
            },
        )
        .unwrap();
    assert_eq!(probes.hosts, [host]);
    assert!(received.try_recv().is_err());
}

#[test]
fn discovery_tries_alternate_routes_after_a_primary_failure_even_without_mdns() {
    let mut manager = HostManager::new(AppConfig::default());
    let mut host = public_host("tower.local", "known-id");
    manager.remember_host(&mut host, None);
    manager.config.hosts[0].add_alternate("192.168.1.1");
    let probes = manager
        .collect_probes(
            DISCOVERY_PROBE_BUDGET,
            &HashSet::new(),
            true,
            || Err(DiscoveryError::Mdns("unavailable".into())),
            |address, _| {
                if address.host() == "tower.local" {
                    return Err(HostManagerError::Latency(
                        std::io::ErrorKind::TimedOut.into(),
                    ));
                }
                Ok(public_host(address.host(), "known-id"))
            },
        )
        .unwrap();
    let hosts = manager.merge_probes(probes.hosts);
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].address, "192.168.1.1");
    assert_eq!(hosts[0].availability, HostAvailability::Online);
}

#[test]
fn silent_saved_hosts_share_one_discovery_deadline() {
    let tls = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let identity = ClientIdentity {
        unique_id: "0123456789abcdef".into(),
        certificate_pem: tls.cert.pem(),
        private_key_pem: tls.key_pair.serialize_pem(),
    };
    let mut manager = HostManager::new(AppConfig::default()).with_identity(identity);
    // Keep each TCP connection open without answering the TLS handshake.
    // Override both ports so the fixture never reaches any other service.
    let listeners: Vec<_> = (0..2 * MAX_PROBE_WORKERS)
        .map(|id| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let target = listener.local_addr().unwrap();
            let mut record = HostRecord::new(format!("host-{id}"), target.to_string());
            record.paired = true;
            record.https_port = Some(target.port());
            record.set_server_certificate_der(tls.cert.der());
            manager.config.upsert_host(record);
            listener
        })
        .collect();
    let started = Instant::now();
    let probes = manager
        .collect_probes(
            DISCOVERY_PROBE_BUDGET,
            &HashSet::new(),
            true,
            || Ok(Vec::new()),
            |address, timeout| manager.probe_endpoint(address, timeout),
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert!(probes.hosts.is_empty() && probes.refused.is_empty());
    // Allow scheduling slack on slow CI machines. The old serial batches
    // incurred at least 3 seconds of network timeouts in this scenario.
    assert!(
        elapsed < DISCOVERY_PROBE_BUDGET * 3,
        "scan took {elapsed:?}"
    );
    for listener in listeners {
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_ok(), "an endpoint was skipped");
    }
    eprintln!("16 silent TLS endpoints scanned in {elapsed:?}");
}

#[test]
fn discovery_workers_share_time_and_keep_priority_order() {
    let addresses: Vec<_> = (1..=16)
        .map(|id| format!("host-{id}").parse::<HostAddress>().unwrap())
        .collect();
    let actual = probe_routes(&addresses, DISCOVERY_PROBE_BUDGET, &|address, timeout| {
        if address.host() == "host-1" {
            assert!(timeout <= DISCOVERY_PROBE_BUDGET / 2);
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(public_host(address.host(), address.host()))
    });
    assert_eq!(
        actual
            .hosts
            .iter()
            .map(|host| host.address.as_str())
            .collect::<Vec<_>>(),
        addresses.iter().map(HostAddress::host).collect::<Vec<_>>()
    );
}

#[test]
fn cancelling_before_the_probe_sends_no_pairing_request() {
    let mut manager = HostManager::new(AppConfig::default());
    let attempt = PairingAttempt::default();
    assert!(attempt.cancel());
    let result = manager.pair_host_cancellable("localhost", "1234", test_identity(), &attempt);
    assert!(matches!(
        result,
        Err(HostManagerError::Pairing(PairingError::Cancelled))
    ));
    assert!(manager.config.hosts.is_empty());
}

#[test]
fn advertised_https_port_is_used_for_pairing() {
    let address: HostAddress = "sunshine.local".parse().expect("valid address");
    let pairing_address = advertised_https_address(&address, Some(48_123)).unwrap();
    assert_eq!(
        pairing_address.https_url("pair"),
        "https://sunshine.local:48123/pair"
    );
    assert_eq!(
        pairing_address.http_url("serverinfo"),
        "http://sunshine.local:47989/serverinfo"
    );
}

#[test]
fn missing_advertised_https_port_preserves_defaults() {
    let address: HostAddress = "sunshine.local".parse().expect("valid address");
    let pairing_address = advertised_https_address(&address, None).unwrap();
    assert_eq!(
        pairing_address.https_url("pair"),
        "https://sunshine.local:47984/pair"
    );
}

#[test]
fn an_app_left_behind_is_quit_once_the_host_has_ended_the_session() {
    use std::sync::atomic::AtomicU32;
    // The app that runs, and how often the host refuses to quit it.
    let host_with = |game: u32, refusals: u32| {
        let refusals = AtomicU32::new(refusals);
        TestHost::start(move |secure, path| match path {
            "/serverinfo" => server_info("one", secure).replace(
                "</root>",
                &format!(
                    "<state>SUNSHINE_SERVER_BUSY</state><currentgame>{game}</currentgame></root>"
                ),
            ),
            _ if refusals.load(Ordering::Relaxed) == 0 => {
                "<root status_code=\"200\"><cancel>1</cancel></root>".into()
            }
            _ => {
                refusals.fetch_sub(1, Ordering::Relaxed);
                "<root status_code=\"503\" status_message=\"All sessions must be disconnected before quitting\"/>".into()
            }
        })
    };
    let quits = |host: &TestHost| {
        let requests = host.take_requests();
        let cancels = requests.iter().filter(|r| *r == "https /cancel");
        cancels.count()
    };
    let host = host_with(42, 2);
    let manager = paired_manager(&host, "one");
    manager.quit_left_behind(&host.endpoint(), 42).unwrap();
    assert_eq!(quits(&host), 3);

    // An app that somebody else has started meanwhile keeps running.
    let host = host_with(7, 0);
    let manager = paired_manager(&host, "one");
    assert!(matches!(
        manager.quit_left_behind(&host.endpoint(), 42),
        Err(HostManagerError::RunningAppChanged(42))
    ));
    assert_eq!(quits(&host), 0);

    // Someone else keeps the session open for good.
    let host = host_with(42, u32::MAX);
    let manager = paired_manager(&host, "one");
    let soon = Duration::from_millis(400);
    let error = manager.quit_within(soon, &host.endpoint(), 42).unwrap_err();
    assert!(quits(&host) > 1);
    assert!(
        error
            .to_string()
            .contains("All sessions must be disconnected")
    );
}
