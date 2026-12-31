//! The menus. Each one follows its setting and writes it when the user picks
//! something else.

use super::{
    custom::CustomField,
    options::{self, Choice, Display, Pick, Resolution},
    rows::{CONTROL_WIDTH, setting_row},
};
use crate::library::Library;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, SharedString, Subscription, Window,
    div, prelude::*, px,
};
use gpui_kit::{
    IndexPath,
    dropdown::{Dropdown, DropdownEvent, DropdownState},
};
use marslight::{
    config::Updates,
    protocol::{AudioConfiguration, SoundMix, StreamSettings, VideoCodec},
};

/// A dropdown that follows a setting. The Kit widget keeps its own items and
/// highlighted row, both of which can drift from the setting they stand for.
pub(super) struct Menu<T: Clone + PartialEq + 'static> {
    pub state: Entity<DropdownState<Vec<Choice<T>>>>,
    shown: Vec<Choice<T>>,
    /// Focus rests here while the menu is closed and in its list while open.
    closed: FocusHandle,
}

impl<T: Clone + PartialEq + 'static> Menu<T> {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        let state = cx.new(|cx| DropdownState::new(Vec::new(), None, window, cx));
        let closed = state.focus_handle(cx);
        Self {
            state,
            shown: Vec::new(),
            closed,
        }
    }

    fn sync(&mut self, choices: Vec<Choice<T>>, current: &T, window: &mut Window, cx: &mut App) {
        let row = choices
            .iter()
            .position(|choice| matches!(&choice.pick, Pick::Value(value) if value == current))
            .map(|row| IndexPath::default().row(row));
        let changed = choices != self.shown;
        // Escape closes the menu but leaves the last highlighted row showing.
        // While the menu is open that row is the user's place in the list.
        let open = self.state.focus_handle(cx) != self.closed;
        if !changed && (open || self.state.read(cx).selected_index(cx) == row) {
            return;
        }
        self.state.update(cx, |state, cx| {
            if changed {
                state.set_items(choices.clone(), window, cx);
            }
            state.set_selected_index(row, window, cx);
        });
        self.shown = choices;
    }

    fn focus(&self, window: &mut Window) {
        self.closed.focus(window);
    }

    fn focus_handle(&self) -> &FocusHandle {
        &self.closed
    }
}

pub(super) struct Menus {
    pub(super) resolution: Menu<Resolution>,
    pub(super) frame_rate: Menu<u16>,
    pub(super) bitrate: Menu<u16>,
    pub(super) packet_size: Menu<u16>,
    pub(super) codec: Menu<VideoCodec>,
    pub(super) audio: Menu<AudioConfiguration>,
    pub(super) sound_mix: Menu<SoundMix>,
    pub(super) updates: Menu<Updates>,
    _events: [Subscription; 8],
}

impl Menus {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Library>) -> Self {
        let resolution = Menu::new(window, cx);
        let frame_rate = Menu::new(window, cx);
        let bitrate = Menu::new(window, cx);
        let packet_size = Menu::new(window, cx);
        let codec = Menu::new(window, cx);
        let audio = Menu::new(window, cx);
        let sound_mix = Menu::new(window, cx);
        let updates = Menu::new(window, cx);
        let _events = [
            on_pick(
                &resolution,
                Some(CustomField::Resolution),
                |settings, (width, height)| {
                    settings.width = width;
                    settings.height = height;
                },
                window,
                cx,
            ),
            on_pick(
                &frame_rate,
                Some(CustomField::FrameRate),
                |settings, fps| settings.fps = fps,
                window,
                cx,
            ),
            on_pick(
                &bitrate,
                Some(CustomField::Bitrate),
                |settings, rate| {
                    settings.bitrate_mbps = rate;
                    settings.auto_adjust_bitrate = false;
                },
                window,
                cx,
            ),
            on_pick(
                &packet_size,
                None,
                |settings, bytes| settings.packet_size = bytes,
                window,
                cx,
            ),
            on_pick(
                &codec,
                None,
                |settings, codec| settings.codec = codec,
                window,
                cx,
            ),
            on_pick(
                &audio,
                None,
                |settings, audio| settings.audio = audio,
                window,
                cx,
            ),
            on_pick(
                &sound_mix,
                None,
                |settings, mix| settings.sound_mix = mix,
                window,
                cx,
            ),
            // The only one that has nothing to do with streams.
            cx.subscribe(
                &updates.state,
                |library, _, event: &DropdownEvent<Vec<Choice<Updates>>>, cx| {
                    if let DropdownEvent::Confirm(Some(Pick::Value(choice))) = event {
                        library.choose_updates(*choice, cx);
                    }
                },
            ),
        ];
        Self {
            resolution,
            frame_rate,
            bitrate,
            packet_size,
            codec,
            audio,
            sound_mix,
            updates,
            _events,
        }
    }

    pub(super) fn sync(
        &mut self,
        settings: &StreamSettings,
        updates: Updates,
        display: Display,
        window: &mut Window,
        cx: &mut App,
    ) {
        let size = (settings.width, settings.height);
        let sizes = options::resolutions(size, display.resolution);
        self.resolution.sync(sizes, &size, window, cx);
        let rates = options::frame_rates(settings.fps, display.frame_rate);
        self.frame_rate.sync(rates, &settings.fps, window, cx);
        let rates = options::bitrates(settings.bitrate_mbps);
        self.bitrate.sync(rates, &settings.bitrate_mbps, window, cx);
        let sizes = options::packet_sizes(settings.packet_size);
        self.packet_size
            .sync(sizes, &settings.packet_size, window, cx);
        self.codec
            .sync(options::codecs(), &settings.codec, window, cx);
        self.audio
            .sync(options::audio_formats(), &settings.audio, window, cx);
        self.sound_mix
            .sync(options::sound_mixes(), &settings.sound_mix, window, cx);
        self.updates.sync(options::updates(), &updates, window, cx);
    }

    pub(super) fn focus(&self, field: CustomField, window: &mut Window) {
        match field {
            CustomField::Resolution => self.resolution.focus(window),
            CustomField::FrameRate => self.frame_rate.focus(window),
            CustomField::Bitrate => self.bitrate.focus(window),
        }
    }
}

fn on_pick<T: Clone + PartialEq + 'static>(
    menu: &Menu<T>,
    field: Option<CustomField>,
    set: fn(&mut StreamSettings, T),
    window: &mut Window,
    cx: &mut Context<Library>,
) -> Subscription {
    cx.subscribe_in(
        &menu.state,
        window,
        move |library, _, event: &DropdownEvent<Vec<Choice<T>>>, window, cx| {
            match event {
                DropdownEvent::Confirm(Some(Pick::Value(value))) => {
                    let mut settings = library.settings;
                    set(&mut settings, value.clone());
                    library.apply_settings(settings);
                    if library.preferences.custom == field {
                        library.preferences.custom = None;
                    }
                }
                DropdownEvent::Confirm(Some(Pick::Custom)) => {
                    if let Some(field) = field {
                        library.edit_custom(field, window, cx);
                    }
                }
                DropdownEvent::Confirm(None) => {}
            }
            cx.notify();
        },
    )
}

impl Library {
    pub(super) fn choice<T: Clone + PartialEq + 'static>(
        &self,
        label: &'static str,
        hint: impl Into<SharedString>,
        menu: &Menu<T>,
        enabled: bool,
    ) -> AnyElement {
        setting_row(
            label,
            hint,
            enabled,
            div().w(px(CONTROL_WIDTH)).h(px(32.)).child(
                Dropdown::new(&menu.state)
                    .disabled(!enabled)
                    .w_full()
                    .menu_width(px(CONTROL_WIDTH))
                    .when(!enabled, |menu| menu.opacity(0.7)),
            ),
        )
        // Kit opens a menu with Enter or an arrow key. Space works too in
        // every desktop toolkit.
        .on_key_down(|event, window, cx| {
            let key = &event.keystroke;
            if key.key == "space" && !key.modifiers.modified() {
                cx.stop_propagation();
                if !event.is_held {
                    window.defer(cx, |window, cx| {
                        let enter = gpui::Keystroke::parse("enter").expect("a valid key name");
                        window.dispatch_keystroke(enter, cx);
                    });
                }
            }
        })
        .child(self.preferences.scroll.follow(menu.focus_handle()))
        .into_any_element()
    }
}
