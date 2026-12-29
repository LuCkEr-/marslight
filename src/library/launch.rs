//! Opening a stream, from the library or as the command line asked for it.

use super::{Library, Page, navigation::StartedApp};
use crate::players::HAS_PLAYER;
use gpui::{Context, Window};
use marslight::{
    cli::{StreamRequest, StreamTarget},
    discovery::HostId,
};

/// What to show when the client opens.
pub(crate) enum Startup {
    Library,
    Problem(String),
    Target(Box<StreamTarget>),
    /// Started from a shortcut. The window opens first and shows how it goes.
    Request(StreamRequest),
}

/// What becomes of a requested stream once its computer has answered. The user
/// can close the window or start other work before that.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Open,
    Announce,
    Ignore,
}

impl Answer {
    fn new(closing: bool, busy: bool) -> Self {
        match (closing, busy) {
            // A new stream would keep the window from closing.
            (true, _) => Self::Ignore,
            (false, true) => Self::Announce,
            (false, false) => Self::Open,
        }
    }
}

impl Library {
    pub(super) fn launch(
        &mut self,
        id: HostId,
        app_id: u32,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window);
        if !HAS_PLAYER || self.busy || self.page != Page::Library || self.closing {
            return;
        }
        let Some(host) = self
            .selected()
            .filter(|h| h.id == id && h.can_connect())
            .cloned()
        else {
            return;
        };
        let Some(app) = self
            .apps
            .iter()
            .find(|a| a.id == app_id && a.name == name)
            .cloned()
        else {
            return;
        };
        let target = StreamTarget {
            host,
            app,
            settings: self.settings,
        };
        self.navigation.started = Some(StartedApp {
            host: id,
            app: app_id,
        });
        self.open_target(target, window, cx);
    }

    /// Open the stream that the command line asked for. Its options apply to
    /// this stream alone, so the preferences on screen stay as saved.
    pub(crate) fn open_startup(
        &mut self,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.startup_error.is_some() {
            return;
        }
        let request = match startup {
            Startup::Library => return self.refresh_hosts(cx),
            Startup::Problem(problem) => {
                marslight::log!("{problem}");
                self.refresh_hosts(cx);
                self.notice = Some(problem);
                return;
            }
            Startup::Target(target) => Ok(target),
            Startup::Request(request) => {
                self.notice = Some(format!("Connecting to {}…", request.address));
                Err(request)
            }
        };
        let base = self.manager.config().clone();
        let mut worker = self.manager.background();
        cx.spawn_in(window, async move |view, cx| {
            let (worker, result) = match request {
                Ok(target) => (worker, Ok(target)),
                Err(request) => {
                    cx.background_executor()
                        .spawn(async move {
                            let result = request.resolve(&mut worker).map(Box::new);
                            (worker, result)
                        })
                        .await
                }
            };
            let _ = view.update_in(cx, |library, window, cx| {
                let answer = Answer::new(library.closing, library.busy);
                if answer == Answer::Ignore {
                    return;
                }
                match result {
                    Ok(target) => {
                        library.manager.absorb(&base, worker);
                        library.keep_host(target.host.clone());
                        if answer == Answer::Open {
                            // The apps on screen can belong to another computer.
                            if library.apps_host != Some(target.host.id) {
                                library.invalidate_library();
                            }
                            library.selected_host = Some(target.host.id);
                            library.navigation.started = Some(StartedApp {
                                host: target.host.id,
                                app: target.app.id,
                            });
                            let id = target.host.id;
                            library.open_target(*target, window, cx);
                            if library.players.get(id).is_none() {
                                library.refresh_after_stream(cx);
                            }
                        } else {
                            library.notice = Some(format!(
                                "{} is ready. Open {} from its library.",
                                target.host.name, target.app.name
                            ));
                            cx.notify();
                        }
                        library.show_save_warning();
                    }
                    Err(error) => {
                        marslight::log!("{error}");
                        library.refresh_hosts(cx);
                        library.notice = Some(error);
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_answer_never_interrupts_other_work_or_keeps_the_window_open() {
        for (closing, busy, expected) in [
            (false, false, Answer::Open),
            (false, true, Answer::Announce),
            (true, false, Answer::Ignore),
            (true, true, Answer::Ignore),
        ] {
            assert_eq!(Answer::new(closing, busy), expected);
        }
    }
}
