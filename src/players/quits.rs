//! What is left to do once the user has left a stream: quitting its app on the
//! computer, if the stream was opened that way, and closing Marslight, which
//! has to wait for that.

use super::{Next, Situation, StreamEnd};
use crate::{
    library::{Library, Page},
    own_thread::on_own_thread,
};
use gpui::{Context, EntityId, Timer};
use marslight::{
    backend::{HostManagerError, MoonlightApp},
    cli::StreamTarget,
    discovery::{Host, HostId},
};
use std::time::Duration;

/// How long Marslight goes on waiting after it was asked to close once more.
const LAST_PATIENCE: Duration = Duration::from_secs(2);

/// An app that nobody watches any more.
struct Quit {
    /// The view of its stream. A computer can have had several.
    stream: EntityId,
    host: Host,
    app_id: u32,
    app: String,
    /// The computer still owes an answer to the launch. A launch cannot be
    /// called back, so the app is quit once it runs.
    starting: bool,
}

impl Quit {
    fn left_app(&self) -> LeftApp<'_> {
        LeftApp {
            name: &self.app,
            host: &self.host.name,
            starting: self.starting,
        }
    }
}

/// What the library shows about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LeftApp<'a> {
    pub(crate) name: &'a str,
    pub(crate) host: &'a str,
    pub(crate) starting: bool,
}

impl LeftApp<'_> {
    /// Why its computer opens no other stream while the app quits.
    pub(crate) fn obstacle(self) -> String {
        format!(
            "{} is still quitting on {}. Try again in a moment.",
            self.name, self.host
        )
    }
}

#[derive(Default)]
pub(super) struct Quits {
    items: Vec<Quit>,
    /// The last stream wanted Marslight to exit after it.
    exit_after: bool,
    /// The window was asked to close while Marslight was already leaving.
    hurried: bool,
    /// Whether the library was busy when its window was asked to close.
    busy_before: bool,
}

impl Quits {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Notes the app of a stream that has ended. Returns whether to quit it now.
    pub(super) fn add(&mut self, stream: EntityId, target: &StreamTarget, end: &StreamEnd) -> bool {
        let starting = match end {
            StreamEnd::Disconnect => false,
            StreamEnd::Abandoned => true,
            // The user did not mean to leave and may want to come back.
            StreamEnd::HostEnded | StreamEnd::Failed(_) => return false,
        };
        if !target.settings.quit_host_app {
            return false;
        }
        self.items.push(Quit {
            stream,
            host: target.host.clone(),
            app_id: target.app.id,
            app: target.app.name.clone(),
            starting,
        });
        !starting
    }

    /// The computer has answered the launch of a stream that was left before.
    /// Returns whether its app has to be quit now.
    fn launched(&mut self, stream: EntityId, started: bool) -> bool {
        let Some(quit) = self.items.iter_mut().find(|quit| quit.stream == stream) else {
            return false;
        };
        quit.starting = false;
        if !started {
            self.take(stream);
        }
        started
    }

    fn take(&mut self, stream: EntityId) -> Option<Quit> {
        let index = self.items.iter().position(|quit| quit.stream == stream)?;
        Some(self.items.remove(index))
    }

    /// A new stream from this computer decides about its app from now on, and
    /// about Marslight as well.
    pub(super) fn stream_opened(&mut self, id: HostId) {
        self.items.retain(|quit| quit.host.id != id);
        self.exit_after = false;
    }

    pub(super) fn exit_afterwards(&mut self) {
        self.exit_after = true;
    }

    pub(super) fn computers(&self) -> impl Iterator<Item = HostId> + '_ {
        self.items.iter().map(|quit| quit.host.id)
    }

    pub(super) fn left_app(&self, id: HostId) -> Option<LeftApp<'_>> {
        let quit = self.items.iter().find(|quit| quit.host.id == id)?;
        Some(quit.left_app())
    }

    /// What Marslight waits for before it closes, and how to leave earlier.
    fn progress(&self, streams: usize, closing: bool) -> Option<String> {
        if !closing && !self.exit_after {
            return None;
        }
        let mut text = Vec::new();
        if streams > 0 {
            text.push("Disconnecting streams…".to_owned());
        }
        for quit in &self.items {
            let (app, host) = (&quit.app, &quit.host.name);
            text.push(if quit.starting {
                format!("Waiting for {host} to start {app} before quitting it…")
            } else {
                format!("Quitting {app} on {host}…")
            });
        }
        if self.hurried {
            text.push("Marslight closes in a moment.".to_owned());
            if !self.items.is_empty() {
                text.push("An app that has not quit by then may keep running.".to_owned());
            }
        } else if !self.items.is_empty() {
            let again = if closing { " again" } else { "" };
            text.push(format!(
                "Marslight closes after that. Close the window{again} to leave now."
            ));
        }
        (!text.is_empty()).then(|| text.join(" "))
    }
}

impl super::Players {
    /// The app that is about to be quit on this computer.
    pub(crate) fn left_app(&self, id: HostId) -> Option<LeftApp<'_>> {
        self.quits.left_app(id)
    }

    /// Decides whether a window that was asked to close can do so now.
    pub(super) fn after_closing(&self, library: Situation) -> Next {
        if !self.is_settled() {
            Next::Stay
        } else if library.unread && !self.quits.hurried {
            // An app still runs. That is worth a look, but only one.
            Next::KeepOpen
        } else {
            Next::Exit
        }
    }

    /// Decides what follows once a computer has answered.
    fn after_quit(&mut self, library: Situation) -> Next {
        if !self.is_settled() {
            return Next::Stay;
        }
        let exit = std::mem::take(&mut self.quits.exit_after);
        if library.closing {
            self.after_closing(library)
        } else if exit && !library.unread && !library.busy && library.page == Page::Library {
            Next::Exit
        } else {
            Next::Stay
        }
    }
}

impl Library {
    /// The computer has answered a launch, but the user had left by then.
    pub(crate) fn launch_answered(
        &mut self,
        stream: EntityId,
        host: &Host,
        app: &MoonlightApp,
        started: bool,
        cx: &mut Context<Self>,
    ) {
        let id = host.id;
        if self.players.quits.launched(stream, started) {
            self.quit_left_app(stream, cx);
        } else if !started {
            self.quit_answered(id, cx);
        } else if self.players.get(id).is_none() && self.players.left_app(id).is_none() {
            // Nobody has opened the same computer again meanwhile.
            self.app_runs_unwatched(id, app.id);
            self.add_notice(format!(
                "{} started on {} after you left. Resume it or quit it from its library.",
                app.name, host.name
            ));
        }
        cx.notify();
    }

    /// Ask the computer to quit the app. The commands that undo what it
    /// changed can take a while.
    pub(super) fn quit_left_app(&mut self, stream: EntityId, cx: &mut Context<Self>) {
        let quits = &self.players.quits.items;
        let Some(quit) = quits.iter().find(|quit| quit.stream == stream) else {
            return;
        };
        let (id, address, app_id) = (quit.host.id, quit.host.address.clone(), quit.app_id);
        // It is what the library shows if this fails.
        self.app_runs_unwatched(id, app_id);
        let worker = self.manager.background();
        cx.spawn(async move |view, cx| {
            let result = on_own_thread(move || worker.quit_left_behind(&address, app_id)).await;
            let _ = view.update(cx, |library, cx| library.app_quit(stream, result, cx));
        })
        .detach();
    }

    fn app_quit(
        &mut self,
        stream: EntityId,
        result: Option<Result<(), HostManagerError>>,
        cx: &mut Context<Self>,
    ) {
        let Some(quit) = self.players.quits.take(stream) else {
            return;
        };
        let id = quit.host.id;
        // Someone who tried too early can try again now.
        self.notice
            .take_if(|notice| *notice == quit.left_app().obstacle());
        let reason = match result {
            Some(Ok(())) => {
                self.app_is_gone(id);
                None
            }
            // It has ended already. Another one belongs to somebody else.
            Some(Err(HostManagerError::RunningAppChanged(_))) => None,
            Some(Err(error)) => {
                if error.needs_pairing() {
                    self.pairing_is_lost(id);
                }
                Some(error.to_string())
            }
            None => Some("Restart Marslight.".to_owned()),
        };
        let failed = reason.is_some();
        if let Some(reason) = reason {
            let message = format!(
                "Could not quit {} on {}. {reason}",
                quit.app, quit.host.name
            );
            marslight::log!("{message}");
            self.players.told.push(message.clone());
            self.add_notice(message);
        }
        if !self.quit_answered(id, cx) && !failed {
            self.check_after_quit(id, cx);
        }
        cx.notify();
    }

    /// One thing less that keeps Marslight open. Returns whether it leaves.
    fn quit_answered(&mut self, id: HostId, cx: &mut Context<Self>) -> bool {
        let next = self.players.after_quit(self.situation(id));
        match next {
            Next::Exit => cx.quit(),
            Next::KeepOpen => self.keep_open(cx),
            Next::Wait | Next::Refresh | Next::Stay => {}
        }
        next == Next::Exit
    }

    /// The window was about to close, but it has to say that an app still runs.
    /// Until now the library kept earlier failures and old states to itself.
    pub(super) fn keep_open(&mut self, cx: &mut Context<Self>) {
        self.closing = false;
        self.forget_restart();
        // Other work resets this by itself.
        if !self.players.quits.busy_before {
            self.busy = false;
        }
        self.players.hand_over(&mut self.notice);
        self.refresh_after_stream(cx);
    }

    /// Asks everything to end that keeps the window open. Returns whether
    /// nothing does.
    pub(crate) fn close_window(&mut self, cx: &mut Context<Self>) -> bool {
        self.stop_updates();
        if self.players.is_settled() {
            return true;
        }
        if self.closing || self.leaving().is_some() {
            if !std::mem::replace(&mut self.players.quits.hurried, true) {
                cx.spawn(async move |_, cx| {
                    Timer::after(LAST_PATIENCE).await;
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            }
        } else {
            self.players.quits.busy_before = self.busy;
        }
        self.closing = true;
        self.busy = true;
        self.notice = None;
        let open: Vec<_> = self.players.items.iter().map(|p| p.host.id).collect();
        for id in open {
            self.close_player(id, cx);
        }
        cx.notify();
        false
    }

    /// What Marslight still waits for, if it is about to close.
    pub(crate) fn leaving(&self) -> Option<String> {
        // Whoever goes on in the library keeps Marslight open.
        let going_on = !self.closing && (self.busy || self.page != Page::Library);
        self.players
            .quits
            .progress(self.players.len(), self.closing)
            .filter(|_| !going_on)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Players, tests::target};
    use super::*;

    fn stream(number: u64) -> EntityId {
        EntityId::from(number)
    }

    /// A stream from the computer with this number, opened with the setting.
    fn quitting(number: u64) -> StreamTarget {
        let mut target = target(number);
        target.settings.quit_host_app = true;
        target
    }

    const IDLE: Situation = Situation {
        closing: false,
        busy: false,
        page: Page::Library,
        selected: true,
        unread: false,
    };

    #[test]
    fn only_a_stream_that_the_user_left_takes_its_app_along() {
        let failed = StreamEnd::Failed("No video".into());
        for (target, end, now, app) in [
            (quitting(1), StreamEnd::Disconnect, true, Some(false)),
            // The app is quit once the computer has started it.
            (quitting(1), StreamEnd::Abandoned, false, Some(true)),
            (quitting(1), StreamEnd::HostEnded, false, None),
            (quitting(1), failed, false, None),
            (target(1), StreamEnd::Disconnect, false, None),
            (target(1), StreamEnd::Abandoned, false, None),
        ] {
            let mut quits = Quits::default();
            assert_eq!(quits.add(stream(1), &target, &end), now, "{end:?}");
            let left = quits.left_app(HostId(1)).map(|app| app.starting);
            assert_eq!(left, app, "{end:?}");
        }
    }

    #[test]
    fn a_launch_that_was_left_is_quit_only_if_it_started() {
        let mut quits = Quits::default();
        for number in 1..=2 {
            quits.add(stream(number), &quitting(number), &StreamEnd::Abandoned);
        }
        assert!(!quits.launched(stream(2), false));
        assert_eq!(quits.left_app(HostId(2)), None);
        assert!(quits.launched(stream(1), true));
        assert!(!quits.left_app(HostId(1)).unwrap().starting);
        // This one was left with the setting off.
        assert!(!quits.launched(stream(3), true));
    }

    #[test]
    fn a_computer_opens_again_while_its_app_starts_but_not_while_it_quits() {
        let mut group = Players::default();
        let again = target(1);
        group
            .quits
            .add(stream(1), &quitting(1), &StreamEnd::Disconnect);
        assert_eq!(group.reserve(&again), Err(super::super::Refused::Quitting));
        group.reserve(&target(2)).unwrap();

        group.quits.take(stream(1)).unwrap();
        group
            .quits
            .add(stream(1), &quitting(1), &StreamEnd::Abandoned);
        group.reserve(&again).unwrap();
        // The new stream was opened to leave the app alone.
        assert!(!group.quits.launched(stream(1), true));
    }

    #[test]
    fn marslight_exits_after_the_last_app_unless_something_came_up() {
        for (library, expected) in [
            (IDLE, Next::Exit),
            (Situation { busy: true, ..IDLE }, Next::Stay),
            (
                Situation {
                    page: Page::Preferences,
                    ..IDLE
                },
                Next::Stay,
            ),
            // The app could not be quit, and the notice says why.
            (
                Situation {
                    unread: true,
                    ..IDLE
                },
                Next::Stay,
            ),
        ] {
            let mut group = Players::default();
            for number in 1..=2 {
                let target = quitting(number);
                let end = StreamEnd::Disconnect;
                group.quits.add(stream(number), &target, &end);
            }
            group.quits.exit_afterwards();
            group.quits.take(stream(2));
            assert_eq!(group.after_quit(library), Next::Stay);
            group.quits.take(stream(1));
            assert_eq!(group.after_quit(library), expected);
        }
        // Without that choice, and after another stream, it stays.
        assert_eq!(Players::default().after_quit(IDLE), Next::Stay);
        let mut group = Players::default();
        group.quits.exit_afterwards();
        group.reserve(&target(3)).unwrap();
        group.remove(HostId(3));
        assert_eq!(group.after_quit(IDLE), Next::Stay);
    }

    #[test]
    fn a_closed_window_stays_once_for_an_app_that_did_not_quit() {
        let closing = Situation {
            closing: true,
            busy: true,
            page: Page::Preferences,
            ..IDLE
        };
        let unread = Situation {
            unread: true,
            ..closing
        };
        let mut group = Players::default();
        assert_eq!(group.after_quit(closing), Next::Exit);
        assert_eq!(group.after_quit(unread), Next::KeepOpen);
        group.quits.hurried = true;
        assert_eq!(group.after_quit(unread), Next::Exit);
        group.reserve(&target(1)).unwrap();
        assert_eq!(group.after_quit(closing), Next::Stay);
    }

    #[test]
    fn the_window_says_what_it_waits_for_and_how_to_leave_now() {
        let mut quits = Quits::default();
        assert_eq!(quits.progress(1, false), None);
        assert_eq!(quits.progress(1, true).unwrap(), "Disconnecting streams…");
        quits.add(stream(1), &quitting(1), &StreamEnd::Disconnect);
        // The page of the computer shows it.
        assert_eq!(quits.progress(0, false), None);
        assert_eq!(
            quits.progress(0, true).unwrap(),
            "Quitting Desktop on PC 1… Marslight closes after that. Close the window again to leave now."
        );
        quits.exit_afterwards();
        assert_eq!(
            quits.progress(0, false).unwrap(),
            "Quitting Desktop on PC 1… Marslight closes after that. Close the window to leave now."
        );
        quits.add(stream(2), &quitting(2), &StreamEnd::Abandoned);
        quits.hurried = true;
        assert_eq!(
            quits.progress(1, true).unwrap(),
            "Disconnecting streams… Quitting Desktop on PC 1… Waiting for PC 2 to start Desktop before quitting it… Marslight closes in a moment. An app that has not quit by then may keep running."
        );
    }
}
