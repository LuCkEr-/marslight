//! A Sunshine instance captures one output. The host helpers give each
//! additional output a stable name and port. Group them only for navigation.
//! Each endpoint keeps its own authenticated HostId, session and input focus.

use super::{Library, Page};
use crate::{
    elements::{button, icon, muted, row, scroll, stack, title},
    players::{HAS_PLAYER, LIMIT, Phase},
    theme::SURFACE,
};
use gpui::{Context, Window, div, prelude::*, px, rgb};
use gpui_kit::{
    Disableable, IconName, StyledExt,
    button::{Button, ButtonVariants},
};
use marslight::{
    backend::{HostAddress, MoonlightApp},
    cli::StreamTarget,
    discovery::{Host, HostAvailability, HostId},
};

const PORT_STEP: u16 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorAction {
    Find,
    Retry,
    /// Nobody knows yet whether it is there.
    Check,
    Wait(&'static str),
    Show(HostId, Phase),
    Pair(HostId),
    Open(HostId),
    Library(HostId),
}

impl MonitorAction {
    /// `quitting` says that the app of an earlier stream is on its way out,
    /// `checking` that the computer still owes its first answer.
    fn resolve(host: Option<&Host>, phase: Option<Phase>, quitting: bool, checking: bool) -> Self {
        let Some(h) = host else { return Self::Find };
        match phase {
            None if quitting => Self::Wait("Quitting the app"),
            Some(Phase::Closing) => Self::Wait("Disconnecting"),
            Some(phase) => Self::Show(h.id, phase),
            None if checking => Self::Check,
            None if h.availability == HostAvailability::Offline => Self::Retry,
            None if h.can_connect() => Self::Open(h.id),
            None if !h.paired && h.availability == HostAvailability::Online => Self::Pair(h.id),
            None => Self::Library(h.id),
        }
    }

    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Find => ("Not connected", "Find"),
            Self::Retry => ("Offline", "Retry"),
            Self::Check => ("Checking connection…", "Retry"),
            Self::Wait(state) => (state, "Wait"),
            Self::Show(_, Phase::Live) => ("Live", "Show"),
            Self::Show(..) => ("Connecting", "Show"),
            Self::Pair(_) => ("Not paired", "Pair"),
            Self::Open(_) => ("Ready", "Open"),
            Self::Library(_) => ("In use", "Library"),
        }
    }
}

struct MonitorGroup<'a> {
    address: HostAddress,
    base: u16,
    slots: [Option<&'a Host>; LIMIT],
}

fn monitor_index(host: &Host) -> usize {
    match host.name.rsplit_once(" [M") {
        Some((_, "2]")) => 1,
        Some((_, "3]")) => 2,
        Some((_, "4]")) => 3,
        _ => 0,
    }
}

impl<'a> MonitorGroup<'a> {
    fn new(selected: &Host, hosts: &'a [Host]) -> Option<Self> {
        let address: HostAddress = selected.address.parse().ok()?;
        let base = address
            .ports()
            .http
            .checked_sub(monitor_index(selected) as u16 * PORT_STEP)?;
        let mut group = Self {
            address,
            base,
            slots: [None; LIMIT],
        };
        for index in 0..LIMIT {
            let Some(port) = group.port(index) else {
                continue;
            };
            group.slots[index] = hosts.iter().find(|host| {
                host.sunshine
                    && monitor_index(host) == index
                    && !group
                        .slots
                        .iter()
                        .flatten()
                        .any(|other| other.id == host.id)
                    && host.address.parse::<HostAddress>().is_ok_and(|addr| {
                        addr.ports().http == port
                            && addr.host().eq_ignore_ascii_case(group.address.host())
                    })
            });
        }
        Some(group)
    }

    fn port(&self, index: usize) -> Option<u16> {
        if index >= LIMIT {
            return None;
        }
        self.base
            .checked_add(index as u16 * PORT_STEP)
            .filter(|p| *p > 5 && *p <= 65514)
    }

    fn endpoint(&self, index: usize) -> Option<String> {
        Some(format!("{}:{}", self.address, self.port(index)?))
    }
}

// Different instances can assign different IDs to Desktop. Never resume
// another application or assume that the first entry is a desktop.
fn desktop_app(current: Option<u32>, apps: Vec<MoonlightApp>) -> Result<MoonlightApp, String> {
    let mut desktops = apps
        .into_iter()
        .filter(|a| a.name.trim().eq_ignore_ascii_case("Desktop"));
    let Some(app) = desktops.next() else {
        return Err("Choose an app from this monitor’s library.".into());
    };
    if desktops.next().is_some() || current.is_some_and(|id| id != app.id) {
        return Err("Select the running app in this monitor’s library.".into());
    }
    Ok(app)
}

impl Library {
    pub(super) fn monitors_button(&self, cx: &mut Context<Self>) -> Button {
        button("monitors")
            .outline()
            .icon(icon("monitor"))
            .label("Monitors")
            .disabled(self.busy)
            .tooltip("Open multiple displays from this computer")
            .on_click(cx.listener(|library, _, _, cx| {
                library.library_page.1.leave();
                library.page = Page::Monitors;
                library.notice = None;
                library.confirm = None;
                cx.notify();
            }))
    }

    pub(super) fn monitors_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(group) = self
            .selected()
            .and_then(|h| MonitorGroup::new(h, &self.hosts))
        else {
            return stack()
                .p_8()
                .child("Select a Sunshine computer in the sidebar.")
                .into_any_element();
        };
        let free = LIMIT.saturating_sub(self.players.len());
        let actions = group.slots.map(|slot| {
            let phase = slot.and_then(|h| self.players.get(h.id)).map(|p| p.phase);
            let left = slot.and_then(|h| self.players.left_app(h.id));
            let quitting = left.is_some_and(|app| !app.starting);
            let checking = slot.is_some_and(|h| self.is_checking(h));
            MonitorAction::resolve(slot, phase, quitting, checking)
        });
        let ready: Vec<_> = actions
            .iter()
            .filter_map(|action| match action {
                MonitorAction::Open(id) => Some(*id),
                _ => None,
            })
            .collect();
        let crowded = ready.len() > free;
        let lines: Vec<_> = (0..)
            .zip(actions)
            .filter_map(|(index, action)| {
                Some(self.monitor_line(index, group.endpoint(index)?, action, cx))
            })
            .collect();
        let body = stack()
            .p_8()
            .gap_4()
            .w_full()
            .child(self.monitors_header(ready, free, cx))
            .child(muted(format!(
                "{}  ·  Each monitor uses one stream slot. You can mix monitors from different computers.",
                group.address
            )))
            .children(lines)
            .when(crowded, |body| {
                body.child(muted(
                    "Open monitors individually or disconnect a stream to free a slot.",
                ))
            })
            .when(actions.contains(&MonitorAction::Find), |body| {
                body.child(
                    stack()
                        .gap_2()
                        .pt_2()
                        .child(div().font_semibold().child("Set up another display"))
                        .child(muted(
                            "Run the Marslight monitor helper on the host for the extra Sunshine displays. Choose Find, then pair each display once on its own PIN page.",
                        )),
                )
            })
            .child(muted(
                "Monitor 1 carries this computer’s audio. Each monitor keeps its own connection when you switch tiles.",
            ));
        scroll("monitors-scroll", body).into_any_element()
    }

    fn monitors_header(
        &self,
        ready: Vec<HostId>,
        free: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let count = ready.len();
        let back = button("monitor-back")
            .ghost()
            .icon(IconName::ArrowLeft)
            .disabled(self.busy)
            .tooltip("Back to library")
            .on_click(cx.listener(|library, _, window, cx| library.go_back(window, cx)));
        let open = button("open-ready")
            .primary()
            .label(format!("Open ready ({count})"))
            .disabled(self.busy || count == 0 || count > free || !HAS_PLAYER)
            .on_click(cx.listener(move |library, _, window, cx| {
                library.open_monitors(&ready, window, cx);
            }));
        row()
            .justify_between()
            .child(row().gap_3().child(back).child(title("Monitors")))
            .child(
                row()
                    .gap_3()
                    .child(muted(format!("{free} of {LIMIT} slots free")))
                    .child(open),
            )
    }

    fn monitor_line(
        &self,
        index: usize,
        endpoint: String,
        action: MonitorAction,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (status, label) = action.labels();
        let full = self.players.len() >= LIMIT;
        let names = stack()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .truncate()
                    .font_semibold()
                    .child(format!("Monitor {}", index + 1)),
            )
            .child(muted(endpoint.clone()).truncate());
        let mut line = row()
            .gap_4()
            .px_4()
            .py_3()
            .bg(rgb(SURFACE))
            .rounded_lg()
            .child(icon("monitor").size_5())
            .child(names)
            .child(muted(status));
        if let MonitorAction::Show(id, _) = action {
            line = line.child(
                button(("stop-monitor", index))
                    .ghost()
                    .label("Disconnect")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |library, _, _, cx| library.close_player(id, cx))),
            );
        }
        let blocked = match action {
            MonitorAction::Wait(_) => true,
            MonitorAction::Open(_) => full || !HAS_PLAYER,
            _ => false,
        };
        line.child(
            button(("monitor-action", index))
                .outline()
                .label(label)
                .w(px(90.))
                .disabled(self.busy || blocked)
                .on_click(cx.listener(move |library, _, window, cx| {
                    library.run_monitor_action(action, &endpoint, window, cx);
                })),
        )
    }

    fn run_monitor_action(
        &mut self,
        action: MonitorAction,
        endpoint: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        match action {
            MonitorAction::Open(id) => self.open_monitors(&[id], window, cx),
            MonitorAction::Show(id, _) => self.show_player(id, window, cx),
            MonitorAction::Pair(id) => {
                self.select_host(id, cx);
                self.start_pairing(window, cx);
            }
            MonitorAction::Library(id) => self.select_host(id, cx),
            MonitorAction::Find | MonitorAction::Retry | MonitorAction::Check => {
                self.notice = None;
                self.probe(endpoint.to_owned(), cx);
            }
            MonitorAction::Wait(_) => {}
        }
    }

    fn open_monitors(&mut self, ids: &[HostId], window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.closing
            || self.page != Page::Monitors
            || !HAS_PLAYER
            || ids.is_empty()
            || self.players.len() + ids.len() > LIMIT
        {
            return;
        }
        let hosts: Vec<_> = ids
            .iter()
            .filter_map(|id| {
                self.hosts
                    .iter()
                    .find(|h| h.id == *id && h.can_connect() && self.players.get(*id).is_none())
                    .cloned()
            })
            .collect();
        if hosts.len() != ids.len() {
            return;
        }
        self.busy = true;
        self.notice = Some("Checking desktop availability…".into());
        cx.notify();
        // Check all app lists concurrently, preserving the selected display
        // order. One unavailable endpoint must not block other ready displays.
        let checks = hosts
            .into_iter()
            .map(|host| {
                let manager = self.manager.clone();
                cx.background_executor().spawn(async move {
                    let apps = manager
                        .apps(&host.address)
                        .map_err(|e| format!("{} · {e}", host.name))?;
                    let app = desktop_app(host.current_game, apps)
                        .map_err(|e| format!("{} · {e}", host.name))?;
                    Ok::<_, String>((host, app))
                })
            })
            .collect::<Vec<_>>();
        cx.spawn_in(window, async move |view, cx| {
            let mut results = Vec::with_capacity(checks.len());
            for check in checks {
                results.push(check.await);
            }
            let _ = view.update_in(cx, |library, window, cx| {
                library.busy = false;
                library.notice = None;
                cx.notify();
                if library.closing || library.page != Page::Monitors {
                    return;
                }
                let mut first = None;
                let mut failures = Vec::new();
                for result in results {
                    let (host, app) = match result {
                        Ok(target) => target,
                        Err(error) => {
                            failures.push(error);
                            continue;
                        }
                    };
                    let id = host.id;
                    library.open_target(
                        StreamTarget {
                            host,
                            app,
                            settings: library.settings,
                        },
                        window,
                        cx,
                    );
                    if library.players.get(id).is_some() {
                        first.get_or_insert(id);
                    } else if let Some(error) = library.notice.take() {
                        failures.push(error);
                    }
                }
                if !library.settings.separate_windows
                    && let Some(id) = first
                {
                    library.show_player(id, window, cx);
                }
                if !failures.is_empty() {
                    library.notice = Some(failures.join("  ·  "));
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::players::tests::target;

    #[test]
    fn the_monitors_of_each_pc_form_a_group_of_their_own() {
        for assignments in [[1, 1, 1, 1], [1, 1, 2, 2], [1, 1, 1, 2], [1, 2, 3, 4]] {
            let mut hosts = Vec::new();
            for (index, pc) in assignments.into_iter().enumerate() {
                let slot = assignments[..=index].iter().filter(|x| **x == pc).count();
                let mut host = target(index as u64 + 1).host;
                host.address = format!("192.0.2.{pc}:{}", 47989 + (slot - 1) * 100);
                host.name = if slot == 1 {
                    format!("PC {pc}")
                } else {
                    format!("PC {pc} [M{slot}]")
                };
                hosts.push(host);
            }
            for (host, pc) in hosts.iter().zip(assignments) {
                let monitors = MonitorGroup::new(host, &hosts).unwrap();
                let ids: Vec<_> = monitors.slots.iter().flatten().map(|h| h.id).collect();
                let expected: Vec<_> = hosts
                    .iter()
                    .zip(assignments)
                    .filter(|(_, device)| *device == pc)
                    .map(|(h, _)| h.id)
                    .collect();
                assert_eq!(ids, expected);
            }
        }
    }

    #[test]
    fn monitors_require_independent_endpoints_and_preserve_ipv6_ports() {
        let mut primary = target(1).host;
        primary.address = "[2001:db8::1]:49000".into();
        let mut unrelated = target(2).host;
        unrelated.address = "[2001:db8::1]:49100".into();
        let mut alias = primary.clone();
        alias.name = "PC 1 [M3]".into();
        alias.address = "[2001:db8::1]:49200".into();
        let hosts = [primary, unrelated, alias];
        let group = MonitorGroup::new(&hosts[0], &hosts).unwrap();
        assert_eq!(group.endpoint(3).as_deref(), Some("[2001:db8::1]:49300"));
        assert_eq!(group.slots.iter().flatten().count(), 1);
        assert_eq!(group.endpoint(4), None);
        let mut high = target(3).host;
        high.address = "example.org:65490".into();
        assert!(MonitorGroup::new(&high, &[]).unwrap().endpoint(1).is_none());
    }

    #[test]
    fn monitor_actions_follow_actual_session_and_pairing_state() {
        use super::MonitorAction as A;
        let mut host = target(1).host;
        let id = host.id;
        let idle = |host: Option<&Host>| A::resolve(host, None, false, false);
        assert_eq!(idle(None), A::Find);
        assert_eq!(idle(Some(&host)), A::Open(id));
        host.paired = false;
        assert_eq!(idle(Some(&host)), A::Pair(id));
        host.availability = HostAvailability::Busy;
        assert_eq!(idle(Some(&host)), A::Library(id));
        host.availability = HostAvailability::Offline;
        assert_eq!(idle(Some(&host)), A::Retry);
        assert_eq!(A::resolve(Some(&host), None, false, true), A::Check);
        assert_eq!(
            A::resolve(Some(&host), Some(Phase::Live), false, true),
            A::Show(id, Phase::Live)
        );
        assert_eq!(
            A::resolve(Some(&host), Some(Phase::Closing), false, false),
            A::Wait("Disconnecting")
        );
        host.availability = HostAvailability::Busy;
        host.paired = true;
        assert_eq!(
            A::resolve(Some(&host), None, true, false),
            A::Wait("Quitting the app")
        );
    }

    #[test]
    fn batch_open_respects_other_apps_and_never_uses_an_arbitrary_app_id() {
        let session = target(1);
        let mut game = session.app.clone();
        game.name = "Game".into();
        game.id = 7;
        assert!(desktop_app(None, vec![game.clone()]).is_err());
        assert!(desktop_app(Some(7), vec![game.clone(), session.app.clone()]).is_err());
        assert!(desktop_app(Some(8), vec![session.app.clone()]).is_err());
        assert_eq!(
            desktop_app(Some(42), vec![game, session.app]).unwrap().id,
            42
        );
    }
}
