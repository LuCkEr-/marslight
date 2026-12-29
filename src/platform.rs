//! What differs between Windows, X11 and Wayland: capturing the pointer and the
//! keyboard, keeping the computer awake, starting without a console and the end
//! of the process.

use crate::input::InputEvent;

mod console;
#[cfg(target_os = "linux")]
mod exit;
#[cfg(feature = "native-core")]
mod keep_awake;
#[cfg(target_os = "windows")]
pub use console::detach_private_console;
pub use console::started_from_shortcut;
#[cfg(target_os = "linux")]
pub use exit::exit_at_once;
#[cfg(feature = "native-core")]
pub use keep_awake::KeepAwakeGuard;

#[cfg(feature = "native-core")]
mod capture_area;

#[cfg(feature = "native-core")]
mod click_order;

#[cfg(feature = "native-core")]
mod device_motion;
#[cfg(feature = "native-core")]
pub use device_motion::WholeUnits;

#[cfg(all(target_os = "windows", feature = "native-core"))]
mod windows_keyboard;
#[cfg(all(target_os = "windows", feature = "native-core"))]
mod windows_pointer;
#[cfg(all(target_os = "windows", feature = "native-core"))]
mod windows_raw_mouse;

#[cfg(all(target_os = "linux", feature = "native-core"))]
mod wayland;
#[cfg(all(target_os = "linux", feature = "native-core"))]
mod x11_pointer;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PointerCaptureError {
    #[error("pointer capture is unavailable on this desktop session")]
    Unavailable,
    #[cfg(target_os = "linux")]
    #[error("this desktop does not support global shortcut capture under Wayland")]
    WaylandUnavailable,
    #[cfg(target_os = "linux")]
    #[error("{0}")]
    Wayland(&'static str),
    #[error("pointer capture could not be initialized: {0}")]
    Initialization(String),
    #[error("The middle of the video is off screen. Move the window and try again.")]
    OutOfReach,
    #[error("The connection to the mouse was lost.")]
    ReaderStopped,
}

/// A key that the Windows hook took before any window could see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemKeyboardEvent {
    /// The position of the key, as in GPUI's `PhysicalKeyEvent`.
    pub code: u32,
    pub pressed: bool,
    /// When the key moved, on the clock of `GetMessageTime`.
    pub time: u32,
}

/// Owns whatever passes system-wide keyboard shortcuts to the host. It is
/// scoped to a stream, and dropping it gives the shortcuts back.
#[cfg(all(target_os = "windows", feature = "native-core"))]
pub struct SystemKeyboardCapture {
    receiver: std::sync::mpsc::Receiver<SystemKeyboardEvent>,
    /// Received, but newer than input that the window has yet to handle.
    next: std::cell::Cell<Option<SystemKeyboardEvent>>,
    /// Closed once another stream has the hook.
    ready: smol::channel::Receiver<()>,
}

#[cfg(all(target_os = "linux", feature = "native-core"))]
pub struct SystemKeyboardCapture(LinuxKeyboardCapture);

#[cfg(all(target_os = "linux", feature = "native-core"))]
enum LinuxKeyboardCapture {
    X11(X11KeyboardCapture),
    Wayland(wayland::KeyboardCapture),
}

/// Holds the active keyboard grab of the player window.
#[cfg(all(target_os = "linux", feature = "native-core"))]
struct X11KeyboardCapture {
    grab: std::cell::RefCell<Option<gpui::Subscription>>,
    started: std::time::Instant,
}

#[cfg(not(feature = "native-core"))]
pub struct SystemKeyboardCapture;

impl SystemKeyboardCapture {
    /// Call when a stream gets the keyboard, before it captures any shortcuts.
    /// Ends the capture of the stream that had it before, which may not know
    /// yet. Returns the modifiers that are still down from there and that this
    /// window has not seen. It does see them come up, or the next capture does.
    #[cfg(feature = "native-core")]
    pub fn take_over() -> Vec<crate::keymap::HostKey> {
        #[cfg(target_os = "windows")]
        {
            windows_keyboard::take_over()
        }
        #[cfg(not(target_os = "windows"))]
        Vec::new()
    }

    /// Call only for a focused remote stream with shortcut forwarding enabled.
    pub fn start_for_window(
        _window: &gpui::Window,
        _cx: &mut gpui::App,
    ) -> Result<Self, PointerCaptureError> {
        #[cfg(all(target_os = "windows", feature = "native-core"))]
        {
            windows_keyboard::start(foreground_owner()? as usize)
        }

        #[cfg(all(target_os = "linux", feature = "native-core"))]
        {
            let capture = Self(if _cx.compositor_name() == "Wayland" {
                LinuxKeyboardCapture::Wayland(wayland::KeyboardCapture::start(_window, _cx)?)
            } else {
                LinuxKeyboardCapture::X11(X11KeyboardCapture {
                    grab: Default::default(),
                    started: std::time::Instant::now(),
                })
            });
            capture.poll(_window)?;
            Ok(capture)
        }

        #[cfg(not(feature = "native-core"))]
        Err(PointerCaptureError::Unavailable)
    }

    /// Call while the player is drawn. Fails once the desktop has refused or
    /// ended the capture.
    pub fn poll(&self, _window: &gpui::Window) -> Result<(), PointerCaptureError> {
        #[cfg(all(target_os = "linux", feature = "native-core"))]
        match &self.0 {
            LinuxKeyboardCapture::X11(capture) => capture.poll(|| _window.grab_keyboard())?,
            LinuxKeyboardCapture::Wayland(capture) => capture.poll(_window)?,
        }
        Ok(())
    }

    /// Wakes when [`Self::next_key`] has something to offer. Only the Windows
    /// hook takes keys away from the window. Elsewhere they arrive as usual.
    #[cfg(feature = "native-core")]
    pub fn key_notifications(&self) -> Option<smol::channel::Receiver<()>> {
        #[cfg(target_os = "windows")]
        {
            Some(self.ready.clone())
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }

    /// Gives the shortcuts back while the stream goes on. Returns the captured
    /// keys that nobody asked for yet. The window never saw them, so it cannot
    /// notice their releases on its own.
    pub fn finish(self) -> Vec<SystemKeyboardEvent> {
        #[cfg(all(target_os = "windows", feature = "native-core"))]
        {
            // The hook can still take a key until then.
            windows_keyboard::stop(&self);
            self.next
                .take()
                .into_iter()
                .chain(self.receiver.try_iter())
                .collect()
        }
        #[cfg(not(all(target_os = "windows", feature = "native-core")))]
        Vec::new()
    }

    /// Takes the next captured key in the order the keys were pressed. Call
    /// with `handling_input` before the window handles a key or a click. Then
    /// only keys from before that input are returned. Otherwise nothing is
    /// returned while such input still waits, because it may be older.
    pub fn next_key(&self, _handling_input: bool) -> Option<SystemKeyboardEvent> {
        #[cfg(all(target_os = "windows", feature = "native-core"))]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetInputState, GetMessageTime};

            let event = self.next.take().or_else(|| self.receiver.try_recv().ok())?;
            // SAFETY: both only read the state of this thread's message queue.
            let (message_time, input_waits) =
                unsafe { (GetMessageTime() as u32, GetInputState() != 0) };
            let due = if _handling_input {
                !click_order::is_later(event.time, message_time)
            } else {
                !input_waits
            };
            if due {
                return Some(event);
            }
            self.next.set(Some(event));
        }
        None
    }
}

#[cfg(all(target_os = "linux", feature = "native-core"))]
impl X11KeyboardCapture {
    /// A window switcher can still hold the keyboard when it hands over the
    /// focus. Keep trying for a moment before reporting the refusal.
    fn poll<E: std::fmt::Display>(
        &self,
        grab: impl FnOnce() -> Result<gpui::Subscription, E>,
    ) -> Result<(), PointerCaptureError> {
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(1);

        let mut held = self.grab.borrow_mut();
        if held.is_some() {
            return Ok(());
        }
        match grab() {
            Ok(grab) => *held = Some(grab),
            Err(error) if self.started.elapsed() > PATIENCE => {
                return Err(PointerCaptureError::Initialization(error.to_string()));
            }
            Err(_) => {}
        }
        Ok(())
    }
}

#[cfg(all(target_os = "windows", feature = "native-core"))]
impl Drop for SystemKeyboardCapture {
    fn drop(&mut self) {
        windows_keyboard::stop(self);
    }
}

/// Where a relative capture sends motion and buttons. Called on the thread that
/// reads the device, so it must not block.
pub type InputSink = Box<dyn FnMut(InputEvent) + Send>;

/// Keeps the pointer on the video, and in relative mode reads the mouse behind
/// it. Released on drop, also when the stream or application ends unexpectedly.
pub struct PointerCapture {
    #[cfg(all(target_os = "windows", feature = "native-core"))]
    backend: windows_pointer::Capture,
    #[cfg(all(target_os = "linux", feature = "native-core"))]
    backend: LinuxPointerCapture,
}

#[cfg(all(target_os = "linux", feature = "native-core"))]
enum LinuxPointerCapture {
    X11(Box<x11_pointer::Capture>),
    Wayland(wayland::Capture),
}

#[cfg(feature = "native-core")]
impl PointerCapture {
    /// Confine the pointer to the video region, in GPUI's logical client
    /// coordinates. Unless `absolute`, also hide it and pass its motion and
    /// buttons to `send` without going through the window.
    pub fn capture_for_window(
        window: &gpui::Window,
        _cx: &mut gpui::App,
        absolute: bool,
        region: Option<gpui::Bounds<gpui::Pixels>>,
        send: InputSink,
    ) -> Result<Self, PointerCaptureError> {
        #[cfg(target_os = "windows")]
        let backend = windows_pointer::Capture::start(window, absolute, region, send)?;
        // Use the actual window backend. A Wayland desktop often also exports
        // DISPLAY, but Xwayland cannot constrain a native Wayland surface.
        #[cfg(target_os = "linux")]
        let backend = match _cx.compositor_name() {
            "Wayland" => {
                LinuxPointerCapture::Wayland(wayland::Capture::start(window, _cx, absolute, send)?)
            }
            "X11" => LinuxPointerCapture::X11(Box::new(x11_pointer::Capture::start(
                window, absolute, region, send,
            )?)),
            _ => return Err(PointerCaptureError::Unavailable),
        };
        Ok(Self { backend })
    }

    /// Follow the video as it moves, and find out whether the desktop ended
    /// the capture.
    pub fn poll(
        &mut self,
        window: &gpui::Window,
        region: Option<gpui::Bounds<gpui::Pixels>>,
    ) -> Result<(), PointerCaptureError> {
        #[cfg(target_os = "windows")]
        return self.backend.poll(window, region);
        #[cfg(target_os = "linux")]
        match &mut self.backend {
            LinuxPointerCapture::X11(capture) => capture.poll(window, region),
            LinuxPointerCapture::Wayland(capture) => capture.poll(window),
        }
    }

    /// True while `poll` has something to do that no frame may be coming for.
    pub fn needs_poll(&self) -> bool {
        #[cfg(target_os = "windows")]
        return self.backend.is_broken();
        #[cfg(target_os = "linux")]
        match &self.backend {
            LinuxPointerCapture::X11(capture) => capture.is_broken(),
            LinuxPointerCapture::Wayland(capture) => capture.needs_poll(),
        }
    }

    /// The compositor has not granted the capture yet.
    pub fn is_pending(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let LinuxPointerCapture::Wayland(capture) = &self.backend {
            return capture.is_pending();
        }
        false
    }

    /// True while motion and buttons go straight to the sink. The window still
    /// receives its own copy, which must not be sent a second time.
    pub fn reads_device(&self) -> bool {
        #[cfg(target_os = "windows")]
        return self.backend.reads_device();
        #[cfg(target_os = "linux")]
        match &self.backend {
            LinuxPointerCapture::X11(capture) => capture.reads_device(),
            LinuxPointerCapture::Wayland(capture) => capture.locked(),
        }
    }

    /// Only a relative capture sends clicks past the window.
    fn click_order(&self) -> Option<&click_order::ClickOrder> {
        #[cfg(target_os = "windows")]
        return self.backend.click_order();
        #[cfg(target_os = "linux")]
        match &self.backend {
            LinuxPointerCapture::X11(capture) => capture.click_order(),
            LinuxPointerCapture::Wayland(capture) => capture.click_order(),
        }
    }

    /// Call after the window has passed on a key edge or a wheel step, with its
    /// time from [`input_time`] or [`SystemKeyboardEvent`]. Clicks that came
    /// after it wait for this.
    pub fn step_handled(&self, time: u32) {
        if let Some(order) = self.click_order() {
            order.step_handled(time);
        }
    }

    /// Call when the window gets its own copy of a click.
    pub fn click_handled(&self, time: u32) {
        if let Some(order) = self.click_order() {
            order.click_handled(time);
        }
    }

    /// Call now and then. A click must not wait forever for a key that never
    /// reaches the window.
    pub fn send_overdue_clicks(&self) {
        if let Some(order) = self.click_order() {
            order.send_overdue();
        }
    }
}

/// Whether a key was down when the message happened that this thread handles.
#[cfg(all(target_os = "windows", feature = "native-core"))]
pub fn key_is_down(virtual_key: u8) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState;

    // SAFETY: only reads the key state of this thread.
    unsafe { GetKeyState(virtual_key.into()) < 0 }
}

/// When the input that the window is handling happened. Every part of a
/// capture uses this clock.
#[cfg(feature = "native-core")]
pub fn input_time() -> u32 {
    #[cfg(target_os = "windows")]
    {
        // SAFETY: only reads the state of this thread's message queue.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetMessageTime() as u32 }
    }
    #[cfg(target_os = "linux")]
    gpui::input_time()
}

#[cfg(not(feature = "native-core"))]
impl PointerCapture {
    pub fn capture() -> Result<Self, PointerCaptureError> {
        Err(PointerCaptureError::Unavailable)
    }
}

#[cfg(all(target_os = "windows", feature = "native-core"))]
fn foreground_owner() -> Result<windows_sys::Win32::Foundation::HWND, PointerCaptureError> {
    match windows_keyboard::front() {
        windows_keyboard::Front::Window(window) => Ok(window as _),
        _ => Err(PointerCaptureError::Initialization(
            "Marslight must be the foreground application".into(),
        )),
    }
}

#[cfg(all(test, not(feature = "native-core")))]
mod tests {
    use super::{PointerCapture, PointerCaptureError};

    #[test]
    fn pointer_capture_requires_native_core() {
        assert!(matches!(
            PointerCapture::capture(),
            Err(PointerCaptureError::Unavailable)
        ));
    }
}

#[cfg(all(test, target_os = "linux", feature = "native-core"))]
mod x11_shortcut_tests {
    use super::{PointerCaptureError, X11KeyboardCapture};
    use std::{
        cell::Cell,
        rc::Rc,
        time::{Duration, Instant},
    };

    fn capture(age: Duration) -> X11KeyboardCapture {
        X11KeyboardCapture {
            grab: Default::default(),
            started: Instant::now().checked_sub(age).unwrap(),
        }
    }

    #[test]
    fn a_window_switcher_can_let_go_of_the_keyboard_late() {
        let released = Rc::new(Cell::new(false));
        let capture = capture(Duration::ZERO);
        assert_eq!(capture.poll(|| Err("AlreadyGrabbed")), Ok(()));
        let grab = {
            let released = released.clone();
            gpui::Subscription::new(move || released.set(true))
        };
        assert_eq!(capture.poll(|| Ok::<_, &str>(grab)), Ok(()));
        assert_eq!(capture.poll::<&str>(|| panic!("grabbed twice")), Ok(()));
        assert!(!released.get());
        drop(capture);
        assert!(released.get());
    }

    #[test]
    fn a_keyboard_that_stays_taken_is_reported() {
        let error = capture(Duration::from_secs(5)).poll(|| Err("AlreadyGrabbed"));
        assert_eq!(
            error,
            Err(PointerCaptureError::Initialization("AlreadyGrabbed".into()))
        );
    }
}
