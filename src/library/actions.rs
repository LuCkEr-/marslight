//! Quitting an app, unpairing and forgetting a computer. None of them can be
//! taken back, so each asks first.

use super::{Library, host_page::HostPage};
use crate::{
    elements::{button, muted, row, stack, title},
    page_scroll::PageScroll,
};
use gpui::{Context, Window, prelude::*};
use gpui_kit::{Disableable, button::ButtonVariants};
use marslight::discovery::{Host, HostId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Unpair,
    Forget,
    Quit(u32),
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Forget => "Forget",
            Self::Quit(_) => "Quit app",
            Self::Unpair => "Unpair",
        }
    }
    fn prompt(self) -> &'static str {
        match self {
            Self::Forget => {
                "Remove this computer and its pairing from Marslight? To revoke access, also remove Marslight on the host. Nearby computers can reappear during discovery."
            }
            Self::Unpair => {
                "Remove this client’s pairing from the host? You’ll need a new PIN to reconnect."
            }
            Self::Quit(_) => "Quit the running app on the host? Unsaved progress may be lost.",
        }
    }
}

impl Library {
    /// Asks before an action that cannot be taken back.
    pub(super) fn question(
        &self,
        action: Action,
        page: &HostPage<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (id, host) = (page.host.id, &page.host.name);
        let heading = match (action, page.running) {
            (Action::Quit(_), Some(app)) => format!("Quit {} on {host}?", app.name),
            (Action::Quit(_), None) => format!("Quit the app on {host}?"),
            _ => format!("{} {host}?", action.label()),
        };
        let cancel = button("cancel-action")
            .outline()
            .label("Cancel")
            .on_click(cx.listener(|library, _, _, cx| {
                library.confirm = None;
                cx.notify();
            }));
        let confirm = button("confirm-action")
            .danger()
            .label(action.label())
            .on_click(cx.listener(move |library, _, _, cx| library.run_action(action, id, cx)));
        let question = stack()
            .gap_4()
            .items_start()
            .child(title(heading))
            .child(muted(action.prompt()))
            .child(row().gap_3().child(cancel).child(confirm));
        page.scroll.ask("confirm-focus", question, window, cx)
    }

    pub(super) fn confirm_button(
        &self,
        action: Action,
        page: &PageScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        // These would get in the way of the app that is about to be quit.
        let quitting = self
            .selected_host
            .is_some_and(|id| self.players.left_app(id).is_some());
        let ask = button(action.label())
            .ghost()
            .disabled(self.busy || quitting)
            .label(action.label())
            .on_click(cx.listener(move |library, _, _, cx| {
                library.confirm = Some(action);
                cx.notify();
            }));
        page.reveal(action.label(), ask, window, cx)
    }

    fn run_action(&mut self, action: Action, id: HostId, cx: &mut Context<Self>) {
        self.confirm = None;
        if self.busy || Some(id) != self.selected_host || self.players.get(id).is_some() {
            return;
        }
        let Some(host) = self.selected().cloned() else {
            return;
        };
        if action == Action::Forget {
            self.forget(&host, cx);
            return;
        }
        let base = self.manager.config().clone();
        let mut worker = self.manager.background();
        self.busy = true;
        self.notice = None;
        cx.spawn(async move |view, cx| {
            let address = host.address.clone();
            let (worker, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = match action {
                        Action::Quit(expected) => worker.quit_running(&address, expected),
                        Action::Unpair | Action::Forget => worker.unpair(&address),
                    };
                    (worker, result)
                })
                .await;
            let _ = view.update(cx, |library, cx| {
                library.busy = false;
                library.watch.settle(id);
                match result {
                    Err(error) if error.needs_pairing() => library.pairing_refused(id, &error),
                    Err(error) => {
                        library.notice = Some(error.to_string());
                        if matches!(action, Action::Quit(_)) {
                            library.refresh_after_stream(cx);
                        }
                    }
                    Ok(()) => {
                        library.manager.absorb(&base, worker);
                        if action == Action::Unpair {
                            if let Some(host) = library.hosts.iter_mut().find(|h| h.id == id) {
                                host.paired = false;
                            }
                            library.select_host(id, cx);
                        } else {
                            library.refresh_after_stream(cx);
                        }
                        library.show_save_warning();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn forget(&mut self, host: &Host, cx: &mut Context<Self>) {
        self.notice = None;
        self.manager
            .remove_host(host.uuid.as_deref().unwrap_or(&host.address));
        self.watch.forget(host.id);
        self.latency_history.remove(&host.id);
        let hosts = self
            .hosts
            .iter()
            .filter(|entry| entry.id != host.id)
            .cloned()
            .collect();
        self.show_hosts(hosts, None, cx);
        self.show_save_warning();
    }
}
