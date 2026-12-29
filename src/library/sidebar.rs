//! The sidebar: the computers and the ways to the other pages.

use super::{Library, Page};
use crate::{
    elements::{button, dot, icon, label, row, stack},
    page_scroll::PageScroll,
    players::{self, LIMIT, Phase},
    theme::{BORDER, MUTED, PRIMARY, SIDEBAR},
};
use gpui::{AnyView, App, Context, WeakEntity, Window, div, img, prelude::*, px, rgb};
use gpui_kit::{
    Disableable, IconName, Selectable, Sizable, StyledExt,
    button::{Button, ButtonVariants},
    tag::Tag,
    tooltip::Tooltip,
};
use marslight::discovery::{Host, HostAvailability, HostId};

pub(super) const SIDEBAR_WIDTH: f32 = 236.;

/// The line below the name of a computer, and its tooltip. `activity` is what
/// its stream does or which app it quits.
fn describe(
    host: &Host,
    activity: Option<String>,
    checking: bool,
    state: &str,
) -> (String, String) {
    let address = host.address_label();
    let news = activity.as_deref().unwrap_or(state);
    let tooltip = format!("{} · {address} · {news}", host.name);
    let line = if activity.is_some() || checking {
        news
    } else {
        address
    };
    (line.to_owned(), tooltip)
}

fn board_available(open: usize, separate_windows: bool) -> bool {
    open > 0 && !separate_windows
}

impl Library {
    fn board_available(&self) -> bool {
        board_available(self.players.len(), self.settings.separate_windows)
    }

    pub(super) fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = PageScroll::keyed("host-list-scroll", window, cx);
        let mut list = stack().p_3().gap_1();
        for host in &self.hosts {
            let computer = self.computer_button(host, cx);
            list =
                list.child(page.reveal(("reveal-host", host.id.0 as usize), computer, window, cx));
        }
        let add = sidebar_button("add", "Add computer")
            .ghost()
            .px_3()
            .icon(IconName::Plus)
            .selected(self.page == Page::Add)
            .disabled(self.busy)
            .on_click(cx.listener(|library, _, window, cx| library.begin_add(window, cx)));
        list = list.child(page.reveal("reveal-add", add, window, cx));
        let measured = self.selected().filter(|host| {
            self.page == Page::Library && host.availability != HostAvailability::Offline
        });
        stack()
            .h_full()
            .gap_0()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .bg(rgb(SIDEBAR))
            .border_r_1()
            .border_color(rgb(0x28272d))
            .child(self.brand())
            .child(
                row()
                    .pl_5()
                    .pr_3()
                    .justify_between()
                    .child(label("COMPUTERS"))
                    .child(
                        button("scan")
                            .ghost()
                            .icon(icon("refresh"))
                            .tooltip("Refresh computers")
                            .loading(self.scanning)
                            .disabled(self.busy)
                            .on_click(cx.listener(|library, _, _, cx| library.refresh_hosts(cx))),
                    ),
            )
            .child(
                div()
                    .track_focus(&self.navigation.computers)
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(page.view("host-list", list)),
            )
            .children(measured.map(|host| self.latency_card(host.id)))
            .child(self.sidebar_footer(cx))
    }

    /// The name of the client and how many streams are open.
    fn brand(&self) -> impl IntoElement {
        let open = self.players.len();
        let name = stack()
            .gap_1()
            .items_start()
            .child(div().text_size(px(21.)).font_semibold().child("Marslight"))
            .when(players::HAS_PLAYER, |name| {
                let count = if open >= LIMIT {
                    Tag::warning()
                } else if open == 0 {
                    Tag::secondary()
                } else {
                    Tag::success()
                };
                let counted = if self.board_available() {
                    "In use"
                } else {
                    "Streams"
                };
                name.child(
                    row().child(label(counted)).child(
                        count
                            .small()
                            .rounded_full()
                            .child(format!("{open} / {LIMIT}")),
                    ),
                )
            });
        row()
            .px_5()
            .py_5()
            .gap_3()
            .child(img(self.logo.clone()).size_9())
            .child(name)
    }

    /// The line below the name of a computer, and its tooltip.
    fn description(&self, host: &Host) -> (String, String) {
        let stream = self.players.get(host.id);
        let left = self.players.left_app(host.id);
        let activity = stream
            .map(|slot| slot.phase.subtitle(&slot.app))
            .or_else(|| left.map(|app| format!("Quitting · {}", app.name)));
        let (_, state) = self.connection(host);
        describe(host, activity, self.is_checking(host), state)
    }

    /// A click often changes the state before the tooltip comes up, so the
    /// tooltip asks for it each time it is drawn.
    fn computer_tooltip(
        id: HostId,
        library: WeakEntity<Self>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        let text = move |cx: &App| {
            let text = library.read_with(cx, |library, _| {
                let host = library.hosts.iter().find(|host| host.id == id)?;
                Some(library.description(host).1)
            });
            text.ok().flatten().unwrap_or_default()
        };
        move |window, cx| {
            let text = text.clone();
            Tooltip::element(move |_, cx| text(cx)).build(window, cx)
        }
    }

    fn computer_button(&self, host: &Host, cx: &mut Context<Self>) -> Button {
        let id = host.id;
        let selected = self.selected_host == Some(id) && self.page == Page::Library;
        let phase = self.players.get(id).map(|slot| slot.phase);
        let (connection, _) = self.connection(host);
        let (subtitle, _) = self.description(host);
        let tint = phase.map_or(if selected { PRIMARY } else { MUTED }, Phase::color);
        let symbol = icon(if phase.is_some() { "play" } else { "monitor" }).size_5();
        let names = stack()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .items_start()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .font_semibold()
                    .child(host.name.clone()),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(phase.map_or(MUTED, Phase::color)))
                    .child(subtitle),
            );
        let mut computer = button(("computer", id.0 as usize))
            .ghost()
            .h(px(64.))
            .px_3()
            .w_full()
            .rounded_lg()
            .justify_start()
            .when(selected, |b| b.bg(rgb(0x392827)))
            .disabled(self.busy)
            .child(
                row()
                    .w(px(184.))
                    .min_w_0()
                    .gap_3()
                    .child(div().flex_none().text_color(rgb(tint)).child(symbol))
                    .child(names)
                    .child(dot(phase.map_or(connection, Phase::color))),
            )
            .on_click(cx.listener(move |library, event, window, cx| {
                library.clicked_away(event, window);
                library.select_host(id, cx);
            }));
        let tooltip = Self::computer_tooltip(id, cx.weak_entity());
        computer.interactivity().tooltip(tooltip);
        computer
    }

    /// The ways out of the library: to the open streams and the preferences.
    fn sidebar_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        stack()
            .gap_1()
            .border_t_1()
            .border_color(rgb(BORDER))
            .p_3()
            .when(self.board_available(), |footer| {
                footer.child(
                    sidebar_button("streams", "Streams")
                        .outline()
                        .icon(icon("grid"))
                        .tooltip("View all open streams")
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(|library, _, window, cx| library.open_board(window, cx)),
                        ),
                )
            })
            .child(
                sidebar_button("settings", "Preferences")
                    .ghost()
                    .icon(IconName::Settings)
                    .selected(self.page == Page::Preferences)
                    .disabled(self.busy)
                    .on_click(cx.listener(|library, event, window, cx| {
                        if library.page == Page::Preferences {
                            library.go_back(window, cx);
                        } else {
                            library.open_preferences(event, window, cx);
                        }
                    })),
            )
    }
}

fn sidebar_button(id: &'static str, label: &'static str) -> Button {
    button(id).w_full().h(px(42.)).justify_start().label(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::host_watch::tests::host;

    #[test]
    fn a_computer_says_in_words_what_the_dot_shows() {
        let host = host("pc", HostAvailability::Online);
        let live = || Some("Live · Desktop".to_owned());
        for (activity, checking, state, line, news) in [
            (None, false, "Offline", "pc.local", "Offline"),
            (None, true, "Checking…", "Checking…", "Checking…"),
            (live(), false, "Online", "Live · Desktop", "Live · Desktop"),
        ] {
            let tooltip = format!("pc · pc.local · {news}");
            let described = describe(&host, activity, checking, state);
            assert_eq!(described, (line.to_owned(), tooltip));
        }
    }

    #[test]
    fn board_is_available_only_with_open_streams_in_the_main_window() {
        assert!(!board_available(0, false));
        assert!(!board_available(0, true));
        for count in 1..=LIMIT {
            assert!(board_available(count, false));
            assert!(!board_available(count, true));
        }
    }
}
