//! The apps of a computer, as a grid of covers or as a list.

use super::{
    Library,
    actions::Action,
    host_page::{HostPage, StreamView, stream_alert},
    navigation::{grid_steps, step_focus},
    sidebar::SIDEBAR_WIDTH,
};
use crate::{
    elements::{button, icon, muted, row, stack},
    theme::{BORDER, MUTED, PRIMARY, SURFACE, SURFACE_RAISED, WARNING},
};
use gpui::{Context, KeyDownEvent, Window, div, img, prelude::*, px, rgb};
use gpui_kit::{
    Disableable, StyledExt,
    button::{Button, ButtonVariants},
};
use marslight::{backend::MoonlightApp, discovery::HostAvailability};

/// The room beside the sidebar and the margins of the page.
fn grid_width(window: f32) -> f32 {
    window - SIDEBAR_WIDTH - 64.
}

const TILE_GAP: f32 = 16.;
const TILE_HEIGHT: f32 = 268.;
/// The same tile in the list.
const LINE_HEIGHT: f32 = 76.;
const CAPTION_HEIGHT: f32 = 52.;
/// The most room a cover ever gets, in points.
pub(super) const LARGEST_COVER: (f32, f32) = (296., TILE_HEIGHT - CAPTION_HEIGHT);

fn grid_columns(width: f32, list: bool) -> usize {
    if list {
        1
    } else {
        // Wider tiles would cut a portrait cover down to a strip.
        (((grid_width(width) + TILE_GAP) / (192. + TILE_GAP)).floor() as usize).max(2)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AppState {
    Launch,
    Running,
    /// Shown from the last visit. The computer does not answer.
    Offline,
    /// Shown from the last visit until the computer answers.
    Checking,
    Blocked,
}

fn app_state(status: HostAvailability, current: Option<u32>, id: u32) -> AppState {
    match (status, current) {
        (HostAvailability::Offline, _) => AppState::Offline,
        (_, Some(game)) if game == id => AppState::Running,
        (HostAvailability::Online, None) => AppState::Launch,
        _ => AppState::Blocked,
    }
}

impl Library {
    /// The apps of a paired computer.
    pub(super) fn app_library(
        &self,
        body: gpui::Div,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let header = self.library_header(page, window, cx);
        let mut body = body
            .children(stream_alert(page.stream))
            .child(page.scroll.reveal("reveal-library", header, window, cx))
            .children(
                self.apps_error
                    .as_ref()
                    .map(|error| div().text_color(rgb(WARNING)).child(error.clone())),
            );
        if self.apps.is_empty() {
            return if self.apps_loading {
                body.child(muted("Loading apps…"))
            } else if self.apps_error.is_some() {
                // The error above explains the empty library.
                body
            } else {
                body.child(muted(
                    "No apps found. Add an app on the host and refresh the library.",
                ))
            };
        }
        let occupied = page.host.availability == HostAvailability::Busy || page.running.is_some();
        if occupied
            && matches!(page.stream, StreamView::Available)
            && let Some(reason) = page
                .stream
                .obstacle(AppState::Blocked, page.running.map(|app| app.name.as_str()))
        {
            body = body.child(muted(reason));
        }
        body.child(self.app_grid(page, window, cx))
    }

    fn library_header(
        &self,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let list = self.list_view;
        let monitors = self.monitors_button(cx);
        let view = button("show-as")
            .ghost()
            .icon(icon(if list { "grid" } else { "list" }))
            .tooltip(if list { "Grid view" } else { "List view" })
            .on_click(cx.listener(|library, _, _, cx| {
                library.list_view = !library.list_view;
                cx.notify();
            }));
        let reload = button("reload")
            .ghost()
            .icon(icon("refresh"))
            .loading(self.apps_loading)
            .tooltip("Refresh apps")
            .disabled(self.busy)
            .on_click(cx.listener(|library, _, _, cx| library.probe_selected(cx)));
        let scroll = &page.scroll;
        row()
            .justify_between()
            .child(
                row()
                    .gap_3()
                    .child(div().text_xl().font_semibold().child("Library"))
                    .child(muted(format!("{}", self.apps.len()))),
            )
            .child(
                row()
                    .gap_1()
                    .when(page.host.sunshine, |tools| {
                        tools.child(scroll.reveal("reveal-monitors", monitors, window, cx))
                    })
                    .child(scroll.reveal("reveal-view", view, window, cx))
                    .child(scroll.reveal("reveal-reload", reload, window, cx)),
            )
    }

    pub(super) fn app_grid(
        &self,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let columns = grid_columns(page.width, self.list_view);
        let tiles = self.apps.len();
        let mut grid = stack().gap_4();
        for (above, chunk) in self.apps.chunks(columns).enumerate() {
            let mut line = row().w_full().gap_4();
            for (column, app) in chunk.iter().enumerate() {
                let index = above * columns + column;
                let scroll = page.scroll.clone();
                let arrows = cx.listener(move |library, event: &KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if key.modifiers.modified() {
                        return;
                    }
                    match grid_steps(index, columns, tiles, &key.key) {
                        Some(steps) => {
                            scroll.enter(window);
                            step_focus(steps, window);
                        }
                        None if key.key == "left" => library.focus_computers(window),
                        None => return,
                    }
                    cx.stop_propagation();
                });
                let tile = self.tile(app, page, window, cx);
                line = line.child(div().flex_1().min_w_0().on_key_down(arrows).child(tile));
            }
            for _ in chunk.len()..columns {
                line = line.child(div().flex_1().min_w_0());
            }
            grid = grid.child(line);
        }
        grid
    }

    fn tile(
        &self,
        app: &MoonlightApp,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = if self.is_checking(page.host) {
            AppState::Checking
        } else {
            app_state(page.host.availability, page.host.current_game, app.id)
        };
        let enabled = page.stream.can_start(state, self.busy);
        let height = if self.list_view {
            LINE_HEIGHT
        } else {
            TILE_HEIGHT
        };
        let target = self.tile_button(app, state, page, cx);
        div()
            .relative()
            .bg(rgb(SURFACE))
            .w_full()
            .h(px(height))
            .p_0()
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(rgb(if state == AppState::Running {
                PRIMARY
            } else {
                BORDER
            }))
            .child(
                self.tile_face(app, state, enabled)
                    .when(!enabled, |face| face.opacity(0.65)),
            )
            .child(
                page.scroll
                    .reveal(("reveal-app", app.id), target, window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            )
    }

    /// The cover and the name of an app, side by side in a list.
    fn tile_face(&self, app: &MoonlightApp, state: AppState, enabled: bool) -> gpui::Div {
        let mut caption = row().min_w_0().w_full().gap_3().child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .font_semibold()
                .child(app.name.clone()),
        );
        if enabled {
            caption = caption.child(
                div()
                    .text_color(rgb(if state == AppState::Running {
                        PRIMARY
                    } else {
                        MUTED
                    }))
                    .child(icon("play").size_4()),
            );
        }
        let (fit, initials) = if self.list_view {
            (gpui::ObjectFit::Contain, cover_text(&app.name))
        } else {
            let initials = cover_text(&app.name).text_size(px(56.));
            (gpui::ObjectFit::Cover, initials)
        };
        let cover = row()
            .justify_center()
            .overflow_hidden()
            .bg(rgb(SURFACE_RAISED))
            .child(match self.app_assets.get(&app.id) {
                Some(cover) => img(cover.clone())
                    .size_full()
                    .object_fit(fit)
                    .into_any_element(),
                None => initials.into_any_element(),
            });
        let face = div().flex().size_full().min_w_0().items_center();
        if self.list_view {
            face.gap_4()
                .px_4()
                .child(cover.flex_none().w(px(42.)).h(px(56.)).rounded_sm())
                .child(div().flex_1().min_w_0().child(caption))
        } else {
            face.flex_col()
                .child(cover.flex_1().w_full().min_h_0())
                .child(caption.h(px(CAPTION_HEIGHT)).px_3().flex_none())
        }
    }

    /// Lies over the whole tile. A Kit button sizes its children to the label,
    /// so the cover is laid out by itself, and the Kit provides focus, hover,
    /// tooltip and activation. A tile that cannot start stays reachable, since
    /// it holds the reason.
    fn tile_button(
        &self,
        app: &MoonlightApp,
        state: AppState,
        page: &HostPage<'_>,
        cx: &mut Context<Self>,
    ) -> Button {
        let (id, app_id, name) = (page.host.id, app.id, app.name.clone());
        let obstacle = page
            .stream
            .obstacle(state, page.running.map(|app| app.name.as_str()));
        // Quitting only helps when the running app is all that is in the way.
        let quit = page
            .running
            .filter(|_| state == AppState::Blocked && matches!(page.stream, StreamView::Available))
            .map(|app| app.id);
        // The tooltip repeats the name, which the tile may have cut short.
        let hint = match (&obstacle, state) {
            (Some(reason), _) => format!("{name} · {reason}"),
            (None, AppState::Running) => format!("Resume · {name}"),
            (None, _) => format!("Stream · {name}"),
        };
        let tint = if obstacle.is_some() { MUTED } else { 0xffaf8a };
        let style = gpui_kit::button::ButtonCustomVariant::new(cx)
            .hover(gpui::rgba((tint << 8) | 0x18).into())
            .active(gpui::rgba((tint << 8) | 0x2c).into());
        button(("launch", app_id))
            .custom(style)
            .size_full()
            .rounded_lg()
            .tooltip(hint)
            .on_click(cx.listener(move |library, _, window, cx| {
                if library.busy {
                    return;
                }
                if let Some(running) = quit {
                    library.confirm = Some(Action::Quit(running));
                } else if let Some(reason) = &obstacle {
                    library.notice = Some(reason.clone());
                } else {
                    library.launch(id, app_id, name.clone(), window, cx);
                }
                cx.notify();
            }))
    }
}

/// Stands in for a cover that the host does not have or that is still loading.
fn cover_text(name: &str) -> gpui::Div {
    div()
        .text_color(rgb(MUTED))
        .font_semibold()
        .child(initials(name))
}

fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().find(|letter| letter.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_active_app_can_resume() {
        use HostAvailability::*;
        assert_eq!(app_state(Online, None, 2), AppState::Launch);
        assert_eq!(app_state(Busy, Some(2), 2), AppState::Running);
        assert_eq!(app_state(Busy, Some(2), 3), AppState::Blocked);
        assert_eq!(app_state(Busy, None, 2), AppState::Blocked);
        assert_eq!(app_state(Offline, Some(2), 2), AppState::Offline);
    }

    #[test]
    fn covers_fit_the_minimum_and_default_windows() {
        assert_eq!(grid_columns(920., false), 3);
        assert_eq!(grid_columns(1180., false), 4);
        assert_eq!(grid_columns(1920., true), 1);
    }

    #[test]
    fn covers_stay_whole_in_a_window_of_any_width() {
        for width in 920..7680 {
            let columns = grid_columns(width as f32, false) as f32;
            let tile = (grid_width(width as f32) + TILE_GAP) / columns - TILE_GAP;
            assert!(
                (192. ..=LARGEST_COVER.0).contains(&tile),
                "{tile} at {width}"
            );
        }
    }

    #[test]
    fn a_missing_cover_shows_up_to_two_initials() {
        for (name, expected) in [
            ("Desktop", "D"),
            ("steam big picture", "SB"),
            ("The Witcher 3: Wild Hunt", "TW"),
            ("(beta) 2048", "B2"),
            ("Élan vital", "ÉV"),
            ("- ??", ""),
        ] {
            assert_eq!(initials(name), expected, "{name}");
        }
    }
}
