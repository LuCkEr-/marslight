//! All open streams together. The library owns each one until its native worker
//! finishes stopping.
//! A view can be composed into the board or hosted by another GPUI window.
//! Only lifecycle changes cross the weak link back to the library.

mod board;
mod quits;
#[cfg(feature = "audio-output")]
mod sound;

use board::Layout;
pub(super) use board::Tile;
#[cfg(video_player)]
pub(super) use board::TileDrag;
#[cfg(test)]
use board::{HEADER, tiles};
#[cfg(feature = "audio-output")]
pub(super) use sound::SoundMode;
#[cfg(all(video_player, feature = "audio-output"))]
pub(super) use sound::screen_center;

pub(super) use quits::LeftApp;
use quits::Quits;

use crate::{
    library::{Library, Page},
    player::Player,
    theme::{ACCENT, MUTED, WARNING},
};
use gpui::{
    App, Bounds, Context, Entity, TitlebarOptions, Window, WindowBounds, WindowOptions, prelude::*,
    px, size,
};
use gpui_kit::tag::Tag;
use marslight::{
    cli::StreamTarget,
    discovery::{Host, HostId},
    protocol::StreamSettings,
};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub(super) const HAS_PLAYER: bool = cfg!(video_player);
pub(super) const LIMIT: usize = 4;

/// Long enough to read one sentence. Hints leave after this time. So does
/// every message over a full screen picture.
pub(super) const BRIEF: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Starting,
    Live,
    Closing,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Starting => "Connecting",
            Self::Live => "Live",
            Self::Closing => "Disconnecting",
        }
    }

    pub(super) fn color(self) -> u32 {
        match self {
            Self::Starting => WARNING,
            Self::Live => ACCENT,
            Self::Closing => MUTED,
        }
    }

    pub(super) fn tag(self) -> Tag {
        match self {
            Self::Starting => Tag::warning(),
            Self::Live => Tag::success(),
            Self::Closing => Tag::secondary(),
        }
        .child(self.label())
    }

    pub(super) fn subtitle(self, app: &str) -> String {
        format!("{} · {app}", self.label())
    }

    pub(super) fn has_controls(self) -> bool {
        self != Self::Closing
    }
}

/// The place of one stream, taken from its launch until its worker has stopped.
pub(super) struct Slot {
    pub phase: Phase,
    pub app: String,
    host: Host,
    target: StreamTarget,
    /// A preview of this computer, which plays nothing.
    #[cfg(feature = "audio-output")]
    silent: bool,
    view: Option<Entity<Player>>,
    window: Option<gpui::AnyWindowHandle>,
}

impl Slot {
    /// What the stream was opened with. The preferences can have changed since.
    pub(super) fn settings(&self) -> &StreamSettings {
        &self.target.settings
    }
}

/// How a stream came to its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StreamEnd {
    /// The user left it.
    Disconnect,
    /// The user left before the computer had answered the launch.
    Abandoned,
    /// The host closed the app or the session, which is not an error.
    HostEnded,
    Failed(String),
}

impl StreamEnd {
    pub(super) fn failure(&self) -> Option<&str> {
        match self {
            Self::Failed(message) => Some(message),
            _ => None,
        }
    }

    pub(super) fn log_text(&self) -> &str {
        match self {
            Self::Disconnect | Self::Abandoned => "disconnected on this computer",
            Self::HostEnded => "the host ended the stream",
            Self::Failed(message) => message,
        }
    }

    /// The same end while there was no connection yet.
    pub(super) fn before_the_stream(self) -> Self {
        match self {
            Self::Disconnect => Self::Abandoned,
            end => end,
        }
    }
}

/// What the user changed on a running stream. The preferences know nothing
/// about it, so it goes along when the stream is connected again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Adjustments {
    #[cfg(feature = "audio-output")]
    pub(super) muted: bool,
    pub(super) statistics: bool,
    pub(super) pointer_hidden: bool,
}

/// A stream that ended by itself while others keep playing.
struct Failure {
    target: StreamTarget,
    adjustments: Adjustments,
    reason: String,
    /// When the board first showed it to someone.
    seen: Option<Instant>,
}

impl Failure {
    fn message(&self) -> String {
        format!("{} · {}", self.target.host.name, self.reason)
    }
}

/// A notice can have grown since it was given `text`.
fn shows(notice: &Option<String>, text: &str) -> bool {
    notice.as_ref().is_some_and(|notice| notice.contains(text))
}

/// The library decides how streams open. A target that was requested earlier
/// can still hold the previous choice, and its view would never get input.
fn follow_window_mode(target: &mut StreamTarget, library: &StreamSettings) {
    target.settings.separate_windows = library.separate_windows;
}

/// What Disconnect means for the app of a stream with these settings.
pub(super) fn disconnect_effect(settings: &StreamSettings) -> &'static str {
    if settings.quit_host_app {
        "Close this stream and quit the app on the host"
    } else {
        "Close this stream and leave the app running on the host"
    }
}

/// Whether Marslight leaves with its last stream. The user chose that for a
/// normal end. After a failure the window has to say what went wrong, no
/// matter which stream it was. `failed` is also true while an earlier reason
/// is still on screen.
pub(super) fn exits_with_last_stream(
    ended: &StreamSettings,
    failed: bool,
    remaining: usize,
) -> bool {
    ended.exit_after_stream && !failed && remaining == 0
}

/// What the library was doing when a stream ended.
#[derive(Clone, Copy)]
struct Situation {
    closing: bool,
    busy: bool,
    page: Page,
    /// The page of the library would show the computer of that stream.
    selected: bool,
    /// It shows why an earlier stream failed.
    unread: bool,
}

/// What the library does once a stream has ended.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Exit,
    /// Exit once the apps that were left are quit as well.
    Wait,
    /// The window was closing, but it has something to say first.
    KeepOpen,
    Refresh,
    Stay,
}

#[derive(Default)]
pub(super) struct Players {
    items: Vec<Slot>,
    failures: Vec<Failure>,
    /// What went wrong and was said in the notice of the library.
    told: Vec<String>,
    quits: Quits,
    /// The selected stream. It gets the input while its window is active.
    focused: Option<HostId>,
    /// The only one with sound, if the user wants to hear just the selected.
    #[cfg(feature = "audio-output")]
    heard: Option<HostId>,
    zoom: Option<HostId>,
    layout: Layout,
    restore_focus: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Refused {
    Duplicate,
    /// Its last app is being quit, and the request would hit the new stream.
    Quitting,
    Full,
}

impl Players {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// No stream is open, and no app of an earlier one is still to be quit.
    pub fn is_settled(&self) -> bool {
        self.items.is_empty() && self.quits.is_empty()
    }

    /// The computers that stream or still quit the app of an earlier stream.
    pub fn engaged(&self) -> HashSet<HostId> {
        let streams = self.items.iter().map(|slot| slot.host.id);
        streams.chain(self.quits.computers()).collect()
    }

    pub fn get(&self, id: HostId) -> Option<&Slot> {
        self.items.iter().find(|p| p.host.id == id)
    }

    pub fn retain_hosts(&self, hosts: &mut Vec<Host>) {
        for slot in &self.items {
            if !hosts.iter().any(|h| h.id == slot.host.id) {
                hosts.push(slot.host.clone());
            }
        }
    }

    fn reserve(&mut self, target: &StreamTarget) -> Result<(), Refused> {
        let id = target.host.id;
        if self.get(id).is_some() {
            return Err(Refused::Duplicate);
        }
        if self.left_app(id).is_some_and(|app| !app.starting) {
            return Err(Refused::Quitting);
        }
        if self.len() >= LIMIT {
            return Err(Refused::Full);
        }
        self.items.push(Slot {
            phase: Phase::Starting,
            app: target.app.name.clone(),
            host: target.host.clone(),
            target: target.clone(),
            #[cfg(feature = "audio-output")]
            silent: false,
            view: None,
            window: None,
        });
        self.take_failure(id);
        self.quits.stream_opened(id);
        self.focused = Some(id);
        self.zoom = None;
        Ok(())
    }

    fn live(&mut self, id: HostId) {
        if let Some(p) = self.items.iter_mut().find(|p| p.host.id == id)
            && p.phase == Phase::Starting
        {
            p.phase = Phase::Live;
        }
    }

    fn close(&mut self, id: HostId) {
        if let Some(p) = self.items.iter_mut().find(|p| p.host.id == id) {
            p.phase = Phase::Closing;
        }
    }

    fn remove(&mut self, id: HostId) -> Option<Slot> {
        let index = self.items.iter().position(|p| p.host.id == id)?;
        let slot = self.items.remove(index);
        if self.focused == Some(id) {
            self.focused = self
                .items
                .get(index)
                .or_else(|| self.items.last())
                .map(|p| p.host.id);
            self.restore_focus = true;
        }
        if self.zoom == Some(id) || self.len() < 2 {
            self.zoom = None;
        }
        Some(slot)
    }

    fn fail(&mut self, target: StreamTarget, adjustments: Adjustments, reason: String) {
        self.take_failure(target.host.id);
        self.failures.push(Failure {
            target,
            adjustments,
            reason,
            seen: None,
        });
    }

    /// Call while someone looks at the board. Returns whether there is a
    /// reason that was not on screen before.
    fn failures_seen(&mut self, now: Instant) -> bool {
        let mut new = false;
        for failure in &mut self.failures {
            new |= failure.seen.is_none();
            failure.seen.get_or_insert(now);
        }
        new
    }

    /// Full screen shows each one briefly. It is still there afterwards.
    fn failures(&self, fullscreen: bool, now: Instant) -> impl Iterator<Item = &Failure> {
        self.failures.iter().filter(move |failure| {
            !fullscreen
                || failure
                    .seen
                    .is_none_or(|seen| now.duration_since(seen) < BRIEF)
        })
    }

    /// Bring back a failed stream in its old settings. The host may still
    /// run the app or may have restarted, so let it decide which applies.
    /// The reason stays on the board until a slot is really taken.
    fn retry(&self, id: HostId) -> Option<(StreamTarget, Adjustments)> {
        let failure = self.failures.iter().find(|f| f.target.host.id == id)?;
        let mut target = failure.target.clone();
        target.host.current_game = None;
        Some((target, failure.adjustments))
    }

    fn take_failure(&mut self, id: HostId) -> Option<Failure> {
        let index = self
            .failures
            .iter()
            .position(|failure| failure.target.host.id == id)?;
        Some(self.failures.remove(index))
    }

    /// Decides what follows the end of a stream that has left its slot.
    fn after(&self, ended: &StreamSettings, failed: bool, library: Situation) -> Next {
        let last = self.len() == 0;
        if library.closing {
            return self.after_closing(library);
        }
        // The board has nothing left to show.
        let returning = last && library.page == Page::Streams;
        // Work that began in the library meanwhile goes on.
        if library.busy || !returning && library.page != Page::Library {
            return Next::Stay;
        }
        let unread = library.unread || !self.failures.is_empty();
        if exits_with_last_stream(ended, failed || unread, self.len()) {
            if self.is_settled() {
                Next::Exit
            } else {
                Next::Wait
            }
        } else if returning || library.selected {
            Next::Refresh
        } else {
            Next::Stay
        }
    }

    /// Moves every reason that nobody dismissed yet to the notice of a page
    /// without the board. One that it shows already stays in front.
    fn hand_over(&mut self, notice: &mut Option<String>) {
        if self.failures.is_empty() {
            return;
        }
        self.told.retain(|told| shows(notice, told));
        self.told
            .extend(self.failures.drain(..).map(|f| f.message()));
        *notice = Some(self.told.join("\n"));
    }

    /// Whether the notice still says that something went wrong.
    fn tells(&self, notice: &Option<String>) -> bool {
        self.told.iter().any(|told| shows(notice, told))
    }

    /// Unlike most preferences, this one also reaches open streams.
    pub fn follow_f11(&self, changes_fullscreen: bool, cx: &mut App) {
        for view in self.items.iter().filter_map(|slot| slot.view.as_ref()) {
            view.update(cx, |player, _| {
                player.set_f11_fullscreen(changes_fullscreen);
            });
        }
    }

    fn update_input_policy(&self, cx: &mut App) {
        let solo = self.len() == 1;
        for slot in &self.items {
            if let Some(view) = &slot.view {
                view.update(cx, |player, _| player.set_solo(solo));
            }
        }
    }
}

pub(super) enum Status {
    Phase(Phase),
    /// The stream asks for full screen now that it is connected.
    Fullscreen,
    Exited(StreamEnd),
}

impl Library {
    /// `player` tells a stream from an earlier one of the same computer.
    pub(super) fn player_reported(
        &mut self,
        id: HostId,
        player: gpui::EntityId,
        status: Status,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.players.get(id) else {
            return;
        };
        if slot.view.as_ref().is_none_or(|v| v.entity_id() != player) {
            return;
        }
        match status {
            Status::Phase(Phase::Live) => {
                let game = slot.target.app.id;
                #[cfg(feature = "audio-output")]
                if slot.view.as_ref().is_some_and(|v| v.read(cx).is_preview()) {
                    self.players.plays_nothing(id);
                }
                self.players.live(id);
                self.stream_runs(id, game);
                #[cfg(feature = "audio-output")]
                self.sync_window_audio(cx);
            }
            Status::Phase(Phase::Closing) => {
                self.players.close(id);
                #[cfg(feature = "audio-output")]
                self.sync_window_audio(cx);
            }
            Status::Phase(Phase::Starting) => return, // Set synchronously by reserve.
            // Never take the screen from streams already arranged
            // beside it, or from the library.
            Status::Fullscreen => {
                if self.players.len() == 1 && self.page == Page::Streams {
                    self.fullscreen.stream_started();
                }
            }
            Status::Exited(end) => self.player_exited(id, end, cx),
        }
        cx.notify();
    }

    /// The user turned to this stream, in its tile or in its own window.
    pub(super) fn player_focused(&mut self, id: HostId, cx: &mut Context<Self>) {
        let on_screen = self.settings.separate_windows || self.page == Page::Streams;
        if on_screen && self.players.focused != Some(id) && self.players.get(id).is_some() {
            self.players.focused = Some(id);
            #[cfg(feature = "audio-output")]
            self.sync_window_audio(cx);
            cx.notify();
        }
    }

    pub(super) fn close_player(&mut self, id: HostId, cx: &mut Context<Self>) {
        self.players.close(id);
        if let Some(view) = self.players.get(id).and_then(|p| p.view.as_ref()) {
            view.update(cx, |player, cx| player.disconnect(cx));
        }
        cx.notify();
    }

    pub(super) fn open_target(
        &mut self,
        mut target: StreamTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = target.host.id;
        follow_window_mode(&mut target, &self.settings);
        self.stream_opens(id);
        match self.players.reserve(&target) {
            Ok(()) => (),
            Err(Refused::Duplicate) => return self.show_player(id, window, cx),
            Err(Refused::Quitting) => {
                self.notice = self.players.left_app(id).map(LeftApp::obstacle);
                cx.notify();
                return;
            }
            Err(Refused::Full) => {
                self.notice =
                    Some("Four streams are open. Disconnect one to stream from another PC.".into());
                cx.notify();
                return;
            }
        }
        self.notice = None;
        self.stop_updates();
        self.players.update_input_policy(cx);
        let (library, manager) = (cx.weak_entity(), self.manager.clone());
        let slot = self.players.items.last_mut().expect("just reserved");
        if self.settings.separate_windows {
            let title = format!("Marslight — {} / {}", target.host.name, target.app.name);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1120.), px(678.)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.clone().into()),
                    ..Default::default()
                }),
                app_id: Some("com.marslight.client".into()),
                window_min_size: Some(size(px(480.), px(320.))),
                ..Default::default()
            };
            let result = cx.open_window(options, |window, cx| {
                window.set_window_title(&title);
                let view = cx.new(|cx| Player::new(target, library, manager, window, cx));
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    weak.update(cx, |player, cx| player.disconnect(cx)).is_err()
                });
                slot.view = Some(view.clone());
                cx.new(|cx| gpui_kit::Root::new(view.into(), window, cx))
            });
            match result {
                Ok(handle) => slot.window = Some(handle.into()),
                Err(error) => {
                    self.players.remove(id);
                    self.notice = Some(format!("Could not open the player. {error}"));
                }
            }
        } else {
            slot.view = Some(cx.new(|cx| Player::new(target, library, manager, window, cx)));
            self.open_board(window, cx);
        }
        #[cfg(feature = "audio-output")]
        {
            self.sync_screen_audio(self.grid_size(window), cx);
        }
        self.players.update_input_policy(cx);
        cx.notify();
    }

    pub(super) fn reconnect(&mut self, id: HostId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closing
            && let Some((target, adjustments)) = self.players.retry(id)
        {
            self.open_target(target, window, cx);
            // There may have been no room for it.
            if let Some(view) = self.players.get(id).and_then(|slot| slot.view.as_ref()) {
                view.update(cx, |player, _| player.adjust(adjustments));
            }
        }
    }

    fn player_exited(&mut self, id: HostId, end: StreamEnd, cx: &mut Context<Self>) {
        let Some(slot) = self.players.remove(id) else {
            return;
        };
        if let Some(view) = &slot.view
            && self.players.quits.add(view.entity_id(), &slot.target, &end)
        {
            self.quit_left_app(view.entity_id(), cx);
        }
        let adjustments = slot
            .view
            .as_ref()
            .map(|view| view.read(cx).adjustments())
            .unwrap_or_default();
        if let Some(handle) = slot.window {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        } else if let Some(view) = slot.view {
            let scene = view.update(cx, |player, _| player.take_scene());
            self.scene_images.retire_player(scene);
        }
        self.players.update_input_policy(cx);
        #[cfg(feature = "audio-output")]
        self.sync_window_audio(cx);
        let failed = end.failure().is_some();
        let library = self.situation(id);
        let next = self.players.after(&slot.target.settings, failed, library);
        if next == Next::Exit {
            cx.quit();
            return;
        }
        let last = self.players.len() == 0;
        if last {
            if self.page == Page::Streams {
                self.page = Page::Library;
            }
            self.fullscreen.stream_ended();
        }
        if self.closing {
            if next == Next::KeepOpen {
                self.keep_open(cx);
            } else if last {
                // The library is on screen for the rest of the wait.
                self.refresh_after_stream(cx);
            }
            return;
        }
        if let StreamEnd::Failed(reason) = end {
            self.players.fail(slot.target, adjustments, reason);
        }
        if self.page != Page::Streams && (failed || last) {
            self.players.hand_over(&mut self.notice);
        }
        match next {
            Next::Wait => {
                self.players.quits.exit_afterwards();
                self.refresh_after_stream(cx);
            }
            Next::Refresh => self.refresh_after_stream(cx),
            Next::Exit | Next::KeepOpen | Next::Stay => {}
        }
        self.check_after_end(id, cx);
    }

    fn situation(&self, ended: HostId) -> Situation {
        Situation {
            closing: self.closing,
            busy: self.busy,
            page: self.page,
            selected: self.selected_host == Some(ended),
            unread: self.players.tells(&self.notice),
        }
    }

    pub(super) fn watch_library_close(&self, window: &Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            view.update(cx, |library, cx| library.close_window(cx))
                .unwrap_or(true)
        });
    }
}
#[cfg(test)]
pub(super) mod tests;
#[cfg(all(test, target_os = "linux", video_player, feature = "audio-output"))]
mod window_tests;
