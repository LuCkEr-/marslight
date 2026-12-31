//! The main window. This is its state and the frame around its pages, which
//! are the child modules. The board of streams takes the whole window instead
//! and belongs to `players`.

mod actions;
mod apps;
mod covers;
mod host_page;
mod host_watch;
mod hosts;
mod latency;
mod launch;
mod monitors;
mod navigation;
mod notice;
mod preferences;
mod setup;
mod sidebar;
mod startup;
mod updates;
mod window_placement;
#[cfg(all(test, target_os = "linux"))]
mod window_tests;

use actions::Action;
use latency::History;
pub(super) use launch::Startup;
pub(super) use window_placement::window_options;

use crate::{
    assets,
    fullscreen::FullscreenState,
    page_scroll::PageScroll,
    players::Players,
    scene_images, supported,
    theme::{BACKGROUND, TEXT},
};
use gpui::{
    Context, Entity, FocusHandle, Image, ImageFormat, Render, Subscription, Window, div, img,
    prelude::*, px, rgb,
};
use gpui_kit::input::{InputEvent as KitInputEvent, InputState};
use marslight::{
    backend::{HostManager, MoonlightApp, PairingAttempt},
    config::AppConfig,
    discovery::{Host, HostId},
    protocol::StreamSettings,
};
use std::{collections::HashMap, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Library,
    Monitors,
    Preferences,
    Add,
    Pairing,
    Streams,
}

/// The main window: the computers and their apps, the preferences, and the
/// board of streams that play in it.
pub(super) struct Library {
    pub(super) players: Players,
    pub(super) closing: bool,
    pub(super) fullscreen: FullscreenState,
    startup_error: Option<startup::StartupError>,
    landscape: Arc<Image>,
    list_view: bool,
    pub(super) manager: HostManager,
    hosts: Vec<Host>,
    watch: host_watch::HostWatch,
    pub(super) selected_host: Option<HostId>,
    logo: Arc<Image>,
    pub(super) page: Page,
    preferences: preferences::State,
    navigation: navigation::State,
    placement: window_placement::PlacementWatch,
    updates: updates::State,
    pub(super) busy: bool,
    scanning: bool,
    cancel_pair: Option<Arc<PairingAttempt>>,
    confirm: Option<Action>,
    generation: u64,
    pub(super) settings: StreamSettings,
    apps: Vec<MoonlightApp>,
    app_assets: HashMap<u32, Arc<gpui::RenderImage>>,
    /// The display scale the covers were made for.
    cover_scale: f32,
    apps_host: Option<HostId>,
    apps_error: Option<String>,
    apps_loading: bool,
    latency_history: HashMap<HostId, History>,
    pub(super) notice: Option<String>,
    pub(super) focus: FocusHandle,
    /// The control in the sidebar that opened the page over the library.
    came_from: Option<FocusHandle>,
    /// Where the library of a computer was left.
    library_page: (Option<HostId>, PageScroll),
    pair_address: String,
    pair_pin: String,
    pair_address_input: Entity<InputState>,
    _pair_address_events: Subscription,
    pub(super) scene_images: scene_images::SceneImages,
}

impl Library {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (manager, startup_error) = match startup::load(AppConfig::default_path()) {
            Ok(manager) => (manager, None),
            Err(error) => (HostManager::new(AppConfig::default()), Some(error)),
        };
        let config = manager.config();
        let settings = supported::supported_settings(config.stream);
        let hosts = manager.stored_hosts();
        let selected_host = config
            .last_host
            .as_deref()
            .and_then(|address| manager.saved_id(address))
            .filter(|id| hosts.iter().any(|host| host.id == *id))
            .or_else(|| hosts.first().map(|host| host.id));
        let pair_address_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("192.168.1.50 or gaming-pc.local"));
        let _pair_address_events = cx.subscribe(
            &pair_address_input,
            |library, input, event: &KitInputEvent, cx| match event {
                KitInputEvent::PressEnter { .. } => library.add_host(cx),
                KitInputEvent::Change => {
                    library.pair_address = input.read(cx).value().to_string();
                    cx.notify();
                }
                _ => {}
            },
        );
        let mut library = Self {
            players: Default::default(),
            closing: false,
            fullscreen: FullscreenState::default(),
            startup_error,
            landscape: Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!(concat!(env!("OUT_DIR"), "/horizon.png")).to_vec(),
            )),
            list_view: false,
            manager,
            selected_host,
            hosts,
            watch: Default::default(),
            logo: assets::logo(),
            page: Page::Library,
            preferences: preferences::State::new(window, cx),
            navigation: navigation::State::new(cx),
            placement: Default::default(),
            updates: updates::State::new(),
            scanning: false,
            busy: false,
            cancel_pair: None,
            confirm: None,
            generation: 0,
            settings,
            apps: Vec::new(),
            app_assets: HashMap::new(),
            cover_scale: window.scale_factor(),
            apps_host: None,
            apps_error: None,
            apps_loading: false,
            latency_history: HashMap::new(),
            notice: None,
            focus: cx.focus_handle(),
            came_from: None,
            library_page: Default::default(),
            pair_address: String::new(),
            pair_pin: String::new(),
            pair_address_input,
            _pair_address_events,
            scene_images: scene_images::SceneImages::default(),
        };
        // Without a focused element GPUI finds no key bindings, and Tab
        // would do nothing until the first click.
        library.focus.focus(window);
        // The same happens when the focused control leaves the page.
        cx.on_focus_lost(window, |library, window, cx| {
            library.recover_focus(window, cx);
        })
        .detach();
        #[cfg(feature = "gamepad-input")]
        cx.observe_window_activation(window, |library, window, cx| {
            library.follow_controller(window, cx);
        })
        .detach();
        if library.startup_error.is_none() {
            library.start_background_work(window, cx);
        }
        library
    }

    /// Starts what needs a readable profile: everything that saves to it or
    /// asks its computers.
    fn start_background_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_library_close(window, cx);
        self.watch_placement(window, cx);
        cx.observe_window_bounds(window, Self::fit_covers).detach();
        self.start_latency_poll(cx);
        self.start_host_poll(window, cx);
        self.start_updates(cx);
        // Streams in windows of their own play on while someone turns to the
        // library.
        cx.observe_window_activation(window, |library, window, cx| {
            library.catch_up(window, cx);
        })
        .detach();
        // The library of the last visit is there before any answer.
        if let Some(id) = self.selected_host {
            self.refresh_apps(id, covers::COVER_LIFETIME, cx);
        }
    }

    /// Kit buttons take no focus from the mouse. Clear the ring from wherever
    /// it was, but let someone who uses the keyboard go on from here.
    fn clicked_away(&self, event: &gpui::ClickEvent, window: &mut Window) {
        if matches!(event, gpui::ClickEvent::Mouse(_)) {
            self.focus.focus(window);
        }
    }

    fn selected(&self) -> Option<&Host> {
        self.selected_host
            .and_then(|id| self.hosts.iter().find(|host| host.id == id))
    }

    /// The board takes the window, and with it goes a question that was open.
    pub(super) fn turn_to_streams(&mut self) {
        self.page = Page::Streams;
        self.confirm = None;
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let leaving_monitors = self.page == Page::Monitors;
        let cancellation = self.cancel_pair.is_some();
        if let Some(cancel) = &self.cancel_pair {
            if !cancel.cancel() {
                self.notice = Some("The host approved pairing. Finishing the connection…".into());
                cx.notify();
                return;
            }
            self.cancel_pair = None;
            self.pair_pin.clear();
            self.busy = false;
        } else if self.busy {
            return;
        }
        self.watch.cancel_add();
        if let Some(error) = &mut self.startup_error {
            error.keep();
        }
        // A question in the library returns the keyboard by itself.
        if self.page != Page::Library {
            self.came_from
                .take()
                .unwrap_or_else(|| self.focus.clone())
                .focus(window);
        }
        self.page = Page::Library;
        self.confirm = None;
        self.notice = cancellation.then(|| {
            "Pairing cancelled. Dismiss any pending request on the host before retrying.".into()
        });
        if leaving_monitors
            && self
                .selected_host
                .is_some_and(|id| self.players.get(id).is_none())
        {
            self.refresh_after_stream(cx);
        }
        self.catch_up(window, cx);
        cx.notify();
    }

    /// The landscape at the top of a page with the heading over it.
    fn banner(&self, height: f32, heading: gpui::Div) -> impl IntoElement {
        div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .child(
                img(self.landscape.clone())
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover),
            )
            .child(heading.size_full().justify_center().px_8())
    }
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self
            .fullscreen
            .request_native_toggle(window.is_fullscreen())
        {
            window.toggle_fullscreen();
        }
        self.scene_images.begin_scene(window, false);
        #[cfg(feature = "audio-output")]
        if self.players.len() > 0 {
            self.sync_screen_audio(self.grid_size(window), cx);
        }
        self.sync_board_input(window, cx);
        self.players.follow_f11(self.settings.f11_fullscreen, cx);
        #[cfg(feature = "gamepad-input")]
        self.follow_controller(window, cx);
        self.track_focus_side(window, cx);
        self.return_to_app(window, cx);
        if self.page == Page::Streams {
            return div().flex().size_full().child(self.board(window, cx));
        }
        let root = div()
            .flex()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT));
        if let Some(error) = &self.startup_error {
            return root.child(self.startup_page(error, window, cx));
        }
        let body = match self.page {
            Page::Library => self.host_page(window, cx),
            Page::Monitors => self.monitors_panel(cx).into_any_element(),
            Page::Add | Page::Pairing => self.setup(cx).into_any_element(),
            Page::Preferences => self.settings_panel(window, cx).into_any_element(),
            Page::Streams => unreachable!("the board has the window to itself"),
        };
        let mut main = div()
            .track_focus(&self.navigation.page)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden();
        if let Some(message) = self.leaving() {
            main = main.child(Self::leaving_bar(message));
        }
        if let Some(message) = &self.notice {
            main = main.child(self.notice_bar(message, cx));
        }
        if let Some(bar) = self.update_bar(cx) {
            main = main.child(bar);
        }
        root.child(self.sidebar(window, cx)).child(
            main.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(body),
            ),
        )
    }
}
