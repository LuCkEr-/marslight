//! The computers the library knows: finding, checking, selecting and waking
//! them. The requests run in the background, and their results are merged into
//! the library.

use super::{
    Library, Page,
    covers::COVER_LIFETIME,
    host_watch::{LibraryChange, POLL_INTERVAL, follow, library_change, sort},
    notice::joined,
};
use crate::theme::{ACCENT, MUTED, WARNING};
use gpui::{Context, Task, Timer, Window};
use marslight::{
    backend::{HostManager, HostManagerError},
    config::AppConfig,
    discovery::{Host, HostAvailability, HostId},
};
use std::time::{Duration, Instant};

fn reset_host_selection(
    selected_host: &mut Option<HostId>,
    apps_host: &mut Option<HostId>,
    apps_loading: &mut bool,
    host_id: HostId,
) {
    *selected_host = Some(host_id);
    *apps_host = None;
    *apps_loading = false;
}

/// The color and the words for the state of a computer. `checking` is what
/// `Library::is_checking` says about it.
fn connection(host: &Host, checking: bool) -> (u32, &'static str) {
    match host.availability {
        _ if checking => (MUTED, "Checking connection…"),
        HostAvailability::Online => (ACCENT, "Online"),
        HostAvailability::Busy if host.paired && host.current_game.is_some() => {
            (WARNING, "Session active")
        }
        HostAvailability::Busy => (WARNING, "In use"),
        HostAvailability::Offline => (0x777481, "Offline"),
    }
}

impl Library {
    /// Put a computer into the list. It replaces an entry for the same one.
    pub(super) fn keep_host(&mut self, host: Host) {
        self.watch.settle(host.id);
        self.hosts
            .retain(|entry| entry.id != host.id && entry.address != host.address);
        self.hosts.push(host);
        sort(&mut self.hosts);
    }

    /// A stream from this computer is about to open. A scan that is still
    /// running must not report the computer as idle.
    pub(crate) fn stream_opens(&mut self, id: HostId) {
        self.watch.settle(id);
    }

    /// The stream is connected, so its app runs on the computer now.
    pub(crate) fn stream_runs(&mut self, id: HostId, app_id: u32) {
        if let Some(host) = self.hosts.iter_mut().find(|host| host.id == id) {
            host.current_game = Some(app_id);
        }
    }

    /// An app runs on the computer, and no stream shows it.
    pub(crate) fn app_runs_unwatched(&mut self, id: HostId, app_id: u32) {
        self.watch.settle(id);
        if let Some(host) = self.hosts.iter_mut().find(|host| host.id == id) {
            host.availability = HostAvailability::Busy;
            host.current_game = Some(app_id);
        }
    }

    /// The computer has quit the app that it ran.
    pub(crate) fn app_is_gone(&mut self, id: HostId) {
        self.watch.settle(id);
        if let Some(host) = self.hosts.iter_mut().find(|host| host.id == id) {
            host.availability = HostAvailability::Online;
            host.current_game = None;
        }
    }

    pub(super) fn set_host(&mut self, host: Host, cx: &mut Context<Self>) {
        let id = host.id;
        self.keep_host(host);
        self.select_host(id, cx);
    }

    /// Show new facts about the computers. The page and the selection stay.
    /// `reload` brings the selected library up to date even if nothing about
    /// its computer changed, with covers no older than this.
    pub(super) fn show_hosts(
        &mut self,
        mut hosts: Vec<Host>,
        reload: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        self.players.retain_hosts(&mut hosts);
        let before = self.selected().cloned();
        self.selected_host = follow(before.as_ref(), &hosts);
        self.hosts = hosts;
        let after = self.selected().cloned();
        match (library_change(before.as_ref(), after.as_ref()), &after) {
            (LibraryChange::Clear, _) | (_, None) => self.invalidate_library(),
            (LibraryChange::Keep, _) if reload.is_none() => {}
            (_, Some(host)) if self.players.get(host.id).is_some() => {}
            (_, Some(host)) => {
                self.refresh_apps(host.id, reload.unwrap_or(COVER_LIFETIME), cx);
            }
        }
        for (id, awake) in self.watch.wake_results(&self.hosts, Instant::now()) {
            let Some(host) = self.hosts.iter().find(|host| host.id == id) else {
                continue;
            };
            self.notice = Some(if awake {
                format!("{} is awake.", host.name)
            } else {
                format!(
                    "{} did not wake up. Make sure Wake-on-LAN is turned on in its firmware and network adapter settings.",
                    host.name
                )
            });
        }
        cx.notify();
    }

    /// The computer answered but turned the saved pairing down. Offer to pair
    /// again. The saved certificate stays until a new pairing replaces it.
    pub(super) fn pairing_refused(&mut self, id: HostId, error: &HostManagerError) {
        if let Some(name) = self.pairing_is_lost(id) {
            self.add_notice(format!("{name} · {error}"));
        }
    }

    /// Returns the name of the computer, if it is still in the list.
    pub(crate) fn pairing_is_lost(&mut self, id: HostId) -> Option<String> {
        self.watch.settle(id);
        let host = self.hosts.iter_mut().find(|host| host.id == id)?;
        host.paired = false;
        host.current_game = None;
        host.availability = HostAvailability::Online;
        let name = host.name.clone();
        if self.selected_host == Some(id) {
            self.invalidate_library();
        }
        Some(name)
    }

    pub(super) fn select_host(&mut self, id: HostId, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.watch.cancel_add();
        self.came_from = None;
        self.page = Page::Library;
        self.confirm = None;
        self.notice = None;
        self.invalidate_library();
        reset_host_selection(
            &mut self.selected_host,
            &mut self.apps_host,
            &mut self.apps_loading,
            id,
        );
        if let Some(address) = self.selected().map(|host| host.address.clone())
            && self.manager.config().last_host.as_ref() != Some(&address)
        {
            self.manager
                .edit_config(|config| config.last_host = Some(address));
            self.show_save_warning();
        }
        if self.players.get(id).is_none() {
            self.refresh_apps(id, COVER_LIFETIME, cx);
            // It can have come back since the last round.
            if self
                .selected()
                .is_some_and(|host| host.availability == HostAvailability::Offline)
            {
                self.check_host(id, None, cx);
            }
        }
        cx.notify();
    }

    /// Someone asked, so covers are loaded again as well.
    pub(super) fn probe_selected(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        if let Some(id) = self.selected_host {
            self.check_host(id, Some(Duration::ZERO), cx);
        }
    }

    // A background refresh must not erase the reason playback ended.
    pub(crate) fn refresh_after_stream(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_host else {
            return;
        };
        // They are still missing if a shortcut started the stream.
        if self.apps_host != Some(id) || self.apps.is_empty() {
            self.refresh_apps(id, COVER_LIFETIME, cx);
        }
        // A computer that still quits an app is checked after that, and the
        // state of any other does not matter to a window that closes.
        if !self.closing && self.players.left_app(id).is_none() {
            self.check_host(id, Some(COVER_LIFETIME), cx);
        }
    }

    /// The app of a stream can have ended with it, and no round asks a computer
    /// that streams. One that still quits an app is checked after that.
    pub(crate) fn check_after_end(&mut self, id: HostId, cx: &mut Context<Self>) {
        if self.players.left_app(id).is_none() {
            self.check_host(id, None, cx);
        }
    }

    /// The board checks the selected computer when it returns to the library.
    pub(crate) fn check_after_quit(&mut self, id: HostId, cx: &mut Context<Self>) {
        self.watch.settle(id);
        if self.page != Page::Streams && !self.closing {
            self.check_host(id, Some(COVER_LIFETIME), cx);
        }
    }

    /// Whether "offline" is about to be replaced by an answer, or only means
    /// that nobody has asked the computer yet.
    pub(super) fn is_checking(&self, host: &Host) -> bool {
        host.availability == HostAvailability::Offline
            && (self.scanning || self.watch.is_checking(host.id) || !self.watch.was_asked(host.id))
    }

    /// The state of a computer as the sidebar and its page show it.
    pub(super) fn connection(&self, host: &Host) -> (u32, &'static str) {
        connection(host, self.is_checking(host))
    }

    /// Check one saved computer on each of its addresses. The library stays
    /// usable meanwhile. `reload` is the same as for `show_hosts`. Without it
    /// nobody asked for this check, so it only reports good news.
    fn check_host(&mut self, id: HostId, reload: Option<Duration>, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.iter().find(|host| host.id == id).cloned() else {
            return;
        };
        let Some(check) = self.watch.begin_check(id) else {
            return;
        };
        let base = self.manager.config().clone();
        let mut worker = self.manager.background();
        cx.spawn(async move |view, cx| {
            let query = host.uuid.unwrap_or(host.address);
            let (worker, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = worker.connect(&query);
                    (worker, result)
                })
                .await;
            let _ = view.update(cx, |library, cx| {
                if !library.watch.finish_check(id, check) {
                    return;
                }
                let selected = library.selected_host == Some(id);
                match result {
                    Ok(found) => {
                        library.manager.absorb(&base, worker);
                        let mut hosts = library.hosts.clone();
                        hosts.retain(|entry| entry.id != id && entry.address != found.address);
                        hosts.push(found);
                        sort(&mut hosts);
                        library.show_hosts(hosts, reload.filter(|_| selected), cx);
                    }
                    Err(error) if error.needs_pairing() => library.pairing_refused(id, &error),
                    Err(_) if reload.is_none() => {}
                    Err(error) => {
                        if let Some(host) = library.hosts.iter_mut().find(|host| host.id == id) {
                            host.availability = HostAvailability::Offline;
                            host.current_game = None;
                        }
                        library.add_notice(format!("Could not reach {}. {error}", host.name));
                    }
                }
                library.show_save_warning();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Look for computers because someone asked, or because the client opened.
    pub(super) fn refresh_hosts(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.scanning {
            return;
        }
        self.scanning = true;
        self.notice = None;
        self.watch.remember_all();
        let scan = self.watch.begin_scan();
        let base = self.manager.config().clone();
        let mut worker = self.manager.background();
        cx.spawn(async move |view, cx| {
            let (worker, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = worker.discover(Duration::from_millis(700));
                    (worker, result)
                })
                .await;
            let _ = view.update(cx, |library, cx| {
                library.scanning = false;
                library.watch.finish_round(Instant::now());
                match result {
                    Ok(hosts) => library.finish_scan(scan, &base, worker, hosts, false, cx),
                    Err(error) => library.add_notice(joined(
                        Some(error.to_string()),
                        "You can still add a computer by its address.".into(),
                    )),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_scan(
        &mut self,
        scan: u64,
        base: &AppConfig,
        worker: HostManager,
        hosts: Vec<Host>,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.watch.is_current_scan(scan) {
            return;
        }
        self.manager.absorb(base, worker);
        let hosts = self.watch.merge(&self.hosts, hosts, quiet);
        self.show_hosts(hosts, (!quiet).then_some(COVER_LIFETIME), cx);
        self.show_save_warning();
    }

    /// Keep the state of every computer current while someone can see it.
    pub(super) fn start_host_poll(&self, window: &Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |view, cx| {
            loop {
                Timer::after(POLL_INTERVAL).await;
                let Ok(round) =
                    view.update_in(cx, |library, window, cx| library.poll_hosts(window, cx))
                else {
                    break;
                };
                if let Some(round) = round {
                    round.await;
                }
            }
        })
        .detach();
    }

    /// The library comes back on screen. While streams play it is rarely up to
    /// date, so it does not wait for the next round.
    pub(crate) fn catch_up(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.players.is_settled()
            && let Some(round) = self.poll_hosts(window, cx)
        {
            round.detach();
        }
    }

    /// Ask every computer that no stream uses, if it is time for that. A board
    /// that hides the library sends nothing.
    fn poll_hosts(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Task<()>> {
        let streaming = !self.players.is_settled();
        let idle = self.page == Page::Library && !self.busy && !self.scanning && !self.closing;
        if !idle
            || !self
                .watch
                .is_due(Instant::now(), window.is_window_active(), streaming)
        {
            return None;
        }
        let (scan, skipped) = self.watch.begin_poll(self.players.engaged());
        let base = self.manager.config().clone();
        let mut worker = self.manager.background();
        Some(cx.spawn(async move |view, cx| {
            let (worker, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = worker.poll(&skipped);
                    (worker, result)
                })
                .await;
            let _ = view.update(cx, |library, cx| {
                library.watch.finish_poll(Instant::now());
                if let Ok(hosts) = result {
                    library.finish_scan(scan, &base, worker, hosts, true, cx);
                }
            });
        }))
    }

    pub(super) fn wake_host(&mut self, id: HostId, cx: &mut Context<Self>) {
        let Some(host) = self.hosts.iter().find(|host| host.id == id).cloned() else {
            return;
        };
        self.watch.wait_for(id, Instant::now());
        self.notice = Some(format!(
            "Waking {}. Its library opens as soon as it answers, usually within a minute or two.",
            host.name
        ));
        let manager = self.manager.background();
        cx.spawn(async move |view, cx| {
            let query = host.uuid.unwrap_or(host.address);
            let result = cx
                .background_executor()
                .spawn(async move { manager.wake(&query) })
                .await;
            if let Err(error) = result {
                let _ = view.update(cx, |library, cx| {
                    library.watch.stop_waiting(id);
                    library.notice = Some(format!("Could not wake {}. {error}", host.name));
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::host_watch::tests::host;

    #[test]
    fn a_computer_is_called_offline_only_once_that_is_known() {
        use HostAvailability::*;
        for (availability, game, checking, expected) in [
            (Offline, None, true, "Checking connection…"),
            (Offline, None, false, "Offline"),
            (Online, None, false, "Online"),
            (Busy, Some(7), false, "Session active"),
            // Someone else uses it, or it does not say for what.
            (Busy, None, false, "In use"),
        ] {
            let mut host = host("a", availability);
            host.current_game = game;
            assert_eq!(connection(&host, checking).1, expected);
        }
    }

    #[test]
    fn selecting_a_host_clears_stale_app_loading_state() {
        let mut selected_host = Some(HostId(1));
        let mut apps_host = Some(HostId(1));
        let mut apps_loading = true;

        reset_host_selection(
            &mut selected_host,
            &mut apps_host,
            &mut apps_loading,
            HostId(2),
        );

        assert_eq!(selected_host, Some(HostId(2)));
        assert_eq!(apps_host, None);
        assert!(!apps_loading);
    }
}
