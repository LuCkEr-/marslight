//! Moving through the pages of the window with a controller. This turns
//! presses, held directions and the left stick into single steps.

use std::time::{Duration, Instant};

use gilrs::{Axis, Button, Gamepad, GamepadId, Gilrs};
use smol::channel::{Receiver, Sender};

use super::{Request, ask_reader, pads::PadInput};

/// A step on a page. The controller has done its part once this is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Left,
    Right,
    Activate,
    Back,
    PreviousTab,
    NextTab,
}

const KEYS: [NavKey; 8] = [
    NavKey::Up,
    NavKey::Down,
    NavKey::Left,
    NavKey::Right,
    NavKey::Activate,
    NavKey::Back,
    NavKey::PreviousTab,
    NavKey::NextTab,
];

/// A held direction repeats like a key on the keyboard.
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_INTERVAL: Duration = Duration::from_millis(100);

/// The stick counts as pushed beyond the first value and as let go below the
/// second. The gap keeps a stick near one of them from pressing repeatedly.
const STICK_PUSHED: f32 = 0.6;
const STICK_RELEASED: f32 = 0.4;

/// Windows shows a controller at rest until the window is in front, so a
/// button that was down all along looks like a new press right afterwards.
const SETTLE: Duration = Duration::from_millis(150);

/// More steps than anyone can press ahead of a page that is slow to draw.
const QUEUE: usize = 8;

impl NavKey {
    fn bit(self) -> u8 {
        1 << self as u8
    }

    fn repeats(self) -> bool {
        matches!(self, Self::Up | Self::Down | Self::Left | Self::Right)
    }

    fn from_button(button: Button, swap_face_buttons: bool) -> Option<Self> {
        let (activate, back) = if swap_face_buttons {
            (Button::East, Button::South)
        } else {
            (Button::South, Button::East)
        };
        Some(match button {
            Button::DPadUp => Self::Up,
            Button::DPadDown => Self::Down,
            Button::DPadLeft => Self::Left,
            Button::DPadRight => Self::Right,
            Button::LeftTrigger => Self::PreviousTab,
            Button::RightTrigger => Self::NextTab,
            button if button == activate => Self::Activate,
            button if button == back => Self::Back,
            _ => return None,
        })
    }

    /// The direction of a stick that pointed to `held` until now.
    fn from_stick(held: Option<Self>, (x, y): (f32, f32)) -> Option<Self> {
        let still_pushed = held.is_some_and(|key| {
            let reach = match key {
                Self::Up => y,
                Self::Down => -y,
                Self::Left => -x,
                _ => x,
            };
            reach > STICK_RELEASED
        });
        if still_pushed {
            return held;
        }
        let (key, reach) = if x.abs() > y.abs() {
            (if x < 0. { Self::Left } else { Self::Right }, x.abs())
        } else {
            (if y < 0. { Self::Down } else { Self::Up }, y.abs())
        };
        (reach > STICK_PUSHED).then_some(key)
    }
}

/// What a controller reads when the pages start to listen, or after an event.
#[derive(Debug, Clone, Copy)]
struct Reading {
    id: usize,
    stick: (f32, f32),
    /// No button is down, whether it does something here or not.
    buttons_up: bool,
}

impl Reading {
    fn of(id: GamepadId, gamepad: &Gamepad<'_>) -> Self {
        Self {
            id: id.into(),
            stick: (
                gamepad.value(Axis::LeftStickX),
                gamepad.value(Axis::LeftStickY),
            ),
            buttons_up: gamepad
                .state()
                .buttons()
                .all(|(_, button)| !button.is_pressed()),
        }
    }

    fn at_rest(&self) -> bool {
        self.buttons_up && self.stick.0.abs().max(self.stick.1.abs()) <= STICK_RELEASED
    }
}

struct Pad {
    id: usize,
    buttons: u8,
    stick: Option<NavKey>,
    /// Everything was up since the pages began to listen. Until then this
    /// controller may still hold a button that was meant for something else.
    rested: bool,
}

/// Turns the state of all controllers into steps. Several of them count as
/// one, because Steam can show the same controller a second time.
struct Navigator {
    /// Presses before this belong to whatever had the controllers earlier.
    since: Instant,
    swap_face_buttons: bool,
    pads: Vec<Pad>,
    /// The direction that repeats, and when it does so next.
    repeat: Option<(NavKey, Instant)>,
}

impl Navigator {
    fn new(
        since: Instant,
        swap_face_buttons: bool,
        connected: impl IntoIterator<Item = Reading>,
    ) -> Self {
        let pads = connected
            .into_iter()
            .map(|reading| Pad {
                id: reading.id,
                buttons: 0,
                stick: None,
                rested: reading.at_rest(),
            })
            .collect();
        Self {
            since,
            swap_face_buttons,
            pads,
            repeat: None,
        }
    }

    /// The steps that any controller holds down.
    fn held(&self) -> u8 {
        self.pads
            .iter()
            .filter(|pad| pad.rested)
            .fold(0, |held, pad| {
                held | pad.buttons | pad.stick.map_or(0, NavKey::bit)
            })
    }

    /// Take one change of a controller, which now reads `reading`.
    fn input(&mut self, input: PadInput, reading: Reading, now: Instant) -> Option<NavKey> {
        let before = self.held();
        let pad = self.pads.iter_mut().find(|pad| pad.id == reading.id)?;
        match input {
            PadInput::Button(button, pressed) => {
                let key = NavKey::from_button(button, self.swap_face_buttons);
                let bit = key.map_or(0, NavKey::bit);
                if pressed {
                    pad.buttons |= bit;
                } else {
                    pad.buttons &= !bit;
                }
            }
            PadInput::Axis(..) => pad.stick = NavKey::from_stick(pad.stick, reading.stick),
            // Triggers press and release like any other button as well.
            PadInput::Value(..) => return None,
        }
        pad.rested = reading.at_rest() || pad.rested && now >= self.since;
        let held = self.held();
        if self.repeat.is_some_and(|(key, _)| held & key.bit() == 0) {
            self.repeat = None;
        }
        let pressed = KEYS
            .into_iter()
            .find(|key| held & !before & key.bit() != 0)?;
        // Like on a keyboard, only the newest key repeats.
        self.repeat = pressed.repeats().then(|| (pressed, now + REPEAT_DELAY));
        Some(pressed)
    }

    fn repeat(&mut self, now: Instant) -> Option<NavKey> {
        let (key, due) = self.repeat.as_mut()?;
        if now < *due {
            return None;
        }
        *due = now + REPEAT_INTERVAL;
        Some(*key)
    }
}

/// The pages that asked for the controllers.
pub(super) struct Pages {
    keys: Sender<NavKey>,
    swap_face_buttons: bool,
    /// Missing while a stream has the controllers.
    navigator: Option<Navigator>,
}

impl Pages {
    pub(super) fn new(keys: Sender<NavKey>, swap_face_buttons: bool) -> Self {
        Self {
            keys,
            swap_face_buttons,
            navigator: None,
        }
    }

    /// Whether anyone still waits for keys.
    pub(super) fn open(&self) -> bool {
        !self.keys.is_closed()
    }

    /// Begin again with whatever is held now. Used when a stream takes the
    /// controllers, and when one of them comes or goes.
    pub(super) fn forget(&mut self) {
        self.navigator = None;
    }

    pub(super) fn listen(&mut self, gilrs: &Gilrs) {
        let swap = self.swap_face_buttons;
        self.navigator.get_or_insert_with(|| {
            let pads = gilrs.gamepads().map(|(id, pad)| Reading::of(id, &pad));
            Navigator::new(Instant::now() + SETTLE, swap, pads)
        });
    }

    pub(super) fn input(&mut self, input: PadInput, id: GamepadId, gilrs: &Gilrs, now: Instant) {
        let reading = Reading::of(id, &gilrs.gamepad(id));
        if let Some(navigator) = &mut self.navigator
            && let Some(key) = navigator.input(input, reading, now)
        {
            let _ = self.keys.try_send(key);
        }
    }

    pub(super) fn tick(&mut self, now: Instant) {
        // A page that lags behind must not run on after the button is up.
        if let Some(key) = self.navigator.as_mut().and_then(|pads| pads.repeat(now))
            && self.keys.is_empty()
        {
            let _ = self.keys.try_send(key);
        }
    }

    /// How long the reader may sleep, at most `idle`.
    pub(super) fn wait(&self, now: Instant, idle: Duration) -> Duration {
        self.navigator
            .as_ref()
            .and_then(|navigator| navigator.repeat)
            .map_or(idle, |(_, due)| {
                due.saturating_duration_since(now).min(idle)
            })
    }
}

/// Follow every controller until the receiver is dropped. Only one window has
/// pages, so a new call takes over from the one before. Nothing arrives while
/// a stream has the controllers, and a button that was already down has to be
/// let go before it counts.
pub fn navigation_keys(swap_face_buttons: bool) -> Receiver<NavKey> {
    let (sender, keys) = smol::channel::bounded(QUEUE);
    ask_reader(Request::Navigate(Pages::new(sender, swap_face_buttons)));
    keys
}

#[cfg(test)]
mod tests;
