//! The keys, buttons and sticks that the computer still holds down.

use crate::{
    ffi,
    input::{ButtonAction, InputEvent, KeyboardEvent, MouseButton},
};

/// The two Enter keys share a virtual key, so releasing one must not count
/// for the other.
fn key_identity(key: &KeyboardEvent) -> (u16, u8) {
    (key.key_code, key.modifiers & ffi::MODIFIER_EXTENDED as u8)
}

/// Remember only events accepted by common-c. Pending input can be dropped
/// during shutdown, so the GUI's key state alone cannot drive releases.
#[derive(Default)]
pub(super) struct HeldInputs {
    keys: Vec<((u16, u8), Option<u8>)>,
    buttons: Vec<MouseButton>,
    controller_mask: u16,
    non_neutral: u16,
}

impl HeldInputs {
    pub(super) fn is_unmatched_release(&self, input: &InputEvent) -> bool {
        match input {
            InputEvent::Keyboard(key) | InputEvent::KeyboardExtended { event: key, .. }
                if key.action == ButtonAction::Release =>
            {
                !self.keys.iter().any(|(held, _)| *held == key_identity(key))
            }
            InputEvent::MouseButton {
                button,
                action: ButtonAction::Release,
            } => !self.buttons.contains(button),
            _ => false,
        }
    }

    pub(super) fn record(&mut self, input: &InputEvent) {
        match input {
            InputEvent::Keyboard(key) => self.record_key(key, None),
            InputEvent::KeyboardExtended { event, flags } => self.record_key(event, Some(*flags)),
            InputEvent::MouseButton { button, action } => match action {
                ButtonAction::Press if !self.buttons.contains(button) => self.buttons.push(*button),
                ButtonAction::Release => self.buttons.retain(|held| held != button),
                _ => {}
            },
            InputEvent::Controller(pad) => {
                self.controller_mask = pad.active_gamepad_mask;
                let bit = 1u16
                    .checked_shl(u32::from(pad.controller_number))
                    .unwrap_or(0);
                self.non_neutral &= self.controller_mask & !bit;
                if pad.button_flags != 0
                    || pad.left_trigger != 0
                    || pad.right_trigger != 0
                    || pad.left_stick_x != 0
                    || pad.left_stick_y != 0
                    || pad.right_stick_x != 0
                    || pad.right_stick_y != 0
                {
                    self.non_neutral |= self.controller_mask & bit;
                }
            }
            InputEvent::ControllerArrival(pad) => {
                self.controller_mask = pad.active_gamepad_mask;
                self.non_neutral &= self.controller_mask;
            }
            _ => {}
        }
    }

    fn record_key(&mut self, key: &KeyboardEvent, flags: Option<u8>) {
        let key_id = key_identity(key);
        match key.action {
            ButtonAction::Release => self.keys.retain(|(held, _)| *held != key_id),
            ButtonAction::Press => {
                if !self.keys.iter().any(|(held, _)| *held == key_id) {
                    self.keys.push((key_id, flags));
                }
            }
        }
    }

    pub(super) fn releases(&self, include_controllers: bool) -> Vec<InputEvent> {
        let mut events = Vec::new();
        for &button in self.buttons.iter().rev() {
            events.push(InputEvent::MouseButton {
                button,
                action: ButtonAction::Release,
            });
        }
        for &((key_code, extended), flags) in self.keys.iter().rev() {
            let event = KeyboardEvent {
                key_code,
                action: ButtonAction::Release,
                modifiers: extended,
            };
            events.push(match flags {
                Some(flags) => InputEvent::KeyboardExtended { event, flags },
                None => InputEvent::Keyboard(event),
            });
        }
        if include_controllers {
            for number in 0..16 {
                if self.non_neutral & (1 << number) == 0 {
                    continue;
                }
                events.push(InputEvent::Controller(crate::input::ControllerEvent {
                    controller_number: number,
                    active_gamepad_mask: self.controller_mask,
                    button_flags: 0,
                    left_trigger: 0,
                    right_trigger: 0,
                    left_stick_x: 0,
                    left_stick_y: 0,
                    right_stick_x: 0,
                    right_stick_y: 0,
                }));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_loss_releases_only_held_keys_and_buttons_in_reverse_order() {
        let mut held = HeldInputs::default();
        let key = |code, action| KeyboardEvent {
            key_code: code,
            action,
            modifiers: 0,
        };
        let ctrl = InputEvent::Keyboard(key(0xa2, ButtonAction::Press));
        let c = InputEvent::KeyboardExtended {
            event: KeyboardEvent {
                modifiers: 2,
                ..key(0x43, ButtonAction::Press)
            },
            flags: 1,
        };
        let button = |button, action| InputEvent::MouseButton { button, action };
        for event in [
            ctrl,
            c.clone(),
            c,
            button(MouseButton::Left, ButtonAction::Press),
            button(MouseButton::Right, ButtonAction::Press),
            button(MouseButton::Right, ButtonAction::Release),
        ] {
            held.record(&event);
        }
        let releases = held.releases(false);
        assert_eq!(
            releases,
            vec![
                button(MouseButton::Left, ButtonAction::Release),
                InputEvent::KeyboardExtended {
                    event: key(0x43, ButtonAction::Release),
                    flags: 1
                },
                InputEvent::Keyboard(key(0xa2, ButtonAction::Release)),
            ]
        );
        for event in &releases {
            held.record(event);
        }
        assert!(held.releases(true).is_empty());
    }

    #[test]
    fn releasing_one_enter_key_leaves_the_other_held() {
        let key = |action, modifiers| {
            InputEvent::Keyboard(KeyboardEvent {
                key_code: 0x0d,
                action,
                modifiers,
            })
        };
        let mut held = HeldInputs::default();
        held.record(&key(ButtonAction::Press, 0));
        let keypad_up = key(ButtonAction::Release, 0x10);
        assert!(held.is_unmatched_release(&keypad_up));
        // A modifier that is down as well does not change the key.
        held.record(&key(ButtonAction::Press, 0x11));
        assert!(!held.is_unmatched_release(&keypad_up));
        assert_eq!(
            held.releases(false),
            [keypad_up.clone(), key(ButtonAction::Release, 0)]
        );
        held.record(&keypad_up);
        assert_eq!(held.releases(false), [key(ButtonAction::Release, 0)]);
    }

    #[test]
    fn local_shortcuts_do_not_forward_orphaned_key_ups() {
        let mut held = HeldInputs::default();
        for key_code in [0x51, 0x5a, 0x7a] {
            let key = |action| {
                InputEvent::Keyboard(KeyboardEvent {
                    key_code,
                    action,
                    modifiers: 0,
                })
            };
            let up = key(ButtonAction::Release);
            assert!(held.is_unmatched_release(&up));
            held.record(&key(ButtonAction::Press));
            assert!(!held.is_unmatched_release(&up));
            held.record(&up);
            assert!(held.is_unmatched_release(&up));
        }
    }

    #[test]
    fn stopping_neutralizes_held_controller_buttons_without_reconnecting_a_removed_pad() {
        use crate::input::ControllerEvent;
        let mut held = HeldInputs::default();
        let pad = |number, mask, buttons| {
            InputEvent::Controller(ControllerEvent {
                controller_number: number,
                active_gamepad_mask: mask,
                button_flags: buttons,
                left_trigger: 0,
                right_trigger: 0,
                left_stick_x: 0,
                left_stick_y: 0,
                right_stick_x: 0,
                right_stick_y: 0,
            })
        };
        held.record(&pad(0, 3, 1));
        held.record(&pad(1, 3, 4));
        held.record(&pad(0, 2, 0));
        assert!(held.releases(false).is_empty());
        assert_eq!(held.releases(true), vec![pad(1, 2, 0)]);
        held.record(&pad(1, 2, 0));
        assert!(held.releases(true).is_empty());
    }
}
