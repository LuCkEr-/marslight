//! What is known about a new version, what is being done about it and what may
//! follow. Nothing in here waits, draws or asks a server, so every rule can be
//! tested as it is.

use marslight::{
    config::Updates,
    update::{AtExit, Cancel, News, Next, Release, Start, Tried, UpdateError, Version},
};
use std::time::SystemTime;

/// Work that waits for the network, the disk or another program. Only one job
/// runs at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::library) enum Job {
    /// Look at what earlier runs left behind.
    Start,
    Check,
    Prepare,
    Install,
    /// Make sure that no other copy is in the way. Marslight restarts then.
    Restart,
}

/// On whose behalf a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::library) enum For {
    /// Nobody asked, so a failure goes to the log only.
    Itself,
    /// Someone waits for the answer.
    Click,
    /// The same, and it goes on until the new version is open.
    Update,
}

/// What a job came to.
#[derive(Debug)]
pub(in crate::library) enum Report {
    Started(Start),
    Checked(Result<Option<Release>, UpdateError>),
    /// Of `Prepare` and `Install`, and of a `Restart` that is not possible.
    Done(Result<Next, UpdateError>),
    /// Of `Restart`: whether no other copy is open.
    Alone(bool),
}

/// What comes after a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::library) enum Follow {
    Job(Job, For),
    /// Close the window and open the new version.
    Restart,
}

#[derive(Debug)]
pub(in crate::library) struct Running {
    pub job: Job,
    pub by: For,
    cancel: Cancel,
}

impl Running {
    /// The package manager goes on in any case, so its answer still counts.
    fn cancel(&self) {
        if self.job != Job::Install {
            self.cancel.cancel();
        }
    }
}

/// What went wrong with something that the user asked for.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::library) struct Problem {
    pub job: Job,
    /// Missing if the updater itself broke down.
    pub error: Option<UpdateError>,
}

#[derive(Debug, Default)]
pub(in crate::library) struct Flow {
    /// Why this copy can only tell about new versions, if that is so.
    pub(in crate::library) obstacle: Option<String>,
    pub(super) release: Option<Release>,
    /// A version that has been downloaded, and what is left to do for it.
    pub(in crate::library) ready: Option<(Version, Next)>,
    pub(super) last_check: Option<SystemTime>,
    pub(in crate::library) running: Option<Running>,
    /// How much of the download is here.
    pub(in crate::library) percent: Option<u8>,
    /// What the user chose while something else was still running.
    pub(super) wish: Option<(Job, For)>,
    pub(super) news: Option<News>,
    pub(super) problem: Option<Problem>,
    /// The offer that the user has put away until the next start.
    dismissed: Option<Version>,
    /// A download failed or was cancelled, so the next one waits for a check.
    paused: bool,
    /// The user has asked for this version, so the bar also shows it to those
    /// who do not want to hear about new ones.
    pub(super) wanted: bool,
    /// The updater broke down. It is left alone unless the user asks.
    broken: bool,
}

impl Flow {
    pub fn new(obstacle: Option<String>) -> Self {
        Self {
            obstacle,
            ..Self::default()
        }
    }

    /// The job that is not about to end anyway.
    pub fn active(&self) -> Option<&Running> {
        self.running
            .as_ref()
            .filter(|running| !running.cancel.is_cancelled())
    }

    /// The version that the interface talks about.
    pub fn offered(&self) -> Option<Version> {
        self.ready
            .map(|(version, _)| version)
            .or(self.release.map(|release| release.version))
    }

    pub fn is_dismissed(&self) -> bool {
        self.dismissed.is_some() && self.dismissed == self.offered()
    }

    /// Call only while nothing is running.
    pub fn begin(&mut self, job: Job, by: For) -> Cancel {
        let cancel = Cancel::default();
        self.percent = None;
        self.running = Some(Running {
            job,
            by,
            cancel: cancel.clone(),
        });
        cancel
    }

    /// What to do without being asked. `due` is whether it is time for a check.
    pub fn by_itself(&self, choice: Updates, due: bool) -> Option<Job> {
        if self.running.is_some() || self.broken || choice == Updates::Off {
            return None;
        }
        if due {
            return Some(Job::Check);
        }
        let missing = self.release.is_some_and(|release| {
            let here = self
                .ready
                .is_some_and(|(version, _)| version == release.version);
            release.size.is_some() && release.tried == Tried::NotYet && !here
        });
        let wanted = choice == Updates::Automatic && self.obstacle.is_none();
        (wanted && missing && !self.paused).then_some(Job::Prepare)
    }

    /// What the main button does.
    pub fn next_step(&self) -> (Job, For) {
        match self.ready {
            Some((_, Next::Install)) => (Job::Install, For::Click),
            Some((_, Next::Close | Next::Restart)) => (Job::Restart, For::Click),
            None => (Job::Prepare, For::Update),
        }
    }

    /// The user wants this now. Returns it if it can begin at once. Otherwise
    /// it follows the job that is running.
    pub fn ask(&mut self, job: Job, by: For) -> Option<(Job, For)> {
        self.problem = None;
        self.news = None;
        if job != Job::Check {
            self.dismissed = None;
            self.wanted = true;
        }
        let Some(running) = &mut self.running else {
            return Some((job, by));
        };
        if running.job == job && !running.cancel.is_cancelled() {
            running.by = by;
            return None;
        }
        // A check can wait for a download, but nobody should wait for a check.
        if job != Job::Check {
            running.cancel();
        }
        self.wish = Some((job, by));
        None
    }

    /// End what can be ended. It begins again later if nobody asked for it.
    pub fn stop(&mut self) {
        self.wish = None;
        if let Some(running) = &self.running {
            running.cancel();
        }
    }

    /// The user does not want this download now.
    pub fn cancel(&mut self) {
        self.stop();
        self.paused = true;
        self.wanted = false;
    }

    pub fn dismiss(&mut self) {
        // The bar does not show what went wrong with a check.
        let problem = self.problem.take_if(|problem| problem.job != Job::Check);
        // The offer behind the news has not been on screen yet.
        if self.news.take().is_none() || problem.is_some() {
            self.dismissed = self.offered();
        }
    }

    /// The preference has changed, and with it what the user wants to hear.
    pub fn choose(&mut self, choice: Updates) {
        self.dismissed = None;
        self.paused = false;
        self.wanted = false;
        let unwanted = self.active().is_some_and(|running| {
            running.by == For::Itself
                && match running.job {
                    Job::Check => choice == Updates::Off,
                    Job::Prepare => choice != Updates::Automatic,
                    Job::Start | Job::Install | Job::Restart => false,
                }
        });
        if unwanted {
            self.stop();
        }
    }

    /// Takes the answer of the job that was running, or `None` if it broke
    /// down. `free` is whether the user is not in the middle of something else.
    /// Returns what follows.
    pub fn finish(&mut self, report: Option<Report>, free: bool) -> Option<Follow> {
        let running = self.running.take()?;
        self.percent = None;
        let cancelled = running.cancel.is_cancelled();
        let mut follow = None;
        match report {
            Some(Report::Started(start)) => {
                self.news = start.news;
                self.release = start.release;
                let version = start.release.map(|release| release.version);
                self.ready = version.zip(start.next);
            }
            Some(Report::Checked(Ok(release))) => self.found(release),
            Some(Report::Done(Ok(next))) => {
                // What an earlier click ran into does not matter any more.
                self.problem.take_if(|problem| problem.job != Job::Check);
                let version = self.release.map(|release| release.version);
                self.ready = version.map(|version| (version, next));
                if running.by == For::Update && free && !cancelled {
                    let job = match next {
                        Next::Install => Job::Install,
                        Next::Close | Next::Restart => Job::Restart,
                    };
                    follow = Some(Follow::Job(job, For::Update));
                }
            }
            Some(Report::Alone(true)) if !cancelled => return Some(Follow::Restart),
            Some(Report::Alone(true)) => {}
            Some(Report::Alone(false)) => self.fail(&running, Some(UpdateError::OtherCopyOpen)),
            Some(Report::Checked(Err(error)) | Report::Done(Err(error))) => {
                self.fail(&running, Some(error));
            }
            None => self.fail(&running, None),
        }
        self.wish
            .take()
            .map(|(job, by)| Follow::Job(job, by))
            .or(follow)
    }

    fn found(&mut self, release: Option<Release>) {
        self.paused = false;
        self.problem = None;
        let version = release.map(|release| release.version);
        // What is in the place of this program already stays there.
        self.ready
            .take_if(|(ready, next)| *next != Next::Restart && Some(*ready) != version);
        self.release = release;
    }

    fn fail(&mut self, running: &Running, error: Option<UpdateError>) {
        if error.as_ref().is_some_and(UpdateError::is_cancelled) {
            return;
        }
        match &error {
            Some(error) => marslight::log!("Update: {error}"),
            None => marslight::log!("Update: {:?} broke down", running.job),
        }
        match (running.job, &error) {
            (_, None) => self.broken = true,
            // It can go on in a minute, once the other copy is done.
            (_, Some(UpdateError::Busy)) => {}
            (Job::Prepare, _) => self.paused = true,
            (Job::Install, Some(UpdateError::Damaged | UpdateError::NothingToInstall)) => {
                self.ready = None;
                self.paused = true;
            }
            _ => {}
        }
        if let Some(UpdateError::DoesNotStart(_)) = error
            && let Some(release) = &mut self.release
        {
            release.tried = Tried::DoesNotStart;
        }
        // Nobody waits for a job that was left behind.
        if running.by != For::Itself && !running.cancel.is_cancelled() {
            self.problem = Some(Problem {
                job: running.job,
                error,
            });
        }
    }

    /// What happens when the window closes by itself or by its button.
    pub fn at_exit(&self, choice: Updates) -> AtExit {
        let untried = self
            .release
            .is_some_and(|release| release.tried == Tried::NotYet);
        match self.ready {
            Some((_, Next::Close)) if choice == Updates::Automatic && untried => AtExit::Install,
            _ => AtExit::Nothing,
        }
    }
}

#[cfg(test)]
pub(in crate::library) mod tests;
