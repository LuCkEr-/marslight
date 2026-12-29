//! The library owns the layout. Players receive a position even while hidden
//! so zoom, focus, and browsing the library never change the sound field. Only
//! a user who wants to hear nothing but the selected stream hears it move.

use super::{
    LIMIT, Phase, Players, Slot,
    board::{self, Layout},
};
use crate::library::Library;
use gpui::{Context, Window};
use marslight::{
    audio::AudioPosition::{self, *},
    discovery::HostId,
    protocol::SoundMix,
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoundMode {
    #[default]
    Single,
    Standard,
    Spatial(AudioPosition),
    /// Only one stream is heard, and this says whether it is this one.
    Selected(bool),
}

impl SoundMode {
    pub(crate) fn position(self) -> AudioPosition {
        match self {
            Self::Spatial(position) => position,
            _ => Direct,
        }
    }

    pub(crate) fn spatial(self) -> bool {
        matches!(self, Self::Spatial(_))
    }

    /// Separate from the mute button, which stays as the user left it.
    pub(crate) fn heard(self) -> bool {
        self != Self::Selected(false)
    }

    pub(crate) fn label(
        self,
        inline: bool,
        muted: bool,
        unavailable: bool,
        channels: Option<u16>,
    ) -> Option<&'static str> {
        match self {
            Self::Single => None,
            Self::Standard | Self::Selected(_) if inline => None,
            _ if muted => Some("Muted"),
            _ if unavailable => Some("Unavailable"),
            Self::Standard => Some("Standard"),
            Self::Selected(true) => Some("Selected"),
            Self::Selected(false) => Some("Not selected"),
            Self::Spatial(position) => Some(assignment(position, channels)),
        }
    }
}

pub(super) fn grid_routes(
    n: usize,
    layout: Layout,
    width: f32,
    height: f32,
) -> [AudioPosition; LIMIT] {
    match n {
        2 if board::columns(n, layout, width, height) == 1 => [Front, Rear, Direct, Direct],
        2 => [Left, Right, Direct, Direct],
        3 => [FrontLeft, FrontRight, Rear, Direct],
        4 => [FrontLeft, FrontRight, RearLeft, RearRight],
        _ => [Direct; LIMIT],
    }
}

pub(super) fn window_routes(centers: &[(f32, f32)]) -> [AudioPosition; LIMIT] {
    use std::cmp::Ordering::*;
    let n = centers.len();
    let mut routes = [Direct; LIMIT];
    if !(2..=LIMIT).contains(&n) {
        return routes;
    }
    let (mut left, mut top) = centers[0];
    let (mut right, mut bottom) = centers[0];
    for &(x, y) in centers {
        left = left.min(x);
        top = top.min(y);
        right = right.max(x);
        bottom = bottom.max(y);
    }
    let (w, h) = (right - left, bottom - top);
    // Wayland hides global coordinates. Use launch order for coincident windows too.
    if w.max(h) < 1. {
        return grid_routes(n, Layout::Columns, 0., 0.);
    }
    // A small vertical offset in a horizontal row shouldn't send sound to the rear.
    let axis = |offset: f32, span: f32, other: f32| {
        if span < 0.2 * other || offset.abs() <= 0.2 * span {
            Equal
        } else if offset < 0. {
            Less
        } else {
            Greater
        }
    };
    for (&(x, y), route) in centers.iter().zip(&mut routes) {
        let dx = x - (left + right) * 0.5;
        let dy = y - (top + bottom) * 0.5;
        *route = if n == 2 {
            if w >= h {
                if dx < 0. { Left } else { Right }
            } else if dy < 0. {
                Front
            } else {
                Rear
            }
        } else {
            match (axis(dx, w, h), axis(dy, h, w)) {
                (Less, Less) => FrontLeft,
                (Greater, Less) => FrontRight,
                (Less, Greater) => RearLeft,
                (Greater, Greater) => RearRight,
                (Equal, Less) => Front,
                (Equal, Greater) => Rear,
                (Less, Equal) => Left,
                (Greater, Equal) => Right,
                (Equal, Equal) => Direct,
            }
        };
    }
    routes
}

pub(super) fn assignment(position: AudioPosition, channels: Option<u16>) -> &'static str {
    let Some(channels) = channels else {
        return "Connecting";
    };
    match position.for_output(channels) {
        Direct if channels == 1 => "Mono",
        Direct if position == Direct => "Full mix",
        Direct => "Stereo",
        Left => "Left",
        Right => "Right",
        Front => "Front",
        // A 5.1 endpoint has one surround pair, either side or back.
        // On 7.1 the rear pair is distinct from the side speakers.
        Rear if channels == 6 => "Surround",
        RearLeft if channels == 6 => "Surround left",
        RearRight if channels == 6 => "Surround right",
        Rear => "Rear",
        FrontLeft => "Front left",
        FrontRight => "Front right",
        RearLeft => "Rear left",
        RearRight => "Rear right",
    }
}

#[cfg(any(test, target_os = "windows"))]
pub(super) fn windows_center(
    previous: (f32, f32),
    minimized: bool,
    client_rect: impl FnOnce() -> Option<[i32; 4]>,
) -> (f32, f32) {
    // WM_MOVE can report an offscreen origin during minimization. Retain
    // the last placement until the window has valid, visible bounds again.
    if minimized {
        return previous;
    }
    let Some([x, y, width, height]) = client_rect() else {
        return previous;
    };
    if width <= 0 || height <= 0 {
        return previous;
    }
    (
        x as f32 + width as f32 * 0.5,
        y as f32 + height as f32 * 0.5,
    )
}

#[cfg(target_os = "windows")]
pub(crate) fn screen_center(window: &Window, previous: (f32, f32)) -> (f32, f32) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{GetClientRect, IsIconic},
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return previous;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return previous;
    };
    let hwnd = handle.hwnd.get() as HWND;
    // GPUI divides each window's screen origin by its own monitor scale.
    // Compare all players in one physical desktop coordinate space instead.
    // SAFETY: the live GPUI window owns this HWND for the duration of the query.
    let minimized = unsafe { IsIconic(hwnd) } != 0;
    windows_center(previous, minimized, || {
        let mut origin = POINT::default();
        let mut client = RECT::default();
        // SAFETY: both calls write to local structures. GetClientRect starts at (0, 0).
        let valid = unsafe {
            GetClientRect(hwnd, &mut client) != 0 && ClientToScreen(hwnd, &mut origin) != 0
        };
        valid.then_some([origin.x, origin.y, client.right, client.bottom])
    })
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn screen_center(window: &Window, _previous: (f32, f32)) -> (f32, f32) {
    let point = window.bounds().center();
    (f32::from(point.x), f32::from(point.y))
}

impl Players {
    pub(super) fn plays_nothing(&mut self, id: HostId) {
        if let Some(slot) = self.items.iter_mut().find(|slot| slot.host.id == id) {
            slot.silent = true;
        }
    }

    /// Moves the sound to the selected stream. While that one connects or ends
    /// it has nothing to play, and a preview never has. Then the stream before
    /// it stays, or else the last one that does play.
    pub(super) fn follow_selection(&mut self) {
        let plays = |id: &HostId| {
            self.get(*id)
                .is_some_and(|slot| slot.phase == Phase::Live && !slot.silent)
        };
        let others = self.items.iter().rev().map(|slot| slot.host.id);
        self.heard = [self.focused, self.heard]
            .into_iter()
            .flatten()
            .chain(others)
            .find(plays)
            .or(self.focused);
    }

    pub(super) fn sound_mode(
        &self,
        slot: &Slot,
        mix: SoundMix,
        position: AudioPosition,
    ) -> SoundMode {
        match mix {
            _ if self.len() == 1 => SoundMode::Single,
            SoundMix::All => SoundMode::Standard,
            SoundMix::Placed => SoundMode::Spatial(position),
            SoundMix::Selected => SoundMode::Selected(self.heard == Some(slot.host.id)),
        }
    }
}

impl Library {
    // A minimized library may not repaint when a separate player moves or
    // exits. Only speaker positions in the board need its size, so everything
    // else changes at once, also while the board draws nothing.
    pub(crate) fn sync_window_audio(&mut self, cx: &mut Context<Self>) {
        if self.settings.separate_windows || self.settings.sound_mix != SoundMix::Placed {
            self.sync_screen_audio((0., 0.), cx);
        }
    }

    pub(crate) fn sync_screen_audio(&mut self, (w, h): (f32, f32), cx: &mut Context<Self>) {
        self.players.follow_selection();
        let n = self.players.len();
        let mix = self.settings.sound_mix;
        let positions = if mix != SoundMix::Placed || n < 2 {
            [Direct; LIMIT]
        } else if self.settings.separate_windows {
            let mut centers = [(0., 0.); LIMIT];
            for (p, center) in self.players.items.iter().zip(&mut centers) {
                if let Some(view) = &p.view {
                    *center = view.read(cx).sound_center();
                }
            }
            window_routes(&centers[..n])
        } else {
            grid_routes(n, self.players.layout, w, h)
        };
        for (slot, position) in self.players.items.iter().zip(positions) {
            let Some(view) = &slot.view else { continue };
            let mode = self.players.sound_mode(slot, mix, position);
            view.update(cx, |player, cx| player.set_sound_mode(mode, cx));
        }
    }
}
