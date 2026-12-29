//! Physical keys and the codes that a GameStream host expects for them.
//!
//! The protocol names a key by the Windows virtual key that a US keyboard has
//! in the same position, whatever the layout on either computer. The host
//! turns that back into a scan code and applies its own layout.

use crate::{
    ffi::{
        MODIFIER_ALT, MODIFIER_CTRL, MODIFIER_EXTENDED, MODIFIER_META, MODIFIER_SHIFT,
        SS_KBE_FLAG_NON_NORMALIZED,
    },
    input::{ButtonAction, InputEvent, KeyboardEvent},
};

/// A key in the form the host understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostKey {
    /// The virtual key in this position on a US keyboard.
    pub code: u8,
    /// Tells keys with an E0 scan code from their twins, such as the two
    /// Enter keys.
    pub extended: bool,
    /// The position does not exist on a US keyboard, so the host has to use
    /// the virtual key as it is instead of deriving a scan code from it.
    pub literal: bool,
}

/// A row of the table: Windows scan code, evdev key code and virtual key.
type Row = (u16, u16, u8);

/// Scan codes are set 1 as Windows reports them, with 0x100 for the E0
/// prefix. The two quirks are Num Lock, which Windows marks as extended, and
/// Pause, which has the scan code that Num Lock sends.
#[rustfmt::skip]
const KEYS: &[Row] = &[
    (0x01, 1, 0x1b),    // Escape
    (0x02, 2, 0x31),    // 1
    (0x03, 3, 0x32),    // 2
    (0x04, 4, 0x33),    // 3
    (0x05, 5, 0x34),    // 4
    (0x06, 6, 0x35),    // 5
    (0x07, 7, 0x36),    // 6
    (0x08, 8, 0x37),    // 7
    (0x09, 9, 0x38),    // 8
    (0x0a, 10, 0x39),   // 9
    (0x0b, 11, 0x30),   // 0
    (0x0c, 12, 0xbd),   // Minus
    (0x0d, 13, 0xbb),   // Equals
    (0x0e, 14, 0x08),   // Backspace
    (0x0f, 15, 0x09),   // Tab
    (0x10, 16, b'Q'),
    (0x11, 17, b'W'),
    (0x12, 18, b'E'),
    (0x13, 19, b'R'),
    (0x14, 20, b'T'),
    (0x15, 21, b'Y'),
    (0x16, 22, b'U'),
    (0x17, 23, b'I'),
    (0x18, 24, b'O'),
    (0x19, 25, b'P'),
    (0x1a, 26, 0xdb),   // Left bracket
    (0x1b, 27, 0xdd),   // Right bracket
    (0x1c, 28, 0x0d),   // Enter
    (0x1d, 29, 0xa2),   // Left Ctrl
    (0x1e, 30, b'A'),
    (0x1f, 31, b'S'),
    (0x20, 32, b'D'),
    (0x21, 33, b'F'),
    (0x22, 34, b'G'),
    (0x23, 35, b'H'),
    (0x24, 36, b'J'),
    (0x25, 37, b'K'),
    (0x26, 38, b'L'),
    (0x27, 39, 0xba),   // Semicolon
    (0x28, 40, 0xde),   // Apostrophe
    (0x29, 41, 0xc0),   // Grave
    (0x2a, 42, 0xa0),   // Left Shift
    (0x2b, 43, 0xdc),   // Backslash
    (0x2c, 44, b'Z'),
    (0x2d, 45, b'X'),
    (0x2e, 46, b'C'),
    (0x2f, 47, b'V'),
    (0x30, 48, b'B'),
    (0x31, 49, b'N'),
    (0x32, 50, b'M'),
    (0x33, 51, 0xbc),   // Comma
    (0x34, 52, 0xbe),   // Period
    (0x35, 53, 0xbf),   // Slash
    (0x36, 54, 0xa1),   // Right Shift
    (0x37, 55, 0x6a),   // Keypad *
    (0x38, 56, 0xa4),   // Left Alt
    (0x39, 57, 0x20),   // Space
    (0x3a, 58, 0x14),   // Caps Lock
    (0x3b, 59, 0x70),   // F1
    (0x3c, 60, 0x71),   // F2
    (0x3d, 61, 0x72),   // F3
    (0x3e, 62, 0x73),   // F4
    (0x3f, 63, 0x74),   // F5
    (0x40, 64, 0x75),   // F6
    (0x41, 65, 0x76),   // F7
    (0x42, 66, 0x77),   // F8
    (0x43, 67, 0x78),   // F9
    (0x44, 68, 0x79),   // F10
    (0x57, 87, 0x7a),   // F11
    (0x58, 88, 0x7b),   // F12
    (0x64, 183, 0x7c),  // F13
    (0x65, 184, 0x7d),  // F14
    (0x66, 185, 0x7e),  // F15
    (0x67, 186, 0x7f),  // F16
    (0x68, 187, 0x80),  // F17
    (0x69, 188, 0x81),  // F18
    (0x6a, 189, 0x82),  // F19
    (0x6b, 190, 0x83),  // F20
    (0x6c, 191, 0x84),  // F21
    (0x6d, 192, 0x85),  // F22
    (0x6e, 193, 0x86),  // F23
    (0x76, 194, 0x87),  // F24
    (0x137, 99, 0x2c),  // Print Screen
    (0x46, 70, 0x91),   // Scroll Lock
    (0x45, 119, 0x13),  // Pause
    (0x152, 110, 0x2d), // Insert
    (0x147, 102, 0x24), // Home
    (0x149, 104, 0x21), // Page Up
    (0x153, 111, 0x2e), // Delete
    (0x14f, 107, 0x23), // End
    (0x151, 109, 0x22), // Page Down
    (0x14d, 106, 0x27), // Right
    (0x14b, 105, 0x25), // Left
    (0x150, 108, 0x28), // Down
    (0x148, 103, 0x26), // Up
    (0x145, 69, 0x90),  // Num Lock
    (0x135, 98, 0x6f),  // Keypad /
    (0x4a, 74, 0x6d),   // Keypad -
    (0x4e, 78, 0x6b),   // Keypad +
    (0x11c, 96, 0x0d),  // Keypad Enter
    (0x4f, 79, 0x61),   // Keypad 1
    (0x50, 80, 0x62),   // Keypad 2
    (0x51, 81, 0x63),   // Keypad 3
    (0x4b, 75, 0x64),   // Keypad 4
    (0x4c, 76, 0x65),   // Keypad 5
    (0x4d, 77, 0x66),   // Keypad 6
    (0x47, 71, 0x67),   // Keypad 7
    (0x48, 72, 0x68),   // Keypad 8
    (0x49, 73, 0x69),   // Keypad 9
    (0x52, 82, 0x60),   // Keypad 0
    (0x53, 83, 0x6e),   // Keypad .
    // A US keyboard lacks these two, but hosts know their positions. The
    // layout of the host decides what they type.
    (0x73, 89, 0xc1),   // Slash on Brazilian, backslash on Japanese keyboards
    (0x7e, 121, 0xc2),  // Keypad separator on Brazilian keyboards
    (0x11d, 97, 0xa3),  // Right Ctrl
    (0x138, 100, 0xa5), // Right Alt
    (0x15b, 125, 0x5b), // Left Windows
    (0x15c, 126, 0x5c), // Right Windows
    (0x15d, 127, 0x5d), // Menu
    (0x56, 86, 0xe2),   // The key beside left Shift on ISO keyboards
    (0x16a, 158, 0xa6), // Browser back
    (0x169, 159, 0xa7), // Browser forward
    (0x167, 173, 0xa8), // Browser refresh
    (0x168, 128, 0xa9), // Browser stop
    (0x165, 217, 0xaa), // Browser search
    (0x166, 156, 0xab), // Browser favorites
    (0x132, 172, 0xac), // Browser home
    (0x120, 113, 0xad), // Mute
    (0x12e, 114, 0xae), // Volume down
    (0x130, 115, 0xaf), // Volume up
    (0x119, 163, 0xb0), // Next track
    (0x110, 165, 0xb1), // Previous track
    (0x124, 166, 0xb2), // Stop
    (0x122, 164, 0xb3), // Play or pause
];

/// Keys that Japanese and Korean keyboards add. Their codes only mean
/// something on a host with the same layout.
#[rustfmt::skip]
const LITERAL_KEYS: &[Row] = &[
    (0x7d, 124, 0xdc),  // Yen
    (0x79, 92, 0x1c),   // Henkan
    (0x7b, 94, 0x1d),   // Muhenkan
    (0xf2, 122, 0x15),  // Hangul
    (0xf1, 123, 0x19),  // Hanja
];

const TAB: u8 = 0x09;
const ENTER: u8 = 0x0d;
const PRINT_SCREEN: u8 = 0x2c;
const NUM_LOCK: u8 = 0x90;

impl HostKey {
    /// Finds the key for a code from GPUI's `PhysicalKeyEvent` or from the
    /// keyboard hook.
    pub fn from_physical(code: u32) -> Option<Self> {
        if cfg!(windows) {
            Self::from_scan_code(code)
        } else {
            Self::from_evdev(code)
        }
    }

    fn from_scan_code(code: u32) -> Option<Self> {
        let code = match code {
            // Ctrl turns Pause into Break, and Alt turns Print Screen into
            // SysRq. The release can come without the modifier.
            0x146 => 0x45,
            0x54 => 0x137,
            // The keyboard hook marks right Shift as extended.
            0x136 => 0x36,
            code => code,
        };
        Self::find(|row| u32::from(row.0) == code)
    }

    fn from_evdev(code: u32) -> Option<Self> {
        Self::find(|row| u32::from(row.1) == code)
    }

    fn find(matches: impl Fn(&Row) -> bool) -> Option<Self> {
        let keys = KEYS.iter().map(|row| (row, false));
        let literal_keys = LITERAL_KEYS.iter().map(|row| (row, true));
        let (&(scan_code, _, code), literal) =
            keys.chain(literal_keys).find(|(row, _)| matches(row))?;
        Some(Self {
            code,
            extended: scan_code & 0x100 != 0 && code != NUM_LOCK,
            literal,
        })
    }

    /// Whether a press belongs to this computer even while a stream has the
    /// keyboard. `captured` tells whether system shortcuts go to the host.
    pub fn is_local(self, modifiers: u8, captured: bool) -> bool {
        const LEFT_WINDOWS: u8 = 0x5b;
        const RIGHT_WINDOWS: u8 = 0x5c;
        const MUTE: u8 = 0xad;
        const VOLUME_UP: u8 = 0xaf;
        const SPACE: u8 = 0x20;
        const F4: u8 = 0x73;

        match self.code {
            // The desktop reacts to a lone press of these as well.
            LEFT_WINDOWS | RIGHT_WINDOWS => !captured,
            // Windows still changes its own volume after the window saw the
            // key. On Linux the key only arrives if the desktop has no use
            // for it.
            MUTE..=VOLUME_UP => cfg!(windows),
            // The window menu and closing the window.
            SPACE | F4 => cfg!(windows) && !captured && i32::from(modifiers) & MODIFIER_ALT != 0,
            _ => false,
        }
    }

    /// The keys on both sides for Shift, Ctrl, Alt and the Windows key.
    #[cfg(any(windows, test))]
    pub fn modifiers() -> impl Iterator<Item = Self> {
        KEYS.iter()
            .filter_map(|row| Self::from_scan_code(row.0.into()))
            .filter(|key| key.modifier() != 0)
    }

    #[cfg(any(windows, test))]
    pub fn is_shift(self) -> bool {
        i32::from(self.modifier()) == MODIFIER_SHIFT
    }

    /// The protocol flag for this key while it is held.
    fn modifier(self) -> u8 {
        let flag = match self.code {
            0xa0 | 0xa1 => MODIFIER_SHIFT,
            0xa2 | 0xa3 => MODIFIER_CTRL,
            0xa4 | 0xa5 => MODIFIER_ALT,
            0x5b | 0x5c => MODIFIER_META,
            _ => 0,
        };
        flag as u8
    }

    fn event(self, action: ButtonAction, modifiers: u8) -> InputEvent {
        let extended = if self.extended {
            MODIFIER_EXTENDED as u8
        } else {
            0
        };
        let event = KeyboardEvent {
            key_code: self.code.into(),
            action,
            modifiers: modifiers | extended,
        };
        if self.literal {
            InputEvent::KeyboardExtended {
                event,
                flags: SS_KBE_FLAG_NON_NORMALIZED,
            }
        } else {
            InputEvent::Keyboard(event)
        }
    }
}

/// A key press for a character that hosts do not type as text. A line feed as
/// text is not the Enter key to most programs.
pub(crate) fn key_for(character: char) -> Option<[InputEvent; 2]> {
    let code = match character {
        '\n' => ENTER,
        '\t' => TAB,
        _ => return None,
    };
    let key = HostKey {
        code,
        extended: false,
        literal: false,
    };
    Some([ButtonAction::Press, ButtonAction::Release].map(|action| key.event(action, 0)))
}

/// The protocol flags for the modifiers that a window reports.
pub fn modifier_flags(modifiers: gpui::Modifiers) -> u8 {
    [
        (modifiers.shift, MODIFIER_SHIFT),
        (modifiers.control, MODIFIER_CTRL),
        (modifiers.alt, MODIFIER_ALT),
        (modifiers.platform, MODIFIER_META),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |flags, (_, flag)| flags | flag as u8)
}

/// The keys that are down while a stream has the keyboard.
///
/// A host repeats a key by itself until the release arrives. Each press must
/// therefore reach it once, followed by one release with the same code.
#[derive(Default)]
pub struct HeldKeys(Vec<HeldKey>);

struct HeldKey {
    key: HostKey,
    /// Whether the host still thinks that the key is down.
    on_host: bool,
}

impl HeldKeys {
    /// Returns what to send when a key goes down. `window_modifiers` covers
    /// modifiers that were already down when the stream got the keyboard.
    pub fn press(&mut self, key: HostKey, window_modifiers: u8) -> Option<InputEvent> {
        if self.is_down(key) {
            return None;
        }
        self.0.push(HeldKey { key, on_host: true });
        Some(self.event(key, ButtonAction::Press, window_modifiers))
    }

    /// Notes a key that has been down since before the stream got the keyboard,
    /// for the shortcuts of Marslight. The host never hears of it.
    pub fn already_down(&mut self, key: HostKey) {
        if !self.is_down(key) {
            self.0.push(HeldKey {
                key,
                on_host: false,
            });
        }
    }

    /// Returns what to send when a key goes up, unless the host never got the
    /// press or has already released the key.
    pub fn release(&mut self, key: HostKey, window_modifiers: u8) -> Option<InputEvent> {
        let index = self.0.iter().position(|held| held.key == key)?;
        self.0
            .remove(index)
            .on_host
            .then(|| self.event(key, ButtonAction::Release, window_modifiers))
    }

    fn event(&self, key: HostKey, action: ButtonAction, window_modifiers: u8) -> InputEvent {
        // X11 reports the modifiers from just before the key moved.
        let window_modifiers = window_modifiers & !key.modifier();
        key.event(action, self.modifiers() | window_modifiers)
    }

    /// Windows keeps the press of Print Screen for itself and reports only
    /// the release.
    pub fn lacks_press(&self, key: HostKey) -> bool {
        key.code == PRINT_SCREEN && !self.is_down(key)
    }

    /// While both Shift keys are down, Windows reports only the last release.
    /// Returns the Shift keys that came up without one. Call when either is
    /// released, because until then the host needs Shift anyway.
    #[cfg(any(windows, test))]
    pub fn lost_shifts(&self, is_down: impl Fn(u8) -> bool) -> Vec<HostKey> {
        self.0
            .iter()
            .map(|held| held.key)
            .filter(|key| key.is_shift() && !is_down(key.code))
            .collect()
    }

    pub fn is_down(&self, key: HostKey) -> bool {
        self.0.iter().any(|held| held.key == key)
    }

    pub fn modifiers(&self) -> u8 {
        self.0
            .iter()
            .fold(0, |flags, held| flags | held.key.modifier())
    }

    /// Call after the host released all input. Keys that are still down stay
    /// quiet until they are pressed again.
    pub fn silence(&mut self) {
        for held in &mut self.0 {
            held.on_host = false;
        }
    }

    /// Returns the releases for all keys that the host still has down, for
    /// input that they must not change. They stay quiet like after `silence`.
    pub fn lift(&mut self) -> Vec<InputEvent> {
        let mut keys: Vec<_> = self.0.iter().filter(|held| held.on_host).collect();
        // Ctrl goes last. Windows opens the menu of a program when Alt comes
        // up without it.
        keys.sort_by_key(|held| i32::from(held.key.modifier()) == MODIFIER_CTRL);
        let releases = (1..=keys.len())
            .map(|released| {
                let left = &keys[released..];
                let modifiers = left
                    .iter()
                    .fold(0, |flags, held| flags | held.key.modifier());
                keys[released - 1]
                    .key
                    .event(ButtonAction::Release, modifiers)
            })
            .collect();
        self.silence();
        releases
    }

    /// Call when the stream loses the keyboard. Releases can go unseen from
    /// here on, so nothing may be remembered.
    pub fn reset(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: HostKey = plain(b'A');
    const ONE: HostKey = plain(b'1');
    const LEFT_SHIFT: HostKey = plain(0xa0);
    const LEFT_CTRL: HostKey = plain(0xa2);
    const LEFT_ALT: HostKey = plain(0xa4);

    const fn plain(code: u8) -> HostKey {
        HostKey {
            code,
            extended: false,
            literal: false,
        }
    }

    const fn extended(code: u8) -> HostKey {
        HostKey {
            extended: true,
            ..plain(code)
        }
    }

    fn sent(event: Option<InputEvent>) -> Option<(u16, ButtonAction, u8)> {
        match event? {
            InputEvent::Keyboard(key) => Some((key.key_code, key.action, key.modifiers)),
            event => panic!("unexpected {event:?}"),
        }
    }

    use ButtonAction::{Press, Release};

    /// Checks one key against what Windows and Linux report for it.
    #[track_caller]
    fn check(scan_code: u32, evdev: u32, key: HostKey) {
        assert_eq!(
            HostKey::from_scan_code(scan_code),
            Some(key),
            "scan code {scan_code:#x}"
        );
        assert_eq!(HostKey::from_evdev(evdev), Some(key), "evdev {evdev}");
    }

    #[test]
    fn writing_keys_send_their_us_position_on_every_layout() {
        // The rows of a US keyboard. Set 1 scan codes and evdev codes agree here.
        for (first, keys) in [
            (0x02, &b"1234567890"[..]),
            (0x10, b"QWERTYUIOP"),
            (0x1e, b"ASDFGHJKL"),
            (0x2c, b"ZXCVBNM"),
        ] {
            for (code, &key) in (first..).zip(keys) {
                check(code, code, plain(key));
            }
        }
        for (code, key) in [
            (0x0c, 0xbd), // -
            (0x0d, 0xbb), // =
            (0x1a, 0xdb), // [
            (0x1b, 0xdd), // ]
            (0x27, 0xba), // ;
            (0x28, 0xde), // '
            (0x29, 0xc0), // `
            (0x2b, 0xdc), // backslash
            (0x33, 0xbc), // ,
            (0x34, 0xbe), // .
            (0x35, 0xbf), // /
            (0x56, 0xe2), // the extra key on ISO keyboards
        ] {
            check(code, code, plain(key));
        }
    }

    #[test]
    fn editing_and_lock_keys_have_the_code_of_a_us_keyboard() {
        for (scan_code, evdev, key) in [
            (0x01, 1, plain(0x1b)),       // Escape
            (0x0e, 14, plain(0x08)),      // Backspace
            (0x0f, 15, plain(0x09)),      // Tab
            (0x1c, 28, plain(0x0d)),      // Enter
            (0x39, 57, plain(0x20)),      // Space
            (0x3a, 58, plain(0x14)),      // Caps Lock
            (0x46, 70, plain(0x91)),      // Scroll Lock
            (0x145, 69, plain(0x90)),     // Num Lock
            (0x45, 119, plain(0x13)),     // Pause
            (0x137, 99, extended(0x2c)),  // Print Screen
            (0x147, 102, extended(0x24)), // Home
            (0x148, 103, extended(0x26)), // Up
            (0x149, 104, extended(0x21)), // Page Up
            (0x14b, 105, extended(0x25)), // Left
            (0x14d, 106, extended(0x27)), // Right
            (0x14f, 107, extended(0x23)), // End
            (0x150, 108, extended(0x28)), // Down
            (0x151, 109, extended(0x22)), // Page Down
            (0x152, 110, extended(0x2d)), // Insert
            (0x153, 111, extended(0x2e)), // Delete
            (0x15d, 127, extended(0x5d)), // Menu
        ] {
            check(scan_code, evdev, key);
        }
    }

    #[test]
    fn modifiers_keep_their_side() {
        for (scan_code, evdev, key, flag) in [
            (0x2a, 42, plain(0xa0), 1),
            (0x36, 54, plain(0xa1), 1),
            (0x1d, 29, plain(0xa2), 2),
            (0x11d, 97, extended(0xa3), 2),
            (0x38, 56, plain(0xa4), 4),
            (0x138, 100, extended(0xa5), 4),
            (0x15b, 125, extended(0x5b), 8),
            (0x15c, 126, extended(0x5c), 8),
        ] {
            check(scan_code, evdev, key);
            assert_eq!(key.modifier(), flag);
        }
    }

    #[test]
    fn the_keypad_never_looks_like_the_keys_it_duplicates() {
        for (scan_code, evdev, key) in [
            (0x52, 82, plain(0x60)),
            (0x4f, 79, plain(0x61)),
            (0x50, 80, plain(0x62)),
            (0x51, 81, plain(0x63)),
            (0x4b, 75, plain(0x64)),
            (0x4c, 76, plain(0x65)),
            (0x4d, 77, plain(0x66)),
            (0x47, 71, plain(0x67)),
            (0x48, 72, plain(0x68)),
            (0x49, 73, plain(0x69)),
            (0x37, 55, plain(0x6a)),     // *
            (0x4e, 78, plain(0x6b)),     // +
            (0x7e, 121, plain(0xc2)),    // separator
            (0x4a, 74, plain(0x6d)),     // -
            (0x53, 83, plain(0x6e)),     // .
            (0x135, 98, extended(0x6f)), // /
            (0x11c, 96, extended(0x0d)), // Enter
        ] {
            check(scan_code, evdev, key);
        }
    }

    #[test]
    fn function_keys_run_from_f1_to_f24() {
        let scan_codes = (0x3b..=0x44)
            .chain([0x57, 0x58])
            .chain(0x64..=0x6e)
            .chain([0x76]);
        let evdev = (59..=68).chain([87, 88]).chain(183..=194);
        let keys: Vec<_> = scan_codes.zip(evdev).zip(0x70..=0x87).collect();
        assert_eq!(keys.len(), 24);
        for ((scan_code, evdev), code) in keys {
            check(scan_code, evdev, plain(code));
        }
    }

    #[test]
    fn browser_and_media_keys_reach_the_host() {
        for (scan_code, evdev, code) in [
            (0x16a, 158, 0xa6),
            (0x169, 159, 0xa7),
            (0x167, 173, 0xa8),
            (0x168, 128, 0xa9),
            (0x165, 217, 0xaa),
            (0x166, 156, 0xab),
            (0x132, 172, 0xac),
            (0x120, 113, 0xad),
            (0x12e, 114, 0xae),
            (0x130, 115, 0xaf),
            (0x119, 163, 0xb0),
            (0x110, 165, 0xb1),
            (0x124, 166, 0xb2),
            (0x122, 164, 0xb3),
        ] {
            check(scan_code, evdev, extended(code));
        }
    }

    #[test]
    fn keys_without_a_us_position_are_marked_for_the_host() {
        for (scan_code, evdev, code) in [
            (0x7d, 124, 0xdc),
            (0x79, 92, 0x1c),
            (0x7b, 94, 0x1d),
            (0xf2, 122, 0x15),
            (0xf1, 123, 0x19),
        ] {
            let key = HostKey {
                literal: true,
                ..plain(code)
            };
            check(scan_code, evdev, key);
            assert!(matches!(
                HeldKeys::default().press(key, 0),
                Some(InputEvent::KeyboardExtended { flags: 1, .. })
            ));
        }
    }

    #[test]
    fn the_extra_letter_key_of_brazil_and_japan_is_not_the_iso_key() {
        check(0x73, 89, plain(0xc1));
        check(0x56, 86, plain(0xe2));
        // Sent without a flag, so the host uses the position.
        assert!(matches!(
            HeldKeys::default().press(plain(0xc1), 0),
            Some(InputEvent::Keyboard(_))
        ));
    }

    #[test]
    fn no_two_keys_share_a_position_or_a_host_code() {
        let rows: Vec<_> = KEYS.iter().chain(LITERAL_KEYS).collect();
        for (index, row) in rows.iter().enumerate() {
            for other in &rows[index + 1..] {
                assert_ne!(row.0, other.0, "scan code {:#x}", row.0);
                assert_ne!(row.1, other.1, "evdev {}", row.1);
                assert_ne!(
                    HostKey::from_scan_code(row.0.into()),
                    HostKey::from_scan_code(other.0.into())
                );
            }
        }
        assert_eq!(HostKey::from_scan_code(0), None);
        assert_eq!(HostKey::from_evdev(0), None);
    }

    #[cfg(windows)]
    #[test]
    fn keys_that_arrive_without_a_scan_code_still_find_their_position() {
        // Some keyboards and programs report only the virtual key.
        let mut wrong = Vec::new();
        for key in [
            plain(0x0d),
            plain(0x13),
            plain(0x90),
            plain(0x74),
            plain(0xa0),
            plain(0xa1),
            plain(0xa4),
            extended(0xa3),
            extended(0xa5),
            extended(0x5b),
            extended(0x2c),
            extended(0x25),
            extended(0x2e),
            extended(0xaf),
            extended(0xb3),
        ] {
            let position = gpui::physical_key_code(key.code.into(), 0, false);
            if HostKey::from_physical(position) != Some(key) {
                wrong.push((key, position));
            }
        }
        assert_eq!(wrong, []);
    }

    #[test]
    fn a_shift_key_that_came_up_without_a_message_is_found() {
        const RIGHT_SHIFT: HostKey = plain(0xa1);
        let mut keys = HeldKeys::default();
        for key in [LEFT_SHIFT, RIGHT_SHIFT, A, LEFT_CTRL] {
            keys.press(key, 0);
        }
        // The left one came up first, which Windows kept to itself.
        assert!(keys.release(RIGHT_SHIFT, 0).is_some());
        assert_eq!(keys.lost_shifts(|code| code == 0xa0), []);
        assert_eq!(keys.lost_shifts(|_| false), [LEFT_SHIFT]);
        assert_eq!(
            sent(keys.release(LEFT_SHIFT, 0)),
            Some((0xa0, Release, MODIFIER_CTRL as u8))
        );
        assert_eq!(keys.lost_shifts(|_| false), []);
    }

    #[test]
    fn a_modifier_cannot_change_which_key_a_release_belongs_to() {
        let pause = HostKey::from_scan_code(0x45);
        assert_eq!(HostKey::from_scan_code(0x146), pause);
        let print_screen = HostKey::from_scan_code(0x137);
        assert_eq!(HostKey::from_scan_code(0x54), print_screen);
        let right_shift = HostKey::from_scan_code(0x36);
        assert_eq!(HostKey::from_scan_code(0x136), right_shift);
    }

    #[test]
    fn keys_of_the_desktop_stay_here_until_shortcuts_are_forwarded() {
        for key in [extended(0x5b), extended(0x5c)] {
            assert!(key.is_local(0, false));
            assert!(!key.is_local(0, true));
        }
        for key in [plain(0x73), plain(0x20)] {
            assert_eq!(key.is_local(4, false), cfg!(windows));
            assert!(!key.is_local(4, true));
            assert!(!key.is_local(0, false));
        }
        assert_eq!(extended(0xaf).is_local(0, true), cfg!(windows));
        // Alt itself and every other key go to the host.
        for key in [LEFT_ALT, A, plain(0x09), extended(0xb3)] {
            assert!(!key.is_local(4, false));
        }
    }

    #[test]
    fn a_release_has_the_code_of_its_press_after_shift_changes() {
        let mut keys = HeldKeys::default();
        assert_eq!(sent(keys.press(ONE, 0)), Some((0x31, Press, 0)));
        assert_eq!(sent(keys.press(LEFT_SHIFT, 0)), Some((0xa0, Press, 1)));
        assert_eq!(sent(keys.release(ONE, 1)), Some((0x31, Release, 1)));
        assert_eq!(sent(keys.release(LEFT_SHIFT, 1)), Some((0xa0, Release, 0)));
    }

    #[test]
    fn modifier_changes_forward_standalone_keys_and_only_the_changed_edges() {
        let mut keys = HeldKeys::default();
        assert_eq!(sent(keys.press(LEFT_SHIFT, 0)), Some((0xa0, Press, 1)));
        assert_eq!(keys.press(LEFT_SHIFT, 1), None);
        assert_eq!(sent(keys.press(plain(0xa1), 1)), Some((0xa1, Press, 1)));
        // The other Shift is still down.
        assert_eq!(sent(keys.release(LEFT_SHIFT, 1)), Some((0xa0, Release, 1)));
        assert_eq!(sent(keys.press(LEFT_CTRL, 1)), Some((0xa2, Press, 3)));
        assert_eq!(sent(keys.press(LEFT_ALT, 3)), Some((0xa4, Press, 7)));
        let windows = extended(0x5b);
        assert_eq!(sent(keys.press(windows, 7)), Some((0x5b, Press, 0x1f)));
        assert_eq!(
            sent(keys.release(windows, 0xf)),
            Some((0x5b, Release, 0x17))
        );
        assert_eq!(keys.release(windows, 7), None);
    }

    #[test]
    fn a_modifier_held_since_before_the_stream_still_applies_to_a_key() {
        let mut keys = HeldKeys::default();
        assert_eq!(sent(keys.press(A, 2)), Some((0x41, Press, 2)));
        assert_eq!(keys.release(LEFT_CTRL, 2), None);
    }

    #[test]
    fn a_key_from_before_the_stream_never_reaches_the_host() {
        let mut keys = HeldKeys::default();
        let modifiers: Vec<_> = HostKey::modifiers().collect();
        assert_eq!(modifiers.len(), 8);
        assert!(keys.press(LEFT_ALT, 0).is_some());
        for &key in &modifiers {
            keys.already_down(key);
        }
        assert_eq!(keys.modifiers(), 0xf);
        for key in modifiers {
            let input = keys.release(key, 0);
            assert_eq!(input.is_some(), key == LEFT_ALT, "{key:?}");
        }
        assert_eq!(keys.modifiers(), 0);
        assert!(keys.press(LEFT_SHIFT, 0).is_some());
    }

    #[test]
    fn focus_reset_discards_up_events_already_released_by_the_session() {
        let mut keys = HeldKeys::default();
        assert!(keys.press(LEFT_ALT, 0).is_some());
        keys.reset();
        assert_eq!(keys.modifiers(), 0);
        assert_eq!(keys.release(LEFT_ALT, 4), None);
        assert!(keys.press(LEFT_ALT, 0).is_some());
    }

    #[test]
    fn modifiers_of_a_local_shortcut_are_not_pressed_again_while_they_are_released() {
        let mut keys = HeldKeys::default();
        let chord = [LEFT_CTRL, LEFT_ALT, LEFT_SHIFT];
        for key in chord {
            assert!(keys.press(key, 0).is_some());
        }
        keys.silence();
        // The shortcut can be used again without letting go.
        assert_eq!(keys.modifiers(), 7);
        for key in chord {
            assert_eq!(keys.press(key, 7), None);
        }
        for key in chord {
            assert_eq!(keys.release(key, 7), None);
        }
        assert_eq!(sent(keys.press(LEFT_CTRL, 0)), Some((0xa2, Press, 2)));
    }

    #[test]
    fn lifted_keys_come_up_once_in_whatever_order_the_user_lets_go() {
        let chord = [LEFT_CTRL, LEFT_ALT, LEFT_SHIFT];
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
            let mut keys = HeldKeys::default();
            for key in [A].into_iter().chain(chord) {
                assert!(keys.press(key, 0).is_some());
            }
            let lifted: Vec<_> = keys.lift().into_iter().map(|e| sent(Some(e))).collect();
            assert_eq!(
                lifted,
                [
                    Some((0x41, Release, 7)),
                    Some((0xa4, Release, 3)),
                    Some((0xa0, Release, 2)),
                    Some((0xa2, Release, 0)),
                ]
            );
            // Still held here, so the shortcut works again without letting go.
            assert_eq!(keys.modifiers(), 7);
            assert_eq!(keys.lift(), []);
            for index in order {
                assert_eq!(keys.release(chord[index], 0), None);
            }
            assert_eq!(keys.release(A, 0), None);
            assert_eq!(keys.modifiers(), 0);
            assert_eq!(sent(keys.press(A, 0)), Some((0x41, Press, 0)));
        }
    }

    #[test]
    fn a_key_pressed_after_the_lift_is_released_as_usual() {
        let mut keys = HeldKeys::default();
        keys.press(LEFT_CTRL, 0);
        keys.lift();
        assert_eq!(sent(keys.press(A, 0)), Some((0x41, Press, 2)));
        let lifted: Vec<_> = keys.lift().into_iter().map(|e| sent(Some(e))).collect();
        assert_eq!(lifted, [Some((0x41, Release, 0))]);
    }

    #[test]
    fn only_line_breaks_and_tabs_are_typed_with_a_key() {
        for (character, code) in [('\n', 0x0d), ('\t', 0x09)] {
            let events = key_for(character).unwrap().map(|event| sent(Some(event)));
            assert_eq!(events, [Some((code, Press, 0)), Some((code, Release, 0))]);
        }
        for character in ['a', ' ', '\r', '\u{1f600}'] {
            assert_eq!(key_for(character), None);
        }
    }

    #[test]
    fn print_screen_gets_the_press_that_windows_never_reports() {
        let mut keys = HeldKeys::default();
        let print_screen = extended(0x2c);
        assert!(keys.lacks_press(print_screen));
        assert!(!keys.lacks_press(A));
        assert!(keys.press(print_screen, 0).is_some());
        assert!(!keys.lacks_press(print_screen));
    }
}
