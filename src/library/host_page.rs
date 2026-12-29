//! The page of one computer: its state, its apps or why they are closed, and
//! the stream that runs from it.

use super::{Library, actions::Action, apps::AppState, sidebar::SIDEBAR_WIDTH};
use crate::{
    elements::{button, dot, icon, label, muted, row, scroll, stack, title},
    page_scroll::PageScroll,
    players::{self, LIMIT, LeftApp, Phase},
    theme::{BORDER, SURFACE_RAISED, WARNING},
};
use gpui::{AnyElement, Context, Window, div, prelude::*, px, rgb};
use gpui_kit::{
    Disableable, IconName, StyledExt, alert::Alert, button::ButtonVariants, group_box::GroupBox,
    indicator::Indicator,
};
use marslight::{
    backend::MoonlightApp,
    discovery::{Host, HostAvailability, HostId},
    protocol::StreamSettings,
};

fn banner_height(window: f32) -> f32 {
    ((window - SIDEBAR_WIDTH) / 4.).clamp(192., 300.)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HostView {
    Offline,
    InUse,
    Pair,
    Apps,
}

impl HostView {
    fn for_status(status: HostAvailability, paired: bool) -> Self {
        match (status, paired) {
            (HostAvailability::Offline, _) => Self::Offline,
            (_, true) => Self::Apps,
            (HostAvailability::Busy, false) => Self::InUse,
            (_, false) => Self::Pair,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum StreamView<'a> {
    Open(Phase, &'a str),
    /// The app of a stream that was left is on its way out.
    Quitting(LeftApp<'a>),
    Available,
    Full,
    Unavailable,
}

impl<'a> StreamView<'a> {
    fn resolve(
        available: bool,
        count: usize,
        player: Option<(Phase, &'a str)>,
        left: Option<LeftApp<'a>>,
    ) -> Self {
        // A stream occupies a slot from launch through teardown. Its controls
        // stay available even when a host refresh reports a stale state.
        match player {
            Some((phase, app)) => Self::Open(phase, app),
            None if let Some(app) = left.filter(|app| !app.starting) => Self::Quitting(app),
            None if !available => Self::Unavailable,
            None if count >= LIMIT => Self::Full,
            None => Self::Available,
        }
    }

    pub(super) fn can_start(self, app: AppState, busy: bool) -> bool {
        matches!(self, Self::Available)
            && !busy
            && matches!(app, AppState::Launch | AppState::Running)
    }

    /// Why an app cannot start, and what to do about it. `running` names the
    /// app that holds the host's only session, if this library knows it.
    pub(super) fn obstacle(self, app: AppState, running: Option<&str>) -> Option<String> {
        Some(match (self, app, running) {
            (Self::Open(..), ..) => "This computer already has an open stream.".to_owned(),
            (Self::Quitting(app), ..) => app.obstacle(),
            (Self::Unavailable, ..) => "Streaming is unavailable in this build.".to_owned(),
            (Self::Full, ..) => {
                format!("All {LIMIT} streams are in use. Disconnect one to start another.")
            }
            (Self::Available, AppState::Offline, _) => {
                "This computer is offline. Its apps can start once it is back.".to_owned()
            }
            (Self::Available, AppState::Checking, _) => {
                "Marslight is still checking this computer.".to_owned()
            }
            (Self::Available, AppState::Blocked, Some(name)) => {
                format!("{name} is running. Quit it to start another app.")
            }
            (Self::Available, AppState::Blocked, None) => {
                "Another session is active. Check the connection again after it ends.".to_owned()
            }
            (Self::Available, AppState::Launch | AppState::Running, _) => return None,
        })
    }
}

/// The computer on screen and what its page depends on.
pub(super) struct HostPage<'a> {
    pub(super) host: &'a Host,
    view: HostView,
    pub(super) stream: StreamView<'a>,
    left: Option<LeftApp<'a>>,
    /// The app that runs on the computer, if its library lists it.
    pub(super) running: Option<&'a MoonlightApp>,
    pub(super) scroll: PageScroll,
    /// Width of the whole window.
    pub(super) width: f32,
}

impl Library {
    /// Where the page of the selected computer was left.
    pub(super) fn page_scroll(&mut self) -> &PageScroll {
        if self.library_page.0 != self.selected_host {
            self.library_page = (self.selected_host, PageScroll::default());
        }
        &self.library_page.1
    }

    pub(super) fn host_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let page_scroll = self.page_scroll().clone();
        let width = f32::from(window.viewport_size().width);
        let Some(host) = self.selected() else {
            return self.welcome(width, cx).into_any_element();
        };
        let left = self.players.left_app(host.id);
        let page = HostPage {
            host,
            view: HostView::for_status(host.availability, host.paired),
            stream: StreamView::resolve(
                players::HAS_PLAYER,
                self.players.len(),
                self.players
                    .get(host.id)
                    .map(|slot| (slot.phase, slot.app.as_str())),
                left,
            ),
            left,
            running: host
                .current_game
                .and_then(|id| self.apps.iter().find(|app| app.id == id)),
            scroll: page_scroll,
            width,
        };
        let heading = self.host_heading(&page, window, cx);
        let content = stack()
            .w_full()
            .gap_0()
            .child(self.banner(banner_height(width), heading));
        if let StreamView::Open(phase, app) = page.stream
            && let Some(slot) = self.players.get(host.id)
        {
            let controls = self.stream_controls(host.id, app, phase, slot.settings(), cx);
            let content = content.child(controls);
            return scroll("active-stream", content).into_any_element();
        }
        let body = stack().gap_5().p_8().pt_5().w_full();
        let body = match (self.confirm, page.view) {
            (Some(action), _) => body.child(self.question(action, &page, window, cx)),
            (None, HostView::Apps) => self
                .app_library(body, &page, window, cx)
                .child(self.connection_row(&page, window, cx)),
            (None, _) => self
                .closed_library(body, &page, window, cx)
                .child(self.connection_row(&page, window, cx)),
        };
        page.scroll
            .view("host-detail", content.child(body))
            .into_any_element()
    }

    /// The first page of a new profile, which has no computers yet.
    fn welcome(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = stack().child(title(if self.scanning {
            "Looking for computers…"
        } else {
            "Welcome to Marslight"
        }));
        let intro = stack()
            .p_8()
            .items_start()
            .gap_4()
            .child(title("Connect a computer"))
            .child(muted(
                "Start Sunshine or GameStream on the host. Select it from the sidebar or enter its address.",
            ))
            .child(
                button("first")
                    .primary()
                    .icon(IconName::Plus)
                    .label("Add computer")
                    .disabled(self.busy)
                    .on_click(cx.listener(|library, _, window, cx| library.begin_add(window, cx))),
            );
        let content = stack()
            .gap_0()
            .child(self.banner(banner_height(width), heading))
            .child(intro);
        scroll("welcome", content)
    }

    /// The state and the name of the computer, and below them what matters
    /// most about it right now.
    fn host_heading(
        &self,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let host = page.host;
        let heading = stack()
            .items_start()
            .gap_3()
            .child(
                self.host_state(page)
                    .child(muted(format!("  /  {}", host.software_label()))),
            )
            .child(
                div()
                    .w(px(((page.width - SIDEBAR_WIDTH) * 0.55).min(620.)))
                    .truncate()
                    .text_size(px(38.))
                    .font_semibold()
                    .child(host.name.clone()),
            );
        match (page.stream, page.view, page.running) {
            (StreamView::Open(..), ..) => {
                heading.child(muted(host.address.clone()).w_full().truncate())
            }
            _ if let Some(left) = page.left => heading.child(leaving_app(left)),
            (_, HostView::Apps, Some(app)) if self.confirm.is_none() => {
                heading.child(self.running_app(app, page, window, cx))
            }
            (_, HostView::Apps, _) => heading.child(muted(format!(
                "{} × {}     /     {} FPS     /     {} Mbps",
                self.settings.width,
                self.settings.height,
                self.settings.fps,
                self.settings.bitrate_mbps
            ))),
            _ => heading.child(muted(host.address_label().to_owned())),
        }
    }

    fn host_state(&self, page: &HostPage<'_>) -> gpui::Div {
        if let StreamView::Open(phase, _) = page.stream {
            return row().child(phase.tag());
        }
        let (color, state) = self.connection(page.host);
        row().text_sm().child(dot(color)).child(state)
    }

    /// Resume the app that the computer runs already, or quit it.
    fn running_app(
        &self,
        app: &MoonlightApp,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (id, app_id, name) = (page.host.id, app.id, app.name.clone());
        let resume = button("resume")
            .primary()
            .h(px(38.))
            .icon(icon("play"))
            .disabled(!page.stream.can_start(AppState::Running, self.busy))
            .child(
                div()
                    .max_w(px((page.width * 0.3).min(340.)))
                    .truncate()
                    .child(format!("Resume {name}")),
            )
            .on_click(cx.listener(move |library, _, window, cx| {
                library.launch(id, app_id, name.clone(), window, cx);
            }));
        let quit = self.confirm_button(Action::Quit(app_id), &page.scroll, window, cx);
        row()
            .gap_3()
            .child(page.scroll.reveal("reveal-resume", resume, window, cx))
            .child(quit)
    }

    fn stream_controls(
        &self,
        id: HostId,
        app: &str,
        phase: Phase,
        settings: &StreamSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let badge = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(44.))
            .rounded_lg()
            .text_color(rgb(phase.color()))
            .bg(rgb(SURFACE_RAISED));
        let badge = match phase {
            Phase::Live => badge.child(icon("monitor").size_5()),
            Phase::Starting | Phase::Closing => {
                badge.child(Indicator::new().color(rgb(phase.color()).into()))
            }
        };
        let mut panel = row().w_full().gap_4().child(badge).child(
            stack()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(label("APP"))
                .child(title(app.to_owned()).w_full().truncate()),
        );
        if phase.has_controls() {
            panel = panel.child(
                row()
                    .flex_none()
                    .child(
                        button(("show-stream", id.0 as usize))
                            .primary()
                            .icon(icon("maximize"))
                            .h(px(38.))
                            .label("Show stream")
                            .tooltip(if self.settings.separate_windows {
                                "Bring the player window to the front"
                            } else {
                                "Select this computer in Streams"
                            })
                            .on_click(cx.listener(move |library, _, window, cx| {
                                library.show_player(id, window, cx)
                            })),
                    )
                    .child(
                        button(("close-stream", id.0 as usize))
                            .outline()
                            .h(px(38.))
                            .label("Disconnect")
                            .tooltip(players::disconnect_effect(settings))
                            .on_click(
                                cx.listener(move |library, _, _, cx| library.close_player(id, cx)),
                            ),
                    ),
            );
        }
        stack()
            .w_full()
            .p_8()
            .gap_4()
            .child(GroupBox::new().id("current-stream").fill().child(panel))
            .when(self.selected().is_some_and(|h| h.sunshine), |s| {
                s.child(row().child(self.monitors_button(cx)))
            })
            .child(muted(if !phase.has_controls() {
                "Waiting for the stream to close…"
            } else if self.settings.separate_windows {
                "With multiple streams, keyboard, mouse and controllers follow the focused window. Local previews ignore input."
            } else {
                "Select a tile in Streams to send it keyboard, mouse and controller input. Local previews ignore input."
            }))
    }

    /// Why the library of a computer cannot be opened and what helps.
    fn closed_library(
        &self,
        body: gpui::Div,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let host = page.host;
        let id = host.id;
        let (heading, explanation) = match page.view {
            HostView::Offline if self.is_checking(host) => (
                "Checking connection…",
                "Looking for this computer on the network.",
            ),
            HostView::Offline => (
                "Computer offline",
                "Check that the host is awake and its streaming service is running.",
            ),
            HostView::InUse => (
                "Session in progress",
                "Pairing will be available when the current session ends.",
            ),
            HostView::Pair if self.manager.refused_pairing(host) => (
                "Pair this computer again",
                "It no longer accepts the pairing saved here. Marslight will show a new four-digit PIN to enter on the host computer.",
            ),
            _ => (
                "Pair to unlock your library",
                "Marslight will show a four-digit PIN. Enter it on the host computer to access your apps and games.",
            ),
        };
        let mut section = stack()
            .gap_3()
            .items_start()
            .child(title(heading))
            .child(muted(explanation));
        if page.view == HostView::Pair {
            let pair = button("pair")
                .primary()
                .icon(icon("link"))
                .label("Pair computer")
                .h(px(40.))
                .disabled(self.busy)
                .on_click(cx.listener(|library, _, window, cx| library.start_pairing(window, cx)));
            section = section.child(page.scroll.reveal("reveal-pair", pair, window, cx).mt_2());
        } else if page.view == HostView::Offline && host.mac_address.is_some() {
            let waking = self.watch.is_waking(id);
            let wake = button("wake")
                .primary()
                .icon(icon("power"))
                .label(if waking { "Waking…" } else { "Wake computer" })
                .h(px(40.))
                .loading(waking)
                .disabled(self.busy)
                .on_click(cx.listener(move |library, _, _, cx| library.wake_host(id, cx)));
            section = section.child(page.scroll.reveal("reveal-wake", wake, window, cx).mt_2());
        }
        let body = body.child(section);
        // The apps of the last visit stay in sight.
        if page.view == HostView::Offline && !self.apps.is_empty() {
            return body.child(self.app_grid(page, window, cx));
        }
        body
    }

    /// Check, unpair and forget at the end of the page.
    fn connection_row(
        &self,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let host = page.host;
        let checking = self.watch.is_checking(host.id);
        let check = button("test")
            .ghost()
            .icon(icon("signal"))
            .label("Check connection")
            .loading(checking)
            .disabled(self.busy)
            .on_click(cx.listener(|library, _, _, cx| library.probe_selected(cx)));
        let mut tools = row()
            .pt_4()
            .mt_2()
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(page.scroll.reveal("reveal-test", check, window, cx))
            .child(div().flex_1());
        // Sunshine offers clients no way to do this.
        if host.paired && !host.sunshine && page.view != HostView::Offline {
            tools = tools.child(self.confirm_button(Action::Unpair, &page.scroll, window, cx));
        }
        tools.child(self.confirm_button(Action::Forget, &page.scroll, window, cx))
    }
}

/// A name that is too long is cut short, so it comes last.
fn leaving_text(app: LeftApp<'_>) -> String {
    let state = if app.starting {
        "Quits as soon as it has started"
    } else {
        "Quitting"
    };
    format!("{state} · {}", app.name)
}

/// Takes the place of the buttons for a running app, and their height.
fn leaving_app(app: LeftApp<'_>) -> impl IntoElement {
    row()
        .w_full()
        .h(px(38.))
        .gap_3()
        .child(Indicator::new().color(rgb(WARNING).into()))
        .child(muted(leaving_text(app)).flex_1().min_w_0().truncate())
}

pub(super) fn stream_alert(stream: StreamView<'_>) -> Option<Alert> {
    let alert = match stream {
        StreamView::Full => Alert::new(
            "stream-limit",
            "Select an active computer in the sidebar and disconnect its stream to start another.",
        )
        .title(format!("All {LIMIT} streams are in use")),
        StreamView::Unavailable => {
            Alert::new("missing-player", "Streaming is unavailable in this build.")
        }
        StreamView::Open(..) | StreamView::Quitting(_) | StreamView::Available => return None,
    };
    Some(alert.icon(icon("info")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUITTING: LeftApp<'_> = LeftApp {
        name: "Desktop",
        host: "Tower",
        starting: false,
    };

    #[test]
    fn a_computer_whose_app_quits_is_not_ready_for_another_stream() {
        for used in [0, LIMIT] {
            let view = StreamView::resolve(true, used, None, Some(QUITTING));
            assert!(matches!(view, StreamView::Quitting(QUITTING)));
        }
        // Until the computer has answered the launch, it can be joined again.
        let starting = LeftApp {
            starting: true,
            ..QUITTING
        };
        let view = StreamView::resolve(true, 0, None, Some(starting));
        assert!(view.can_start(AppState::Launch, false));
    }

    #[test]
    fn a_long_name_does_not_hide_what_happens_to_the_app() {
        for starting in [false, true] {
            let app = LeftApp {
                starting,
                ..QUITTING
            };
            let text = leaving_text(app);
            assert!(text.starts_with("Quit") && text.ends_with(app.name));
        }
    }

    #[test]
    fn own_player_wins_over_the_limit_and_the_hosts_last_known_state() {
        for phase in [Phase::Starting, Phase::Live, Phase::Closing] {
            let view = StreamView::resolve(true, LIMIT, Some((phase, "Desktop")), Some(QUITTING));
            assert!(matches!(view, StreamView::Open(shown, "Desktop") if shown == phase));
            for app in [AppState::Launch, AppState::Running] {
                assert!(!view.can_start(app, false));
            }
        }
    }

    #[test]
    fn the_fourth_session_is_allowed_and_a_fifth_cannot_launch_or_resume() {
        assert_eq!(LIMIT, 4);
        for app in [AppState::Launch, AppState::Running] {
            let last = StreamView::resolve(true, LIMIT - 1, None, None);
            assert!(last.can_start(app, false));
            assert!(!last.can_start(app, true));
            for used in [LIMIT, LIMIT + 1] {
                let full = StreamView::resolve(true, used, None, None);
                assert!(matches!(full, StreamView::Full));
                assert!(!full.can_start(app, false));
            }
        }
        assert!(!StreamView::resolve(true, 0, None, None).can_start(AppState::Blocked, false));
        let unavailable = StreamView::resolve(false, 0, None, None);
        assert!(matches!(unavailable, StreamView::Unavailable));
        assert!(!unavailable.can_start(AppState::Launch, false));
        assert!(!unavailable.can_start(AppState::Running, false));
    }

    #[test]
    fn a_tile_gives_a_reason_exactly_when_it_cannot_start() {
        let views = [
            StreamView::resolve(true, 0, None, None),
            StreamView::resolve(true, LIMIT, None, None),
            StreamView::resolve(false, 0, None, None),
            StreamView::resolve(true, 1, Some((Phase::Live, "Desktop")), None),
            StreamView::resolve(true, 0, None, Some(QUITTING)),
        ];
        for view in views {
            for app in [
                AppState::Launch,
                AppState::Running,
                AppState::Offline,
                AppState::Checking,
                AppState::Blocked,
            ] {
                for running in [None, Some("Portal 2")] {
                    assert_eq!(
                        view.obstacle(app, running).is_none(),
                        view.can_start(app, false)
                    );
                }
            }
        }
        let available = StreamView::resolve(true, 0, None, None);
        assert_eq!(
            available
                .obstacle(AppState::Blocked, Some("Portal 2"))
                .unwrap(),
            "Portal 2 is running. Quit it to start another app."
        );
        // An app missing from the library belongs to someone else's session.
        let unknown = available.obstacle(AppState::Blocked, None).unwrap();
        assert!(unknown.starts_with("Another session is active."));
        // Quitting the app would not free a stream slot.
        let full = StreamView::resolve(true, LIMIT, None, None);
        let reason = full.obstacle(AppState::Blocked, Some("Portal 2")).unwrap();
        assert!(reason.contains("streams are in use"));
    }

    #[test]
    fn offline_and_unpaired_hosts_cannot_launch() {
        use HostAvailability::*;
        assert_eq!(HostView::for_status(Online, false), HostView::Pair);
        assert_eq!(HostView::for_status(Busy, false), HostView::InUse);
        for paired in [true, false] {
            assert_eq!(HostView::for_status(Offline, paired), HostView::Offline);
        }
        assert_eq!(HostView::for_status(Online, true), HostView::Apps);
        assert_eq!(HostView::for_status(Busy, true), HostView::Apps);
    }
}
