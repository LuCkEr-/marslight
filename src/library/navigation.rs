//! Moving between controls with the arrow keys and with a controller. The
//! controller types the keys that already work on every page, so there is one
//! set of handlers and both look and behave the same.

use super::{Library, Page};
use crate::fullscreen::is_fullscreen_key;
use gpui::{App, Context, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke, Window};
use marslight::discovery::HostId;
#[cfg(feature = "gamepad-input")]
use {
    gpui::{Entity, PlatformInput, Task},
    marslight::native_runtime::{NavKey, navigation_keys},
};

/// An app that the user started.
#[derive(Clone, Copy)]
pub(super) struct StartedApp {
    pub(super) host: HostId,
    pub(super) app: u32,
}

pub(super) struct State {
    /// Where the list of computers and the page beside it begin. They are not
    /// Tab stops themselves, so the next stop is the first control inside.
    pub(super) computers: FocusHandle,
    pub(super) page: FocusHandle,
    /// The focused control is part of the page and not of the sidebar.
    in_page: bool,
    /// The latest one, from its start until no stream is left.
    pub(super) started: Option<StartedApp>,
    /// The keyboard waits in front of its tile once the library shows it.
    returning: Option<StartedApp>,
    /// Listens to the controllers, with face buttons swapped or not.
    #[cfg(feature = "gamepad-input")]
    controller: Option<(bool, Task<()>)>,
}

impl State {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            computers: cx.focus_handle(),
            page: cx.focus_handle(),
            in_page: false,
            started: None,
            returning: None,
            #[cfg(feature = "gamepad-input")]
            controller: None,
        }
    }
}

/// Go forward or back by a number of Tab stops.
pub(super) fn step_focus(steps: isize, window: &mut Window) {
    for _ in 0..steps.unsigned_abs() {
        if steps > 0 {
            window.focus_next();
        } else {
            window.focus_prev();
        }
    }
}

/// The Tab stops between a tile and the one an arrow key leads to, or none for
/// a key that leaves the grid sideways. Every tile is one stop, in reading
/// order. Up and down leave the grid at its first and last row.
pub(super) fn grid_steps(index: usize, columns: usize, tiles: usize, key: &str) -> Option<isize> {
    let column = index % columns;
    let last_row = (tiles - 1) / columns;
    let steps = match key {
        "left" if column > 0 => -1,
        "right" if column + 1 < columns && index + 1 < tiles => 1,
        "right" => 0,
        "up" => -(columns.min(index + 1) as isize),
        "down" if index / columns == last_row => (tiles - index) as isize,
        // The last row can be shorter.
        "down" => columns.min(tiles - 1 - index) as isize,
        _ => return None,
    };
    Some(steps)
}

impl Library {
    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke.key;
        if is_fullscreen_key(&event.keystroke, self.settings.f11_fullscreen) {
            if !event.is_held {
                self.toggle_fullscreen(window, cx);
            }
        } else if key == "escape" {
            self.go_back(window, cx);
        } else if !self.change_side(&event.keystroke, window, cx) {
            return;
        }
        cx.stop_propagation();
    }

    pub(super) fn key_up(
        &mut self,
        event: &KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key.eq_ignore_ascii_case("f11") {
            cx.stop_propagation();
        }
    }

    /// Remember which side of the window is in use for `recover_focus`.
    pub(super) fn track_focus_side(&mut self, window: &Window, cx: &App) {
        self.navigation.in_page = self.navigation.page.contains_focused(window, cx);
    }

    /// The focused control is gone. On the board the selected stream gets every
    /// key, also F11. Elsewhere stay on that side of the window, so that the
    /// next key does not start over at the other end.
    pub(super) fn recover_focus(&self, window: &mut Window, cx: &App) {
        if self.page == Page::Streams {
            self.players.focus_current(window, cx);
        } else if self.navigation.in_page {
            self.navigation.page.focus(window);
        } else {
            self.focus.focus(window);
        }
    }

    /// Once the last stream is over, go on at the app that was started. Its
    /// tile can take a moment to appear. Whoever has moved on in the library
    /// by then keeps their place. Keys that were meant for the stream must not
    /// start the app again, so the keyboard only waits in front of the tile.
    pub(super) fn return_to_app(&mut self, window: &mut Window, cx: &App) {
        if self.players.take_library_focus() {
            self.navigation.returning = self.navigation.started.take();
            if self.page == Page::Library && !self.focus.contains_focused(window, cx) {
                self.focus.focus(window);
            }
        }
        let Some(started) = self.navigation.returning else {
            return;
        };
        let idle = self.focus.is_focused(window) || self.navigation.page.is_focused(window);
        if !idle || self.page != Page::Library || self.selected_host != Some(started.host) {
            self.navigation.returning = None;
        } else if self.apps_host == Some(started.host)
            && self.apps.iter().any(|app| app.id == started.app)
        {
            self.navigation.returning = None;
            let key = ("reveal-app", started.app);
            self.page_scroll().wait_at(key, cx);
        }
    }

    /// Go to the selected computer. Each one is a single Tab stop.
    pub(super) fn focus_computers(&self, window: &mut Window) {
        let selected = self
            .hosts
            .iter()
            .position(|host| Some(host.id) == self.selected_host)
            .unwrap_or(0);
        self.navigation.computers.focus(window);
        step_focus(selected as isize + 1, window);
    }

    /// Left and right lead from the sidebar to the page, and from an unused
    /// window to either. Returns whether the key was for this.
    fn change_side(&self, key: &Keystroke, window: &mut Window, cx: &App) -> bool {
        if key.modifiers.modified()
            || self.startup_error.is_some()
            || self.navigation.page.contains_focused(window, cx)
        {
            return false;
        }
        match key.key.as_str() {
            "right" => {
                self.navigation.page.focus(window);
                window.focus_next();
            }
            "left" if self.focus.is_focused(window) => self.focus_computers(window),
            // Nothing is left of the sidebar.
            "left" => {}
            _ => return false,
        }
        true
    }
}

#[cfg(feature = "gamepad-input")]
impl Library {
    /// Controllers move through the pages only while this window is in front
    /// and shows one. "Send controller input" has no say here. It is about
    /// streams, and whoever turns it off with a controller must be able to
    /// turn it on again.
    fn takes_controller(&self, window: &Window) -> bool {
        window.is_window_active() && self.page != Page::Streams
    }

    /// Start or stop listening after a change of the page or the window. Each
    /// start ignores what is held until it is let go.
    pub(super) fn follow_controller(&mut self, window: &Window, cx: &mut Context<Self>) {
        let wanted = self
            .takes_controller(window)
            .then_some(self.settings.swap_face_buttons);
        if self.navigation.controller.as_ref().map(|(swap, _)| *swap) == wanted {
            return;
        }
        self.navigation.controller = wanted.map(|swap| {
            let keys = navigation_keys(swap);
            let task = cx.spawn_in(window, async move |view, cx| {
                while let Ok(key) = keys.recv().await {
                    let Some(library) = view.upgrade() else { break };
                    if cx
                        .update(|window, cx| navigate(&library, key, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            (swap, task)
        });
    }
}

/// Runs outside the view, because the keys end up in its own handlers.
#[cfg(feature = "gamepad-input")]
fn navigate(library: &Entity<Library>, key: NavKey, window: &mut Window, cx: &mut App) {
    let view = library.read(cx);
    // The page can change while a key is on its way.
    if !view.takes_controller(window) {
        return;
    }
    let (arrow, tab) = match key {
        NavKey::Up => ("up", "shift-tab"),
        NavKey::Down => ("down", "tab"),
        NavKey::Left => ("left", "shift-tab"),
        NavKey::Right => ("right", "tab"),
        NavKey::Activate => {
            press("enter", window, cx);
            return;
        }
        // Escape empties the address field, which a controller cannot fill.
        NavKey::Back if view.page == Page::Add => {
            library.update(cx, |library, cx| library.go_back(window, cx));
            return;
        }
        NavKey::Back => {
            press("escape", window, cx);
            return;
        }
        NavKey::PreviousTab | NavKey::NextTab => {
            if view.page == Page::Preferences {
                view.preferences.focus_tabs(window);
                let next = key == NavKey::NextTab;
                press(if next { "right" } else { "left" }, window, cx);
            }
            return;
        }
    };
    let contexts = window.context_stack();
    let within = |name| contexts.iter().any(|context| context.contains(name));
    // An open menu keeps the focus until it is answered.
    if within("List") {
        press(arrow, window, cx);
        return;
    }
    let in_page = view.navigation.page.contains_focused(window, cx);
    // Up and down would open a dropdown, and a text field swallows them.
    let vertical = matches!(key, NavKey::Up | NavKey::Down);
    let stuck = vertical && (within("Dropdown") || within("Input"));
    if !stuck && press(arrow, window, cx) {
        return;
    }
    press(tab, window, cx);
    // Left of the page is the selected computer, not the end of the sidebar.
    let view = library.read(cx);
    if key == NavKey::Left && in_page && !view.navigation.page.contains_focused(window, cx) {
        view.focus_computers(window);
    }
}

/// Type a key like a keyboard does. Returns whether anything used it.
#[cfg(feature = "gamepad-input")]
fn press(key: &str, window: &mut Window, cx: &mut App) -> bool {
    let keystroke = Keystroke::parse(key).expect("a valid key name");
    let down = KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
    };
    let result = window.dispatch_event(PlatformInput::KeyDown(down), cx);
    // Buttons act when the key comes up.
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    !result.propagate
}

#[cfg(test)]
mod tests {
    use super::grid_steps;

    #[test]
    fn arrow_keys_move_by_row_and_column_in_the_app_grid() {
        // 0 1 2
        // 3 4 5
        // 6 7
        for (from, key, to) in [
            (4, "up", 1),
            (4, "down", 7),
            (4, "left", 3),
            (4, "right", 5),
            // The row below has no third tile.
            (5, "down", 7),
            (0, "down", 3),
            (7, "up", 4),
            // The right edge holds, wherever the row ends.
            (2, "right", 2),
            (7, "right", 7),
            // Beyond the first and the last row are the controls around it.
            (0, "up", -1),
            (2, "up", -1),
            (6, "down", 8),
            (7, "down", 8),
        ] {
            let steps = grid_steps(from, 3, 8, key).unwrap();
            assert_eq!(from as isize + steps, to, "{key} from {from}");
        }
        for from in [0, 3, 6] {
            assert_eq!(grid_steps(from, 3, 8, "left"), None);
        }
        for key in ["enter", "tab", "escape", "a"] {
            assert_eq!(grid_steps(4, 3, 8, key), None);
        }
    }

    #[test]
    fn a_list_or_a_single_app_is_a_grid_of_one_column() {
        assert_eq!(grid_steps(1, 1, 3, "up"), Some(-1));
        assert_eq!(grid_steps(1, 1, 3, "down"), Some(1));
        assert_eq!(grid_steps(1, 1, 3, "left"), None);
        assert_eq!(grid_steps(1, 1, 3, "right"), Some(0));
        assert_eq!(grid_steps(0, 4, 1, "up"), Some(-1));
        assert_eq!(grid_steps(0, 4, 1, "down"), Some(1));
        assert_eq!(grid_steps(0, 4, 1, "right"), Some(0));
    }
}
