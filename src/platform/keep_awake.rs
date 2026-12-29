//! Keeps this computer and its display awake while a stream runs. Someone who
//! plays with a controller or watches a film touches neither mouse nor keyboard.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// Lives as long as the stream. Several can overlap, and each one ends only its
/// own request.
pub struct KeepAwakeGuard {
    #[cfg(target_os = "windows")]
    system: windows::Request,
    #[cfg(target_os = "linux")]
    system: linux::Request,
    /// Wayland leaves the display to the compositor, which wants to know the
    /// window. Under X11 there is none.
    #[cfg(target_os = "linux")]
    compositor: Option<Result<super::wayland::IdleInhibitor, super::PointerCaptureError>>,
    settled: bool,
}

impl KeepAwakeGuard {
    pub fn start_for_window(_window: &gpui::Window, _cx: &mut gpui::App) -> Self {
        Self {
            #[cfg(target_os = "windows")]
            system: windows::Request::start(),
            #[cfg(target_os = "linux")]
            system: linux::Request::start(linux::Ways::of_this_desktop(
                _cx.compositor_name() == "X11",
            )),
            #[cfg(target_os = "linux")]
            compositor: (_cx.compositor_name() == "Wayland")
                .then(|| super::wayland::IdleInhibitor::start(_window, _cx)),
            settled: false,
        }
    }

    /// Call while the player is drawn. Tells once why the display may go dark
    /// after all.
    pub fn poll(&mut self, _window: &gpui::Window) -> Option<String> {
        if self.settled {
            return None;
        }
        #[cfg(target_os = "linux")]
        if let Some(Ok(inhibitor)) = &mut self.compositor {
            match inhibitor.poll(_window) {
                Ok(active) => {
                    self.settled = active;
                    return None;
                }
                Err(error) => self.compositor = Some(Err(error)),
            }
        }
        let refusal = self.system.answer()?.err();
        self.settled = true;
        #[cfg(target_os = "linux")]
        if let (Some(refusal), Some(Err(error))) = (&refusal, &self.compositor) {
            return Some(format!("{refusal} {error}"));
        }
        refusal
    }
}
