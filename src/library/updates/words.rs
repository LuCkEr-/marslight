//! What the interface says about a new version: a card for the bar above the
//! pages and for Preferences, and the line about the last check.

use super::flow::{Flow, For, Job, Problem, Running};
use marslight::{
    config::Updates,
    update::{AtExit, News, Next, Release, Tried, UpdateError, Version},
};
use std::time::{Duration, SystemTime};

const FAILED_BEFORE: &str =
    "It could not be installed before. You can try again, or get it from the download page.";

/// What a button does. The first four go on with the update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::library) enum Act {
    Update,
    TryAgain,
    Install,
    Restart,
    Cancel,
    WhatsNew(Version),
    DownloadPage,
    CopyCommand(String),
}

impl Act {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Update => "Update",
            Self::TryAgain => "Try again",
            Self::Install => "Install",
            Self::Restart => "Restart to update",
            Self::Cancel => "Cancel",
            Self::WhatsNew(_) => "What’s new",
            Self::DownloadPage => "Download page",
            Self::CopyCommand(_) => "Copy command",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::library) struct Card {
    pub text: String,
    /// How it goes on. Can be empty.
    pub hint: String,
    pub main: Option<Act>,
    pub side: Option<Act>,
    /// The main button is at work.
    pub waits: bool,
    pub failed: bool,
}

/// The line about the last check.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::library) struct Checked {
    pub text: &'static str,
    pub hint: String,
    pub failed: bool,
    /// Someone looks for a new version right now.
    pub waits: bool,
}

impl Flow {
    /// The bar above the pages. It says only what the user wants to be told,
    /// and one thing at a time.
    pub fn bar(&self, choice: Updates) -> Option<Card> {
        let running = self.active().filter(|running| running.by != For::Itself);
        if let Some(card) = running.and_then(|running| self.at_work(running)) {
            return Some(card);
        }
        if let Some(card) = self.trouble() {
            return Some(card);
        }
        if let Some(news) = self.news {
            return Some(told(news));
        }
        let silent = choice == Updates::Off && !(self.wanted && self.ready.is_some());
        // Preferences offers a version that failed before.
        let failed = self.tried() != Tried::NotYet && !self.wanted;
        if self.is_dismissed() || silent || failed {
            return None;
        }
        if self.ready.is_some() {
            return self.offer(choice);
        }
        // In the automatic mode there is nothing to do before the download is
        // complete.
        let wanted = choice == Updates::Notify || self.is_out_of_reach();
        self.offer(choice).filter(|_| wanted).map(|card| Card {
            hint: String::new(),
            ..card
        })
    }

    /// Preferences shows everything that is known, also what happens by itself.
    pub fn row(&self, choice: Updates) -> Option<Card> {
        self.active()
            .and_then(|running| self.at_work(running))
            .or_else(|| self.trouble())
            .or_else(|| self.offer(choice))
    }

    /// Something was asked for and has not come to its end.
    fn waits(&self) -> bool {
        let quiet = |job| matches!(job, Job::Start | Job::Check);
        self.running
            .as_ref()
            .is_some_and(|running| !quiet(running.job))
            || self.wish.is_some_and(|(job, _)| !quiet(job))
    }

    fn at_work(&self, running: &Running) -> Option<Card> {
        let version = self.release.map(|release| release.version);
        let ready = self.ready.map(|(version, _)| version);
        let card = match running.job {
            Job::Start | Job::Check => return None,
            Job::Prepare => Card {
                text: match self.percent {
                    Some(percent) if percent < 100 => {
                        format!("Downloading Marslight {}… {percent}%", version?)
                    }
                    // Before the first piece, and while the package is checked.
                    _ => format!("Getting Marslight {} ready…", version?),
                },
                hint: String::new(),
                // The button that was pressed stays under the keyboard.
                main: (running.by != For::Itself).then_some(Act::Update),
                side: Some(Act::Cancel),
                waits: true,
                failed: false,
            },
            Job::Install => Card {
                text: format!("Installing Marslight {}…", ready?),
                hint: "Enter your password when the system asks for it.".into(),
                main: Some(Act::Install),
                side: None,
                waits: true,
                failed: false,
            },
            Job::Restart => Card {
                text: format!("Restarting for Marslight {}…", ready?),
                hint: String::new(),
                main: Some(Act::Restart),
                side: None,
                waits: true,
                failed: false,
            },
        };
        Some(card)
    }

    /// What came of a click on Update, Install or Restart.
    fn trouble(&self) -> Option<Card> {
        let problem = self.problem.as_ref().filter(|it| it.job != Job::Check)?;
        Some(Card {
            text: problem.text(),
            hint: String::new(),
            main: Some(Act::TryAgain),
            side: Some(match &problem.error {
                Some(UpdateError::ByHand { command, .. }) => Act::CopyCommand(command.clone()),
                _ => Act::DownloadPage,
            }),
            waits: self.waits(),
            failed: true,
        })
    }

    fn offer(&self, choice: Updates) -> Option<Card> {
        let (text, hint, main) = match (self.ready, self.release) {
            (Some((version, next)), _) => {
                let (hint, main) = match next {
                    Next::Install => ("Installing it needs your password.", Act::Install),
                    Next::Restart => ("It opens the next time you start Marslight.", Act::Restart),
                    Next::Close if self.at_exit(choice) == AtExit::Install => {
                        ("It installs when you close Marslight.", Act::Restart)
                    }
                    Next::Close => ("", Act::Restart),
                };
                let hint = match self.tried() {
                    Tried::Failed => FAILED_BEFORE,
                    Tried::NotYet | Tried::DoesNotStart => hint,
                };
                (format!("Marslight {version} is ready."), hint.into(), main)
            }
            (None, Some(release)) => (
                format!("Marslight {} is available.", release.version),
                self.what_to_expect(release),
                if self.is_out_of_reach() {
                    Act::DownloadPage
                } else {
                    Act::Update
                },
            ),
            (None, None) => return None,
        };
        // The download page says the same.
        let side = (main != Act::DownloadPage).then_some(self.offered().map(Act::WhatsNew));
        Some(Card {
            text,
            hint,
            main: Some(main),
            side: side.flatten(),
            waits: self.waits(),
            failed: false,
        })
    }

    /// How it went with the version that the interface talks about. One that is
    /// in place has not failed, whatever happened before.
    fn tried(&self) -> Tried {
        let in_place = matches!(self.ready, Some((_, Next::Restart)));
        self.release
            .filter(|_| !in_place)
            .map_or(Tried::NotYet, |release| release.tried)
    }

    /// Whether only the download page can help.
    fn is_out_of_reach(&self) -> bool {
        self.obstacle.is_some() || self.release.is_some_and(|release| release.size.is_none())
    }

    fn what_to_expect(&self, release: Release) -> String {
        if self.obstacle.is_some() {
            return "Get it from the download page.".into();
        }
        let Some(size) = release.size else {
            return "It has no package that fits this copy. See the download page.".into();
        };
        match release.tried {
            Tried::NotYet => format!("{} MB to download.", size.div_ceil(1_000_000)),
            Tried::Failed => FAILED_BEFORE.into(),
            Tried::DoesNotStart => {
                "It did not start on this computer before. You can try again.".into()
            }
        }
    }

    pub fn checked(&self, now: SystemTime) -> Checked {
        let running = self.active().is_some_and(|it| it.job == Job::Check);
        let waits = running || self.wish.is_some_and(|(job, _)| job == Job::Check);
        let problem = self.problem.as_ref().filter(|it| it.job == Job::Check);
        let last = self
            .last_check
            .map(|last| now.duration_since(last).unwrap_or_default());
        let (text, hint) = match (problem, last) {
            _ if waits => ("Looking for a new version…", String::new()),
            (Some(problem), _) => ("Marslight could not look for new versions", problem.text()),
            (None, None) => ("Not checked yet", String::new()),
            (None, Some(last)) if self.offered().is_some() => ("Last check", capital(ago(last))),
            (None, Some(last)) => ("Marslight is up to date", format!("Checked {}.", ago(last))),
        };
        Checked {
            text,
            hint,
            failed: !waits && problem.is_some(),
            waits,
        }
    }
}

impl Problem {
    fn text(&self) -> String {
        match &self.error {
            Some(error) => error.to_string(),
            None => "The updater stopped working. Restart Marslight and try again.".into(),
        }
    }
}

/// How the last update went.
fn told(news: News) -> Card {
    let (text, main) = match news {
        News::Updated(version) => (
            format!("Marslight was updated to {version}."),
            Act::WhatsNew(version),
        ),
        News::Failed(version) => (
            format!("Marslight could not be updated to {version}. You can still use this version."),
            Act::DownloadPage,
        ),
    };
    Card {
        text,
        hint: String::new(),
        main: Some(main),
        side: None,
        waits: false,
        failed: matches!(news, News::Failed(_)),
    }
}

fn ago(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    let (count, unit) = match minutes {
        0 => return "just now".into(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

fn capital(text: String) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).chain(['.']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::updates::flow::{
        Report,
        tests::{found, release, version},
    };
    use Updates::{Automatic, Notify, Off};

    fn available() -> Flow {
        let mut flow = Flow::default();
        flow.begin(Job::Check, For::Itself);
        flow.finish(Some(found("0.2.0")), true);
        flow
    }

    fn ready(next: Next) -> Flow {
        let mut flow = available();
        flow.ready = Some((version("0.2.0"), next));
        flow
    }

    /// The card in one line, with its buttons in brackets.
    fn line(card: Option<Card>) -> String {
        let Some(card) = card else {
            return "nothing".into();
        };
        let mut line = card.text;
        if !card.hint.is_empty() {
            line = format!("{line} {}", card.hint);
        }
        for act in card.side.iter().chain(&card.main) {
            line = format!("{line} [{}]", act.label());
        }
        if card.waits { line + " …" } else { line }
    }

    #[test]
    fn the_bar_offers_what_can_be_done_now() {
        for (flow, choice, expected) in [
            (Flow::default(), Automatic, "nothing"),
            (
                available(),
                Notify,
                "Marslight 0.2.0 is available. [What’s new] [Update]",
            ),
            // It downloads by itself, or nobody wants to hear about it.
            (available(), Automatic, "nothing"),
            (available(), Off, "nothing"),
            (ready(Next::Close), Off, "nothing"),
            (
                ready(Next::Close),
                Automatic,
                "Marslight 0.2.0 is ready. It installs when you close Marslight. [What’s new] [Restart to update]",
            ),
            (
                ready(Next::Close),
                Notify,
                "Marslight 0.2.0 is ready. [What’s new] [Restart to update]",
            ),
            (
                ready(Next::Restart),
                Automatic,
                "Marslight 0.2.0 is ready. It opens the next time you start Marslight. [What’s new] [Restart to update]",
            ),
            (
                ready(Next::Install),
                Automatic,
                "Marslight 0.2.0 is ready. Installing it needs your password. [What’s new] [Install]",
            ),
        ] {
            assert_eq!(line(flow.bar(choice)), expected, "{choice:?}");
        }
    }

    #[test]
    fn a_copy_that_cannot_update_itself_leads_to_the_download_page() {
        for choice in [Automatic, Notify] {
            let mut flow = available();
            flow.obstacle = Some("It may not change its folder.".into());
            assert_eq!(
                line(flow.bar(choice)),
                "Marslight 0.2.0 is available. [Download page]"
            );
            assert_eq!(
                line(flow.row(choice)),
                "Marslight 0.2.0 is available. Get it from the download page. [Download page]"
            );
            let mut flow = available();
            flow.release.as_mut().unwrap().size = None;
            assert_eq!(
                line(flow.bar(choice)),
                "Marslight 0.2.0 is available. [Download page]"
            );
            assert_eq!(
                line(flow.row(choice)),
                "Marslight 0.2.0 is available. It has no package that fits this copy. See the download page. [Download page]"
            );
        }
    }

    #[test]
    fn a_version_that_failed_before_is_offered_only_in_preferences() {
        for (tried, hint) in [
            (Tried::Failed, FAILED_BEFORE),
            (
                Tried::DoesNotStart,
                "It did not start on this computer before. You can try again.",
            ),
        ] {
            let mut flow = available();
            flow.release.as_mut().unwrap().tried = tried;
            assert_eq!(flow.bar(Notify), None);
            assert_eq!(
                line(flow.row(Automatic)),
                format!("Marslight 0.2.0 is available. {hint} [What’s new] [Update]")
            );
        }
        // Its package is still here.
        for (next, button) in [
            (Next::Close, "Restart to update"),
            (Next::Install, "Install"),
        ] {
            let mut flow = ready(next);
            flow.release.as_mut().unwrap().tried = Tried::Failed;
            for choice in [Automatic, Notify, Off] {
                assert_eq!(flow.bar(choice), None);
            }
            let expected =
                format!("Marslight 0.2.0 is ready. {FAILED_BEFORE} [What’s new] [{button}]");
            assert_eq!(line(flow.row(Automatic)), expected);
            // Whoever tries it again wants to see what comes of it.
            flow.wanted = true;
            assert_eq!(line(flow.bar(Automatic)), expected);
        }
        // This time it went well, so it only has to be opened.
        for tried in [Tried::Failed, Tried::DoesNotStart] {
            let mut flow = ready(Next::Restart);
            flow.release.as_mut().unwrap().tried = tried;
            for card in [flow.bar(Automatic), flow.row(Automatic)] {
                assert_eq!(
                    line(card),
                    "Marslight 0.2.0 is ready. It opens the next time you start Marslight. [What’s new] [Restart to update]"
                );
            }
        }
        // Another version is in place already.
        let mut flow = ready(Next::Restart);
        flow.release = Some(release("0.3.0"));
        flow.release.as_mut().unwrap().tried = Tried::DoesNotStart;
        assert!(line(flow.bar(Automatic)).starts_with("Marslight 0.2.0 is ready."));
        assert_eq!(
            line(available().row(Off)),
            "Marslight 0.2.0 is available. 24 MB to download. [What’s new] [Update]"
        );
    }

    #[test]
    fn a_download_shows_in_the_bar_only_if_someone_asked_for_it() {
        for (percent, text) in [
            (None, "Getting Marslight 0.2.0 ready…"),
            (Some(0), "Downloading Marslight 0.2.0… 0%"),
            (Some(37), "Downloading Marslight 0.2.0… 37%"),
            (Some(100), "Getting Marslight 0.2.0 ready…"),
        ] {
            for (by, bar, row) in [
                (
                    For::Itself,
                    "nothing".to_owned(),
                    format!("{text} [Cancel] …"),
                ),
                (
                    For::Update,
                    format!("{text} [Cancel] [Update] …"),
                    format!("{text} [Cancel] [Update] …"),
                ),
            ] {
                let mut flow = available();
                flow.begin(Job::Prepare, by);
                flow.percent = percent;
                assert_eq!(line(flow.bar(Automatic)), bar);
                assert_eq!(line(flow.row(Automatic)), row);
                // It is asked for also if the user does not want offers.
                assert_eq!(line(flow.bar(Off)), bar);
            }
        }
    }

    /// Someone who turned updates off can still ask for one in Preferences and
    /// then do something else until it is ready.
    #[test]
    fn an_update_that_was_asked_for_also_shows_its_end_if_updates_are_off() {
        let mut flow = available();
        assert!(flow.ask(Job::Prepare, For::Update).is_some());
        flow.begin(Job::Prepare, For::Update);
        flow.finish(Some(Report::Done(Ok(Next::Close))), false);
        assert_eq!(
            line(flow.bar(Off)),
            "Marslight 0.2.0 is ready. [What’s new] [Restart to update]"
        );
        flow.choose(Off);
        assert_eq!(flow.bar(Off), None);
    }

    /// The button turns until the job has really ended, which takes a moment.
    #[test]
    fn a_cancelled_download_returns_to_its_offer() {
        let mut flow = available();
        flow.begin(Job::Prepare, For::Update);
        flow.cancel();
        let offer = "Marslight 0.2.0 is available. [What’s new] [Update]";
        assert_eq!(line(flow.bar(Notify)), format!("{offer} …"));
        flow.finish(Some(Report::Done(Err(UpdateError::Cancelled))), true);
        assert_eq!(line(flow.bar(Notify)), offer);
    }

    #[test]
    fn the_password_prompt_and_the_restart_are_announced() {
        let mut flow = ready(Next::Install);
        flow.begin(Job::Install, For::Click);
        let expected = "Installing Marslight 0.2.0… Enter your password when the system asks for it. [Install] …";
        assert_eq!(line(flow.bar(Automatic)), expected);
        assert_eq!(line(flow.row(Automatic)), expected);
        let mut flow = ready(Next::Close);
        flow.begin(Job::Restart, For::Click);
        assert_eq!(
            line(flow.bar(Automatic)),
            "Restarting for Marslight 0.2.0… [Restart to update] …"
        );
    }

    #[test]
    fn an_error_says_what_to_do_next() {
        let command = "sudo /usr/bin/marslight install-update /tmp/update";
        for (error, expected) in [
            (
                Some(UpdateError::NoSpace),
                "There is not enough free space for the update. [Download page] [Try again]",
            ),
            (
                Some(UpdateError::ByHand {
                    reason: "The system did not allow the update.",
                    command: command.into(),
                }),
                "The system did not allow the update. To install the update yourself, run: sudo /usr/bin/marslight install-update /tmp/update [Copy command] [Try again]",
            ),
            (
                None,
                "The updater stopped working. Restart Marslight and try again. [Download page] [Try again]",
            ),
        ] {
            let mut flow = available();
            flow.begin(Job::Prepare, For::Update);
            flow.finish(error.map(|error| Report::Done(Err(error))), true);
            for card in [flow.bar(Notify), flow.row(Notify)] {
                assert!(card.as_ref().unwrap().failed);
                assert_eq!(line(card), expected);
            }
        }
    }

    #[test]
    fn the_end_of_the_last_update_comes_before_the_next_offer() {
        for (news, expected) in [
            (
                News::Updated(version("0.1.0")),
                "Marslight was updated to 0.1.0. [What’s new]",
            ),
            (
                News::Failed(version("0.2.0")),
                "Marslight could not be updated to 0.2.0. You can still use this version. [Download page]",
            ),
        ] {
            let mut flow = ready(Next::Close);
            flow.news = Some(news);
            assert_eq!(line(flow.bar(Off)), expected);
            flow.dismiss();
            assert!(line(flow.bar(Notify)).starts_with("Marslight 0.2.0 is ready."));
            flow.dismiss();
            assert_eq!(flow.bar(Notify), None);
            assert!(flow.row(Notify).is_some());
        }
    }

    #[test]
    fn the_last_check_is_told_in_words() {
        let last = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let line = |flow: &Flow, seconds| {
            let now = last + Duration::from_secs(seconds);
            let Checked { text, hint, .. } = flow.checked(now);
            format!("{text}: {hint}")
        };
        let mut flow = Flow::default();
        assert_eq!(line(&flow, 0), "Not checked yet: ");
        flow.last_check = Some(last);
        for (seconds, expected) in [
            (0, "Checked just now."),
            (59, "Checked just now."),
            (60, "Checked 1 minute ago."),
            (59 * 60 + 59, "Checked 59 minutes ago."),
            (60 * 60, "Checked 1 hour ago."),
            (47 * 60 * 60, "Checked 1 day ago."),
            (48 * 60 * 60, "Checked 2 days ago."),
        ] {
            let expected = format!("Marslight is up to date: {expected}");
            assert_eq!(line(&flow, seconds), expected);
        }
        // The clock was set back.
        let earlier = flow.checked(SystemTime::UNIX_EPOCH);
        assert_eq!(earlier.hint, "Checked just now.");

        flow.release = Some(release("0.2.0"));
        assert_eq!(line(&flow, 300), "Last check: 5 minutes ago.");
        assert_eq!(line(&flow, 0), "Last check: Just now.");
    }

    #[test]
    fn a_check_that_failed_says_so_in_preferences_and_nowhere_else() {
        let now = SystemTime::UNIX_EPOCH;
        let mut flow = Flow::default();
        flow.begin(Job::Check, For::Click);
        let checking = flow.checked(now);
        assert!(checking.waits && !checking.failed);
        let failed = Report::Checked(Err(UpdateError::Unreachable));
        flow.finish(Some(failed), true);
        let checked = flow.checked(now);
        assert!(checked.failed && !checked.waits);
        assert_eq!(checked.hint, UpdateError::Unreachable.to_string());
        assert_eq!((flow.bar(Notify), flow.row(Notify)), (None, None));
        // It is still there after the news above the page was read.
        flow.news = Some(News::Updated(version("0.1.0")));
        flow.dismiss();
        assert!(flow.checked(now).failed);
    }
}
