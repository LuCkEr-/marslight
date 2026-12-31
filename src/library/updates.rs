//! New versions of Marslight itself: when to look for one, what may happen by
//! itself and what the user has to choose. `marslight::update` does the work on
//! a thread, and `flow.rs` decides what comes next.
//!
//! A stream always comes first. Nothing begins while one is open, and one that
//! opens ends a check or a download.

mod bar;
pub(super) mod flow;
mod words;

pub(super) use words::{Act, Card};

use super::{Library, Page};
use crate::own_thread::on_own_thread;
use flow::{Flow, Follow, For, Job, Report};
use gpui::{Context, Timer};
use marslight::{
    config::Updates,
    update::{AtExit, Cancel, Kind, UpdateError, Updater, download_page, release_page},
};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

/// The start of Marslight is busy enough without a check.
const FIRST_LOOK: Duration = Duration::from_secs(10);
/// How often to see whether it is time for something. That needs no network.
const ROUND: Duration = Duration::from_secs(60);

/// What the interface needs of the updater. In the tests something else takes
/// its place, which asks no server and replaces no program.
pub(super) trait Engine: Send + Sync {
    fn check_is_due(&self) -> bool;
    fn last_check(&self) -> Option<SystemTime>;
    fn work(&self, job: Job, progress: &mut dyn FnMut(u8), cancel: &Cancel) -> Report;
    fn at_exit(&self, plan: AtExit);
}

impl Engine for Updater {
    fn check_is_due(&self) -> bool {
        self.check_is_due()
    }

    fn last_check(&self) -> Option<SystemTime> {
        self.last_check()
    }

    fn work(&self, job: Job, progress: &mut dyn FnMut(u8), cancel: &Cancel) -> Report {
        match job {
            Job::Start => Report::Started(self.start()),
            Job::Check => Report::Checked(self.check(cancel)),
            Job::Prepare => Report::Done(self.prepare(progress, cancel)),
            Job::Install => Report::Done(self.install()),
            // The window would close, and no other one could open.
            Job::Restart if !self.is_in_place() => Report::Done(Err(UpdateError::Moved)),
            Job::Restart => Report::Alone(!self.other_copy_is_open()),
        }
    }

    fn at_exit(&self, plan: AtExit) {
        self.at_exit(plan);
    }
}

#[derive(Default)]
pub(super) struct State {
    /// Missing in a program that did not come in a package.
    engine: Option<Arc<dyn Engine>>,
    pub(super) kind: Option<Kind>,
    pub(super) flow: Flow,
    /// Marslight closes in order to open the new version.
    restarting: bool,
    /// The command that is in the clipboard now.
    copied: Option<String>,
}

impl State {
    /// This also tells other copies that this one is open, so it is there even
    /// if the profile cannot be read.
    pub(super) fn new() -> Self {
        Updater::new().map_or_else(Self::default, |updater| {
            let obstacle = updater.obstacle().map(ToOwned::to_owned);
            Self::with(updater.kind(), obstacle, Arc::new(updater))
        })
    }

    pub(super) fn with(kind: Kind, obstacle: Option<String>, engine: Arc<dyn Engine>) -> Self {
        Self {
            engine: Some(engine),
            kind: Some(kind),
            flow: Flow::new(obstacle),
            ..Self::default()
        }
    }
}

impl Library {
    pub(super) fn update_choice(&self) -> Updates {
        self.manager.config().updates
    }

    /// Whether an update may begin or go on now.
    pub(super) fn may_update(&self) -> bool {
        self.players.len() == 0 && !self.busy && !self.closing
    }

    /// Whether nobody would lose their place if Marslight restarted.
    fn may_restart(&self) -> bool {
        self.may_update()
            && self.confirm.is_none()
            && matches!(self.page, Page::Library | Page::Preferences)
    }

    pub(super) fn start_updates(&mut self, cx: &mut Context<Self>) {
        if self.updates.engine.is_none() {
            return;
        }
        self.run_update(Job::Start, For::Itself, cx);
        cx.spawn(async move |view, cx| {
            let mut wait = FIRST_LOOK;
            loop {
                Timer::after(std::mem::replace(&mut wait, ROUND)).await;
                if view.update(cx, Self::look_for_updates).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Do what is due. Finding that out takes a small file, so it happens in
    /// the background.
    pub(super) fn look_for_updates(&mut self, cx: &mut Context<Self>) {
        // It says how many minutes ago the last check was.
        if self.page == Page::Preferences {
            cx.notify();
        }
        let Some(engine) = self.updates.engine.clone().filter(|_| self.may_update()) else {
            return;
        };
        cx.spawn(async move |view, cx| {
            let due = cx
                .background_executor()
                .spawn(async move { engine.check_is_due() })
                .await;
            let _ = view.update(cx, |library, cx| library.update_by_itself(due, cx));
        })
        .detach();
    }

    fn update_by_itself(&mut self, due: bool, cx: &mut Context<Self>) {
        if self.may_update()
            && let Some(job) = self.updates.flow.by_itself(self.update_choice(), due)
        {
            self.run_update(job, For::Itself, cx);
        }
    }

    fn run_update(&mut self, job: Job, by: For, cx: &mut Context<Self>) {
        let Some(engine) = self.updates.engine.clone() else {
            return;
        };
        let cancel = self.updates.flow.begin(job, by);
        let (percents, progress) = smol::channel::bounded(1);
        let work = on_own_thread(move || {
            let mut show = |percent| {
                // Only the latest one matters.
                let _ = percents.force_send(percent);
            };
            let report = engine.work(job, &mut show, &cancel);
            (report, engine.last_check())
        });
        cx.spawn(async move |view, cx| {
            let show = async {
                while let Ok(percent) = progress.recv().await {
                    let _ = view.update(cx, |library, cx| {
                        library.updates.flow.percent = Some(percent);
                        cx.notify();
                    });
                }
                std::future::pending().await
            };
            let answer = smol::future::or(work, show).await;
            let _ = view.update(cx, |library, cx| library.update_answered(answer, cx));
        })
        .detach();
        cx.notify();
    }

    fn update_answered(
        &mut self,
        answer: Option<(Report, Option<SystemTime>)>,
        cx: &mut Context<Self>,
    ) {
        let (report, last_check) = answer.unzip();
        // Only a check can find something to download. Everything else waits for
        // the next round, above all a copy that finds another one busy.
        let checked = matches!(report, Some(Report::Checked(Ok(_))));
        let free = self.may_restart();
        let flow = &mut self.updates.flow;
        flow.last_check = last_check.flatten().or(flow.last_check);
        match flow.finish(report, free) {
            Some(Follow::Job(job, by)) if self.may_update() => self.run_update(job, by, cx),
            Some(Follow::Restart) if self.may_update() => self.restart_for_update(cx),
            None if checked => self.update_by_itself(false, cx),
            _ => {}
        }
        self.plan_exit();
        cx.notify();
    }

    /// Close like the button of the window does. `main` opens the new version.
    fn restart_for_update(&mut self, cx: &mut Context<Self>) {
        self.updates.restarting = true;
        self.plan_exit();
        if self.close_window(cx) {
            cx.quit();
        }
    }

    /// Say what `main` does at the end. Call it whenever that can have changed.
    fn plan_exit(&self) {
        if let Some(engine) = &self.updates.engine {
            engine.at_exit(if self.updates.restarting {
                AtExit::Restart
            } else {
                self.updates.flow.at_exit(self.update_choice())
            });
        }
    }

    /// A stream opens and gets the whole network, or the window closes, and a
    /// download would leave an unfinished file behind.
    pub(crate) fn stop_updates(&mut self) {
        self.updates.flow.stop();
    }

    /// The window stays open after all, so nobody expects a restart later.
    pub(crate) fn forget_restart(&mut self) {
        self.updates.restarting = false;
        self.plan_exit();
    }

    pub(super) fn choose_updates(&mut self, choice: Updates, cx: &mut Context<Self>) {
        if choice == self.update_choice() {
            return;
        }
        self.manager.edit_config(|config| config.updates = choice);
        self.show_save_warning();
        self.updates.flow.choose(choice);
        self.plan_exit();
        self.look_for_updates(cx);
        cx.notify();
    }

    pub(super) fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.ask_update(Job::Check, For::Click, cx);
    }

    fn ask_update(&mut self, job: Job, by: For, cx: &mut Context<Self>) {
        if self.may_update()
            && let Some((job, by)) = self.updates.flow.ask(job, by)
        {
            self.run_update(job, by, cx);
        }
        cx.notify();
    }

    /// A button in the bar or in Preferences.
    pub(super) fn act_on_update(&mut self, act: &Act, cx: &mut Context<Self>) {
        match act {
            Act::Update | Act::TryAgain | Act::Install | Act::Restart => {
                let (job, by) = self.updates.flow.next_step();
                self.ask_update(job, by, cx);
            }
            Act::Cancel => self.updates.flow.cancel(),
            Act::WhatsNew(version) => cx.open_url(&release_page(*version)),
            Act::DownloadPage => cx.open_url(&download_page()),
            Act::CopyCommand(command) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.clone()));
                self.updates.copied = Some(command.clone());
            }
        }
        cx.notify();
    }
}
