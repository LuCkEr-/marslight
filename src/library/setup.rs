//! Adding a computer by its address, and pairing with one.

use super::{Library, Page, notice::joined};
use crate::{
    elements::{button, dot, label, muted, row, scroll, stack, title},
    own_thread::on_own_thread,
    theme::{BORDER, PRIMARY, SURFACE, WARNING},
};
use gpui::{Context, Window, div, prelude::*, px, rgb};
use gpui_kit::{Disableable, StyledExt, button::ButtonVariants, input::TextInput};
use marslight::{
    backend::{FileIdentityStore, PairingAttempt},
    discovery::{Host, HostAvailability},
};
use rand::Rng;
use std::sync::Arc;

fn valid_pair_pin(value: &str) -> bool {
    value.len() == 4 && value.chars().all(|character| character.is_ascii_digit())
}

fn generate_pair_pin() -> String {
    format!("{:04}", rand::thread_rng().gen_range(0..10_000))
}

impl Library {
    pub(super) fn begin_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.watch.cancel_add();
        self.came_from = window.focused(cx);
        self.page = Page::Add;
        self.notice = None;
        self.pair_address.clear();
        self.pair_address_input.update(cx, |field, cx| {
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn add_host(&mut self, cx: &mut Context<Self>) {
        let address = self.pair_address.trim().to_owned();
        if self.page == Page::Add && !address.is_empty() {
            self.notice = None;
            self.probe(address, cx);
        }
    }

    /// Connect to the computer at an address. Going back or choosing another
    /// computer leaves the attempt behind.
    pub(super) fn probe(&mut self, address: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let page = self.page;
        let add = self.watch.begin_add();
        let base = self.manager.config().clone();
        let mut worker = self.manager.background();
        cx.spawn(async move |view, cx| {
            let target = address.clone();
            let (worker, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = worker.add(&target);
                    (worker, result)
                })
                .await;
            let _ = view.update(cx, |library, cx| {
                if !library.watch.finish_add(add) {
                    return;
                }
                match result {
                    Ok(host) => {
                        library.manager.absorb(&base, worker);
                        if library.page == page && !library.busy {
                            library.set_host(host, cx);
                        } else {
                            library.keep_host(host);
                        }
                        library.show_save_warning();
                    }
                    Err(error) => {
                        let known = library
                            .manager
                            .saved_id(&address)
                            .filter(|_| error.needs_pairing());
                        if let Some(id) = known {
                            library.notice = None;
                            library.pairing_refused(id, &error);
                            let notice = library.notice.take();
                            if library.page == page {
                                library.select_host(id, cx);
                            }
                            library.notice = notice;
                        } else {
                            library.notice =
                                Some(format!("Could not connect to {address}. {error}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_pairing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(host) = self.selected().cloned() else {
            return;
        };
        if host.paired || host.availability != HostAvailability::Online {
            return;
        }
        self.page = Page::Pairing;
        self.busy = true;
        self.notice = None;
        self.library_page.1.leave();
        self.focus.focus(window);
        self.pair_pin = generate_pair_pin();
        debug_assert!(valid_pair_pin(&self.pair_pin));
        let pin = self.pair_pin.clone();
        let cancelled = Arc::new(PairingAttempt::default());
        self.cancel_pair = Some(cancelled.clone());
        let base = self.manager.config().clone();
        // The worker saves the certificate itself. The host may have approved
        // the pairing by the time this window closes.
        let mut manager = self.manager.clone();
        cx.spawn(async move |view, cx| {
            let token = cancelled.clone();
            let result = on_own_thread(move || {
                let store = FileIdentityStore::new(
                    FileIdentityStore::default_path()
                        .ok_or("The folder for the client identity could not be found.")?,
                );
                let identity = store.load_or_create().map_err(|e| e.to_string())?;
                if token.is_cancelled() {
                    return Err("Cancelled.".to_owned());
                }
                manager
                    .pair_host_cancellable(&host.address, &pin, identity, &token)
                    .map_err(|error| error.to_string())?;
                let paired = manager
                    .paired_host(&host.address)
                    .ok_or("Could not verify the new pairing.")?;
                Ok::<_, String>((manager, paired))
            })
            .await
            .unwrap_or_else(|| Err("Pairing could not start.".into()));
            let _ = view.update(cx, |library, cx| {
                if cancelled.is_cancelled() {
                    return;
                }
                library.cancel_pair = None;
                library.busy = false;
                library.pair_pin.clear();
                library.page = Page::Library;
                match result {
                    Ok((manager, host)) => {
                        library.manager.absorb(&base, manager);
                        library.set_host(host, cx);
                        library.show_save_warning();
                    }
                    Err(error) => {
                        library.notice = Some(joined(
                            Some(error),
                            "Select Pair computer to get another PIN.".into(),
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Adding a computer by its address, or pairing with the selected one.
    pub(super) fn setup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = stack().p_8().gap_4().max_w(px(620.));
        let (heading, content) = if self.page == Page::Add {
            ("Add computer".to_owned(), self.address_form(content, cx))
        } else {
            let host = self.selected();
            let name = host.map_or("", |host| host.name.as_str());
            let content = match host {
                Some(host) => self.pairing_code(content, host, cx),
                None => content,
            };
            (format!("Pair with {name}"), content)
        };
        let heading = stack().child(label("CONNECTION")).child(title(heading));
        let page = stack()
            .gap_0()
            .child(self.banner(174., heading))
            .child(content);
        scroll("setup-scroll", page)
    }

    fn address_form(&self, content: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let connecting = self.watch.is_adding();
        let address = TextInput::new(&self.pair_address_input)
            .disabled(connecting)
            .w_full()
            .cleanable();
        let connect = button("probe")
            .primary()
            .label("Connect")
            .loading(connecting)
            .disabled(self.pair_address.trim().is_empty())
            .on_click(cx.listener(|library, _, _, cx| library.add_host(cx)));
        let cancel = button("cancel-add")
            .ghost()
            .label("Cancel")
            .on_click(cx.listener(|library, _, window, cx| library.go_back(window, cx)));
        content
            .child(muted(
                "Enter the name or IP address of a computer running Sunshine or GameStream. Include the port if you changed it.",
            ))
            .child(
                stack()
                    .child(div().text_sm().font_semibold().child("Computer address"))
                    .child(address),
            )
            .child(row().gap_3().child(connect).child(cancel))
    }

    /// The PIN that the user has to enter on the host, and where.
    fn pairing_code(&self, content: gpui::Div, host: &Host, cx: &mut Context<Self>) -> gpui::Div {
        let name = &host.name;
        let hint = if host.sunshine {
            let port = host
                .address
                .parse::<marslight::backend::HostAddress>()
                .ok()
                .and_then(|address| address.ports().http.checked_add(1))
                .unwrap_or(47990);
            format!(
                "On {name}, enter this code at https://localhost:{port}/pin to pair with Sunshine. The code works for five minutes."
            )
        } else {
            format!(
                "Enter this code in the pairing prompt on {name}. Your library will load automatically."
            )
        };
        let digits = self.pair_pin.chars().map(|digit| {
            div()
                .flex()
                .justify_center()
                .items_center()
                .w(px(62.))
                .h(px(78.))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded_lg()
                .bg(rgb(SURFACE))
                .text_size(px(36.))
                .font_semibold()
                .text_color(rgb(PRIMARY))
                .child(digit.to_string())
        });
        let cancel = button("cancel-pair")
            .outline()
            .label("Cancel")
            .on_click(cx.listener(|library, _, window, cx| library.go_back(window, cx)));
        content
            .child(muted(hint))
            .child(row().gap_3().children(digits))
            .child(
                row()
                    .gap_3()
                    .child(dot(WARNING))
                    .child(muted("Waiting for approval…"))
                    .child(cancel),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_pin_requires_exactly_four_ascii_digits() {
        assert!(valid_pair_pin("0427"));
        assert!(!valid_pair_pin("04275"));
        assert!(!valid_pair_pin("427"));
        assert!(!valid_pair_pin("04a7"));
        assert!(!valid_pair_pin("４２７"));
    }

    #[test]
    fn generated_pairing_pin_is_always_four_ascii_digits() {
        let pin = generate_pair_pin();
        assert_eq!(pin.len(), 4);
        assert!(valid_pair_pin(&pin));
    }
}
