//! The board shows all streams in the main window. This is where each tile
//! goes, the controls above them and what full screen means for them.

use super::{BRIEF, LIMIT, Players};
use crate::{
    elements::{button, dismiss_button, icon, muted, notice_card, row, stack},
    fullscreen::fullscreen_key,
    library::{Library, Page},
    player::Player,
    theme::{ACCENT, ACCENT_DARK, BACKGROUND, MUTED, TEXT},
};
use gpui::{App, Context, Entity, Render, Timer, Window, div, prelude::*, px, rgb};
use gpui_kit::{
    IconName, Selectable,
    button::{Button, ButtonVariants},
};
use marslight::{discovery::HostId, protocol::SoundMix};
use std::time::Instant;

pub(super) const HEADER: f32 = 52.;
const GAP: f32 = 6.;

#[derive(Clone)]
pub(crate) struct TileDrag(pub HostId, pub String);
impl Render for TileDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .bg(rgb(ACCENT_DARK))
            .text_color(rgb(ACCENT))
            .px_3()
            .py_2()
            .max_w(px(280.))
            .truncate()
            .child(self.1.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Layout {
    #[default]
    Auto,
    Columns,
    Rows,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Tile {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) fullscreen: bool,
}

impl Tile {
    pub(crate) fn local(self, (x, y): (f32, f32)) -> (f32, f32) {
        (x - self.x, y - self.y)
    }
}

fn grid_height(height: f32, fullscreen: bool) -> f32 {
    (height - if fullscreen { 0. } else { HEADER }).max(1.)
}

// Width and height describe the space available to the streams. Spatial
// audio must use the same split as the video even near the Auto threshold.
pub(super) fn columns(n: usize, layout: Layout, width: f32, height: f32) -> usize {
    match n {
        0 | 1 => 1,
        2 if layout == Layout::Rows || (layout == Layout::Auto && width < height * 1.65) => 1,
        _ => 2,
    }
}

// Use the same pixel edges for layout, letterboxing and hit testing. With an
// odd viewport, the last column/row gets the spare pixel.
pub(super) fn tiles(
    n: usize,
    layout: Layout,
    width: f32,
    height: f32,
    fullscreen: bool,
) -> Vec<Tile> {
    let gap = if fullscreen { 0. } else { GAP };
    let height = grid_height(height, fullscreen);
    let columns = columns(n, layout, width, height);
    let rows = n.div_ceil(columns);
    let half_w = ((width - gap) * 0.5).floor();
    let half_h = ((height - gap) * 0.5).floor();
    (0..n)
        .map(|i| {
            let x = if i % columns == 0 { 0. } else { half_w + gap };
            let y = if i < columns { 0. } else { half_h + gap };
            let w = if columns == 2 && x == 0. {
                half_w
            } else {
                width - x
            };
            let h = if rows == 2 && y == 0. {
                half_h
            } else {
                height - y
            };
            let x = if n == 3 && i == 2 {
                ((width - w) * 0.5).floor()
            } else {
                x
            };
            Tile {
                x,
                y: if fullscreen { y } else { HEADER + y },
                w,
                h,
                fullscreen,
            }
        })
        .collect()
}

impl Players {
    pub(crate) fn take_library_focus(&mut self) -> bool {
        self.len() == 0 && std::mem::take(&mut self.restore_focus)
    }

    pub(super) fn swap_hosts(&mut self, source: HostId, target: HostId) {
        let index = |id| self.items.iter().position(|p| p.host.id == id);
        if let (Some(a), Some(b)) = (index(source), index(target)) {
            self.items.swap(a, b);
            self.focused = Some(source);
        }
    }

    pub(super) fn shift(&mut self, step: isize) {
        let Some(i) = self
            .items
            .iter()
            .position(|p| Some(p.host.id) == self.focused)
        else {
            return;
        };
        let next = (i as isize + step).rem_euclid(self.len() as isize) as usize;
        self.items.swap(i, next);
    }

    pub(crate) fn toggle_zoom(&mut self) {
        self.zoom = if self.zoom.is_none() && self.len() > 1 {
            self.focused
        } else {
            None
        };
    }

    fn current(&self) -> Option<&Entity<Player>> {
        self.get(self.focused?)?.view.as_ref()
    }

    /// Gives the keyboard to the selected stream.
    pub(crate) fn focus_current(&self, window: &mut Window, cx: &App) {
        if let Some(view) = self.current() {
            view.read(cx).focus(window);
        }
    }
}

#[cfg(all(test, video_player, target_os = "linux"))]
impl Players {
    pub(crate) fn player(&self, tile: usize) -> &gpui::Entity<crate::player::Player> {
        self.items[tile].view.as_ref().unwrap()
    }

    pub(crate) fn has_keyboard(&self, tile: usize, window: &Window, cx: &App) -> bool {
        self.player(tile).read(cx).has_keyboard(window, cx)
    }

    #[cfg(feature = "audio-output")]
    pub(crate) fn heard_tile(&self) -> Option<usize> {
        let heard = self.heard?;
        self.items.iter().position(|slot| slot.host.id == heard)
    }

    /// For every failure on the board, whether someone could see it.
    pub(crate) fn seen_failures(&self) -> Vec<bool> {
        let failures = self.failures.iter();
        failures.map(|failure| failure.seen.is_some()).collect()
    }
}

/// Long reasons wrap, because the last words usually say what to do.
fn message_card(text: &str) -> gpui::Div {
    notice_card()
        .flex()
        .items_center()
        .gap_2()
        .w_full()
        .max_w(px(760.))
        .shadow_md()
        .child(div().flex_1().min_w_0().child(text.to_owned()))
}

impl Library {
    // Grabs are exclusive across the entire native window. GPUI can paint
    // the newly focused tile before the previous tile receives its blur.
    // Revoke the old permission before rendering any player.
    pub(crate) fn sync_board_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.separate_windows {
            return;
        }
        for slot in &self.players.items {
            let Some(view) = &slot.view else {
                continue;
            };
            let selected = self.page == Page::Streams && self.players.focused == Some(slot.host.id);
            let visible =
                self.page == Page::Streams && self.players.zoom.is_none_or(|id| id == slot.host.id);
            view.update(cx, |player, cx| {
                player.sync_input(selected, visible, window, cx);
            });
        }
    }

    // Compositors may delay or ignore the window state change. Keep the key
    // usable for showing and hiding controls even in a fixed-size shell.
    pub(crate) fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fullscreen.toggle(window.is_fullscreen());
        cx.notify();
    }

    #[cfg(feature = "audio-output")]
    pub(crate) fn grid_size(&self, window: &Window) -> (f32, f32) {
        let size = window.viewport_size();
        (
            size.width.into(),
            grid_height(
                size.height.into(),
                self.fullscreen.active(window.is_fullscreen()),
            ),
        )
    }

    pub(crate) fn show_player(&mut self, id: HostId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.players.get(id) else {
            return;
        };
        if let Some(handle) = slot.window {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        self.players.focused = Some(id);
        self.players.zoom = None;
        self.open_board(window, cx);
    }

    pub(crate) fn open_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.players.len() == 0 || self.settings.separate_windows || self.busy {
            return;
        }
        self.turn_to_streams();
        self.players.focus_current(window, cx);
        cx.notify();
    }

    /// Changes the board and returns the keyboard to the selected stream.
    fn arrange(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Players),
    ) {
        change(&mut self.players);
        self.players.focus_current(window, cx);
        cx.notify();
    }

    fn board_header(&self, width: f32, cx: &mut Context<Self>) -> gpui::Div {
        let open = self.players.len();
        let zoomed = self.players.zoom.is_some();
        let focused = self.players.focused.and_then(|id| self.players.get(id));
        row()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(HEADER))
            .px_3()
            .bg(rgb(BACKGROUND))
            .child(
                button("library")
                    .outline()
                    .label("Library")
                    .tooltip("Open another app or computer while streams keep playing")
                    .on_click(
                        cx.listener(|library, _, window, cx| library.leave_board(window, cx)),
                    ),
            )
            .child(muted(format!("{open} / {LIMIT}")).ml_2())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(rgb(ACCENT))
                    .child(
                        focused
                            .map_or_else(String::new, |slot| format!("Input · {}", slot.host.name)),
                    ),
            )
            .when(open > 1 && cfg!(feature = "audio-output"), |header| {
                // The buttons for the layout need the room of the labels.
                let icons = open == 2 && !zoomed && width < 1100.;
                header.child(self.sound_buttons(icons, cx))
            })
            .when(open == 2 && !zoomed, |header| {
                header.children(self.layout_buttons(cx))
            })
            .when(open > 1 && !zoomed, |header| {
                header.children(Self::swap_buttons(cx))
            })
            .when(open > 1, |header| {
                header.child(
                    button("zoom")
                        .outline()
                        .label(if zoomed { "Show all" } else { "Enlarge" })
                        .tooltip("Switch between the selected stream and the full layout")
                        .on_click(cx.listener(|library, _, window, cx| {
                            library.arrange(window, cx, Players::toggle_zoom);
                        })),
                )
            })
            .child(
                button("board-fullscreen")
                    .ghost()
                    .icon(IconName::Maximize)
                    .tooltip(format!(
                        "Full screen · Press {} to exit",
                        fullscreen_key(self.settings.f11_fullscreen)
                    ))
                    .on_click(cx.listener(|library, _, window, cx| {
                        library.players.focus_current(window, cx);
                        library.toggle_fullscreen(window, cx);
                    })),
            )
    }

    /// Shows the library while the streams keep playing.
    pub(crate) fn leave_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Library;
        self.focus.focus(window);
        if let Some(id) = self.selected_host
            && self.players.get(id).is_none()
            && !self.busy
        {
            self.refresh_after_stream(cx);
        }
        self.catch_up(window, cx);
        cx.notify();
    }

    /// The choice from Preferences, next to the streams it is about.
    fn sound_buttons(&self, icons: bool, cx: &mut Context<Self>) -> gpui::Div {
        let buttons = [
            (
                "sound-all",
                "volume-2",
                "All",
                "Hear every stream on all speakers",
                SoundMix::All,
            ),
            (
                "sound-placed",
                "spatial-audio",
                "Placed",
                "Hear each stream from its place on the screen. Stacked streams share stereo unless you have surround speakers.",
                SoundMix::Placed,
            ),
            (
                "sound-selected",
                "volume-selected",
                "Selected",
                "Hear only the stream that receives your input",
                SoundMix::Selected,
            ),
        ]
        .map(|(id, symbol, label, tooltip, mix)| {
            button(id)
                .ghost()
                .when(icons, |button| button.icon(icon(symbol)))
                .when(!icons, |button| button.label(label))
                .tooltip(tooltip)
                .selected(self.settings.sound_mix == mix)
                .on_click(cx.listener(move |library, _, window, cx| {
                    let mut settings = library.settings;
                    settings.sound_mix = mix;
                    library.apply_settings(settings);
                    library.players.focus_current(window, cx);
                    cx.notify();
                }))
        });
        row()
            .flex_none()
            .mr_2()
            .when(!icons, |row| {
                row.child(icon("volume-2").text_color(rgb(MUTED)))
            })
            .children(buttons)
    }

    /// Two streams are the only number with more than one good layout.
    fn layout_buttons(&self, cx: &mut Context<Self>) -> [Button; 3] {
        [
            ("auto", "Auto", Layout::Auto),
            ("columns", "Side by side", Layout::Columns),
            ("rows", "Stacked", Layout::Rows),
        ]
        .map(|(id, label, layout)| {
            button(id)
                .ghost()
                .label(label)
                .selected(self.players.layout == layout)
                .on_click(cx.listener(move |library, _, window, cx| {
                    library.arrange(window, cx, |players| players.layout = layout);
                }))
        })
    }

    fn swap_buttons(cx: &mut Context<Self>) -> [Button; 2] {
        [
            (
                "previous",
                IconName::ArrowLeft,
                "Swap with previous tile",
                -1,
            ),
            ("next", IconName::ArrowRight, "Swap with next tile", 1),
        ]
        .map(|(id, icon, tooltip, step)| {
            button(id)
                .outline()
                .icon(icon)
                .tooltip(tooltip)
                .on_click(cx.listener(move |library, _, window, cx| {
                    library.arrange(window, cx, |players| players.shift(step));
                }))
        })
    }

    pub(crate) fn board(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let n = self.players.len();
        let zoomed = self.players.zoom.is_some();
        let fullscreen = self.fullscreen.active(window.is_fullscreen());
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let rects = tiles(
            if zoomed { 1 } else { n },
            self.players.layout,
            width,
            height,
            fullscreen,
        );
        if std::mem::take(&mut self.players.restore_focus) {
            self.players.focus_current(window, cx);
        }
        let current = self.players.current().cloned();
        let mut board = div()
            .relative()
            .size_full()
            // What no control took. A listener of the library would keep the
            // player from changing full screen, which belongs to the library.
            .on_key_down(move |event, window, cx| {
                if let Some(player) = &current {
                    player.update(cx, |player, cx| player.key_beside(event, window, cx));
                }
            })
            .text_color(rgb(TEXT))
            .bg(rgb(if fullscreen { 0 } else { BACKGROUND }))
            .when(!fullscreen, |board| {
                board.child(self.board_header(width, cx))
            });
        let visible = self
            .players
            .items
            .iter()
            .filter(|p| self.players.zoom.is_none_or(|id| id == p.host.id));
        for (p, tile) in visible.zip(rects) {
            let Some(view) = &p.view else {
                continue;
            };
            let can_rearrange = n > 1 && !zoomed && !fullscreen;
            view.update(cx, |player, _| player.place(tile, can_rearrange));
            let target = p.host.id;
            let focused = Some(p.host.id) == self.players.focused;
            board = board.child(
                div()
                    .absolute()
                    .left(px(tile.x))
                    .top(px(tile.y))
                    .w(px(tile.w))
                    .h(px(tile.h))
                    .overflow_hidden()
                    .when(can_rearrange, |tile| {
                        tile.on_drop(cx.listener(move |library, drag: &TileDrag, window, cx| {
                            library
                                .arrange(window, cx, |players| players.swap_hosts(drag.0, target));
                        }))
                    })
                    .child(view.clone())
                    .when(focused && can_rearrange, |tile| {
                        tile.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h(px(2.))
                                .bg(rgb(ACCENT)),
                        )
                    }),
            );
        }
        if window.is_window_active() && self.players.failures_seen(Instant::now()) {
            // Nothing else redraws a full screen of still pictures.
            cx.spawn(async move |view, cx| {
                Timer::after(BRIEF).await;
                let _ = view.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        board.children(self.board_messages(fullscreen, cx))
    }

    /// Failures lie over the streams instead of taking a row from them. A
    /// moved picture would also move every pointer position.
    fn board_messages(&self, fullscreen: bool, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let mut cards = Vec::new();
        for failure in self.players.failures(fullscreen, Instant::now()) {
            let id = failure.target.host.id;
            let card = message_card(&failure.message());
            cards.push(if fullscreen {
                // The pointer belongs to the host here.
                card.child(div().flex_none().text_color(rgb(MUTED)).child(format!(
                    "{} for options",
                    fullscreen_key(self.settings.f11_fullscreen)
                )))
            } else {
                card.child(
                    button(("reconnect", id.0))
                        .outline()
                        .label("Reconnect")
                        .on_click(cx.listener(move |library, _, window, cx| {
                            library.reconnect(id, window, cx);
                        })),
                )
                .child(
                    dismiss_button(("dismiss-failure", id.0)).on_click(cx.listener(
                        move |library, _, window, cx| {
                            library.players.take_failure(id);
                            library.players.focus_current(window, cx);
                            cx.notify();
                        },
                    )),
                )
            });
        }
        if !fullscreen && let Some(message) = &self.notice {
            cards.push(message_card(message).child(
                dismiss_button("dismiss-board-notice").on_click(cx.listener(
                    |library, _, window, cx| {
                        library.notice = None;
                        library.players.focus_current(window, cx);
                        cx.notify();
                    },
                )),
            ));
        }
        cards.extend(self.leaving().map(|text| message_card(&text)));
        if cards.is_empty() {
            return None;
        }
        Some(
            stack()
                .absolute()
                // The stream toolbars and their own notices are at the top.
                .when(fullscreen, |cards| cards.top_2())
                .when(!fullscreen, |cards| cards.bottom_4())
                .left_0()
                .w_full()
                .px_4()
                .items_center()
                .children(
                    cards
                        .into_iter()
                        .map(|card| card.when(!fullscreen, |card| card.occlude())),
                ),
        )
    }
}
