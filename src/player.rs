//! One stream on screen: the picture, the controls above it and everything
//! that lies over it.

mod capture;
mod diagnostics;
mod events;
mod input;
mod notices;
mod picture;
#[cfg(feature = "audio-output")]
mod sound;
mod toolbar;
mod typing;

use input::{CaptureWish, PlayerShortcuts, StreamMouse};

use crate::{
    assets,
    fullscreen::FullscreenState,
    library::Library,
    own_thread, players, scene_images, supported,
    theme::{BACKGROUND, TEXT},
};
use gpui::{App, Context, FocusHandle, Image, Render, Window, div, prelude::*, px, rgb, size};
use marslight::{
    backend::{HostManager, MoonlightApp, RemoteInputSecrets},
    cli::StreamTarget,
    discovery::Host,
    native_runtime::NativeStreamRuntime,
    protocol::StreamSettings,
};
use std::sync::Arc;

/// One stream, drawn as a tile in the board of the library or in a window of
/// its own.
pub(super) struct Player {
    library: gpui::WeakEntity<Library>,
    host: Host,
    window: gpui::AnyWindowHandle,
    /// Its place in the board. A window of its own has none.
    tile: Option<players::Tile>,
    input_eligible: bool,
    visible: bool,
    window_active: bool,
    can_rearrange: bool,
    closing: bool,
    solo: bool,
    #[cfg(feature = "audio-output")]
    sound: sound::ScreenSound,
    shortcuts: PlayerShortcuts,
    /// Where the key is that `key_down` or `key_up` gets next. Both only know
    /// its name, which depends on the layout and on Ctrl.
    key_position: Option<u32>,
    fullscreen: FullscreenState,
    stream_mouse: StreamMouse,
    /// The user has turned to the stream, which may not have started yet.
    stream_active: bool,
    /// The stream is active, and the host accepts what it sends.
    has_input: bool,
    logo: Arc<Image>,
    settings: StreamSettings,
    notice: Option<String>,
    #[cfg(feature = "audio-output")]
    audio_notice: Option<String>,
    notices: notices::PlayerNotices,
    focus: FocusHandle,
    native_stream: Option<NativeStreamRuntime>,
    /// The host has accepted the stream, so input can go there.
    connected: bool,
    keep_awake: Option<marslight::platform::KeepAwakeGuard>,
    system_keyboard_capture: Option<marslight::platform::SystemKeyboardCapture>,
    held_keys: marslight::keymap::HeldKeys,
    #[cfg(all(test, target_os = "linux"))]
    held_before: Vec<marslight::keymap::HostKey>,
    typing: typing::Typing,
    /// The last picture came as HDR10 and was converted for this window.
    tone_mapped: bool,
    native_connection_status: Option<i32>,
    diagnostics: diagnostics::Diagnostics,
    native_bitrate_recommendation: Option<marslight::streaming::BitrateRecommendation>,
    show_native_stats: bool,
    hide_local_cursor: bool,
    pointer_capture: Option<marslight::platform::PointerCapture>,
    capture_wish: CaptureWish,
    fullscreen_capture: capture::FullscreenCapture,
    scene_images: scene_images::SceneImages,
    last_presented_frame: Option<i32>,
}

impl Player {
    pub(super) fn new(
        target: StreamTarget,
        library: gpui::WeakEntity<Library>,
        manager: HostManager,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = supported::supported_settings(target.settings);
        let mut player = Self {
            library,
            host: target.host,
            window: window.window_handle(),
            tile: None,
            input_eligible: settings.separate_windows,
            visible: true,
            window_active: false,
            can_rearrange: false,
            closing: false,
            solo: false,
            #[cfg(feature = "audio-output")]
            sound: sound::ScreenSound::default(),
            stream_mouse: StreamMouse::default(),
            shortcuts: PlayerShortcuts::default(),
            key_position: None,
            fullscreen: FullscreenState::default(),
            stream_active: false,
            has_input: false,
            logo: assets::logo(),
            settings,
            notice: None,
            #[cfg(feature = "audio-output")]
            audio_notice: None,
            notices: Default::default(),
            focus: cx.focus_handle(),
            native_stream: None,
            connected: false,
            keep_awake: settings
                .keep_awake
                .then(|| marslight::platform::KeepAwakeGuard::start_for_window(window, cx)),
            system_keyboard_capture: None,
            held_keys: Default::default(),
            #[cfg(all(test, target_os = "linux"))]
            held_before: Vec::new(),
            typing: Default::default(),
            tone_mapped: false,
            native_connection_status: None,
            diagnostics: diagnostics::Diagnostics::default(),
            native_bitrate_recommendation: None,
            show_native_stats: settings.show_stats,
            hide_local_cursor: false,
            pointer_capture: None,
            capture_wish: CaptureWish::default(),
            fullscreen_capture: Default::default(),
            scene_images: scene_images::SceneImages::default(),
            last_presented_frame: None,
        };
        cx.observe_window_activation(window, |player, window, cx| {
            if !player.in_board() && window.is_window_active() {
                player.report_focus(cx);
            }
            player.update_focus(window, cx);
        })
        .detach();
        cx.capture_physical_keys(window, Self::physical_key)
            .detach();
        if player.in_board() {
            cx.on_focus(&player.focus, window, |player, window, cx| {
                player.report_focus(cx);
                player.update_focus(window, cx);
            })
            .detach();
            cx.on_blur(&player.focus, window, Self::update_focus)
                .detach();
        }
        #[cfg(feature = "audio-output")]
        if settings.separate_windows {
            player.watch_sound_position(window, cx);
        }
        player.focus.focus(window);
        player.start(target.app, manager, cx);
        player
    }

    /// Waits for the current update to end. The library may be in the middle
    /// of one itself, and it may be what closes this player.
    fn tell_library(
        &self,
        cx: &mut App,
        tell: impl FnOnce(&mut Library, &mut Context<Library>) + 'static,
    ) {
        let library = self.library.clone();
        cx.defer(move |cx| {
            let _ = library.update(cx, tell);
        });
    }

    fn report(&self, status: players::Status, cx: &mut Context<Self>) {
        let (id, player) = (self.host.id, cx.entity_id());
        self.tell_library(cx, move |library, cx| {
            library.player_reported(id, player, status, cx);
        });
    }

    fn report_focus(&self, cx: &mut App) {
        let id = self.host.id;
        self.tell_library(cx, move |library, cx| library.player_focused(id, cx));
    }

    pub(super) fn focus(&self, window: &mut Window) {
        self.focus.focus(window);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Whether the stream has the mouse, and whether it has the system shortcuts.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn captures(&self) -> (bool, bool) {
        (
            self.pointer_capture.is_some(),
            self.system_keyboard_capture.is_some(),
        )
    }

    /// What stands in place of the picture, and how many cards lie over it.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn messages(&self) -> (Option<String>, usize) {
        (self.notice.clone(), self.notices.visible(false).count())
    }

    /// Whether text for the host is on its way.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn is_typing(&self) -> bool {
        self.remote_stream()
            .is_some_and(NativeStreamRuntime::is_typing)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn messages_are_read(&self) -> bool {
        self.notices.are_read()
    }

    #[cfg(feature = "audio-output")]
    pub(super) fn is_preview(&self) -> bool {
        self.native_stream
            .as_ref()
            .is_some_and(NativeStreamRuntime::is_loopback)
    }

    pub(super) fn adjustments(&self) -> players::Adjustments {
        players::Adjustments {
            #[cfg(feature = "audio-output")]
            muted: self.sound.muted,
            statistics: self.show_native_stats,
            pointer_hidden: self.hide_local_cursor,
        }
    }

    pub(super) fn adjust(&mut self, adjustments: players::Adjustments) {
        #[cfg(feature = "audio-output")]
        self.set_muted(adjustments.muted);
        self.show_native_stats = adjustments.statistics;
        self.hide_local_cursor = adjustments.pointer_hidden;
    }

    /// Controllers may play in the background only while there is no other
    /// stream they could be meant for.
    pub(super) fn set_solo(&mut self, solo: bool) {
        if self.solo == solo {
            return;
        }
        self.solo = solo;
        if let Some(stream) = &self.native_stream {
            stream.set_gamepad_background_allowed(solo);
        }
    }

    pub(super) fn place(&mut self, tile: players::Tile, can_rearrange: bool) {
        self.tile = Some(tile);
        self.can_rearrange = can_rearrange;
    }

    /// Whether the board sends this player input and shows it.
    pub(super) fn sync_input(
        &mut self,
        selected: bool,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.input_eligible == selected && self.visible == visible {
            return;
        }
        self.input_eligible = selected;
        self.visible = visible;
        if !selected {
            self.update_focus(window, cx);
        }
    }

    /// The pictures that the window of this player still has to let go.
    pub(super) fn take_scene(&mut self) -> scene_images::SceneImages {
        std::mem::take(&mut self.scene_images)
    }

    fn viewport(&self, window: &Window) -> gpui::Size<gpui::Pixels> {
        self.tile.map_or_else(
            || window.viewport_size(),
            |tile| size(px(tile.w), px(tile.h)),
        )
    }

    fn is_fullscreen(&self, window: &Window) -> bool {
        self.tile.map_or_else(
            || self.fullscreen.active(window.is_fullscreen()),
            |tile| tile.fullscreen,
        )
    }

    fn video_region(&self, window: &Window) -> gpui::Bounds<gpui::Pixels> {
        let tile = self.tile.unwrap_or_else(|| {
            let size = window.viewport_size();
            players::Tile {
                w: size.width.into(),
                h: size.height.into(),
                fullscreen: self.is_fullscreen(window),
                ..players::Tile::default()
            }
        });
        tile.video_region(self.frame_size())
    }

    fn local_position(&self, pos: (f32, f32)) -> (f32, f32) {
        self.tile.map_or(pos, |tile| tile.local(pos))
    }

    fn in_board(&self) -> bool {
        !self.settings.separate_windows
    }

    // The library owns the full screen of its window, and with it that of
    // every tile.
    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_board() {
            let _ = self
                .library
                .update(cx, |library, cx| library.toggle_fullscreen(window, cx));
            return;
        }
        self.fullscreen.toggle(window.is_fullscreen());
        cx.notify();
    }

    /// The stream, unless it only shows this computer to itself.
    fn remote_stream(&self) -> Option<&NativeStreamRuntime> {
        self.native_stream
            .as_ref()
            .filter(|stream| !stream.is_loopback())
    }

    /// The same, once the host has connected it. Until then nothing that the
    /// user does gets there.
    fn live_stream(&self) -> Option<&NativeStreamRuntime> {
        self.remote_stream().filter(|_| self.connected)
    }

    fn start(&mut self, app: MoonlightApp, manager: HostManager, cx: &mut Context<Self>) {
        let (app_id, name) = (app.id, app.name.clone());
        let (stream, host) = (cx.entity_id(), self.host.clone());
        let resume = self.host.current_game == Some(app_id);
        let address = self.host.address.clone();
        #[cfg(feature = "audio-output")]
        let volume = manager.config().volume(&address, self.host.uuid.as_deref());
        let settings = self.settings;
        let library = self.library.clone();
        let verb = if resume { "Resuming" } else { "Starting" };
        self.notice = Some(format!("{verb} {name}…"));
        cx.spawn(async move |view, cx| {
            // A launch may take two minutes, and the user can leave earlier.
            let result = own_thread::on_own_thread(move || {
                let preparation = NativeStreamRuntime::prepare(&address, settings);
                let secrets = RemoteInputSecrets::random();
                let result = if resume {
                    manager.resume_stream(&address, app_id, settings, secrets)
                } else {
                    manager.launch_stream(&address, app_id, settings, secrets)
                };
                (preparation, result)
            })
            .await;
            let started = result.as_ref().is_some_and(|(_, launch)| launch.is_ok());
            let watched = view.update(cx, |player, cx| {
                if player.closing {
                    return false;
                }
                let stream = match result {
                    None => Err(format!("Could not start {name}. Restart Marslight.")),
                    Some((_, Err(error))) => {
                        let verb = if resume { "resume" } else { "start" };
                        Err(format!("Could not {verb} {name}. {error}"))
                    }
                    Some((preparation, Ok(launch))) => preparation
                        .and_then(|prepared| prepared.start(&launch))
                        .map_err(|error| format!("Could not open the player. {error}")),
                };
                match stream {
                    Ok(stream) => {
                        stream.set_gamepad_background_allowed(player.solo);
                        player.notice = None;
                        player.native_stream = Some(stream);
                        #[cfg(feature = "audio-output")]
                        player.sync_sound();
                        #[cfg(feature = "audio-output")]
                        player.restore_volume(volume, cx);
                        player.start_native_event_pump(cx);
                    }
                    Err(reason) => player.end_stream(players::StreamEnd::Failed(reason), cx),
                }
                cx.notify();
                true
            });
            if !matches!(watched, Ok(true)) {
                let _ = library.update(cx, |library, cx| {
                    library.launch_answered(stream, &host, &app, started, cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// The controls and below them the picture.
    fn content(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut content = div().flex().flex_col().size_full().bg(rgb(0x000000));
        if !self.is_fullscreen(window) {
            content = content.child(self.toolbar(window, cx));
        }
        content.child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(self.surface(window, cx)),
        )
    }

    /// The desktop can refuse or end a capture at any time.
    fn poll_captures(&mut self, window: &mut Window) {
        let region = self.video_region(window);
        if let Some(capture) = self.pointer_capture.as_mut()
            && let Err(error) = capture.poll(window, Some(region))
        {
            let was_pending = capture.is_pending();
            self.release_mouse_capture();
            if self.capture_wish.refusal_frees_keyboard(was_pending) {
                self.release_system_shortcuts();
            }
            self.capture_hint(&format!("Mouse capture ended. {error}"));
        }
        if let Some(hook) = &self.system_keyboard_capture
            && let Err(error) = hook.poll(window)
        {
            self.release_system_shortcuts();
            marslight::log!("System shortcut capture stopped: {error}");
            self.notice = Some("System shortcuts will stay on this computer.".into());
        }
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self
            .fullscreen
            .request_native_toggle(window.is_fullscreen())
        {
            window.toggle_fullscreen();
        }
        // Showing player controls must also make them reachable. A compositor
        // can keep a relative lock active across a resize without a blur.
        let fullscreen = self.is_fullscreen(window);
        if self.fullscreen.exited(fullscreen) {
            self.release_mouse_capture();
        }
        let new_picture = self.scene_images.begin_scene(window, true);
        self.update_focus(window, cx);
        self.follow_fullscreen(window, cx);
        if let Some(stream) = &self.native_stream {
            if new_picture {
                stream.frame_drawn();
            }
            if self.stream_active {
                self.poll_captures(window);
            }
            self.poll_keep_awake(window);
        }
        div()
            .flex()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .child(self.content(window, cx))
    }
}
