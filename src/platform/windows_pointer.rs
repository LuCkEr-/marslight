use super::{
    InputSink, PointerCaptureError as Error,
    capture_area::{CaptureArea, capture_area},
    click_order::ClickOrder,
    device_motion::DeviceMouse,
    foreground_owner,
    windows_raw_mouse::RawMouse,
};
use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::{
        ClipCursor, GetClientRect, GetClipCursor, GetCursorPos, GetForegroundWindow,
        GetSystemMetrics, SM_REMOTESESSION, SetCursorPos, ShowCursor,
    },
};

/// Keeps the pointer inside the picture until dropped. Drop on the UI thread
/// that created it, which balances the ShowCursor calls.
pub(super) struct Capture {
    owner: HWND,
    clip: Clip,
    relative: Option<Relative>,
}

struct Relative {
    // Declared first, so the reader stops before the pointer is put back.
    mouse: RawMouse,
    _pointer: HiddenPointer,
}

/// Hides the pointer, and shows it again where it was.
struct HiddenPointer {
    owner: HWND,
    position: Option<POINT>,
}

impl HiddenPointer {
    fn new(owner: HWND) -> Self {
        let mut position = POINT::default();
        // SAFETY: Win32 writes to a local point. ShowCursor is balanced in
        // Drop on the same thread.
        unsafe {
            let known = GetCursorPos(&mut position) != 0;
            ShowCursor(0);
            Self {
                owner,
                position: known.then_some(position),
            }
        }
    }
}

impl Drop for HiddenPointer {
    fn drop(&mut self) {
        // SAFETY: neither call takes memory. The pointer belongs to another
        // application as soon as this window is in the background.
        unsafe {
            ShowCursor(1);
            if let Some(position) = self.position
                && GetForegroundWindow() == self.owner
            {
                SetCursorPos(position.x, position.y);
            }
        }
    }
}

/// The system-wide pointer confinement.
struct Clip {
    area: CaptureArea,
    parked: bool,
    applied: [i32; 4],
}

impl Clip {
    fn new(area: CaptureArea, parked: bool) -> Result<Self, Error> {
        Ok(Self {
            area,
            parked,
            applied: confine(area, parked)?,
        })
    }

    // Windows drops the clip on its own, for example for a UAC prompt.
    fn follow(&mut self, area: CaptureArea) -> Result<(), Error> {
        if area != self.area || current_clip() != Some(self.applied) {
            self.applied = confine(area, self.parked)?;
            self.area = area;
        }
        Ok(())
    }
}

fn confine(area: CaptureArea, parked: bool) -> Result<[i32; 4], Error> {
    let wanted = if parked { area.parked() } else { area };
    let [left, top, right, bottom] = wanted.clip;
    let bounds = RECT {
        left,
        top,
        right,
        bottom,
    };
    // SAFETY: Win32 copies the rectangle.
    if unsafe { ClipCursor(&bounds) } == 0 {
        return Err(Error::Initialization(
            "Windows refused to confine the pointer".into(),
        ));
    }
    current_clip()
        .filter(|clip| wanted.accepts_clip(*clip))
        .ok_or_else(|| {
            // SAFETY: a null rectangle undoes the request above.
            unsafe { ClipCursor(std::ptr::null()) };
            Error::OutOfReach
        })
}

impl Drop for Clip {
    fn drop(&mut self) {
        // Leave a successor's clip untouched.
        if current_clip() == Some(self.applied) {
            // SAFETY: a null rectangle removes the constraint.
            unsafe { ClipCursor(std::ptr::null()) };
        }
    }
}

fn current_clip() -> Option<[i32; 4]> {
    let mut bounds = RECT::default();
    // SAFETY: Win32 writes to a local rectangle.
    (unsafe { GetClipCursor(&mut bounds) } != 0).then_some([
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
    ])
}

fn hwnd(window: &Window) -> Result<HWND, Error> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| Error::Unavailable)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(Error::Unavailable);
    };
    Ok(handle.hwnd.get() as HWND)
}

fn area(window: &Window, region: Option<Bounds<Pixels>>) -> Result<(HWND, CaptureArea), Error> {
    let owner = hwnd(window)?;
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: both Win32 calls write only to their respective local structures.
    if unsafe { GetClientRect(owner, &mut client) == 0 || ClientToScreen(owner, &mut origin) == 0 }
    {
        return Err(Error::Unavailable);
    }
    let area = capture_area(
        (origin.x, origin.y),
        (client.right, client.bottom),
        window.scale_factor(),
        region,
    )
    .ok_or(Error::OutOfReach)?;
    Ok((owner, area))
}

impl Capture {
    pub(super) fn start(
        window: &Window,
        absolute: bool,
        region: Option<Bounds<Pixels>>,
        send: InputSink,
    ) -> Result<Self, Error> {
        let (owner, area) = area(window, region)?;
        if owner != foreground_owner()? {
            return Err(Error::Unavailable);
        }
        if absolute {
            return Ok(Self {
                owner,
                clip: Clip::new(area, false)?,
                relative: None,
            });
        }
        // A remote desktop client draws the pointer of this session under the
        // user's own hand and reports positions. Let it roam the picture, or
        // its positions would barely change.
        // SAFETY: no pointers and no preconditions.
        let parked = unsafe { GetSystemMetrics(SM_REMOTESESSION) } == 0;
        // Each step undoes itself when a later one fails.
        let pointer = HiddenPointer::new(owner);
        let clip = Clip::new(area, parked)?;
        let mouse = RawMouse::start(owner, DeviceMouse::new(send))?;
        Ok(Self {
            owner,
            clip,
            relative: Some(Relative {
                mouse,
                _pointer: pointer,
            }),
        })
    }

    pub(super) fn reads_device(&self) -> bool {
        self.relative.is_some()
    }

    pub(super) fn click_order(&self) -> Option<&ClickOrder> {
        self.relative
            .as_ref()
            .map(|relative| relative.mouse.click_order())
    }

    pub(super) fn is_broken(&self) -> bool {
        self.relative
            .as_ref()
            .is_some_and(|relative| !relative.mouse.is_running())
    }

    /// Follow the picture as the window moves, resizes or changes monitor.
    pub(super) fn poll(
        &mut self,
        window: &Window,
        region: Option<Bounds<Pixels>>,
    ) -> Result<(), Error> {
        let (owner, area) = area(window, region)?;
        // SAFETY: no arguments and no preconditions.
        if owner != self.owner || unsafe { GetForegroundWindow() } != owner {
            return Err(Error::Unavailable);
        }
        if self.is_broken() {
            return Err(Error::ReaderStopped);
        }
        self.clip.follow(area)
    }
}
