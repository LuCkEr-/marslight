use super::*;
use Updates::{Automatic, Notify, Off};

pub fn version(text: &str) -> Version {
    text.parse().unwrap()
}

pub fn release(text: &str) -> Release {
    Release {
        version: version(text),
        size: Some(24_000_000),
        tried: Tried::NotYet,
    }
}

pub fn found(text: &str) -> Report {
    Report::Checked(Ok(Some(release(text))))
}

/// Has found 0.2.0, but not downloaded it.
fn available() -> Flow {
    let mut flow = Flow::default();
    run(&mut flow, Job::Check, For::Itself, found("0.2.0"));
    flow
}

fn ready(next: Next) -> Flow {
    let mut flow = available();
    run(&mut flow, Job::Prepare, For::Itself, Report::Done(Ok(next)));
    flow
}

fn run(flow: &mut Flow, job: Job, by: For, report: Report) -> Option<Follow> {
    flow.begin(job, by);
    flow.finish(Some(report), true)
}

#[test]
fn only_what_the_preference_allows_happens_by_itself() {
    for (choice, due, expected) in [
        (Automatic, true, Some(Job::Check)),
        (Automatic, false, Some(Job::Prepare)),
        (Notify, true, Some(Job::Check)),
        (Notify, false, None),
        (Off, true, None),
        (Off, false, None),
    ] {
        assert_eq!(available().by_itself(choice, due), expected, "{choice:?}");
    }
    let nothing_new = Flow::default();
    assert_eq!(nothing_new.by_itself(Automatic, false), None);
    assert_eq!(ready(Next::Close).by_itself(Automatic, false), None);
}

#[test]
fn a_version_that_failed_or_cannot_be_installed_waits_for_a_click() {
    for tried in [Tried::Failed, Tried::DoesNotStart] {
        let mut flow = available();
        flow.release.as_mut().unwrap().tried = tried;
        assert_eq!(flow.by_itself(Automatic, false), None);
        assert_eq!(flow.next_step(), (Job::Prepare, For::Update));
    }
    let mut stuck = Flow::new(Some("The folder is read-only.".into()));
    assert_eq!(stuck.by_itself(Automatic, true), Some(Job::Check));
    run(&mut stuck, Job::Check, For::Itself, found("0.2.0"));
    assert_eq!(stuck.by_itself(Automatic, false), None);

    let mut without_package = available();
    without_package.release.as_mut().unwrap().size = None;
    assert_eq!(without_package.by_itself(Automatic, false), None);
    assert_eq!(without_package.by_itself(Automatic, true), Some(Job::Check));
}

#[test]
fn only_one_job_runs_and_a_click_does_not_wait_for_a_check() {
    for (running, wanted, cancelled) in [
        (Job::Check, Job::Prepare, true),
        (Job::Prepare, Job::Restart, true),
        (Job::Prepare, Job::Check, false),
        (Job::Start, Job::Check, false),
    ] {
        let mut flow = available();
        let cancel = flow.begin(running, For::Itself);
        assert_eq!(flow.by_itself(Automatic, true), None, "{running:?}");
        assert_eq!(flow.ask(wanted, For::Click), None);
        assert_eq!(cancel.is_cancelled(), cancelled, "{running:?}");
        let next = flow.finish(Some(Report::Done(Err(UpdateError::Cancelled))), true);
        assert_eq!(next, Some(Follow::Job(wanted, For::Click)));
        assert_eq!(flow.problem, None);
    }
    let mut idle = available();
    let step = (Job::Check, For::Click);
    assert_eq!(idle.ask(step.0, step.1), Some(step));
}

/// Someone selects "Check now" while a check runs already.
#[test]
fn a_click_on_what_runs_already_waits_for_its_answer() {
    let mut flow = Flow::default();
    flow.begin(Job::Check, For::Itself);
    assert_eq!(flow.ask(Job::Check, For::Click), None);
    let failed = Report::Checked(Err(UpdateError::Unreachable));
    assert_eq!(flow.finish(Some(failed), true), None);
    assert_eq!(flow.problem.unwrap().error, Some(UpdateError::Unreachable));
}

#[test]
fn update_goes_on_until_the_new_version_is_open() {
    for (next, job) in [
        (Next::Restart, Job::Restart),
        (Next::Close, Job::Restart),
        (Next::Install, Job::Install),
    ] {
        let done = || Report::Done(Ok(next));
        let follow = run(&mut available(), Job::Prepare, For::Update, done());
        assert_eq!(follow, Some(Follow::Job(job, For::Update)));
        // Not while the user does something else, nor without a click.
        let mut flow = available();
        flow.begin(Job::Prepare, For::Update);
        assert_eq!(flow.finish(Some(done()), false), None);
        assert_eq!(flow.next_step(), (job, For::Click));
        let follow = run(&mut available(), Job::Prepare, For::Itself, done());
        assert_eq!(follow, None);
    }
    let installed = || Report::Done(Ok(Next::Restart));
    let mut flow = ready(Next::Install);
    let follow = run(&mut flow, Job::Install, For::Update, installed());
    assert_eq!(follow, Some(Follow::Job(Job::Restart, For::Update)));
    // "Install" alone leaves the window open.
    let mut flow = ready(Next::Install);
    assert_eq!(run(&mut flow, Job::Install, For::Click, installed()), None);
    assert_eq!(flow.next_step(), (Job::Restart, For::Click));
}

#[test]
fn marslight_restarts_only_without_another_copy_and_from_its_place() {
    let mut flow = ready(Next::Close);
    let alone = Report::Alone(true);
    let follow = run(&mut flow, Job::Restart, For::Click, alone);
    assert_eq!(follow, Some(Follow::Restart));

    let mut flow = ready(Next::Close);
    let follow = run(&mut flow, Job::Restart, For::Click, Report::Alone(false));
    assert_eq!(follow, None);
    let problem = flow.problem.as_ref().unwrap();
    assert_eq!(problem.error, Some(UpdateError::OtherCopyOpen));
    assert_eq!(flow.next_step().0, Job::Restart, "it can be tried again");

    // The AppImage is in another folder now.
    let mut flow = ready(Next::Restart);
    let moved = Report::Done(Err(UpdateError::Moved));
    assert_eq!(run(&mut flow, Job::Restart, For::Click, moved), None);
    assert_eq!(flow.problem.unwrap().error, Some(UpdateError::Moved));

    // A stream has opened in the meantime.
    let mut flow = ready(Next::Close);
    flow.begin(Job::Restart, For::Click);
    flow.stop();
    assert_eq!(flow.finish(Some(Report::Alone(true)), true), None);
}

#[test]
fn a_download_that_a_stream_cancelled_begins_again_and_one_that_the_user_cancelled_waits() {
    for (by_user, expected) in [(false, Some(Job::Prepare)), (true, None)] {
        let mut flow = available();
        let cancel = flow.begin(Job::Prepare, For::Itself);
        if by_user {
            flow.cancel();
        } else {
            flow.stop();
        }
        assert!(cancel.is_cancelled() && flow.active().is_none());
        // It ends in a moment. Until then nothing else begins.
        assert_eq!(flow.by_itself(Automatic, true), None);
        flow.finish(Some(Report::Done(Err(UpdateError::Cancelled))), true);
        assert_eq!(flow.by_itself(Automatic, false), expected);
        assert_eq!(flow.problem, None);
    }
}

/// The password may be entered after a stream has opened.
#[test]
fn an_installation_that_has_begun_still_reports_its_end() {
    for (report, problem) in [
        (Report::Done(Ok(Next::Restart)), false),
        (Report::Done(Err(UpdateError::NoSpace)), true),
    ] {
        let mut flow = ready(Next::Install);
        let cancel = flow.begin(Job::Install, For::Update);
        flow.stop();
        assert!(!cancel.is_cancelled() && flow.active().is_some());
        assert_eq!(flow.finish(Some(report), false), None);
        assert_eq!(flow.problem.is_some(), problem);
    }
}

#[test]
fn a_failed_download_waits_for_the_next_check() {
    for (error, again) in [
        (UpdateError::Interrupted, None),
        (UpdateError::Damaged, None),
        // The other copy is done in a moment.
        (UpdateError::Busy, Some(Job::Prepare)),
    ] {
        let mut flow = available();
        let failed = Report::Done(Err(error.clone()));
        run(&mut flow, Job::Prepare, For::Itself, failed);
        assert_eq!(flow.by_itself(Automatic, false), again, "{error}");
        assert_eq!(flow.problem, None, "nobody asked for it");
        run(&mut flow, Job::Check, For::Itself, found("0.2.0"));
        assert_eq!(flow.by_itself(Automatic, false), Some(Job::Prepare));

        let failed = Report::Done(Err(error.clone()));
        run(&mut flow, Job::Prepare, For::Update, failed);
        assert_eq!(flow.problem.unwrap().error, Some(error));
    }
}

/// Another copy was busy when the user asked. The next round needs no click.
#[test]
fn what_went_wrong_is_forgotten_once_the_version_is_ready() {
    for (job, error, kept) in [
        (Job::Prepare, UpdateError::Busy, false),
        // This is about the last check, and nothing has been checked since.
        (Job::Check, UpdateError::Unreachable, true),
    ] {
        let mut flow = available();
        run(&mut flow, job, For::Click, Report::Done(Err(error)));
        assert!(flow.problem.is_some());
        let ready = Report::Done(Ok(Next::Close));
        run(&mut flow, Job::Prepare, For::Itself, ready);
        assert_eq!(flow.problem.is_some(), kept, "{job:?}");
    }
}

#[test]
fn a_version_that_does_not_start_here_is_not_downloaded_again_by_itself() {
    let mut flow = available();
    let error = UpdateError::DoesNotStart(version("0.2.0"));
    run(
        &mut flow,
        Job::Prepare,
        For::Itself,
        Report::Done(Err(error)),
    );
    flow.paused = false;
    assert_eq!(flow.by_itself(Automatic, false), None);
}

/// Otherwise it would break down once a minute.
#[test]
fn an_updater_that_broke_down_is_left_alone() {
    let mut flow = available();
    flow.begin(Job::Check, For::Itself);
    assert_eq!(flow.finish(None, true), None);
    for due in [true, false] {
        assert_eq!(flow.by_itself(Automatic, due), None);
    }
    assert_eq!(flow.problem, None);
    flow.begin(Job::Check, For::Click);
    flow.finish(None, true);
    assert_eq!(flow.problem.unwrap().error, None);
}

#[test]
fn a_newer_version_replaces_one_that_waits() {
    for (next, kept) in [
        (Next::Close, false),
        (Next::Install, false),
        // It is in the place of this program already.
        (Next::Restart, true),
    ] {
        for later in [Some(release("0.3.0")), None] {
            let mut flow = ready(next);
            run(
                &mut flow,
                Job::Check,
                For::Itself,
                Report::Checked(Ok(later)),
            );
            assert_eq!(flow.ready.is_some(), kept, "{next:?}");
            let expected = later.map(|_| Job::Prepare);
            assert_eq!(flow.by_itself(Automatic, false), expected);
        }
        let mut flow = ready(next);
        run(&mut flow, Job::Check, For::Itself, found("0.2.0"));
        assert_eq!(flow.ready, Some((version("0.2.0"), next)));
    }
}

#[test]
fn a_password_that_was_not_entered_leaves_the_offer() {
    let mut flow = ready(Next::Install);
    let cancelled = Report::Done(Err(UpdateError::Cancelled));
    assert_eq!(run(&mut flow, Job::Install, For::Click, cancelled), None);
    assert_eq!(flow.problem, None);
    assert_eq!(flow.next_step(), (Job::Install, For::Click));

    // A package that somebody changed has to be downloaded again.
    let damaged = Report::Done(Err(UpdateError::Damaged));
    run(&mut flow, Job::Install, For::Click, damaged);
    assert_eq!(flow.next_step(), (Job::Prepare, For::Update));
    assert_eq!(flow.by_itself(Automatic, false), None);
}

#[test]
fn closing_the_window_installs_only_what_was_chosen_and_has_not_failed() {
    for (choice, next, tried, expected) in [
        (Automatic, Next::Close, Tried::NotYet, AtExit::Install),
        (Automatic, Next::Close, Tried::Failed, AtExit::Nothing),
        (Notify, Next::Close, Tried::NotYet, AtExit::Nothing),
        (Off, Next::Close, Tried::NotYet, AtExit::Nothing),
        // These are in place, or need a password.
        (Automatic, Next::Restart, Tried::NotYet, AtExit::Nothing),
        (Automatic, Next::Install, Tried::NotYet, AtExit::Nothing),
    ] {
        let mut flow = ready(next);
        flow.release.as_mut().unwrap().tried = tried;
        assert_eq!(flow.at_exit(choice), expected, "{choice:?} {next:?}");
    }
    assert_eq!(available().at_exit(Automatic), AtExit::Nothing);
}

#[test]
fn an_offer_that_was_put_away_returns_with_a_newer_version() {
    let mut flow = available();
    flow.news = Some(News::Failed(version("0.2.0")));
    flow.dismiss();
    assert!(flow.news.is_none() && !flow.is_dismissed());
    flow.dismiss();
    assert!(flow.is_dismissed());
    run(&mut flow, Job::Check, For::Itself, found("0.2.0"));
    assert!(flow.is_dismissed());
    run(&mut flow, Job::Check, For::Itself, found("0.3.0"));
    assert!(!flow.is_dismissed());
    // An error stands for the offer behind it.
    let failed = Report::Done(Err(UpdateError::NoSpace));
    run(&mut flow, Job::Prepare, For::Update, failed);
    flow.dismiss();
    assert!(flow.problem.is_none() && flow.is_dismissed());
    assert!(!Flow::default().is_dismissed());
}

#[test]
fn a_new_choice_ends_only_what_it_does_not_allow() {
    for (job, by, choice, ends) in [
        (Job::Check, For::Itself, Notify, false),
        (Job::Check, For::Itself, Off, true),
        (Job::Check, For::Click, Off, false),
        (Job::Prepare, For::Itself, Automatic, false),
        (Job::Prepare, For::Itself, Notify, true),
        (Job::Prepare, For::Itself, Off, true),
        (Job::Prepare, For::Update, Off, false),
        (Job::Install, For::Click, Off, false),
    ] {
        let mut flow = available();
        flow.dismiss();
        let cancel = flow.begin(job, by);
        flow.choose(choice);
        assert_eq!(cancel.is_cancelled(), ends, "{job:?} {by:?} {choice:?}");
        assert!(!flow.is_dismissed(), "the choice is about this offer");
    }
    // "Install automatically" goes on with what was only offered so far.
    let mut flow = available();
    flow.cancel();
    assert_eq!(flow.by_itself(Automatic, false), None);
    flow.choose(Automatic);
    assert_eq!(flow.by_itself(Automatic, false), Some(Job::Prepare));
}
