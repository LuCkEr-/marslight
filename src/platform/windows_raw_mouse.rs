//! Unaccelerated mouse input for a relative capture.
//!
//! WM_MOUSEMOVE carries positions after pointer acceleration and clamping, at
//! the rate the UI thread happens to run. Raw input carries the counts of the
//! device. A thread of its own blocks on that queue, so a busy UI neither
//! delays motion nor drops any of it.

use super::{
    PointerCaptureError as Error,
    click_order::ClickOrder,
    device_motion::{DeviceMouse, LastPosition},
    windows_keyboard::{ALTGR_CONTROL, is_false_release, is_false_shift},
};
use crate::input::{ButtonAction, MouseButton};
use std::{
    cell::Cell,
    ptr::{null, null_mut},
    sync::{
        Mutex, TryLockError,
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::Threading::{
            GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        },
        UI::{
            Input::{
                GetRawInputData, HRAWINPUT, KeyboardAndMouse::VK_PACKET, MOUSE_MOVE_ABSOLUTE,
                MOUSE_VIRTUAL_DESKTOP, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWMOUSE,
                RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CallNextHookEx, CreateWindowExW, DestroyWindow, DispatchMessageW,
                GetForegroundWindow, GetMessageW, GetSystemMetrics, HHOOK, HWND_MESSAGE,
                KBDLLHOOKSTRUCT, LLKHF_UP, MSG, PostThreadMessageW, RI_MOUSE_BUTTON_1_DOWN,
                RI_MOUSE_BUTTON_1_UP, RI_MOUSE_BUTTON_2_DOWN, RI_MOUSE_BUTTON_2_UP,
                RI_MOUSE_BUTTON_3_DOWN, RI_MOUSE_BUTTON_3_UP, RI_MOUSE_BUTTON_4_DOWN,
                RI_MOUSE_BUTTON_4_UP, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP,
                RI_MOUSE_HWHEEL, RI_MOUSE_WHEEL, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
                SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SetWindowsHookExW, UnhookWindowsHookEx,
                WH_KEYBOARD_LL, WM_APP, WM_INPUT, WM_QUIT,
            },
        },
    },
    w,
};

// Windows keeps one registration per device type and process. A second one
// would silently take over the first, and removing either removes both.
static REGISTRATION: Mutex<()> = Mutex::new(());

const GENERIC_DESKTOP: u16 = 1;
const MOUSE: u16 = 2;

/// Posted to the reader for each key edge, with its time.
const WM_KEY_MOVED: u32 = WM_APP;

/// The thread of the running reader, or zero.
static READER: AtomicU32 = AtomicU32::new(0);

/// Tells the reader that a key moved. Windows waits for the keyboard hooks
/// that call this, so it only posts a message. That message is ahead of any
/// click that follows the key.
pub(super) fn note_key(key: &KBDLLHOOKSTRUCT) {
    static LAST: AtomicU64 = AtomicU64::new(0);

    let edge = u64::from(key.time) << 32 | u64::from(key.vkCode << 8 | key.flags & LLKHF_UP);
    let reader = READER.load(Ordering::Acquire);
    // Both hooks can see the same key, one right after the other.
    if reader != 0 && LAST.swap(edge, Ordering::Relaxed) != edge {
        // SAFETY: posting to a thread ID passes no memory.
        unsafe { PostThreadMessageW(reader, WM_KEY_MOVED, key.time as WPARAM, 0) };
    }
}

/// Watches when keys move and leaves them alone, except for a Shift key that
/// only seems to come up. Raw input could report keys too, but registering the
/// keyboard may keep Windows from calling the hook that takes system shortcuts.
struct KeyWatch(HHOOK);

thread_local! {
    /// The window that the keys of this reader belong to.
    static OWNER: Cell<usize> = const { Cell::new(0) };
}

impl KeyWatch {
    fn start(owner: usize) -> Self {
        OWNER.set(owner);
        // Without the hook a click can overtake a key, but the mouse works.
        // SAFETY: a low level hook runs on this thread and needs no module.
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(watch_key), null_mut(), 0) };
        // SAFETY: no arguments and no preconditions.
        READER.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        Self(hook)
    }
}

impl Drop for KeyWatch {
    fn drop(&mut self) {
        READER.store(0, Ordering::Release);
        if !self.0.is_null() {
            // SAFETY: installed by this thread and removed only here.
            unsafe { UnhookWindowsHookEx(self.0) };
        }
    }
}

unsafe extern "system" fn watch_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    thread_local! {
        static DOWN: [Cell<bool>; 256] = const { [const { Cell::new(false) }; 256] };
    }
    if code >= 0 && lparam != 0 {
        // SAFETY: for a code of zero or more, lparam points to this structure
        // for the duration of the call.
        let key = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if DOWN.with(|down| is_key_edge(down, key)) {
            note_key(key);
        }
        // SAFETY: takes no arguments and may return null.
        if is_false_release(key) && unsafe { GetForegroundWindow() } as usize == OWNER.get() {
            return 1;
        }
    }
    // SAFETY: passes on the arguments this hook was called with.
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// False for repeats, and for what the window never sends as a key: the Ctrl
/// that Windows makes up for AltGr, a Shift key that only seems to move, and
/// text from an on-screen keyboard.
fn is_key_edge(down: &[Cell<bool>; 256], key: &KBDLLHOOKSTRUCT) -> bool {
    if key.scanCode == ALTGR_CONTROL
        || is_false_shift(key.scanCode)
        || key.vkCode == u32::from(VK_PACKET)
    {
        return false;
    }
    let pressed = key.flags & LLKHF_UP == 0;
    down.get(key.vkCode as usize)
        .is_some_and(|down| !(down.replace(pressed) && pressed))
}

/// Reads the mouse until dropped, while `owner` is the foreground window.
pub(super) struct RawMouse {
    order: ClickOrder,
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl RawMouse {
    pub fn start(owner: HWND, mouse: DeviceMouse) -> Result<Self, Error> {
        // HWND is not Send. The worker only compares it.
        let owner = owner as usize;
        let order = mouse.order();
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("marslight-raw-mouse".into())
            .spawn(move || run(owner, mouse, &ready))
            .map_err(|error| Error::Initialization(error.to_string()))?;
        match started.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                order,
                thread_id,
                worker: Some(worker),
            }),
            Ok(Err(message)) => {
                let _ = worker.join();
                Err(Error::Initialization(message.into()))
            }
            Err(_) => Err(Error::Initialization(
                "the mouse reader stopped before it was ready".into(),
            )),
        }
    }

    pub fn click_order(&self) -> &ClickOrder {
        &self.order
    }

    pub fn is_running(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }
}

impl Drop for RawMouse {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        // Posting only fails while the queue is full, or once the worker left.
        while !worker.is_finished()
            // SAFETY: posting to a thread ID passes no memory. The ID cannot
            // be reused before the join below.
            && unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } == 0
        {
            thread::sleep(Duration::from_millis(1));
        }
        let _ = worker.join();
    }
}

fn register(flags: u32, window: HWND) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: GENERIC_DESKTOP,
        usUsage: MOUSE,
        dwFlags: flags,
        hwndTarget: window,
    };
    // SAFETY: one initialized device and its real size.
    unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
}

/// An invisible message-only window that receives the raw input.
struct Receiver(HWND);

impl Receiver {
    fn open() -> Result<Self, &'static str> {
        // SAFETY: a system class with a constant, terminated name. A message
        // window is never shown and has no position, menu or parameters.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if window.is_null() {
            return Err("Windows could not create the mouse receiver");
        }
        let receiver = Self(window);
        // INPUTSINK, because this window can never be in the foreground. The
        // stream window keeps its ordinary mouse messages for the wheel.
        if !register(RIDEV_INPUTSINK, window) {
            return Err("Windows refused direct access to the mouse");
        }
        Ok(receiver)
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        register(RIDEV_REMOVE, null_mut());
        // SAFETY: created by this thread and destroyed only here.
        unsafe { DestroyWindow(self.0) };
    }
}

fn run(owner: usize, mut mouse: DeviceMouse, ready: &mpsc::SyncSender<Result<u32, &'static str>>) {
    let _registration = match REGISTRATION.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(guard)) => guard.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let _ = ready.send(Err("another stream still has the mouse"));
            return;
        }
    };
    let _receiver = match Receiver::open() {
        Ok(receiver) => receiver,
        Err(message) => {
            let _ = ready.send(Err(message));
            return;
        }
    };
    // Every key on this computer waits for the hook to return, so decoder
    // threads must not hold it up.
    // SAFETY: changes only the calling thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let _keys = KeyWatch::start(owner);
    // Creating the window also created the queue that WM_QUIT is posted to.
    // SAFETY: no arguments and no preconditions.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

    let mut pointer = AbsolutePointer::default();
    let mut message = MSG::default();
    // SAFETY: the message is a local. The result is 0 for WM_QUIT and -1 if
    // the queue broke, and either ends the capture.
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        if message.message == WM_KEY_MOVED && message.hwnd.is_null() {
            mouse.window_step(message.wParam as u32);
        } else if message.message == WM_INPUT
            // SAFETY: no arguments and no preconditions.
            && unsafe { GetForegroundWindow() } as usize == owner
            && let Some(input) = read(message.lParam as HRAWINPUT)
        {
            // SAFETY: `read` only returns mouse reports.
            let report = unsafe { &input.data.mouse };
            let (x, y) = pointer.travel(input.header.hDevice as usize, report, screen);
            mouse.moved(x, y);
            // SAFETY: both views of the union are plain integers.
            let flags = unsafe { report.Anonymous.Anonymous.usButtonFlags };
            // The window sends the wheel.
            if u32::from(flags) & (RI_MOUSE_WHEEL | RI_MOUSE_HWHEEL) != 0 {
                mouse.window_step(message.time);
            }
            if flags != 0 {
                // SAFETY: no pointers and no preconditions.
                let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
                for (button, action) in buttons(flags, swapped) {
                    mouse.button(button, action);
                }
            }
        }
        // The default handler frees the raw input behind the message.
        // SAFETY: a message just returned by GetMessageW.
        unsafe { DispatchMessageW(&message) };
    }
}

fn read(handle: HRAWINPUT) -> Option<RAWINPUT> {
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: the buffer is aligned for RAWINPUT and `size` is its length. A
    // longer report fails instead of overrunning it.
    let copied = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            (&raw mut input).cast(),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    (copied != u32::MAX && input.header.dwType == RIM_TYPEMOUSE).then_some(input)
}

/// Size in pixels of the primary screen, or of all screens together.
fn screen(virtual_desktop: bool) -> (i32, i32) {
    let (width, height) = if virtual_desktop {
        (SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN)
    } else {
        (SM_CXSCREEN, SM_CYSCREEN)
    };
    // SAFETY: no pointers and no preconditions.
    unsafe { (GetSystemMetrics(width), GetSystemMetrics(height)) }
}

/// Raw input reports physical buttons. Windows applies the left-handed setting
/// to ordinary clicks only, so it has to be repeated here.
fn buttons(flags: u16, swapped: bool) -> impl Iterator<Item = (MouseButton, ButtonAction)> {
    use {ButtonAction::*, MouseButton::*};
    let (primary, secondary) = if swapped {
        (Right, Left)
    } else {
        (Left, Right)
    };
    [
        (RI_MOUSE_BUTTON_1_DOWN, primary, Press),
        (RI_MOUSE_BUTTON_1_UP, primary, Release),
        (RI_MOUSE_BUTTON_2_DOWN, secondary, Press),
        (RI_MOUSE_BUTTON_2_UP, secondary, Release),
        (RI_MOUSE_BUTTON_3_DOWN, Middle, Press),
        (RI_MOUSE_BUTTON_3_UP, Middle, Release),
        (RI_MOUSE_BUTTON_4_DOWN, X1, Press),
        (RI_MOUSE_BUTTON_4_UP, X1, Release),
        (RI_MOUSE_BUTTON_5_DOWN, X2, Press),
        (RI_MOUSE_BUTTON_5_UP, X2, Release),
    ]
    .into_iter()
    .filter(move |(flag, ..)| u32::from(flags) & flag != 0)
    .map(|(_, button, action)| (button, action))
}

#[derive(Default)]
struct AbsolutePointer {
    device: Option<usize>,
    x: LastPosition,
    y: LastPosition,
}

impl AbsolutePointer {
    /// How far one report moved the pointer: counts for a mouse, screen pixels
    /// for a tablet, a virtual machine or a remote desktop.
    fn travel(
        &mut self,
        device: usize,
        report: &RAWMOUSE,
        screen: impl FnOnce(bool) -> (i32, i32),
    ) -> (f64, f64) {
        let (x, y) = (f64::from(report.lLastX), f64::from(report.lLastY));
        if report.usFlags & MOUSE_MOVE_ABSOLUTE == 0 {
            return (x, y);
        }
        // Some drivers leave the position empty when only a button changed.
        if (report.lLastX, report.lLastY) == (0, 0) {
            return (0., 0.);
        }
        if self.device.replace(device) != Some(device) {
            (self.x, self.y) = Default::default();
        }
        // The axes cover the screen in 65536 steps.
        let (width, height) = screen(report.usFlags & MOUSE_VIRTUAL_DESKTOP != 0);
        (
            self.x.travel_to(x * f64::from(width) / 65536.),
            self.y.travel_to(y * f64::from(height) / 65536.),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{super::device_motion::tests::recorded, *};
    use crate::input::InputEvent;

    fn report(flags: u16, x: i32, y: i32) -> RAWMOUSE {
        RAWMOUSE {
            usFlags: flags,
            lLastX: x,
            lLastY: y,
            ..Default::default()
        }
    }

    #[test]
    fn counts_reach_the_host_unscaled() {
        let mut pointer = AbsolutePointer::default();
        let no_screen = |_| panic!("relative motion does not depend on the screen");
        assert_eq!(pointer.travel(1, &report(0, 1, -1), no_screen), (1., -1.));
        assert_eq!(
            pointer.travel(1, &report(0, 40_000, -40_000), no_screen),
            (40_000., -40_000.)
        );
    }

    #[test]
    fn an_absolute_device_moves_by_the_difference_in_pixels() {
        const VIRTUAL: u16 = MOUSE_MOVE_ABSOLUTE | MOUSE_VIRTUAL_DESKTOP;
        let screen = |all| if all { (4096, 2048) } else { (2048, 1024) };
        let mut pointer = AbsolutePointer::default();
        let mut travel = |device, flags, x, y| pointer.travel(device, &report(flags, x, y), screen);

        // The first position is only a starting point. It must not throw the
        // view across the room.
        assert_eq!(travel(1, MOUSE_MOVE_ABSOLUTE, 32_768, 32_768), (0., 0.));
        assert_eq!(travel(1, MOUSE_MOVE_ABSOLUTE, 32_800, 32_704), (1., -1.));
        // A click without a position keeps the pointer where it was.
        assert_eq!(travel(1, MOUSE_MOVE_ABSOLUTE, 0, 0), (0., 0.));
        assert_eq!(travel(1, MOUSE_MOVE_ABSOLUTE, 32_832, 32_704), (1., 0.));
        // Another device starts from its own position.
        assert_eq!(travel(2, VIRTUAL, 1_000, 1_000), (0., 0.));
        assert_eq!(travel(2, VIRTUAL, 1_016, 1_032), (1., 1.));
    }

    #[test]
    fn every_button_arrives_with_the_left_handed_setting_applied() {
        use {ButtonAction::*, MouseButton::*};
        let all = |swapped| buttons(0x3ff, swapped).collect::<Vec<_>>();
        assert_eq!(
            all(false),
            [Left, Right, Middle, X1, X2]
                .into_iter()
                .flat_map(|button| [(button, Press), (button, Release)])
                .collect::<Vec<_>>()
        );
        assert_eq!(
            all(true)[..4],
            [
                (Right, Press),
                (Right, Release),
                (Left, Press),
                (Left, Release)
            ]
        );
        // Wheel flags are not buttons. The wheel arrives through the window.
        assert_eq!(buttons(0x0c00, false).count(), 0);
    }

    #[test]
    fn only_edges_of_keys_that_the_window_sends_are_noted() {
        let down = [const { Cell::new(false) }; 256];
        let key = |code, scan, flags| KBDLLHOOKSTRUCT {
            vkCode: code,
            scanCode: scan,
            flags,
            ..Default::default()
        };
        let (ctrl, up) = (0xa2, LLKHF_UP);
        assert!(is_key_edge(&down, &key(ctrl, 0x1d, 0)));
        assert!(!is_key_edge(&down, &key(ctrl, 0x1d, 0)));
        assert!(is_key_edge(&down, &key(ctrl, 0x1d, up)));
        assert!(is_key_edge(&down, &key(ctrl, 0x1d, 0)));
        // A release counts even if the press came before the capture.
        assert!(is_key_edge(&down, &key(0x57, 0x11, up)));
        // For the window, Shift is down all the time.
        let shift = 0xa0;
        assert!(is_key_edge(&down, &key(shift, 0x2a, 0)));
        for restored in [0x2a, 0x22a] {
            assert!(!is_key_edge(&down, &key(shift, 0x22a, up)));
            assert!(!is_key_edge(&down, &key(shift, restored, 0)));
        }
        assert!(is_key_edge(&down, &key(shift, 0x2a, up)));
        for flags in [0, up] {
            assert!(!is_key_edge(&down, &key(ctrl, ALTGR_CONTROL, flags)));
            assert!(!is_key_edge(
                &down,
                &key(u32::from(VK_PACKET), 0x20ac, flags)
            ));
        }
    }

    // The owner is never in the foreground, so the reader starts and stops
    // without looking at the mouse of whoever runs the tests.
    #[test]
    fn a_second_reader_waits_for_the_first_to_leave() {
        let start = || {
            let (mouse, events) = recorded();
            RawMouse::start(null_mut(), mouse).map(|reader| (reader, events))
        };
        let (first, events) = start().unwrap();
        assert!(first.is_running());
        assert_eq!(
            start().err(),
            Some(Error::Initialization(
                "another stream still has the mouse".into()
            ))
        );
        drop(first);
        drop(start().unwrap());
        assert_eq!(*events.lock().unwrap(), Vec::<InputEvent>::new());
    }
}
