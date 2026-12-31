//! New versions of Marslight in the real window. The updater only pretends, so
//! no test asks a server or replaces a program.

use super::*;
use crate::library::updates::{
    self, Engine,
    flow::{Job, Report, tests::found},
};
use marslight::{
    config::Updates,
    update::{AtExit, Cancel, Kind, Next, Start, UpdateError},
};
use std::time::SystemTime;

/// What the pretended updater does next.
enum Answer {
    Percent(u8),
    Report(Report),
}

/// Each job waits for the answer that the test wants, or until it is cancelled.
struct Pretended {
    began: Mutex<Vec<Job>>,
    answers: Mutex<mpsc::Receiver<Answer>>,
    plan: Mutex<AtExit>,
}

impl Engine for Pretended {
    fn check_is_due(&self) -> bool {
        false
    }

    fn last_check(&self) -> Option<SystemTime> {
        None
    }

    fn work(&self, job: Job, progress: &mut dyn FnMut(u8), cancel: &Cancel) -> Report {
        self.began.lock().unwrap().push(job);
        loop {
            let answers = self.answers.lock().unwrap();
            match answers.recv_timeout(Duration::from_millis(5)) {
                Ok(Answer::Percent(percent)) => progress(percent),
                Ok(Answer::Report(report)) => return report,
                Err(_) if cancel.is_cancelled() => {
                    return Report::Done(Err(UpdateError::Cancelled));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => panic!("the test is over"),
            }
        }
    }

    fn at_exit(&self, plan: AtExit) {
        *self.plan.lock().unwrap() = plan;
    }
}

/// The updater as the test sees it.
struct Updater {
    engine: Arc<Pretended>,
    answers: Sender<Answer>,
}

impl Updater {
    fn new() -> Self {
        let (answers, receiver) = mpsc::channel();
        let engine = Arc::new(Pretended {
            began: Mutex::default(),
            answers: Mutex::new(receiver),
            plan: Mutex::new(AtExit::Nothing),
        });
        Self { engine, answers }
    }

    /// Puts it into the window, which has started without one.
    async fn enter(&self, window: &mut TestWindow, choice: Updates) {
        self.enter_after(window, choice, Start::default()).await;
    }

    /// The same after an earlier run that has left something behind.
    async fn enter_after(&self, window: &mut TestWindow, choice: Updates, start: Start) {
        let engine = self.engine.clone();
        window.update(|library, _, cx| {
            library.updates = updates::State::with(Kind::AppImage, None, engine);
            library.choose_updates(choice, cx);
            library.start_updates(cx);
        });
        self.answer(window, Job::Start, Report::Started(start))
            .await;
    }

    async fn begins(&self, window: &mut TestWindow, job: Job) {
        let engine = self.engine.clone();
        window
            .until(&format!("{job:?} begins"), |_| {
                engine.began.lock().unwrap().first() == Some(&job)
            })
            .await;
        engine.began.lock().unwrap().remove(0);
    }

    /// Waits until this job has begun and ends it.
    async fn answer(&self, window: &mut TestWindow, job: Job, report: Report) {
        self.begins(window, job).await;
        self.answers.send(Answer::Report(report)).unwrap();
        window
            .until(&format!("{job:?} has ended"), |library| {
                let running = library.updates.flow.running.as_ref();
                running.is_none_or(|running| running.job != job)
            })
            .await;
    }

    /// Nothing has begun since the last answer.
    fn rests(&self) -> bool {
        self.engine.began.lock().unwrap().is_empty()
    }

    fn plan(&self) -> AtExit {
        *self.engine.plan.lock().unwrap()
    }
}

/// What the bar says, or nothing.
fn bar(window: &mut TestWindow) -> Option<String> {
    window.update(|library, _, cx| {
        library.update_bar(cx)?;
        let choice = library.update_choice();
        library.updates.flow.bar(choice).map(|card| card.text)
    })
}

/// Goes from the list of computers to the button that continues the update.
async fn turn_to_the_bar(window: &mut TestWindow) {
    window.update(|library, window, _| library.focus_computers(window));
    // "What's new" is in front of it.
    for key in ["right", "tab"] {
        window.press(key).await;
    }
}

#[test]
#[ignore = "requires a private X server"]
fn x11_an_update_needs_only_the_keyboard_and_ends_in_a_restart() {
    let updater = Rc::new(Updater::new());
    let shared = updater.clone();
    in_window(1, async move |window| {
        let updater = shared;
        updater.enter(window, Updates::Notify).await;
        assert_eq!(bar(window), None);
        window.tab_to(("reveal-app", 42_u32)).await;
        window.update(|library, _, cx| library.check_for_updates(cx));
        updater.answer(window, Job::Check, found("0.2.0")).await;
        let offer = Some("Marslight 0.2.0 is available.".to_owned());
        assert_eq!(bar(window), offer);
        assert!(window.is_on(("reveal-app", 42_u32)), "it took the keyboard");
        assert!(updater.rests(), "nobody has chosen it yet");

        turn_to_the_bar(window).await;
        window.press("enter").await;
        updater.begins(window, Job::Prepare).await;
        updater.answers.send(Answer::Percent(37)).unwrap();
        window
            .until("the download shows", |library| {
                library.updates.flow.percent == Some(37)
            })
            .await;
        let downloading = Some("Downloading Marslight 0.2.0… 37%".to_owned());
        assert_eq!(bar(window), downloading);
        // The button is at work, so another press changes nothing.
        window.press("enter").await;
        assert_eq!(bar(window), downloading);
        window.press("shift-tab").await;
        window.press("enter").await;
        window
            .until("the download has ended", |library| {
                library.updates.flow.running.is_none()
            })
            .await;
        assert_eq!(bar(window), offer);
        assert!(updater.rests());

        turn_to_the_bar(window).await;
        window.press("enter").await;
        let ready = Report::Done(Ok(Next::Restart));
        updater.answer(window, Job::Prepare, ready).await;
        assert_eq!(updater.plan(), AtExit::Nothing);
        updater.begins(window, Job::Restart).await;
        let alone = Answer::Report(Report::Alone(true));
        updater.answers.send(alone).unwrap();
        window.must_close().await;
    });
    assert_eq!(updater.plan(), AtExit::Restart);
}

#[test]
#[ignore = "requires a private X server"]
fn x11_a_restart_waits_for_whoever_does_something_else_by_then() {
    in_window(1, async |window| {
        let updater = Updater::new();
        updater.enter(window, Updates::Notify).await;
        window.update(|library, _, cx| library.check_for_updates(cx));
        updater.answer(window, Job::Check, found("0.2.0")).await;
        turn_to_the_bar(window).await;
        window.press("enter").await;
        window.update(|library, window, cx| library.begin_add(window, cx));
        let ready = Report::Done(Ok(Next::Restart));
        updater.answer(window, Job::Prepare, ready).await;
        assert_eq!(bar(window).as_deref(), Some("Marslight 0.2.0 is ready."));
        assert!(updater.rests());
        assert_eq!(updater.plan(), AtExit::Nothing);
    });
}

/// The other copy can need minutes, and asking it all the time would keep the
/// processor busy.
#[test]
#[ignore = "requires a private X server"]
fn x11_a_copy_that_finds_another_one_busy_waits_for_the_next_round() {
    in_window(1, async |window| {
        let updater = Updater::new();
        updater.enter(window, Updates::Automatic).await;
        window.update(|library, _, cx| library.check_for_updates(cx));
        updater.answer(window, Job::Check, found("0.2.0")).await;
        let busy = Report::Done(Err(UpdateError::Busy));
        updater.answer(window, Job::Prepare, busy).await;
        window.pause(Duration::from_millis(200)).await;
        assert!(updater.rests());
        window.update(|library, _, cx| library.look_for_updates(cx));
        updater.begins(window, Job::Prepare).await;
    });
}

/// The menu has "Install automatically", "Only tell me" and "Off", in this
/// order.
#[test]
#[ignore = "requires a private X server"]
fn x11_the_choice_in_preferences_applies_to_a_version_that_is_known() {
    in_window(1, async |window| {
        let updater = Updater::new();
        updater.enter(window, Updates::Notify).await;
        window.update(|library, window, cx| {
            let key = gpui::ClickEvent::Keyboard(Default::default());
            library.open_preferences(&key, window, cx);
        });
        window.frames().await;
        window.press("end").await;
        let on = async |window: &mut TestWindow, key: &'static str| {
            for _ in 0..12 {
                let page = window.update(|library, _, _| library.preferences.page());
                if window.update(|_, window, cx| page.is_on(key.into(), window, cx)) {
                    return;
                }
                window.press("tab").await;
            }
            panic!("Tab does not reach {key}");
        };
        on(window, "reveal-check").await;
        window.press("enter").await;
        updater.answer(window, Job::Check, found("0.2.0")).await;
        assert_eq!(bar(window), None, "the tab says it already");
        on(window, "reveal-check").await;
        assert!(updater.rests());

        // The menu is in front of the button.
        window.press("shift-tab").await;
        for key in ["enter", "up", "enter"] {
            window.press(key).await;
        }
        let choice = window.update(|library, _, _| library.update_choice());
        assert_eq!(choice, Updates::Automatic);
        updater.begins(window, Job::Prepare).await;
        for key in ["enter", "down", "down", "enter"] {
            window.press(key).await;
        }
        let choice = window.update(|library, _, _| library.update_choice());
        assert_eq!(choice, Updates::Off);
        window
            .until("the download has ended", |library| {
                library.updates.flow.running.is_none()
            })
            .await;
        window.press("escape").await;
        assert_eq!(bar(window), None, "nobody wants to hear about it");
        assert!(updater.rests());
    });
}

#[cfg(video_player)]
mod with_streams {
    use super::{super::streams, *};
    use crate::library::updates::flow::tests::version;
    use marslight::update::News;

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_stream_ends_a_download_and_nothing_begins_before_its_end() {
        in_window(1, async |window| {
            let updater = Updater::new();
            updater.enter(window, Updates::Automatic).await;
            window.update(|library, _, cx| library.check_for_updates(cx));
            updater.answer(window, Job::Check, found("0.2.0")).await;
            updater.begins(window, Job::Prepare).await;
            window.computers[0].hold(Some("/launch"));
            streams::stream(window, 42).await;
            window
                .until("the download has ended", |library| {
                    library.updates.flow.running.is_none()
                })
                .await;
            for ask in [Library::check_for_updates, Library::look_for_updates] {
                window.update(|library, _, cx| ask(library, cx));
                window.pause(Duration::from_millis(200)).await;
                assert!(updater.rests());
            }
            // The library can be open beside a stream in a window of its own.
            window.update(|library, window, cx| library.leave_board(window, cx));
            window.frames().await;
            assert_eq!(bar(window), None);
            window.update(|library, window, cx| library.open_board(window, cx));
            window.frames().await;

            streams::disconnect(window).await;
            window.update(|library, _, cx| library.look_for_updates(cx));
            let ready = Report::Done(Ok(Next::Restart));
            updater.answer(window, Job::Prepare, ready).await;
            assert_eq!(bar(window).as_deref(), Some("Marslight 0.2.0 is ready."));
        });
    }

    /// Whoever opens Marslight with a shortcut to an app never sees the library
    /// before the stream.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_the_news_of_the_last_update_is_still_there_after_a_stream() {
        in_window(1, async |window| {
            let updater = Updater::new();
            let start = Start {
                news: Some(News::Failed(version("0.2.0"))),
                ..Start::default()
            };
            updater.enter_after(window, Updates::Automatic, start).await;
            let news = bar(window);
            assert!(news.is_some());
            window.computers[0].hold(Some("/launch"));
            streams::stream(window, 42).await;
            assert_eq!(bar(window), None);
            streams::disconnect(window).await;
            assert_eq!(bar(window), news);
        });
    }

    /// The app of the last stream is still to be quit. If that fails, the window
    /// stays open to say so, and closing it later must not open it again.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_window_that_stays_open_after_all_forgets_the_restart() {
        let updater = Rc::new(Updater::new());
        let shared = updater.clone();
        in_window(1, async move |window| {
            let updater = shared;
            updater.enter(window, Updates::Automatic).await;
            streams::leave(window, false).await;
            window.update(|library, _, cx| {
                let release = found("0.2.0");
                let flow = &mut library.updates.flow;
                flow.begin(Job::Check, updates::flow::For::Click);
                flow.finish(Some(release), true);
                flow.ready = Some((version("0.2.0"), Next::Close));
                library.act_on_update(&updates::Act::Restart, cx);
            });
            let alone = Report::Alone(true);
            updater.answer(window, Job::Restart, alone).await;
            window.update(|library, _, _| assert!(library.closing));
            assert_eq!(updater.plan(), AtExit::Restart);
            window.computers[0].refuse("/cancel");
            window.computers[0].hold(None);
            window
                .until("the window stays open", |library| !library.closing)
                .await;
            assert_eq!(updater.plan(), AtExit::Install);
        });
    }
}
