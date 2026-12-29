//! The picture of the stream, where it lies in the player and what lies over it.

use super::{Player, toolbar::toolbar_height};
use crate::{
    elements::{dismiss_button, notice_card, stack},
    players,
    theme::{ACCENT, ACCENT_DARK, MUTED, WARNING},
};
use gpui::{Context, MouseButton as GpuiMouseButton, Window, div, img, prelude::*, px, rgb, size};
use gpui_kit::Sizable;

pub(super) struct PictureBounds {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

// GPUI gives an image an intrinsic aspect ratio during layout. An image
// sized in percentages can grow taller than an ultrawide viewport before
// ObjectFit is applied. Constrain the element itself to the fitted picture.
pub(super) fn picture_bounds(viewport: (f32, f32), frame: (u16, u16)) -> PictureBounds {
    let (w, h) = (viewport.0.max(1.), viewport.1.max(1.));
    let (fw, fh) = (f32::from(frame.0.max(1)), f32::from(frame.1.max(1)));
    let scale = (w / fw).min(h / fh);
    let width = fw * scale;
    let height = fh * scale;
    PictureBounds {
        left: (w - width) / 2.,
        top: (h - height) / 2.,
        width,
        height,
    }
}

impl players::Tile {
    /// The part of the window that shows the picture.
    pub(crate) fn video_region(self, frame: (u16, u16)) -> gpui::Bounds<gpui::Pixels> {
        let toolbar = toolbar_height(self.fullscreen);
        let rect = picture_bounds((self.w, self.h - toolbar), frame);
        gpui::bounds(
            gpui::point(px(self.x + rect.left), px(self.y + toolbar + rect.top)),
            size(px(rect.width), px(rect.height)),
        )
    }
}

/// What the stream is doing while it has no picture to show.
fn empty_picture_text(connected: bool, closing: bool, notice: Option<&str>) -> &str {
    match notice {
        // Before the connection opens this says what is starting, and after a
        // failure why it ended. In between, hints have their own cards.
        Some(notice) if !connected => notice,
        // Stopping can take seconds if the host no longer answers.
        _ if closing => "Disconnecting…",
        _ => "Waiting for the first video frame…",
    }
}

impl Player {
    pub(super) fn frame_size(&self) -> (u16, u16) {
        let fallback = (self.settings.width, self.settings.height);
        let Some(image) = self.scene_images.latest.as_ref() else {
            return fallback;
        };
        let size = image.size(0);
        (
            u16::try_from(u32::from(size.width)).unwrap_or(fallback.0),
            u16::try_from(u32::from(size.height)).unwrap_or(fallback.1),
        )
    }

    /// The picture with everything that lies over it. It takes the mouse.
    pub(super) fn surface(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fullscreen = self.is_fullscreen(window);
        let viewport = self.viewport(window);
        let room = (
            f32::from(viewport.width),
            f32::from(viewport.height) - toolbar_height(fullscreen),
        );
        let surface = div()
            .relative()
            .w_full()
            .h_full()
            .bg(rgb(0x000000))
            .when(self.capture_reads_device(), |surface| {
                surface.cursor(gpui::CursorStyle::None)
            });
        let mut surface = self.show_picture(surface, room);
        if self.show_native_stats {
            surface = surface.child(self.diagnostics.panel(
                room,
                self.frame_size(),
                self.settings,
                self.native_bitrate_recommendation,
            ));
        }
        // On top of the diagnostics, which leave little room in a small tile.
        surface = surface.children(self.notice_cards(fullscreen, cx));
        if !fullscreen {
            surface = surface.children(self.corner_notes());
        }
        for button in GpuiMouseButton::all() {
            surface = surface
                .on_mouse_down(button, cx.listener(Self::native_mouse_down))
                .on_mouse_up(button, cx.listener(Self::native_mouse_up))
                .on_mouse_up_out(button, cx.listener(Self::native_mouse_up));
        }
        surface
            .on_mouse_move(cx.listener(Self::native_mouse_move))
            .on_scroll_wheel(cx.listener(Self::native_scroll))
    }

    fn show_picture(&self, surface: gpui::Div, room: (f32, f32)) -> gpui::Div {
        let Some(image) = self.scene_images.latest.clone() else {
            let connected = self.native_stream.is_some();
            let text = empty_picture_text(connected, self.closing, self.notice.as_deref());
            return surface
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(MUTED))
                .child(text.to_owned());
        };
        let rect = picture_bounds(room, self.frame_size());
        surface.child(
            img(image)
                .absolute()
                .left(px(rect.left))
                .top(px(rect.top))
                .w(px(rect.width))
                .h(px(rect.height))
                .object_fit(gpui::ObjectFit::Fill)
                .when(self.hide_local_cursor, |picture| {
                    picture.cursor(gpui::CursorStyle::None)
                }),
        )
    }

    /// How the picture differs from what the host sent, and which bitrate the
    /// network suggests. The diagnostics say the latter themselves.
    fn corner_notes(&self) -> impl Iterator<Item = gpui::Div> + use<> {
        let note = |text: gpui::SharedString| {
            div()
                .absolute()
                .right_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .text_xs()
                .child(text)
        };
        let converted = self.tone_mapped.then(|| {
            note("HDR to SDR".into())
                .top_2()
                .bg(rgb(ACCENT_DARK))
                .text_color(rgb(ACCENT))
        });
        let bitrate = self
            .native_bitrate_recommendation
            .filter(|_| !self.show_native_stats)
            .map(|advice| {
                let text = format!(
                    "Network suggests {} Mbps from {} Mbps",
                    advice.recommended_mbps, advice.configured_mbps
                );
                note(text.into())
                    .bottom_2()
                    .bg(rgb(0x4d351f))
                    .text_color(rgb(WARNING))
            });
        converted.into_iter().chain(bitrate)
    }

    fn notice_cards(&self, fullscreen: bool, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let mut notices = self.notices.visible(fullscreen).peekable();
        notices.peek()?;
        // The pointer belongs to the host in full screen and while captured.
        // A card there must not take a click that was meant for the game.
        let interactive = !fullscreen && self.pointer_capture.is_none();
        Some(
            stack()
                .absolute()
                .top_2()
                .left_2()
                .right(px(80.))
                .items_start()
                .gap_1()
                .children(notices.map(|notice| {
                    let source = notice.source;
                    let card = notice_card().max_w_full().child(notice.text.clone());
                    card.when(interactive && notice.can_dismiss(), |card| {
                        // Beside the text in a flex row, the button would
                        // squeeze the text to one letter per line.
                        card.occlude().relative().pr_8().child(
                            div().absolute().top_2().right_1().child(
                                dismiss_button(("dismiss-notice", source as usize))
                                    .xsmall()
                                    .on_click(cx.listener(move |player, _, window, cx| {
                                        player.focus.focus(window);
                                        player.notices.dismiss(source);
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closing_stream_never_claims_to_wait_for_its_first_picture() {
        let starting = Some("Starting Desktop…");
        for (connected, closing, notice, expected) in [
            (false, false, starting, "Starting Desktop…"),
            (true, false, None, "Waiting for the first video frame…"),
            (true, false, starting, "Waiting for the first video frame…"),
            (false, true, None, "Disconnecting…"),
            (false, true, Some("No video"), "No video"),
        ] {
            assert_eq!(empty_picture_text(connected, closing, notice), expected);
        }
    }
}
