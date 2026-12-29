//! Reading the clipboard while another program has it open. The test moves
//! away from the desktop first, to a window station with another clipboard, so
//! it never sees the one of the person running it. Other background programs
//! of the same login can use that station too, so the test does not look at
//! the text, and never shows it.
#![cfg(all(windows, debug_assertions))]

use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowStationW(
        name: *const u16,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> *mut c_void;
    fn SetProcessWindowStation(station: *mut c_void) -> i32;
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        mode: *const c_void,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> *mut c_void;
    fn SetThreadDesktop(desktop: *mut c_void) -> i32;
    fn CreateWindowExW(
        extended_style: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        parameter: *const c_void,
    ) -> *mut c_void;
    fn DestroyWindow(window: *mut c_void) -> i32;
    fn OpenClipboard(window: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
}

const WINSTA_ALL_ACCESS: u32 = 0x37f;
const GENERIC_ALL: u32 = 0x1000_0000;
const HWND_MESSAGE: *mut c_void = -3_isize as *mut c_void;

/// Opens the clipboard for a window on another thread, like another program,
/// until `done` has a message or `limit` is over.
fn hold_clipboard(done: mpsc::Receiver<()>, limit: Duration) -> thread::JoinHandle<()> {
    let (held, ready) = mpsc::channel();
    let holder = thread::spawn(move || {
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
        let (name, class) = (wide("marslight-test"), wide("Static"));
        // SAFETY: the names outlive the calls, and this thread has no window
        // before it changes its desktop. It keeps its window and the clipboard
        // to itself. The window only takes messages.
        unsafe {
            let desktop = CreateDesktopW(name.as_ptr(), null(), null(), 0, GENERIC_ALL, null());
            assert_ne!(SetThreadDesktop(desktop), 0);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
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
            );
            assert!(!window.is_null());
            let start = Instant::now();
            while OpenClipboard(window) == 0 {
                assert!(start.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(10));
            }
            held.send(()).unwrap();
            let _ = done.recv_timeout(limit);
            assert_ne!(CloseClipboard(), 0);
            DestroyWindow(window);
        }
    });
    ready.recv().unwrap();
    holder
}

#[test]
fn reading_waits_for_another_program_up_to_the_limit() {
    // Only an administrator can name a station. Without a name it is the one
    // for programs of this login that have no desktop.
    // SAFETY: the process has no window yet that it could lose.
    unsafe {
        let station = CreateWindowStationW(null(), 0, WINSTA_ALL_ACCESS, null());
        assert!(!station.is_null(), "no other window station");
        assert_ne!(SetProcessWindowStation(station), 0);
    }

    let (_open, done) = mpsc::channel();
    let holder = hold_clipboard(done, Duration::from_millis(100));
    let text = gpui::read_clipboard_text(Duration::from_secs(20));
    assert!(text.is_ok(), "it did not wait");
    holder.join().unwrap();

    let (close, done) = mpsc::channel();
    let holder = hold_clipboard(done, Duration::from_secs(20));
    let start = Instant::now();
    let text = gpui::read_clipboard_text(Duration::from_millis(50));
    assert!(text.is_err(), "it read a clipboard that was in use");
    assert!(start.elapsed() < Duration::from_secs(10), "it went on");
    close.send(()).unwrap();
    holder.join().unwrap();
}
