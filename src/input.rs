//! Input for the host, independent of the platform it comes from. `session.rs`
//! passes it to the matching `LiSend*` function.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    X1,
    X2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonAction {
    Press,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardEvent {
    pub key_code: u16,
    pub action: ButtonAction,
    pub modifiers: u8,
}

/// What Ctrl + Alt + Shift and a letter do in Marslight itself. The window and
/// the Windows keyboard hook share this list, because a letter that only one
/// of them knows would go to the host instead. The letters are those of
/// Moonlight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalChord {
    Capture,
    Disconnect,
    Statistics,
    Cursor,
    Fullscreen,
    TypeClipboard,
    Minimize,
}

impl LocalChord {
    pub const ALL: [Self; 7] = [
        Self::Capture,
        Self::Disconnect,
        Self::Statistics,
        Self::Cursor,
        Self::Fullscreen,
        Self::TypeClipboard,
        Self::Minimize,
    ];

    /// The upper case letter, which is also its virtual key on Windows.
    pub const fn letter(self) -> u8 {
        match self {
            Self::Capture => b'Z',
            Self::Disconnect => b'Q',
            Self::Statistics => b'S',
            Self::Cursor => b'C',
            Self::Fullscreen => b'X',
            Self::TypeClipboard => b'V',
            Self::Minimize => b'D',
        }
    }

    pub fn from_letter(letter: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|chord| chord.letter() == letter)
    }

    /// The chord whose letter a window names in either case.
    pub fn from_key(key: &str) -> Option<Self> {
        match key.as_bytes() {
            [letter] => Self::from_letter(letter.to_ascii_uppercase()),
            _ => None,
        }
    }
}

/// Whether controllers can be read while another program has the focus.
/// Windows.Gaming.Input reports nothing without a focused window. XInput
/// would, but its gilrs backend polls more slowly, supports four controllers
/// and loses every controller that is not an Xbox one.
pub const BACKGROUND_GAMEPAD_AVAILABLE: bool = cfg!(not(windows));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerEvent {
    pub controller_number: u8,
    pub active_gamepad_mask: u16,
    pub button_flags: i32,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_stick_x: i16,
    pub left_stick_y: i16,
    pub right_stick_x: i16,
    pub right_stick_y: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerArrivalEvent {
    pub controller_number: u8,
    pub active_gamepad_mask: u16,
    pub controller_type: u8,
    pub supported_button_flags: u32,
    pub capabilities: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerBatteryEvent {
    pub controller_number: u8,
    pub battery_state: u8,
    pub battery_percentage: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    MouseMove {
        delta_x: i16,
        delta_y: i16,
    },
    MousePosition {
        x: i16,
        y: i16,
        reference_width: i16,
        reference_height: i16,
    },
    MouseButton {
        button: MouseButton,
        action: ButtonAction,
    },
    Keyboard(KeyboardEvent),
    KeyboardExtended {
        event: KeyboardEvent,
        flags: u8,
    },
    /// Characters to type, whatever keys the host has for them. For Sunshine
    /// a line feed and a tab become the Enter and Tab keys. GeForce Experience
    /// could press those before the text around them, so it gets them as text.
    Text(String),
    HighResScroll {
        amount: i16,
    },
    HighResHorizontalScroll {
        amount: i16,
    },
    Controller(ControllerEvent),
    ControllerArrival(ControllerArrivalEvent),
    ControllerBattery(ControllerBatteryEvent),
}
