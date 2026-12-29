//! The Controls tab: keyboard, mouse and controllers.

use super::{rows::section, switches::Toggle};
use crate::library::Library;
use gpui::{Context, Div, Window, prelude::*};
use marslight::input::BACKGROUND_GAMEPAD_AVAILABLE;

impl Library {
    pub(super) fn control_preferences(
        &self,
        content: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use Toggle::*;
        content
            .child(section(
                "Keyboard",
                [
                    self.switch_row(Keyboard, "Send keyboard input", "", window, cx),
                    self.switch_row(
                        SystemShortcuts,
                        "Forward system shortcuts",
                        "Send shortcuts such as Alt+Tab to the host.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        F11Fullscreen,
                        "F11 changes full screen",
                        "Turn off to send F11 to the host. Ctrl + Alt + Shift + X always changes full screen.",
                        window,
                        cx,
                    ),
                ],
            ))
            .child(section(
                "Mouse",
                [
                    self.switch_row(
                        CaptureInFullscreen,
                        "Capture the mouse in full screen",
                        "For games that turn the view with the mouse. Ctrl + Alt + Shift + Z captures and releases it at any time.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        AbsoluteMouse,
                        "Absolute positioning during capture",
                        "The free cursor always follows the picture. Leave off for relative controls in games.",
                        window,
                        cx,
                    ),
                    self.switch_row(ReverseScroll, "Reverse scroll direction", "", window, cx),
                    self.switch_row(SwapMouse, "Swap left and right buttons", "", window, cx),
                ],
            ))
            .child(section(
                "Controllers",
                [
                    self.switch_row(
                        Gamepad,
                        "Send controller input",
                        if cfg!(feature = "gamepad-input") {
                            "Press Start, Select, L1 and R1 together to leave a stream, or Select, L1, R1 and X for diagnostics."
                        } else {
                            "Controller support is unavailable in this build."
                        },
                        window,
                        cx,
                    ),
                    self.switch_row(
                        GamepadMouse,
                        "Control the mouse",
                        "Hold Start for a second, then let go, to switch. The sticks move and scroll, A and B click.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        MultipleGamepads,
                        "Allow multiple controllers",
                        "",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        BackgroundGamepad,
                        "Allow input in the background",
                        if BACKGROUND_GAMEPAD_AVAILABLE {
                            "A single stream can receive background input. With multiple streams, only the selected tile or focused window receives input."
                        } else {
                            "Not available on Windows, which sends controller input only to the focused window."
                        },
                        window,
                        cx,
                    ),
                    self.switch_row(
                        SwapButtons,
                        "Swap face buttons",
                        "Exchange A with B and X with Y.",
                        window,
                        cx,
                    ),
                    self.switch_row(
                        PersistentGamepads,
                        "Keep a controller connected",
                        "Reserve the first controller slot on the host.",
                        window,
                        cx,
                    ),
                ],
            ))
    }
}
