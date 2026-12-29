//! Windows makes keys up: a release of Shift around a key of the keypad while
//! Num Lock is on, and a left Ctrl key together with AltGr. The host must not
//! get them, also when the key that proves it arrives late.
#![cfg(windows)]

use gpui::{KeyMessage, KeyboardState, MadeUpKeys};

const LEFT_SHIFT: u32 = 0x2a;
const RIGHT_SHIFT: u32 = 0x36;
const LEFT_CONTROL: u32 = 0x1d;
const RIGHT_ALT: u32 = 0x138;
const KEYPAD_4: u32 = 0x4b;
const KEYPAD_6: u32 = 0x4d;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_NUMPAD4: u16 = 0x64;
const VK_ADD: u16 = 0x6b;

const KEYBOARD: KeyboardState = KeyboardState {
    num_lock: true,
    altgr: true,
};

fn message(virtual_key: u16, code: u32, pressed: bool, time: u32) -> KeyMessage {
    KeyMessage {
        virtual_key,
        code,
        pressed,
        is_held: false,
        time,
    }
}

fn shift(pressed: bool, time: u32) -> KeyMessage {
    message(VK_SHIFT, LEFT_SHIFT, pressed, time)
}

fn control(pressed: bool, time: u32) -> KeyMessage {
    message(VK_CONTROL, LEFT_CONTROL, pressed, time)
}

fn altgr(pressed: bool, time: u32) -> KeyMessage {
    message(VK_MENU, RIGHT_ALT, pressed, time)
}

/// The keys that reach the view, as code and whether the key went down. With
/// `late`, no key is in the queue yet when the one before it is handled.
fn handle(
    keys: &mut MadeUpKeys,
    messages: &[KeyMessage],
    late: bool,
    shift_is_down: bool,
) -> Vec<(u32, bool)> {
    let mut seen = Vec::new();
    for (index, &key) in messages.iter().enumerate() {
        let next = messages.get(index + 1).copied().filter(|_| !late);
        seen.extend(keys.correction(key, KEYBOARD));
        if !keys.is_made_up(key, next, KEYBOARD) {
            seen.push((key.code, key.pressed));
        }
        let missed = keys.missed_release(key, |_| shift_is_down);
        seen.extend(missed.map(|code| (code, false)));
    }
    seen
}

/// The same for a view that starts without any key.
fn seen(messages: &[KeyMessage], late: bool) -> Vec<(u32, bool)> {
    handle(&mut MadeUpKeys::default(), messages, late, true)
}

/// Which keys are down after that, for the host.
fn held(seen: &[(u32, bool)]) -> Vec<u32> {
    let mut held = Vec::new();
    for &(code, pressed) in seen {
        held.retain(|&other| other != code);
        if pressed {
            held.push(code);
        }
    }
    held
}

#[test]
fn shift_stays_down_for_a_key_of_the_keypad() {
    let messages = [
        shift(true, 1),
        shift(false, 50),
        message(VK_LEFT, KEYPAD_4, true, 50),
        message(VK_LEFT, KEYPAD_4, false, 90),
        shift(true, 90),
        shift(false, 200),
    ];
    let expected = [
        (LEFT_SHIFT, true),
        (KEYPAD_4, true),
        (KEYPAD_4, false),
        // The host has Shift down already, so this changes nothing there.
        (LEFT_SHIFT, true),
        (LEFT_SHIFT, false),
    ];
    assert_eq!(seen(&messages, false), expected);
    // Shift is down again before the key that it belongs to.
    let corrected = [(LEFT_SHIFT, true), (LEFT_SHIFT, false), (LEFT_SHIFT, true)];
    let late = seen(&messages, true);
    assert_eq!(late[..3], corrected);
    assert_eq!(late[3..], expected[1..]);
}

#[test]
fn shift_that_went_down_after_the_key_stays_down_too() {
    let messages = [
        message(VK_NUMPAD4, KEYPAD_4, true, 1),
        shift(true, 40),
        shift(false, 90),
        message(VK_LEFT, KEYPAD_4, false, 90),
    ];
    let expected = [(KEYPAD_4, true), (LEFT_SHIFT, true), (KEYPAD_4, false)];
    assert_eq!(seen(&messages, false), expected);
    assert_eq!(held(&seen(&messages, true)), [LEFT_SHIFT]);
}

#[test]
fn a_real_release_is_never_taken_for_a_false_one() {
    let left = message(VK_LEFT, KEYPAD_4, true, 50);
    // What the view gets if the next key is there in time, and if not.
    let check = |release: KeyMessage, next: Option<KeyMessage>, num_lock| {
        let keyboard = KeyboardState {
            num_lock,
            altgr: false,
        };
        let made_up = MadeUpKeys::default().is_made_up(release, next, keyboard);
        let mut late = MadeUpKeys::default();
        assert!(!late.is_made_up(release, None, keyboard));
        let correction = next.and_then(|next| late.correction(next, keyboard));
        assert_eq!(correction, made_up.then_some((LEFT_SHIFT, true)));
        made_up
    };
    assert!(check(shift(false, 50), Some(left), true));
    // Without Num Lock the key is always an arrow, also right after Shift.
    assert!(!check(shift(false, 50), Some(left), false));
    for next in [
        None,
        Some(message(VK_NUMPAD4, KEYPAD_4, true, 50)),
        Some(message(VK_LEFT, KEYPAD_4, true, 51)),
        // The arrow key itself, and a key of the keypad without two meanings.
        Some(message(VK_LEFT, 0x100 | KEYPAD_4, true, 50)),
        Some(message(VK_ADD, 0x4e, true, 50)),
        Some(message(VK_SHIFT, RIGHT_SHIFT, false, 50)),
        Some(altgr(true, 50)),
    ] {
        assert!(!check(shift(false, 50), next, true), "{next:?}");
    }
    assert!(!check(shift(true, 50), Some(left), true));

    // Only the key right behind it counts.
    let messages = [shift(false, 50), altgr(true, 50), left];
    let expected = messages.map(|key| (key.code, key.pressed));
    assert_eq!(seen(&messages, true), expected);
}

#[test]
fn a_release_without_a_message_reaches_the_host_with_the_last_key_of_the_keypad() {
    let hold = [
        shift(false, 50),
        message(VK_LEFT, KEYPAD_4, true, 50),
        message(VK_RIGHT, KEYPAD_6, true, 60),
        message(VK_LEFT, KEYPAD_4, false, 70),
    ];
    let end = [message(VK_RIGHT, KEYPAD_6, false, 80)];
    for late in [false, true] {
        for (shift_is_down, expected) in [
            (true, vec![(KEYPAD_6, false)]),
            (false, vec![(KEYPAD_6, false), (LEFT_SHIFT, false)]),
        ] {
            let mut keys = MadeUpKeys::default();
            // Windows calls Shift up as long as a key of the keypad is down.
            let seen = handle(&mut keys, &hold, late, false);
            let corrected = if late { 2 } else { 0 };
            assert_eq!(
                seen[corrected..],
                [(KEYPAD_4, true), (KEYPAD_6, true), (KEYPAD_4, false)]
            );
            assert_eq!(handle(&mut keys, &end, late, shift_is_down), expected);
            assert_eq!(handle(&mut keys, &end, late, false), [(KEYPAD_6, false)]);
        }
    }

    // With a message there is nothing left to make up for.
    let mut keys = MadeUpKeys::default();
    handle(&mut keys, &hold, false, false);
    let real = [shift(false, 75), end[0]];
    let expected = [(LEFT_SHIFT, false), (KEYPAD_6, false)];
    assert_eq!(handle(&mut keys, &real, false, false), expected);
}

#[test]
fn altgr_leaves_no_ctrl_key_down() {
    let messages = [
        control(true, 10),
        altgr(true, 10),
        control(false, 90),
        altgr(false, 90),
    ];
    let expected = [(RIGHT_ALT, true), (RIGHT_ALT, false)];
    assert_eq!(seen(&messages, false), expected);
    let late = seen(&messages, true);
    assert!(held(&late).is_empty());
    // Ctrl is up before the key that it does not belong to.
    let corrected = [(LEFT_CONTROL, true), (LEFT_CONTROL, false)];
    assert_eq!(late[..2], corrected);
    assert_eq!(late[2], (RIGHT_ALT, true));

    // The press came too late to be recognized, and the release did not.
    let mut keys = MadeUpKeys::default();
    let mut mixed = handle(&mut keys, &messages[..2], true, true);
    mixed.extend(handle(&mut keys, &messages[2..], false, true));
    assert!(held(&mixed).is_empty());
}

#[test]
fn a_real_ctrl_key_stays_down_while_altgr_is_used() {
    // Ctrl went down on its own, and Windows reports it again for AltGr.
    let again = KeyMessage {
        is_held: true,
        ..control(true, 40)
    };
    let messages = [control(true, 10), again, altgr(true, 40)];
    for late in [false, true] {
        assert_eq!(held(&seen(&messages, late)), [LEFT_CONTROL, RIGHT_ALT]);
    }
    // Without AltGr on the layout the two keys have nothing to do with each
    // other, and neither has a Ctrl key that moved at another time.
    let both = [control(true, 10), altgr(true, 10)];
    let plain = KeyboardState {
        altgr: false,
        ..KEYBOARD
    };
    let mut keys = MadeUpKeys::default();
    assert!(!keys.is_made_up(both[0], Some(both[1]), plain));
    assert!(!keys.is_made_up(both[0], None, plain));
    assert_eq!(keys.correction(both[1], plain), None);
    let apart = [control(true, 10), altgr(true, 11)];
    for late in [false, true] {
        assert_eq!(held(&seen(&apart, late)), [LEFT_CONTROL, RIGHT_ALT]);
    }
}
