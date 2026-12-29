//! Decides which news about computers still counts.
//!
//! Scans, checks and wake requests run in the background while the library
//! stays usable, so a result can arrive after the user has moved on.

use marslight::discovery::{Host, HostAvailability, HostId};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

/// The pause between two rounds in which every computer is asked.
pub(super) const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// The pause while Marslight is behind another window.
const BACKGROUND_PAUSE: Duration = Duration::from_secs(15);
/// The pause while the library is on screen and streams play, behind it or
/// beside it. They need the network more than the library does.
const STREAM_PAUSE: Duration = Duration::from_secs(20);
/// Starting up, signing in and starting Sunshine can take this long.
const WAKE_PATIENCE: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(super) struct HostWatch {
    /// A round of the background is on its way.
    polling: bool,
    /// When the last round ended, whoever asked for it.
    last_round: Option<Instant>,
    /// Computers whose state is an answer, or the lack of one. All others are
    /// only known from the profile.
    asked: HashSet<HostId>,
    /// Numbers every scan and check. Only the latest of its kind counts.
    issued: u64,
    scan: u64,
    add: Option<u64>,
    checks: HashMap<HostId, u64>,
    /// Computers that changed for another reason since the scan began.
    settled: HashSet<HostId>,
    forgotten: HashSet<HostId>,
    missed: HashSet<HostId>,
    waking: HashMap<HostId, Instant>,
}

impl HostWatch {
    fn issue(&mut self) -> u64 {
        self.issued += 1;
        self.issued
    }

    /// Whether it is time to ask every computer again. A library that knows
    /// nothing yet asks at once. With streams in windows of their own it can be
    /// in plain sight without being active, so that makes no difference then.
    pub fn is_due(&self, now: Instant, window_active: bool, streaming: bool) -> bool {
        if self.polling {
            return false;
        }
        let Some(last) = self.last_round else {
            return true;
        };
        let pause = if streaming {
            STREAM_PAUSE
        } else if window_active || !self.waking.is_empty() {
            Duration::ZERO
        } else {
            BACKGROUND_PAUSE
        };
        now.saturating_duration_since(last) >= pause
    }

    /// A new scan replaces one that is still running.
    pub fn begin_scan(&mut self) -> u64 {
        self.settled.clear();
        self.scan = self.issue();
        self.scan
    }

    /// Starts a round of the background. It leaves `engaged` computers alone,
    /// and what the library shows about them stays. Returns the number of the
    /// scan and every computer it has to skip.
    pub fn begin_poll(&mut self, engaged: HashSet<HostId>) -> (u64, HashSet<HostId>) {
        let scan = self.begin_scan();
        self.polling = true;
        self.settled.extend(&engaged);
        (scan, engaged.union(&self.forgotten).copied().collect())
    }

    pub fn finish_poll(&mut self, now: Instant) {
        self.polling = false;
        self.finish_round(now);
    }

    pub fn finish_round(&mut self, now: Instant) {
        self.last_round = Some(now);
    }

    /// Whether the state of this computer comes from the computer itself.
    pub fn was_asked(&self, id: HostId) -> bool {
        self.asked.contains(&id)
    }

    pub fn is_current_scan(&self, scan: u64) -> bool {
        self.scan == scan
    }

    /// The user removed this computer. It stays away until the user looks for
    /// computers again.
    pub fn forget(&mut self, id: HostId) {
        self.settle(id);
        self.waking.remove(&id);
        self.forgotten.insert(id);
    }

    pub fn remember_all(&mut self) {
        self.forgotten.clear();
    }

    /// The caller knows better than any request that is still running.
    pub fn settle(&mut self, id: HostId) {
        self.checks.remove(&id);
        self.missed.remove(&id);
        self.forgotten.remove(&id);
        self.settled.insert(id);
        self.asked.insert(id);
    }

    /// Returns `None` while the computer is already being checked.
    pub fn begin_check(&mut self, id: HostId) -> Option<u64> {
        if self.is_checking(id) {
            return None;
        }
        let check = self.issue();
        self.checks.insert(id, check);
        Some(check)
    }

    pub fn finish_check(&mut self, id: HostId, check: u64) -> bool {
        let current = self.checks.get(&id) == Some(&check);
        if current {
            self.settle(id);
        }
        current
    }

    pub fn is_checking(&self, id: HostId) -> bool {
        self.checks.contains_key(&id)
    }

    pub fn begin_add(&mut self) -> u64 {
        let add = self.issue();
        self.add = Some(add);
        add
    }

    pub fn finish_add(&mut self, add: u64) -> bool {
        self.add.take_if(|current| *current == add).is_some()
    }

    pub fn cancel_add(&mut self) {
        self.add = None;
    }

    pub fn is_adding(&self) -> bool {
        self.add.is_some()
    }

    pub fn wait_for(&mut self, id: HostId, now: Instant) {
        self.waking.insert(id, now + WAKE_PATIENCE);
    }

    pub fn stop_waiting(&mut self, id: HostId) {
        self.waking.remove(&id);
    }

    pub fn is_waking(&self, id: HostId) -> bool {
        self.waking.contains_key(&id)
    }

    /// Computers that answered after a wake request, or that took too long.
    pub fn wake_results(&mut self, hosts: &[Host], now: Instant) -> Vec<(HostId, bool)> {
        let mut results: Vec<_> = self
            .waking
            .iter()
            .filter_map(|(id, deadline)| {
                let awake = hosts
                    .iter()
                    .any(|host| host.id == *id && host.availability != HostAvailability::Offline);
                (awake || now >= *deadline).then_some((*id, awake))
            })
            .collect();
        results.sort_by_key(|(id, _)| id.0);
        for (id, _) in &results {
            self.waking.remove(id);
        }
        results
    }

    /// Combine a finished scan with what the library shows. A `patient` scan
    /// gives a computer a second chance before it counts as offline, because
    /// one lost packet is enough to miss it.
    pub fn merge(&mut self, shown: &[Host], found: Vec<Host>, patient: bool) -> Vec<Host> {
        let mut hosts: Vec<_> = found
            .into_iter()
            .filter(|host| !self.forgotten.contains(&host.id))
            .map(|host| {
                let Some(old) = shown.iter().find(|old| same_computer(old, &host)) else {
                    return host;
                };
                if self.settled.contains(&old.id) {
                    return old.clone();
                }
                let lost = host.availability == HostAvailability::Offline
                    && old.availability != HostAvailability::Offline;
                if lost && patient && self.missed.insert(host.id) {
                    return old.clone();
                }
                self.missed.remove(&host.id);
                host
            })
            .collect();
        for old in shown.iter().filter(|old| self.settled.contains(&old.id)) {
            if !hosts.iter().any(|host| same_computer(old, host)) {
                hosts.push(old.clone());
            }
        }
        self.asked.extend(hosts.iter().map(|host| host.id));
        sort(&mut hosts);
        hosts
    }
}

/// A computer gets its lasting ID when it reports a UUID for the first time.
/// Until then its address identifies it.
fn same_computer(old: &Host, new: &Host) -> bool {
    old.id == new.id || (old.uuid.is_none() && old.address == new.address)
}

pub(super) fn sort(hosts: &mut [Host]) {
    hosts.sort_by_cached_key(|host| host.name.to_lowercase());
}

/// Keep the selection on the same computer.
pub(super) fn follow(old: Option<&Host>, hosts: &[Host]) -> Option<HostId> {
    old.and_then(|old| hosts.iter().find(|host| same_computer(old, host)))
        .or_else(|| hosts.first())
        .map(|host| host.id)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LibraryChange {
    Keep,
    Load,
    Clear,
}

/// What a new state of the selected computer means for its app list.
pub(super) fn library_change(old: Option<&Host>, new: Option<&Host>) -> LibraryChange {
    let browsable = |host: &&Host| host.paired && host.availability != HostAvailability::Offline;
    match (old, new) {
        (_, None) => LibraryChange::Clear,
        (Some(old), Some(new)) if old.id == new.id => {
            if new.paired && (!old.paired || (browsable(&new) && !browsable(&old))) {
                LibraryChange::Load
            } else {
                LibraryChange::Keep
            }
        }
        (_, Some(new)) if new.paired => LibraryChange::Load,
        _ => LibraryChange::Clear,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use HostAvailability::*;
    use marslight::discovery::HostPlatform;

    pub(in crate::library) fn host(name: &str, availability: HostAvailability) -> Host {
        Host {
            id: HostId::for_host(Some(name), name),
            name: name.into(),
            uuid: Some(name.into()),
            address: format!("{name}.local"),
            https_port: None,
            platform: HostPlatform::Linux,
            availability,
            current_game: None,
            latency_ms: None,
            paired: true,
            mac_address: None,
            nvidia_server_software: false,
            sunshine: true,
        }
    }

    fn states(hosts: &[Host]) -> Vec<(&str, HostAvailability)> {
        hosts
            .iter()
            .map(|host| (host.name.as_str(), host.availability))
            .collect()
    }

    #[test]
    fn a_computer_appears_at_once_but_disappears_after_two_misses() {
        let mut watch = HostWatch::default();
        let mut shown = vec![host("a", Offline)];
        for (found, expected) in [
            (Online, Online),
            (Busy, Busy),
            (Offline, Busy),
            (Online, Online),
            (Offline, Online),
            (Offline, Offline),
            (Offline, Offline),
            (Online, Online),
        ] {
            watch.begin_scan();
            shown = watch.merge(&shown, vec![host("a", found)], true);
            assert_eq!(states(&shown), [("a", expected)]);
        }
        // Someone who asks gets the answer without a second look.
        shown = watch.merge(&shown, vec![host("a", Offline)], false);
        assert_eq!(states(&shown), [("a", Offline)]);
    }

    #[test]
    fn a_scan_never_overrules_what_happened_while_it_ran() {
        let mut watch = HostWatch::default();
        let mut quit = host("quit", Busy);
        quit.current_game = Some(7);
        let mut shown = vec![quit.clone(), host("forgotten", Online)];
        let scan = watch.begin_scan();
        // Meanwhile the user quits the app, forgets a computer and adds one.
        shown[0] = host("quit", Online);
        watch.settle(shown[0].id);
        watch.forget(shown[1].id);
        shown.remove(1);
        shown.push(host("added", Online));
        watch.settle(shown[1].id);
        let found = vec![quit.clone(), host("forgotten", Online)];
        assert!(watch.is_current_scan(scan));
        let merged = watch.merge(&shown, found, true);
        assert_eq!(states(&merged), [("added", Online), ("quit", Online)]);
        assert_eq!(merged[1].current_game, None);

        // The next scan is news again.
        assert_ne!(watch.begin_scan(), scan);
        assert!(!watch.is_current_scan(scan));
        let merged = watch.merge(&merged, vec![quit, host("added", Online)], true);
        assert_eq!(merged[1].current_game, Some(7));
    }

    #[test]
    fn a_forgotten_computer_returns_only_when_the_user_looks_for_it() {
        let mut watch = HostWatch::default();
        let found = || vec![host("a", Online)];
        watch.forget(host("a", Online).id);
        watch.begin_scan();
        assert!(watch.merge(&[], found(), true).is_empty());
        watch.remember_all();
        watch.begin_scan();
        assert_eq!(watch.merge(&[], found(), false).len(), 1);
    }

    #[test]
    fn results_nobody_waits_for_are_ignored() {
        let mut watch = HostWatch::default();
        let id = host("a", Online).id;
        let check = watch.begin_check(id).unwrap();
        assert!(watch.is_checking(id));
        assert!(watch.begin_check(id).is_none(), "one check at a time");
        assert!(watch.begin_check(host("b", Online).id).is_some());
        watch.settle(id);
        assert!(!watch.finish_check(id, check));
        let check = watch.begin_check(id).unwrap();
        assert!(watch.finish_check(id, check));
        assert!(!watch.is_checking(id));

        let first = watch.begin_add();
        watch.cancel_add();
        assert!(!watch.finish_add(first));
        let first = watch.begin_add();
        let second = watch.begin_add();
        assert!(!watch.finish_add(first));
        assert!(watch.is_adding());
        assert!(watch.finish_add(second));
        assert!(!watch.is_adding());
    }

    #[test]
    fn waking_ends_with_an_answer_or_after_two_minutes() {
        let mut watch = HostWatch::default();
        let now = Instant::now();
        let (fast, slow) = (host("fast", Online), host("slow", Offline));
        watch.wait_for(fast.id, now);
        watch.wait_for(slow.id, now);
        let hosts = [host("fast", Offline), slow.clone()];
        assert!(watch.wake_results(&hosts, now).is_empty());
        let hosts = [fast.clone(), slow.clone()];
        assert_eq!(watch.wake_results(&hosts, now), [(fast.id, true)]);
        assert!(watch.is_waking(slow.id) && !watch.is_waking(fast.id));
        assert!(
            watch
                .wake_results(&hosts, now + Duration::from_secs(119))
                .is_empty()
        );
        assert_eq!(
            watch.wake_results(&hosts, now + WAKE_PATIENCE),
            [(slow.id, false)]
        );
        assert!(!watch.is_waking(slow.id));
    }

    #[test]
    fn computers_are_asked_as_often_as_the_situation_allows() {
        let start = Instant::now();
        let mut watch = HostWatch::default();
        // The library knows nothing yet, so it asks in any situation.
        for (active, streaming) in [(true, false), (false, false), (true, true), (false, true)] {
            assert!(watch.is_due(start, active, streaming));
        }
        watch.begin_poll(HashSet::new());
        assert!(!watch.is_due(start, true, false), "one round at a time");
        watch.finish_poll(start);
        // Streams, the window in front, and the pause that follows from that.
        for (streaming, active, pause) in [
            (false, true, 0),
            (false, false, 15),
            (true, true, 20),
            (true, false, 20),
        ] {
            let first = (0..600).find(|seconds| {
                watch.is_due(start + Duration::from_secs(*seconds), active, streaming)
            });
            let first = first.expect("another round");
            assert_eq!(first, pause, "streaming {streaming}, active {active}");
        }
        // A computer that was sent the wake signal is expected any moment, but
        // not at the cost of a stream.
        watch.wait_for(host("a", Offline).id, start);
        assert!(watch.is_due(start, false, false));
        assert!(!watch.is_due(start, false, true));
    }

    #[test]
    fn a_computer_counts_as_offline_only_after_it_was_asked() {
        let [polled, checked, streaming] =
            ["polled", "checked", "streaming"].map(|name| host(name, Offline));
        let mut watch = HostWatch::default();
        let asked = |watch: &HostWatch| {
            [&polled, &checked, &streaming].map(|host| watch.was_asked(host.id))
        };
        let check = watch.begin_check(checked.id).unwrap();
        assert_eq!(asked(&watch), [false, false, false]);
        // No answer is an answer as well.
        watch.finish_check(checked.id, check);
        assert_eq!(asked(&watch), [false, true, false]);
        watch.begin_poll(HashSet::new());
        assert_eq!(asked(&watch), [false, true, false]);
        watch.merge(&[], vec![polled.clone()], true);
        assert_eq!(asked(&watch), [true, true, false]);
    }

    #[test]
    fn a_round_leaves_the_computers_of_streams_as_they_are() {
        let mut watch = HostWatch::default();
        let mut shown = vec![host("other", Offline), host("streaming", Busy)];
        let forgotten = host("forgotten", Online).id;
        watch.forget(forgotten);
        for _ in 0..3 {
            let engaged = HashSet::from([shown[1].id]);
            let (scan, skipped) = watch.begin_poll(engaged);
            assert!(watch.is_current_scan(scan));
            assert_eq!(skipped, HashSet::from([shown[1].id, forgotten]));
            // Nobody asked it, so it comes back the way the profile has it.
            let found = vec![host("other", Online), host("streaming", Offline)];
            shown = watch.merge(&shown, found, true);
            assert_eq!(states(&shown), [("other", Online), ("streaming", Busy)]);
        }
    }

    #[test]
    fn the_selection_follows_a_computer_that_gets_its_lasting_id() {
        let known = host("b", Online);
        let mut announced = known.clone();
        announced.uuid = None;
        announced.id = HostId::for_host(None, &announced.address);
        assert_ne!(announced.id, known.id);
        let hosts = [host("a", Online), known.clone()];
        assert_eq!(follow(Some(&announced), &hosts), Some(known.id));
        assert_eq!(
            follow(Some(&host("gone", Online)), &hosts),
            Some(hosts[0].id)
        );
        assert_eq!(follow(None, &hosts), Some(hosts[0].id));
        assert_eq!(follow(Some(&known), &[]), None);
    }

    #[test]
    fn the_app_list_reloads_only_when_it_becomes_available() {
        use LibraryChange::*;
        let unpaired = |availability| Host {
            paired: false,
            ..host("a", availability)
        };
        for (old, new, expected) in [
            (host("a", Online), host("a", Online), Keep),
            (host("a", Online), host("a", Busy), Keep),
            (host("a", Online), host("a", Offline), Keep),
            (host("a", Offline), host("a", Online), Load),
            (unpaired(Online), host("a", Online), Load),
            (host("a", Online), unpaired(Online), Keep),
            (host("a", Online), host("b", Online), Load),
            (host("a", Online), host("b", Offline), Load),
        ] {
            assert_eq!(library_change(Some(&old), Some(&new)), expected);
        }
        let other = Host {
            paired: false,
            ..host("b", Online)
        };
        assert_eq!(
            library_change(Some(&host("a", Online)), Some(&other)),
            Clear
        );
        assert_eq!(library_change(Some(&host("a", Online)), None), Clear);
        assert_eq!(library_change(None, None), Clear);
    }
}
