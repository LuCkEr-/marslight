//! Marslight: keys that Windows makes up.
//!
//! While Num Lock is on, Shift gives a key of the keypad its other meaning,
//! such as the left arrow for 4. Windows does that by reporting that Shift came
//! up right before the key moves, and that it went down again afterwards. On a
//! layout with AltGr it reports a left Ctrl key right before the right Alt key.
//! A view that gets keys by their position needs them as they really are.
//!
//! Only the key behind it tells that a key was made up. A keyboard hook, also
//! one of another program, holds that key up. The view may then have got the
//! made up one already, and gets the opposite as soon as the truth is known.

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_LSHIFT: u16 = 0xa0;
const VK_RSHIFT: u16 = 0xa1;
const LEFT_CONTROL: u32 = 0x1d;
const RIGHT_ALT: u32 = 0x138;

/// A message about one key.
#[derive(Clone, Copy, Debug)]
pub struct KeyMessage {
    /// What the key means at the moment.
    pub virtual_key: u16,
    /// The scan code, plus 0x100 for extended keys.
    pub code: u32,
    /// Whether the key went down rather than up.
    pub pressed: bool,
    /// Whether it was down already.
    pub is_held: bool,
    /// When Windows sent the message, in milliseconds.
    pub time: u32,
}

/// What makes Windows make keys up.
#[derive(Clone, Copy, Debug)]
pub struct KeyboardState {
    /// Num Lock is on.
    pub num_lock: bool,
    /// The layout has AltGr in the place of the right Alt key.
    pub altgr: bool,
}

impl KeyMessage {
    /// One bit for each key of the keypad that has two meanings.
    fn keypad_bit(&self) -> Option<u32> {
        matches!(self.code, 0x47..=0x49 | 0x4b..=0x4d | 0x4f..=0x53)
            .then(|| 1 << (self.code - 0x47))
    }

    /// Clear, the arrows and their neighbors, Insert and Delete.
    fn is_navigation(&self) -> bool {
        matches!(self.virtual_key, 0x0c | 0x21..=0x28 | 0x2d | 0x2e)
    }

    /// Whether Windows can have made up this key. It takes the one behind it to
    /// find out.
    pub fn is_doubtful(&self) -> bool {
        match self.virtual_key {
            VK_SHIFT => !self.pressed,
            VK_CONTROL => self.code == LEFT_CONTROL,
            _ => false,
        }
    }

    /// Whether Windows made up this key because of the one behind it.
    fn belongs_to(&self, next: &Self, keyboard: KeyboardState) -> bool {
        self.is_doubtful()
            && next.time == self.time
            && if self.virtual_key == VK_SHIFT {
                // If Shift had come up, the key would have its digit.
                keyboard.num_lock && next.keypad_bit().is_some() && next.is_navigation()
            } else {
                keyboard.altgr && next.code == RIGHT_ALT
            }
    }
}

/// Remembers what is needed to tell a made up key from a real one.
#[derive(Default)]
pub struct MadeUpKeys {
    /// The view got this key before the one behind it was there.
    unproven: Option<KeyMessage>,
    /// The Shift key that Windows reported as up although it was down.
    lifted: Option<u32>,
    /// The keys of the keypad that are down.
    keypad: u32,
}

impl MadeUpKeys {
    /// Call first for each key. If the view got a made up key right before this
    /// one, returns what takes it back: a key, and whether it goes down.
    pub fn correction(
        &mut self,
        key: KeyMessage,
        keyboard: KeyboardState,
    ) -> Option<(u32, bool)> {
        let wrong = self.unproven.take()?;
        if !wrong.belongs_to(&key, keyboard) {
            return None;
        }
        if wrong.virtual_key == VK_SHIFT {
            self.lifted = Some(wrong.code);
            return Some((wrong.code, true));
        }
        // The Ctrl key itself was down before, or is up again anyway.
        (wrong.pressed && !wrong.is_held).then_some((wrong.code, false))
    }

    /// Whether to keep this key from the view. `next` is the key message
    /// behind it, if that is there already.
    pub fn is_made_up(
        &mut self,
        key: KeyMessage,
        next: Option<KeyMessage>,
        keyboard: KeyboardState,
    ) -> bool {
        let made_up = next.is_some_and(|next| key.belongs_to(&next, keyboard));
        if key.virtual_key == VK_SHIFT {
            self.lifted = made_up.then_some(key.code);
        }
        self.unproven = (key.is_doubtful() && next.is_none()).then_some(key);
        made_up
    }

    /// Call after each key. When the last key of the keypad is up, returns a
    /// Shift key that came up in the meantime without a message, so that it
    /// can never stay down.
    pub fn missed_release(
        &mut self,
        key: KeyMessage,
        is_down: impl FnOnce(u16) -> bool,
    ) -> Option<u32> {
        let bit = key.keypad_bit()?;
        if key.pressed {
            self.keypad |= bit;
            return None;
        }
        self.keypad &= !bit;
        if self.keypad != 0 {
            return None;
        }
        let shift = self.lifted.take()?;
        let virtual_key = if shift & 0xff == 0x36 {
            VK_RSHIFT
        } else {
            VK_LSHIFT
        };
        (!is_down(virtual_key)).then_some(shift)
    }
}
