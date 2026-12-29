//! The low level keyboard hook that takes system shortcuts, such as Alt+Tab,
//! from the desktop and passes them to the stream.

use std::{
    sync::{Mutex, MutexGuard, PoisonError, mpsc},
    thread::JoinHandle,
};

use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_PACKET, VK_RMENU},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
            KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
            WM_QUIT,
        },
    },
};

use super::{PointerCaptureError, SystemKeyboardCapture, SystemKeyboardEvent, windows_raw_mouse};
use crate::keymap::HostKey;

const QUEUE_CAPACITY: usize = 256;

/// How often the hook checks whether anyone still needs it, in milliseconds.
const CHECK_INTERVAL: u32 = 100;

/// Layouts with AltGr make the right Alt key report a left Ctrl key too. This
/// scan code tells it from the real one.
pub(super) const ALTGR_CONTROL: u32 = 0x21d;

/// While Num Lock is on, Windows reports a Shift key as up for as long as a key
/// of the keypad needs its other meaning. These scan codes tell that from a
/// Shift key that really moved.
pub(super) fn is_false_shift(scan_code: u32) -> bool {
    matches!(scan_code, 0x22a | 0x236)
}

/// Whether a hook has to keep this from the window of a stream, which could not
/// tell it from a real release. Shift then simply stays down for Windows too,
/// so the real release cannot get lost.
pub(super) fn is_false_release(key: &KBDLLHOOKSTRUCT) -> bool {
    is_false_shift(key.scanCode) && key.flags & LLKHF_UP != 0
}

fn enqueue(sender: &mpsc::SyncSender<SystemKeyboardEvent>, event: SystemKeyboardEvent) -> bool {
    sender.try_send(event).is_ok()
}

struct ShortcutState {
    down: [bool; 256],
    captured: [bool; 256],
    altgr_control: bool,
}

impl ShortcutState {
    const NEW: Self = Self {
        down: [false; 256],
        captured: [false; 256],
        altgr_control: false,
    };

    /// Whether a key is down that Windows knows nothing about.
    fn holds_any(&self) -> bool {
        self.captured.contains(&true)
    }

    /// The modifiers among the keys that `is_down` or that went down here.
    fn modifiers(&self, is_down: impl Fn(u16) -> bool) -> u8 {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        let held = |code: u16| self.down[usize::from(code)] || is_down(code);
        let mut flags = 0;
        if held(VK_LSHIFT) || held(VK_RSHIFT) || held(VK_SHIFT) {
            flags |= crate::ffi::MODIFIER_SHIFT;
        }
        if held(VK_LCONTROL) || held(VK_RCONTROL) || held(VK_CONTROL) {
            flags |= crate::ffi::MODIFIER_CTRL;
        }
        if held(VK_LMENU) || held(VK_RMENU) || held(VK_MENU) {
            flags |= crate::ffi::MODIFIER_ALT;
        }
        if held(VK_LWIN) || held(VK_RWIN) {
            flags |= crate::ffi::MODIFIER_META;
        }
        flags as u8
    }

    /// Decides whether to take a key from the desktop. `is_down` tells which
    /// keys were down for Windows before this one moved. `send` passes the key
    /// on and returns false when that fails, in which case Windows keeps it.
    fn handle(
        &mut self,
        key: u8,
        release: bool,
        is_down: impl Fn(u16) -> bool,
        send: impl FnOnce() -> bool,
    ) -> bool {
        use crate::ffi::{MODIFIER_ALT, MODIFIER_CTRL, MODIFIER_META, MODIFIER_SHIFT};
        use crate::input::LocalChord;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F11, VK_SNAPSHOT};
        let index = usize::from(key);
        let key_code = u16::from(key);
        let was_down = self.down[index];
        if !release && !was_down && is_down(key_code) {
            // It went down for another program and only repeats here. Windows
            // needs its release, so it stays a key of the desktop.
            return false;
        }
        self.down[index] = !release;
        let flags = i32::from(self.modifiers(|_| false));
        if release {
            // Route the release to the same destination as the press, even
            // if the Alt or Windows modifier has already been released.
            if !std::mem::take(&mut self.captured[index]) {
                return false;
            }
        } else {
            if was_down {
                return self.captured[index];
            }
            let local = MODIFIER_CTRL | MODIFIER_SHIFT | MODIFIER_ALT;
            // The window knows whether F11 is for the host. It gets the key
            // with any modifier, so it can still send it on.
            if key_code == VK_F11
                || (LocalChord::from_letter(key).is_some()
                    && i32::from(self.modifiers(is_down)) & local == local)
            {
                return false;
            }
            if flags & (MODIFIER_ALT | MODIFIER_META) == 0
                && key_code != VK_SNAPSHOT
                && !(flags & MODIFIER_CTRL != 0 && key_code == VK_ESCAPE)
            {
                return false;
            }
        }
        let sent = send();
        self.captured[index] = !release && sent;
        sent
    }

    /// Takes the left Ctrl key of AltGr without passing it on. If another
    /// program has seen its press, Windows needs the release, or Ctrl stays
    /// down for every program. Then the right Alt key behind it repeats and
    /// was down before.
    fn handle_altgr_control(&mut self, release: bool, is_down: impl Fn(u16) -> bool) -> bool {
        if !release && !self.altgr_control && is_down(VK_RMENU) {
            return false;
        }
        std::mem::replace(&mut self.altgr_control, !release) || !release
    }
}

/// What gets the keys that no hook takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Front {
    /// A window of Marslight.
    Window(usize),
    /// So it is for a moment while another window comes to the front, and for as
    /// long as Windows shows its own screen, such as the one to sign in.
    Nothing,
    OtherProgram,
}

pub(super) fn front() -> Front {
    // SAFETY: takes no arguments and may return null.
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return Front::Nothing;
    }
    let mut process = 0;
    // SAFETY: the process ID is written during the call.
    unsafe { GetWindowThreadProcessId(window, &mut process) };
    if process == std::process::id() {
        Front::Window(window as usize)
    } else {
        Front::OtherProgram
    }
}

/// The stream that gets the keys which the hook takes.
struct Stream {
    owner: usize,
    sender: mpsc::SyncSender<SystemKeyboardEvent>,
    /// Closes when the stream no longer gets them.
    ready: smol::channel::Sender<()>,
}

struct HookThread {
    id: u32,
    worker: JoinHandle<()>,
}

/// The one hook of the program. Windows never hears of the keys that it takes.
/// If some are still down when their stream lets go, the hook stays until they
/// are up, so the next stream knows about them. It takes no others by then.
struct Hook {
    stream: Option<Stream>,
    keys: ShortcutState,
    nothing_in_front: bool,
    thread: Option<HookThread>,
}

static HOOK: Mutex<Hook> = Mutex::new(Hook::NEW);

/// Windows may be waiting with a key for whoever holds this, so be quick.
fn hook() -> MutexGuard<'static, Hook> {
    HOOK.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hook {
    const NEW: Self = Self {
        stream: None,
        keys: ShortcutState::NEW,
        nothing_in_front: false,
        thread: None,
    };

    /// Ends the capture, whoever has it, and returns the modifiers that are down
    /// without Windows knowing.
    fn take_over(&mut self) -> Vec<HostKey> {
        self.stream = None;
        HostKey::modifiers()
            .filter(|key| self.keys.captured[usize::from(key.code)])
            .collect()
    }

    /// Ends the capture. Returns whether the hook has to stay. Without it nobody
    /// hears the keys come up, so none may be remembered.
    fn let_go(&mut self, front: Front) -> bool {
        self.stream = None;
        let stays = front != Front::OtherProgram && self.keys.holds_any();
        if !stays {
            self.keys = ShortcutState::NEW;
        }
        stays
    }

    /// Call now and then. A key can come up where the hook does not hear of it,
    /// so keys are forgotten once Marslight is no longer in front. Returns
    /// whether the hook has to stay.
    fn is_needed(&mut self, front: Front) -> bool {
        let nothing = front == Front::Nothing;
        let still_nothing = std::mem::replace(&mut self.nothing_in_front, nothing) && nothing;
        if front == Front::OtherProgram || still_nothing {
            self.keys = ShortcutState::NEW;
        }
        let needed = self.stream.is_some() || self.keys.holds_any();
        if !needed {
            self.thread = None;
        }
        needed
    }

    /// Returns whether the desktop must not see this key, which would go to
    /// `front`. `is_down` tells which keys were down for Windows before.
    fn handle(
        &mut self,
        front: Front,
        info: &KBDLLHOOKSTRUCT,
        is_down: impl Fn(u16) -> bool,
    ) -> bool {
        if front == Front::OtherProgram {
            self.keys = ShortcutState::NEW;
            return false;
        }
        let stream = self.stream.as_ref();
        let stream = stream.filter(|stream| front == Front::Window(stream.owner));
        let release = info.flags & LLKHF_UP != 0;
        if info.scanCode == ALTGR_CONTROL {
            return (stream.is_some() || self.keys.altgr_control)
                && self.keys.handle_altgr_control(release, is_down);
        }
        let Ok(key) = u8::try_from(info.vkCode) else {
            return false;
        };
        // Text from an on-screen keyboard has no key to forward.
        if u16::from(key) == VK_PACKET {
            return false;
        }
        if is_false_shift(info.scanCode) {
            return release && stream.is_some() || self.keys.captured[usize::from(key)];
        }
        let extended = info.flags & LLKHF_EXTENDED != 0;
        let code = gpui::physical_key_code(key.into(), info.scanCode, extended);
        // Shift changes what a key of the keypad is called, also while it is
        // down.
        let key = match HostKey::from_physical(code) {
            Some(keypad) if matches!(code, 0x47..=0x53) => keypad.code,
            _ => key,
        };
        // Without a stream the window gets every new key, and the release of
        // each key that the hook still has.
        self.keys.handle(key, release, is_down, || {
            let Some(stream) = stream else {
                return false;
            };
            let queued = enqueue(
                &stream.sender,
                SystemKeyboardEvent {
                    code,
                    pressed: !release,
                    time: info.time,
                },
            );
            if queued {
                windows_raw_mouse::note_key(info);
                let _ = stream.ready.try_send(());
            }
            queued
        })
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        // SAFETY: for a code of zero or more, lparam points to this
        // structure for the duration of the call.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        // Windows calls the hook before it notes that the key moved.
        // SAFETY: only reads the state of the keyboard.
        let is_down = |key: u16| unsafe { GetAsyncKeyState(key.into()) < 0 };
        let front = front();
        let handled = hook().handle(front, info, is_down);
        if handled {
            return 1;
        }
    }
    // SAFETY: passes on the arguments this hook was called with.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Keeps the hook installed until nobody needs it or this thread is asked to
/// quit. `started` receives the id to do that with, or why there is no hook.
fn run_hook(started: &mpsc::SyncSender<Result<u32, String>>) {
    let mut message = MSG::default();
    // SAFETY: message is writable. Peeking creates the message queue,
    // so WM_QUIT cannot get lost once the thread id is known.
    unsafe {
        PeekMessageW(
            &mut message,
            std::ptr::null_mut(),
            WM_QUIT,
            WM_QUIT,
            PM_NOREMOVE,
        );
        // Every key on this computer waits for the hook to return, so
        // decoder threads must not hold it up.
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    // SAFETY: a low level hook runs on this thread and needs no module.
    let hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), std::ptr::null_mut(), 0) };
    if hook.is_null() {
        let _ = started.send(Err(std::io::Error::last_os_error().to_string()));
        return;
    }
    // SAFETY: takes no arguments.
    let _ = started.send(Ok(unsafe { GetCurrentThreadId() }));
    // Windows calls the hook from inside GetMessageW, which returns only for
    // the timer and for WM_QUIT because nothing else is posted here.
    // SAFETY: message is writable, a timer without a window belongs to this
    // thread, and hook was installed above.
    unsafe {
        SetTimer(std::ptr::null_mut(), 0, CHECK_INTERVAL, None);
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            let front = front();
            if !self::hook().is_needed(front) {
                break;
            }
        }
        UnhookWindowsHookEx(hook);
    }
}

impl HookThread {
    fn start() -> Result<Self, String> {
        let (started_sender, started) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("marslight-system-keyboard".into())
            .spawn(move || run_hook(&started_sender))
            .map_err(|error| error.to_string())?;
        // Waiting without a limit is safe. The thread answers or ends, and a
        // limit could leave a running hook that nobody stops.
        let id = started
            .recv()
            .unwrap_or_else(|error| Err(error.to_string()))?;
        Ok(Self { id, worker })
    }

    fn end(self) {
        // SAFETY: posts a message without pointers. The thread made its queue
        // before it reported its id.
        unsafe {
            PostThreadMessageW(self.id, WM_QUIT, 0, 0);
        }
        let _ = self.worker.join();
    }
}

/// Takes system shortcuts from the desktop while `owner` is the foreground
/// window.
pub(super) fn start(owner: usize) -> Result<SystemKeyboardCapture, PointerCaptureError> {
    let mut hook = hook();
    if hook.thread.is_none() {
        // Nobody has watched the keys until now.
        hook.keys = ShortcutState::NEW;
        let thread = HookThread::start().map_err(PointerCaptureError::Initialization)?;
        hook.thread = Some(thread);
    }
    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    let (ready_sender, ready) = smol::channel::bounded(1);
    hook.stream = Some(Stream {
        owner,
        sender,
        ready: ready_sender,
    });
    Ok(SystemKeyboardCapture {
        receiver,
        next: Default::default(),
        ready,
    })
}

pub(super) fn take_over() -> Vec<HostKey> {
    hook().take_over()
}

/// Nothing arrives for this capture any more when this returns.
pub(super) fn stop(capture: &SystemKeyboardCapture) {
    let thread = {
        let mut hook = hook();
        if capture.ready.is_closed() {
            // Another stream may have the hook by now.
            return;
        }
        if hook.let_go(front()) {
            return;
        }
        hook.thread.take()
    };
    if let Some(thread) = thread {
        thread.end();
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, sync::mpsc};

    use super::{
        super::click_order::is_later, ALTGR_CONTROL, Front, Hook, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
        LLKHF_UP, ShortcutState, Stream, SystemKeyboardCapture, SystemKeyboardEvent, enqueue,
    };
    use crate::{
        input::LocalChord,
        keymap::{HeldKeys, HostKey},
    };

    /// No key was down for Windows before.
    const UP: fn(u16) -> bool = |_| false;

    #[test]
    fn captured_shortcut_releases_follow_the_press_even_after_alt_is_released() {
        let mut keys = ShortcutState::NEW;
        for (vk, release) in [(0xa4, false), (0x09, false), (0xa4, true), (0x09, true)] {
            let mut sent = false;
            assert!(keys.handle(vk, release, UP, || {
                sent = true;
                true
            }));
            assert!(sent);
        }
        assert_eq!(keys.modifiers(UP), 0);
    }

    #[test]
    fn a_held_shortcut_is_swallowed_but_sent_only_once() {
        let mut keys = ShortcutState::NEW;
        assert!(keys.handle(0x5b, false, UP, || true));
        assert!(keys.handle(0x5b, false, UP, || panic!("repeat was forwarded")));
        assert!(keys.handle(0x5b, true, UP, || true));
    }

    #[test]
    fn local_key_combinations_are_never_swallowed_or_forwarded() {
        let mut keys = ShortcutState::NEW;
        for key in [0xa4, 0xa0, 0xa2] {
            keys.handle(key, false, UP, || true);
        }
        assert_eq!(keys.modifiers(UP), 7);
        let chords = LocalChord::ALL.map(LocalChord::letter);
        assert_eq!(chords, [0x5a, 0x51, 0x53, 0x43, 0x58, 0x56, 0x44]);
        for key in chords.into_iter().chain([0x7a]) {
            for release in [false, true] {
                assert!(!keys.handle(key, release, UP, || panic!("local shortcut was forwarded")));
            }
        }
        // F2, F4, F7, F9 and two keys of the keypad have the numbers of the
        // lower case letters.
        for key in [0x71, 0x73, 0x76, 0x78, 0x63, 0x64] {
            assert!(keys.handle(key, false, UP, || true));
        }
    }

    #[test]
    fn ordinary_keys_stay_with_the_window_and_print_screen_does_not() {
        let mut keys = ShortcutState::NEW;
        for key in [0x41, 0xa0, 0xa2, 0x14] {
            for release in [false, true] {
                assert!(!keys.handle(key, release, UP, || panic!("key {key:#x} was taken")));
            }
        }
        assert!(keys.handle(0x2c, false, UP, || true));
        assert!(keys.handle(0x2c, true, UP, || true));
    }

    #[test]
    fn a_failed_shortcut_enqueue_never_swallows_a_release() {
        let mut keys = ShortcutState::NEW;
        assert!(!keys.handle(0xa4, false, UP, || false));
        assert!(!keys.handle(0xa4, true, UP, || panic!(
            "release without a captured press"
        )));
    }

    const STREAM: Front = Front::Window(1);
    const SECOND_STREAM: Front = Front::Window(2);
    const LIBRARY: Front = Front::Window(3);
    const OTHER: Front = Front::OtherProgram;

    // Virtual keys and scan codes, with 0x100 for extended keys.
    const TAB: (u32, u32) = (0x09, 0x0f);
    const Q: (u32, u32) = (0x51, 0x10);
    const D: (u32, u32) = (0x44, 0x20);
    const KEYPAD_LEFT: (u32, u32) = (0x25, 0x4b);
    const SHIFT: (u32, u32) = (0xa0, 0x2a);
    const FALSE_SHIFT: (u32, u32) = (0xa0, 0x22a);
    const CONTROL: (u32, u32) = (0xa2, 0x1d);
    const ALT: (u32, u32) = (0xa4, 0x38);
    /// Windows reports the left Ctrl first and then the right Alt.
    const ALTGR: [(u32, u32); 2] = [(0xa2, ALTGR_CONTROL), (0xa5, 0x138)];

    /// Windows, for which a key that the hook takes does not move.
    struct Desktop {
        hook: Hook,
        taken: mpsc::Receiver<SystemKeyboardEvent>,
        foreground: Front,
        down: HashSet<u16>,
    }

    impl Desktop {
        fn new() -> Self {
            let mut desktop = Self {
                hook: Hook::NEW,
                taken: mpsc::channel().1,
                foreground: STREAM,
                down: HashSet::new(),
            };
            desktop.capture();
            desktop
        }

        /// Lets the window in front have the shortcuts.
        fn capture(&mut self) {
            let Front::Window(owner) = self.foreground else {
                panic!("{:?} has no stream", self.foreground);
            };
            let (sender, taken) = mpsc::sync_channel(16);
            self.taken = taken;
            self.hook.stream = Some(Stream {
                owner,
                sender,
                ready: smol::channel::bounded(1).0,
            });
        }

        /// Ends the capture. Returns whether the hook stays.
        fn let_go(&mut self) -> bool {
            self.hook.let_go(self.foreground)
        }

        /// Whether the hook kept the key from the window in front.
        fn moves(&mut self, (vk_code, scan_code): (u32, u32), pressed: bool) -> bool {
            let extended = scan_code & 0x300 == 0x100;
            let info = KBDLLHOOKSTRUCT {
                vkCode: vk_code,
                scanCode: if extended {
                    scan_code & 0xff
                } else {
                    scan_code
                },
                flags: if extended { LLKHF_EXTENDED } else { 0 }
                    | if pressed { 0 } else { LLKHF_UP },
                ..Default::default()
            };
            let was_down = |key| self.down.contains(&key);
            if self.hook.handle(self.foreground, &info, was_down) {
                return true;
            }
            if pressed {
                self.down.insert(vk_code as u16);
            } else {
                self.down.remove(&(vk_code as u16));
            }
            false
        }

        fn is_down(&self, key: (u32, u32)) -> bool {
            self.down.contains(&(key.0 as u16))
        }

        fn sent(&self) -> Vec<(u32, bool)> {
            let events = self.taken.try_iter();
            events.map(|event| (event.code, event.pressed)).collect()
        }
    }

    #[test]
    fn shift_stays_down_for_windows_until_it_really_comes_up() {
        let mut desktop = Desktop::new();
        assert!(!desktop.moves(SHIFT, true));
        // Windows puts Shift back with either scan code, or only before
        // another key goes down.
        for restored in [Some(SHIFT), Some(FALSE_SHIFT), None] {
            assert!(desktop.moves(FALSE_SHIFT, false));
            assert!(!desktop.moves(KEYPAD_LEFT, true));
            assert!(desktop.is_down(SHIFT));
            assert!(!desktop.moves(KEYPAD_LEFT, false));
            assert!(restored.is_none_or(|key| !desktop.moves(key, true)));
        }
        assert!(!desktop.moves(SHIFT, false));
        assert!(desktop.down.is_empty());
        assert_eq!(desktop.sent(), []);
    }

    #[test]
    fn a_false_release_of_shift_never_reaches_the_host() {
        // Shift is captured if Alt went down first.
        let mut desktop = Desktop::new();
        assert!(desktop.moves(ALT, true));
        for (key, pressed) in [
            (SHIFT, true),
            (FALSE_SHIFT, false),
            (FALSE_SHIFT, true),
            (FALSE_SHIFT, false),
            (SHIFT, true),
            (SHIFT, false),
        ] {
            assert!(desktop.moves(key, pressed), "{key:x?} {pressed}");
        }
        assert_eq!(desktop.sent(), [(0x38, true), (0x2a, true), (0x2a, false)]);

        // Otherwise it belongs to the window, while the keypad goes to the host.
        let mut desktop = Desktop::new();
        for (key, pressed, taken) in [
            (SHIFT, true, false),
            (ALT, true, true),
            (FALSE_SHIFT, false, true),
            (KEYPAD_LEFT, true, true),
            (KEYPAD_LEFT, false, true),
            (SHIFT, true, false),
            (SHIFT, false, false),
            (ALT, false, true),
        ] {
            assert_eq!(desktop.moves(key, pressed), taken, "{key:x?} {pressed}");
        }
        assert!(desktop.down.is_empty());
        assert_eq!(
            desktop.sent(),
            [(0x38, true), (0x4b, true), (0x4b, false), (0x38, false)]
        );
    }

    #[test]
    fn a_key_of_the_keypad_may_change_its_name_while_it_is_down() {
        const KEYPAD_4: (u32, u32) = (0x64, 0x4b);
        const LEFT: (u32, u32) = (0x25, 0x14b);
        let mut desktop = Desktop::new();
        desktop.moves(SHIFT, true);
        desktop.moves(ALT, true);
        assert!(desktop.moves(KEYPAD_LEFT, true));
        desktop.moves(SHIFT, false);
        assert!(desktop.moves(KEYPAD_4, false));
        assert!(desktop.moves(LEFT, true));
        assert!(desktop.moves(LEFT, false));
        assert_eq!(
            desktop.sent()[1..],
            [(0x4b, true), (0x4b, false), (0x14b, true), (0x14b, false)]
        );
    }

    #[test]
    fn a_key_belongs_to_whoever_saw_its_press() {
        for keys in [&ALTGR[..], &[ALT]] {
            // The key repeats with the stream in front, or it does not.
            for repeats in [0, 1, 3] {
                let mut desktop = Desktop::new();
                let move_all = |desktop: &mut Desktop, pressed, taken| {
                    for &key in keys {
                        assert_eq!(desktop.moves(key, pressed), taken, "{key:x?} {pressed}");
                    }
                };
                desktop.foreground = OTHER;
                move_all(&mut desktop, true, false);
                desktop.foreground = STREAM;
                for _ in 0..repeats {
                    move_all(&mut desktop, true, false);
                }
                move_all(&mut desktop, false, false);
                assert!(
                    desktop.down.is_empty(),
                    "a key stays down for every program"
                );
                assert_eq!(desktop.sent(), []);

                for pressed in [true, true, false, true] {
                    move_all(&mut desktop, pressed, true);
                }
                desktop.foreground = OTHER;
                move_all(&mut desktop, false, false);
                assert!(desktop.down.is_empty());
                let code = keys.last().unwrap().1;
                assert_eq!(desktop.sent(), [(code, true), (code, false), (code, true)]);
            }
        }
    }

    #[test]
    fn altgr_is_captured_while_the_real_ctrl_key_is_down() {
        let mut desktop = Desktop::new();
        assert!(!desktop.moves(CONTROL, true));
        for pressed in [true, true, false] {
            assert_eq!(ALTGR.map(|key| desktop.moves(key, pressed)), [true, true]);
            assert!(desktop.is_down(CONTROL));
        }
        assert!(!desktop.moves(CONTROL, false));
        assert!(desktop.down.is_empty());
    }

    #[test]
    fn local_shortcuts_count_modifiers_from_before_the_capture() {
        let mut desktop = Desktop::new();
        desktop.foreground = OTHER;
        for key in [CONTROL, SHIFT] {
            assert!(!desktop.moves(key, true));
        }
        desktop.foreground = STREAM;
        assert!(desktop.moves(ALT, true));
        assert!(!desktop.moves(Q, true), "the window has to see this letter");
        assert!(!desktop.moves(Q, false));
        assert!(desktop.moves(TAB, true));
        desktop.moves(SHIFT, false);
        assert!(desktop.moves(Q, true));
    }

    /// A stream that gets the keyboard, with what its window and its host know.
    struct Player {
        held: HeldKeys,
        sent: Vec<HostKey>,
    }

    impl Player {
        fn focus(desktop: &mut Desktop) -> Self {
            let mut held = HeldKeys::default();
            for key in desktop.hook.take_over() {
                held.already_down(key);
            }
            desktop.capture();
            let sent = Vec::new();
            Self { held, sent }
        }

        /// The key reaches the window or the queue of the hook.
        fn moves(&mut self, desktop: &mut Desktop, key: (u32, u32), pressed: bool) {
            if desktop.moves(key, pressed) {
                for (code, pressed) in desktop.sent() {
                    self.hears(HostKey::from_physical(code).unwrap(), pressed);
                }
            } else {
                self.hears(HostKey::from_physical(key.1).unwrap(), pressed);
            }
        }

        fn hears(&mut self, key: HostKey, pressed: bool) {
            let input = if pressed {
                self.held.press(key, 0)
            } else {
                self.held.release(key, 0)
            };
            self.sent.extend(input.map(|_| key));
        }

        /// The modifiers that count for a shortcut.
        fn modifiers(&self, desktop: &Desktop) -> u8 {
            let windows = |key| desktop.down.contains(&key);
            self.held.modifiers() | ShortcutState::NEW.modifiers(windows)
        }
    }

    const ORDERS: [[(u32, u32); 3]; 6] = [
        [CONTROL, ALT, SHIFT],
        [CONTROL, SHIFT, ALT],
        [ALT, CONTROL, SHIFT],
        [ALT, SHIFT, CONTROL],
        [SHIFT, CONTROL, ALT],
        [SHIFT, ALT, CONTROL],
    ];

    /// Presses a shortcut that closes or minimizes the stream, which then lets
    /// go of the keyboard while the modifiers are still down.
    fn leave_a_stream(order: [(u32, u32); 3], letter: (u32, u32)) -> Desktop {
        let mut desktop = Desktop::new();
        for key in order {
            desktop.moves(key, true);
        }
        for pressed in [true, false] {
            assert!(!desktop.moves(letter, pressed));
        }
        assert!(desktop.let_go(), "Alt is still down");
        desktop
    }

    #[test]
    fn held_modifiers_count_for_a_shortcut_in_the_next_stream() {
        for (order, letter) in ORDERS
            .into_iter()
            .flat_map(|order| [(order, Q), (order, D)])
        {
            // The next stream is in the same window or in one of its own.
            for next in [STREAM, SECOND_STREAM] {
                let mut desktop = leave_a_stream(order, letter);
                desktop.foreground = Front::Nothing;
                assert!(desktop.hook.is_needed(desktop.foreground));
                desktop.foreground = next;
                let mut player = Player::focus(&mut desktop);
                assert_eq!(player.modifiers(&desktop), 7, "{order:x?}");
                for pressed in [true, false] {
                    assert!(!desktop.moves(letter, pressed), "the window has to see it");
                }
                for key in order {
                    player.moves(&mut desktop, key, false);
                }
                assert_eq!(player.modifiers(&desktop), 0);
                assert_eq!(player.sent, [], "the host has seen no press");
                assert!(desktop.down.is_empty());
                assert!(!desktop.let_go());
            }
        }
    }

    #[test]
    fn a_modifier_that_comes_up_between_two_streams_is_up() {
        for (order, released) in ORDERS
            .into_iter()
            .flat_map(|order| (1..8).map(move |r| (order, r)))
        {
            let mut desktop = leave_a_stream(order, Q);
            desktop.foreground = LIBRARY;
            let is_released = |index: usize| released & 1 << index != 0;
            let mut left = HeldKeys::default();
            for (index, key) in order.into_iter().enumerate() {
                if is_released(index) {
                    assert!(!desktop.moves(key, false), "a window can see it come up");
                } else {
                    left.already_down(HostKey::from_physical(key.1).unwrap());
                }
            }
            desktop.foreground = STREAM;
            let mut player = Player::focus(&mut desktop);
            assert_eq!(
                player.modifiers(&desktop),
                left.modifiers(),
                "{order:x?} {released:#b}"
            );
            for (index, key) in order.into_iter().enumerate() {
                if !is_released(index) {
                    player.moves(&mut desktop, key, false);
                }
            }
            assert_eq!(player.modifiers(&desktop), 0);
            assert_eq!(player.sent, []);
            assert!(desktop.down.is_empty());

            // From here on the keys are for this stream.
            player.moves(&mut desktop, ALT, true);
            player.moves(&mut desktop, TAB, true);
            assert_eq!(player.sent.len(), 2);
        }
    }

    #[test]
    fn the_hook_takes_no_new_key_without_a_stream_and_goes_with_the_last_one() {
        let mut desktop = leave_a_stream([CONTROL, SHIFT, ALT], Q);
        desktop.foreground = LIBRARY;
        for key in [TAB, KEYPAD_LEFT, Q, ALTGR[0], ALTGR[1]] {
            for pressed in [true, true, false] {
                assert!(!desktop.moves(key, pressed), "{key:x?} {pressed}");
            }
        }
        for pressed in [false, true] {
            assert!(!desktop.moves(FALSE_SHIFT, pressed));
        }
        assert!(desktop.moves(ALT, true), "it only repeats");
        assert!(desktop.hook.is_needed(LIBRARY));
        assert!(!desktop.moves(ALT, false));
        assert!(!desktop.hook.is_needed(LIBRARY));
        for key in [CONTROL, SHIFT] {
            desktop.moves(key, false);
        }
        assert!(desktop.down.is_empty());

        // AltGr as a whole was taken from Windows.
        let mut desktop = Desktop::new();
        for key in ALTGR {
            assert!(desktop.moves(key, true));
        }
        assert!(desktop.let_go());
        for key in ALTGR
            .into_iter()
            .flat_map(|key| [(key, true), (key, false)])
        {
            desktop.moves(key.0, key.1);
        }
        assert!(desktop.down.is_empty());
        assert!(!desktop.hook.is_needed(STREAM));
    }

    #[test]
    fn another_program_in_front_ends_what_the_hook_remembers() {
        // Another program gets a key, or no key moves until it is noticed.
        for (front, key) in [(OTHER, true), (OTHER, false), (Front::Nothing, false)] {
            let mut desktop = leave_a_stream([ALT, SHIFT, CONTROL], Q);
            desktop.foreground = front;
            if key {
                assert!(!desktop.moves(ALT, true), "it belongs to that program");
                assert!(!desktop.moves(ALT, false));
            } else if front == Front::Nothing {
                assert!(desktop.hook.is_needed(front));
            }
            assert!(!desktop.hook.is_needed(front));
            assert!(desktop.down.is_empty());
            desktop.foreground = STREAM;
            assert_eq!(desktop.hook.take_over(), []);
        }
        // The stream can lose the keyboard to another program directly. The
        // hook ends then, and the keys come up without it.
        for order in ORDERS {
            let mut desktop = Desktop::new();
            for key in order {
                desktop.moves(key, true);
            }
            desktop.foreground = OTHER;
            assert!(!desktop.let_go());
            desktop.down.clear();
            desktop.foreground = STREAM;
            let player = Player::focus(&mut desktop);
            assert_eq!(player.modifiers(&desktop), 0, "{order:x?}");
        }
    }

    #[test]
    fn keyboard_hook_queue_drops_when_full_without_blocking() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let event = SystemKeyboardEvent {
            code: 0x1e,
            pressed: true,
            time: 0,
        };

        assert!(enqueue(&sender, event));
        assert!(!enqueue(&sender, event));
        assert_eq!(receiver.try_recv(), Ok(event));
    }

    #[test]
    fn ending_the_hook_hands_over_every_key_it_still_held() {
        let key = |code, pressed, time| SystemKeyboardEvent {
            code,
            pressed,
            time,
        };
        let (sender, receiver) = mpsc::sync_channel(4);
        let waiting = [key(0x0f, false, 11), key(0x38, false, 12)];
        for event in waiting {
            assert!(enqueue(&sender, event));
        }
        let first = key(0x0f, true, 10);
        let capture = SystemKeyboardCapture {
            receiver,
            next: std::cell::Cell::new(Some(first)),
            ready: smol::channel::bounded(1).1,
        };
        assert_eq!(capture.finish(), [first, waiting[0], waiting[1]]);
    }

    #[test]
    fn a_captured_key_waits_for_older_input_in_the_window() {
        assert!(is_later(1001, 1000));
        assert!(!is_later(1000, 1000));
        assert!(!is_later(999, 1000));
        // The clock wrapped between the two.
        assert!(is_later(5, u32::MAX));
        assert!(!is_later(u32::MAX, 5));
    }

    #[test]
    fn stopping_the_hook_ends_its_thread_at_once() {
        // No window has this handle, so the hook passes every key on.
        for _ in 0..3 {
            let capture = super::start(usize::MAX).unwrap();
            let ready = capture.key_notifications().unwrap();
            assert_eq!(capture.next_key(true), None);
            let started = std::time::Instant::now();
            drop(capture);
            assert!(super::hook().thread.is_none());
            assert!(started.elapsed() < std::time::Duration::from_secs(1));
            // Whatever waits for captured keys ends together with the hook.
            assert!(ready.is_closed());
        }

        // A stream may learn late that another one has the hook.
        let first = super::start(usize::MAX).unwrap();
        assert_eq!(SystemKeyboardCapture::take_over(), []);
        let second = super::start(usize::MAX).unwrap();
        drop(first);
        assert!(!second.key_notifications().unwrap().is_closed());

        // Without a stream it finds out by itself that nobody needs it.
        let wait_for_the_end = || {
            let patience = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while super::hook().thread.is_some() {
                assert!(std::time::Instant::now() < patience);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        assert_eq!(SystemKeyboardCapture::take_over(), []);
        wait_for_the_end();

        // No window of this process is in front, so a key that is still down
        // ends together with the hook.
        let capture = super::start(usize::MAX).unwrap();
        super::hook().keys.captured[ALT.0 as usize] = true;
        drop(capture);
        wait_for_the_end();
        assert_eq!(SystemKeyboardCapture::take_over(), []);
    }
}
