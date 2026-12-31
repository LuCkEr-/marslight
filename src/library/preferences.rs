//! The preferences. A change applies at once and is saved with the profile.
//! This is the page around the tabs, and each tab is a child module.

mod about;
mod controls;
mod custom;
mod display;
mod menus;
mod options;
mod rows;
mod session;
mod sound;
mod switches;
mod updates;

use custom::CustomField;
use menus::Menus;
use options::Display;

use super::{Library, Page};
use crate::{
    elements::{button, muted, row, stack, title},
    page_scroll::PageScroll,
    supported::compatible_settings,
    theme::FOCUS,
};
use gpui::{
    ClickEvent, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, Subscription, Window, div,
    prelude::*, px, rgb, transparent_black,
};
use gpui_kit::{
    IconName, Sizable,
    button::ButtonVariants,
    input::{InputEvent as KitInputEvent, InputState},
    tab::{Tab, TabBar},
};
use marslight::protocol::{StreamSettings, default_bitrate_mbps_for_profile};

const TABS: [&str; 5] = ["Display", "Sound", "Controls", "Session", "About"];
const ABOUT: usize = 4;
const COLUMN_WIDTH: f32 = 960.;

/// Everything the Preferences page keeps between frames.
pub(super) struct State {
    tab: usize,
    /// One Tab stop for the whole tab strip. Arrow keys move within it.
    tabs_focus: FocusHandle,
    scroll: PageScroll,
    display: Display,
    menus: Menus,
    /// The setting whose custom value is being typed.
    custom: Option<CustomField>,
    custom_input: Entity<InputState>,
    custom_error: Option<String>,
    confirm_reset: bool,
    copied: bool,
    _custom_events: Subscription,
}

impl State {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Library>) -> Self {
        let custom_input = cx.new(|cx| InputState::new(window, cx));
        let events = cx.subscribe_in(
            &custom_input,
            window,
            |library, _, event: &KitInputEvent, window, cx| match event {
                KitInputEvent::PressEnter { .. } => library.apply_custom(window, cx),
                KitInputEvent::Change => {
                    library.preferences.custom_error = None;
                    cx.notify();
                }
                _ => {}
            },
        );
        Self {
            tab: 0,
            tabs_focus: cx.focus_handle().tab_stop(true),
            scroll: PageScroll::default(),
            display: Display::default(),
            menus: Menus::new(window, cx),
            custom: None,
            custom_input,
            custom_error: None,
            confirm_reset: false,
            copied: false,
            _custom_events: events,
        }
    }

    #[cfg(feature = "gamepad-input")]
    pub(super) fn focus_tabs(&self, window: &mut Window) {
        self.tabs_focus.focus(window);
    }

    /// Whether the section about updates is on this tab.
    pub(super) fn shows_updates(&self) -> bool {
        self.tab == ABOUT
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn page(&self) -> PageScroll {
        self.scroll.clone()
    }

    fn show_tab(&mut self, tab: usize) {
        self.tab = tab;
        self.custom = None;
        self.confirm_reset = false;
        self.scroll.to_top();
    }
}

/// The tab an arrow key moves to, or none for a key the strip does not use.
fn tab_after(active: usize, key: &str) -> Option<usize> {
    let last = TABS.len() - 1;
    match key {
        "left" => Some(active.checked_sub(1).unwrap_or(last)),
        "right" => Some(if active >= last { 0 } else { active + 1 }),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

impl Library {
    pub(crate) fn apply_settings(&mut self, settings: StreamSettings) {
        let previous_settings = self.settings;
        let mut settings = compatible_settings(settings);
        if settings.auto_adjust_bitrate
            && (!previous_settings.auto_adjust_bitrate
                || settings.width != previous_settings.width
                || settings.height != previous_settings.height
                || settings.fps != previous_settings.fps
                || settings.enable_yuv444 != previous_settings.enable_yuv444)
        {
            settings.bitrate_mbps = default_bitrate_mbps_for_profile(
                settings.width,
                settings.height,
                settings.fps,
                settings.enable_yuv444,
            );
        }
        self.settings = settings;
        // Another process may have saved other preferences in the meantime.
        self.manager
            .edit_config(|config| config.stream.adopt_changes(&previous_settings, &settings));
        self.show_save_warning();
    }

    pub(super) fn open_preferences(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clicked_away(event, window);
        self.came_from = window.focused(cx);
        self.page = Page::Preferences;
        self.notice = None;
        self.confirm = None;
        self.preferences.display = Display::of(window);
        self.preferences.custom = None;
        self.preferences.confirm_reset = false;
        if let ClickEvent::Keyboard(_) = event {
            self.preferences.tabs_focus.focus(window);
        }
        cx.notify();
    }

    fn tab_strip(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.preferences.tab;
        let focused = self.preferences.tabs_focus.is_focused(window);
        let tabs = TABS.into_iter().enumerate().map(|(index, name)| {
            // The strip clips its children, so the ring sits inside the tab.
            let label = div()
                .px(px(3.))
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(if focused && index == active {
                    rgb(FOCUS).into()
                } else {
                    transparent_black()
                })
                .child(name);
            let tab = Tab::empty().child(label);
            if index == active {
                tab.track_focus(&self.preferences.tabs_focus)
            } else {
                tab
            }
        });
        // Grow into the header. A full width would ignore the header's limit and
        // run to the edge of a wide window.
        div()
            .flex()
            .on_key_down(cx.listener(|library, event: &KeyDownEvent, window, cx| {
                if library.preferences.tabs_focus.is_focused(window)
                    && let Some(tab) = tab_after(library.preferences.tab, &event.keystroke.key)
                {
                    library.preferences.show_tab(tab);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .child(
                TabBar::new("preference-tabs")
                    .underline()
                    .large()
                    .flex_1()
                    .selected_index(active)
                    .children(tabs)
                    .on_click(cx.listener(|library, index: &usize, window, cx| {
                        library.preferences.show_tab(*index);
                        if !library.preferences.tabs_focus.is_focused(window) {
                            library.focus.focus(window);
                        }
                        cx.notify();
                    })),
            )
    }

    pub(super) fn settings_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let display = self.preferences.display;
        let updates = self.update_choice();
        self.preferences
            .menus
            .sync(&self.settings, updates, display, window, cx);
        let active = self.preferences.tab;
        let subtitle = match active {
            1 if cfg!(feature = "audio-output") => {
                "The sound of several streams changes immediately. Other settings apply to your next stream."
            }
            2 => "The F11 setting applies immediately. Other settings apply to your next stream.",
            ABOUT => "Version, updates, diagnostics and your profile.",
            _ => "Changes apply to your next stream.",
        };
        let header = stack()
            .flex_shrink_0()
            .w_full()
            .max_w(px(COLUMN_WIDTH))
            .mx_auto()
            .gap_3()
            .px_7()
            .pt_6()
            .child(
                row()
                    .justify_between()
                    .gap_4()
                    .child(
                        stack()
                            .min_w_0()
                            .gap_1()
                            .child(title("Preferences"))
                            .child(muted(subtitle)),
                    )
                    .child(
                        button("settings-done")
                            .primary()
                            .icon(IconName::Check)
                            .label("Done")
                            .on_click(
                                cx.listener(|library, _, window, cx| library.go_back(window, cx)),
                            ),
                    ),
            )
            .child(self.tab_strip(window, cx));

        let content = stack()
            .w_full()
            .max_w(px(COLUMN_WIDTH))
            .mx_auto()
            .gap_5()
            .px_7()
            .pt_5()
            .pb_7();
        let content = match active {
            0 => self.display_preferences(content, window, cx),
            1 => self.sound_preferences(content, window, cx),
            2 => self.control_preferences(content, window, cx),
            3 => self.session_preferences(content, window, cx),
            _ => self.about(content, window, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(self.preferences.scroll.view("preferences-scroll", content)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_keys_visit_every_tab_and_wrap_around() {
        let mut visited = vec![0];
        for _ in 1..TABS.len() {
            visited.push(tab_after(*visited.last().unwrap(), "right").unwrap());
        }
        assert_eq!(visited, (0..TABS.len()).collect::<Vec<_>>());
        let last = TABS.len() - 1;
        assert_eq!(tab_after(last, "right"), Some(0));
        assert_eq!(tab_after(0, "left"), Some(last));
        assert_eq!(tab_after(last, "left"), Some(last - 1));
        assert_eq!(
            (tab_after(2, "home"), tab_after(2, "end")),
            (Some(0), Some(last))
        );
        // Enter and Tab keep their usual meaning.
        for key in ["enter", "tab", "up", "down", "escape"] {
            assert_eq!(tab_after(1, key), None);
        }
    }
}
