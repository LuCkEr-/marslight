//! A private event queue on GPUI's Wayland connection. Only GPUI reads
//! the display socket. We never replace its surface or pointer listeners.

use super::{
    InputSink, PointerCaptureError as Error, click_order::ClickOrder, device_motion::DeviceMouse,
};
use crate::input::{ButtonAction, MouseButton};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_callback, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::wp::{
    idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1 as idle,
    },
    keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor,
    },
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1 as confined, zwp_locked_pointer_v1 as locked,
        zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
    },
    relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        zwp_relative_pointer_v1 as relative,
    },
};

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Pending,
    Active,
    Released,
}

/// Nothing reaches the stream before the compositor confirms the lock, or
/// after it takes the lock away.
#[derive(Default)]
struct Motion {
    phase: Phase,
    /// Only for a relative capture. GPUI reports absolute positions itself.
    mouse: Option<DeviceMouse>,
}

impl Motion {
    fn activate(&mut self) {
        if self.phase == Phase::Pending {
            self.phase = Phase::Active;
        }
    }

    fn release(&mut self) {
        self.phase = Phase::Released;
        self.mouse = None;
    }

    fn status(&self, elapsed: Duration) -> Result<(), Error> {
        match self.phase {
            Phase::Released => Err(Error::Wayland("The compositor released the pointer.")),
            Phase::Pending if elapsed >= Duration::from_secs(3) => Err(Error::Wayland(
                "Wayland did not grant capture. Move the pointer over the video and retry.",
            )),
            _ => Ok(()),
        }
    }

    /// The mouse, while its events belong to the stream.
    fn active(&mut self) -> Option<&mut DeviceMouse> {
        self.mouse.as_mut().filter(|_| self.phase == Phase::Active)
    }
}

/// Button codes from linux/input-event-codes.h.
fn mouse_button(code: u32) -> Option<MouseButton> {
    match code {
        0x110 => Some(MouseButton::Left),
        0x111 => Some(MouseButton::Right),
        0x112 => Some(MouseButton::Middle),
        // Side and back, extra and forward.
        0x113 | 0x116 => Some(MouseButton::X1),
        0x114 | 0x115 => Some(MouseButton::X2),
        _ => None,
    }
}

#[derive(Default)]
struct Globals {
    seats: Vec<u32>,
    constraints: Option<u32>,
    relative: Option<u32>,
    shortcuts: Option<u32>,
    idle: Option<u32>,
}

impl Globals {
    fn add(&mut self, name: u32, interface: &str, version: u32) {
        match interface {
            // GPUI 0.2 binds the last seat advertised, with v5 as its minimum.
            "wl_seat" if version >= 5 => self.seats.push(name),
            "zwp_pointer_constraints_v1" => self.constraints = Some(name),
            "zwp_relative_pointer_manager_v1" => self.relative = Some(name),
            "zwp_keyboard_shortcuts_inhibit_manager_v1" => self.shortcuts = Some(name),
            "zwp_idle_inhibit_manager_v1" => self.idle = Some(name),
            _ => {}
        }
    }

    fn remove(&mut self, name: u32) {
        self.seats.retain(|seat| *seat != name);
        if self.constraints == Some(name) {
            self.constraints = None;
        }
        if self.relative == Some(name) {
            self.relative = None;
        }
        if self.shortcuts == Some(name) {
            self.shortcuts = None;
        }
        if self.idle == Some(name) {
            self.idle = None;
        }
    }

    fn seat(&self) -> Result<u32, Error> {
        self.seats
            .last()
            .copied()
            .ok_or(Error::Wayland("No Wayland seat is available."))
    }

    fn keyboard_requirements(&self) -> Result<(u32, u32), Error> {
        Ok((
            self.seat()?,
            self.shortcuts.ok_or(Error::WaylandUnavailable)?,
        ))
    }

    fn requirements(&self, absolute: bool) -> Result<(u32, u32, Option<u32>), Error> {
        let seat = self.seat()?;
        let constraints = self.constraints.ok_or(Error::Wayland(
            "This compositor does not support pointer constraints. Use the unlocked pointer.",
        ))?;
        let relative = if absolute {
            None
        } else {
            Some(self.relative.ok_or(Error::Wayland(
                "This compositor does not support relative motion. Try absolute mouse mode.",
            ))?)
        };
        Ok((seat, constraints, relative))
    }
}

// Never store a borrowed surface in the hub. Its lifetime can be much
// shorter than the display's, e.g. when closing a single GPUI window.
fn surface_for_request(
    window: &impl HasWindowHandle,
    registry: &wl_registry::WlRegistry,
) -> Result<wl_surface::WlSurface, Error> {
    let handle = window.window_handle().map_err(|_| Error::Unavailable)?;
    let RawWindowHandle::Wayland(handle) = handle.as_raw() else {
        return Err(Error::Unavailable);
    };
    // SAFETY: the raw surface is valid for this window borrow. All callers
    // use the proxy synchronously without taking over or destroying it.
    let id = unsafe {
        ObjectId::from_ptr(
            wl_surface::WlSurface::interface(),
            handle.surface.as_ptr().cast(),
        )
    }
    .map_err(|_| Error::Unavailable)?;
    let connection =
        Connection::from_backend(registry.backend().upgrade().ok_or(Error::Unavailable)?);
    wl_surface::WlSurface::from_id(&connection, id).map_err(|_| Error::Unavailable)
}

fn keyboard_status(phase: &Phase, elapsed: Duration) -> Result<(), Error> {
    match phase {
        Phase::Released => Err(Error::Wayland(
            "The compositor restored local keyboard shortcuts.",
        )),
        Phase::Pending if elapsed >= Duration::from_secs(5) => Err(Error::Wayland(
            "The compositor did not grant shortcut forwarding. Keyboard input is still available.",
        )),
        _ => Ok(()),
    }
}

struct KeyboardRequest {
    started: Instant,
    sync: Option<wl_callback::WlCallback>,
    seat: Option<(u32, wl_seat::WlSeat)>,
    inhibitor: Option<inhibitor::ZwpKeyboardShortcutsInhibitorV1>,
    phase: Phase,
}

impl KeyboardRequest {
    fn advance(
        &mut self,
        window: &impl HasWindowHandle,
        globals: &Globals,
        registry: &wl_registry::WlRegistry,
        queue: &QueueHandle<Client>,
    ) -> Result<(), Error> {
        keyboard_status(&self.phase, self.started.elapsed())?;
        if self.sync.is_some() {
            return Ok(());
        }
        let (seat_name, manager_name) = globals.keyboard_requirements()?;
        if let Some((name, _)) = &self.seat {
            return if *name == seat_name {
                Ok(())
            } else {
                Err(Error::Unavailable)
            };
        }
        let surface = surface_for_request(window, registry)?;
        let seat = registry.bind(seat_name, 5, queue, ());
        let manager: ZwpKeyboardShortcutsInhibitManagerV1 =
            registry.bind(manager_name, 1, queue, ());
        self.inhibitor = Some(manager.inhibit_shortcuts(&surface, &seat, queue, ()));
        manager.destroy();
        self.seat = Some((seat_name, seat));
        Ok(())
    }
}

impl Drop for KeyboardRequest {
    fn drop(&mut self) {
        if let Some(inhibitor) = self.inhibitor.take() {
            inhibitor.destroy();
        }
        if let Some((_, seat)) = self.seat.take() {
            seat.release();
        }
    }
}

struct Request {
    started: Instant,
    sync: Option<wl_callback::WlCallback>,
    seat: Option<(u32, wl_seat::WlSeat)>,
    pointer_present: Option<bool>,
    pointer: Option<wl_pointer::WlPointer>,
    /// Tells a relative capture when keys move. The window sends them.
    keyboard: Option<wl_keyboard::WlKeyboard>,
    lock: Option<locked::ZwpLockedPointerV1>,
    confine: Option<confined::ZwpConfinedPointerV1>,
    relative: Option<relative::ZwpRelativePointerV1>,
    motion: Motion,
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            lock.destroy();
        }
        if let Some(confine) = self.confine.take() {
            confine.destroy();
        }
        if let Some(relative) = self.relative.take() {
            relative.destroy();
        }
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        if let Some((_, seat)) = self.seat.take() {
            seat.release();
        }
    }
}

impl Request {
    fn advance(
        &mut self,
        window: &impl HasWindowHandle,
        globals: &Globals,
        registry: &wl_registry::WlRegistry,
        queue: &QueueHandle<Client>,
    ) -> Result<(), Error> {
        self.motion.status(self.started.elapsed())?;
        if self.sync.is_some() {
            return Ok(());
        }
        let (seat_name, constraints_name, relative_name) =
            globals.requirements(self.motion.mouse.is_none())?;
        let Some((name, seat)) = &self.seat else {
            self.seat = Some((seat_name, registry.bind(seat_name, 5, queue, ())));
            return Ok(());
        };
        if *name != seat_name || self.pointer_present == Some(false) {
            return Err(Error::Wayland("The Wayland seat has no available pointer."));
        }
        if self.pointer_present.is_none() || self.pointer.is_some() {
            return Ok(());
        }

        let surface = surface_for_request(window, registry)?;
        let pointer = seat.get_pointer(queue, ());
        let constraints: ZwpPointerConstraintsV1 = registry.bind(constraints_name, 1, queue, ());
        if let Some(manager_name) = relative_name {
            let manager: ZwpRelativePointerManagerV1 = registry.bind(manager_name, 1, queue, ());
            self.relative = Some(manager.get_relative_pointer(&pointer, queue, ()));
            manager.destroy();
            self.lock = Some(constraints.lock_pointer(
                &surface,
                &pointer,
                None,
                Lifetime::Oneshot,
                queue,
                (),
            ));
        } else {
            self.confine = Some(constraints.confine_pointer(
                &surface,
                &pointer,
                None,
                Lifetime::Oneshot,
                queue,
                (),
            ));
        }
        constraints.destroy();
        self.pointer = Some(pointer);
        Ok(())
    }
}

#[derive(Default)]
struct Client {
    globals: Globals,
    /// Set until the compositor has listed all it offers.
    listing: Option<wl_callback::WlCallback>,
    active: Option<Request>,
    keyboard: Option<KeyboardRequest>,
}

struct Hub {
    display: usize,
    queue: EventQueue<Client>,
    registry: wl_registry::WlRegistry,
    client: Client,
}

impl Hub {
    fn new(conn: Connection) -> Self {
        let queue = conn.new_event_queue::<Client>();
        let registry = conn.display().get_registry(&queue.handle(), ());
        let listing = conn.display().sync(&queue.handle(), ());
        Self {
            display: conn.backend().display_ptr() as usize,
            queue,
            registry,
            client: Client {
                listing: Some(listing),
                ..Client::default()
            },
        }
    }

    fn sync(&self) -> Result<wl_callback::WlCallback, Error> {
        let connection = Connection::from_backend(
            self.registry
                .backend()
                .upgrade()
                .ok_or(Error::Unavailable)?,
        );
        // A non-blocking sync barrier accounts for both initial globals
        // and any seat changes since the previous capture.
        let sync = connection.display().sync(&self.queue.handle(), ());
        self.flush()?;
        Ok(sync)
    }

    fn request_keyboard(&mut self) -> Result<(), Error> {
        if self.client.keyboard.is_some() {
            return Err(Error::Unavailable);
        }
        self.client.keyboard = Some(KeyboardRequest {
            started: Instant::now(),
            sync: Some(self.sync()?),
            seat: None,
            inhibitor: None,
            phase: Phase::Pending,
        });
        Ok(())
    }

    /// Without a mouse the pointer is confined, but stays an ordinary pointer.
    fn request(&mut self, mouse: Option<DeviceMouse>) -> Result<(), Error> {
        if self.client.active.is_some() {
            return Err(Error::Unavailable);
        }
        self.client.active = Some(Request {
            started: Instant::now(),
            sync: Some(self.sync()?),
            seat: None,
            pointer_present: None,
            pointer: None,
            keyboard: None,
            lock: None,
            confine: None,
            relative: None,
            motion: Motion {
                phase: Phase::Pending,
                mouse,
            },
        });
        Ok(())
    }

    fn flush(&self) -> Result<(), Error> {
        match self.queue.flush() {
            Ok(()) => Ok(()),
            Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            Err(err) => Err(Error::Initialization(err.to_string())),
        }
    }

    fn release(&mut self) {
        self.client.active.take();
        let _ = self.flush();
    }

    /// Hand events that were already read to their owners. Never reads the
    /// socket or waits for the compositor.
    fn dispatch(&mut self) -> Result<(), Error> {
        self.queue
            .dispatch_pending(&mut self.client)
            .map(drop)
            .map_err(|err| Error::Initialization(err.to_string()))
    }

    fn release_keyboard(&mut self) {
        self.client.keyboard.take();
        let _ = self.flush();
    }

    fn poll_keyboard(&mut self, window: &impl HasWindowHandle) -> Result<(), Error> {
        self.dispatch()?;
        self.client
            .keyboard
            .as_mut()
            .ok_or(Error::Unavailable)?
            .advance(
                window,
                &self.client.globals,
                &self.registry,
                &self.queue.handle(),
            )?;
        self.flush()
    }

    /// Returns nothing while it is unknown whether the compositor can do this.
    fn inhibit_idle(
        &mut self,
        window: &impl HasWindowHandle,
    ) -> Result<Option<idle::ZwpIdleInhibitorV1>, Error> {
        self.dispatch()?;
        if self.client.listing.is_some() {
            return Ok(None);
        }
        let manager_name = self.client.globals.idle.ok_or(Error::Wayland(
            "This compositor does not let a window keep the display on.",
        ))?;
        let surface = surface_for_request(window, &self.registry)?;
        let queue = self.queue.handle();
        let manager: ZwpIdleInhibitManagerV1 = self.registry.bind(manager_name, 1, &queue, ());
        let inhibitor = manager.create_inhibitor(&surface, &queue, ());
        manager.destroy();
        self.flush()?;
        Ok(Some(inhibitor))
    }

    fn poll(&mut self, window: &impl HasWindowHandle) -> Result<(), Error> {
        self.dispatch()?;
        self.client
            .active
            .as_mut()
            .ok_or(Error::Unavailable)?
            .advance(
                window,
                &self.client.globals,
                &self.registry,
                &self.queue.handle(),
            )?;
        self.flush()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.release_keyboard();
        self.release();
    }
}

// wl_registry has no destructor request. Reuse it across toggles and streams.
struct AppHub(Rc<RefCell<Hub>>);
impl gpui::Global for AppHub {}

fn app_hub(window: &gpui::Window, cx: &mut gpui::App) -> Result<Rc<RefCell<Hub>>, Error> {
    let handle = window.display_handle().map_err(|_| Error::Unavailable)?;
    let RawDisplayHandle::Wayland(handle) = handle.as_raw() else {
        return Err(Error::Unavailable);
    };
    let display = handle.display.as_ptr();
    if !cx.has_global::<AppHub>() {
        // SAFETY: GPUI 0.2's WaylandClient owns the display connection
        // through its Clipboard for the life of the platform. GPUI runs
        // on_app_quit synchronously before destroying the windows or
        // platform. The only strong owner is this private GPUI global.
        // Capture handles are Weak and no backend clone crosses threads.
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let conn = Connection::from_backend(backend);
        let hub = Rc::new(RefCell::new(Hub::new(conn)));
        // GPUI just read the socket for both queues. Motion leaves now, and
        // before any event of the window that arrived with it.
        let guest = Rc::downgrade(&hub);
        gpui::set_before_wayland_dispatch(move || {
            if let Some(hub) = guest.upgrade()
                && let Ok(mut hub) = hub.try_borrow_mut()
            {
                // `poll` reports a broken queue.
                let _ = hub.dispatch();
            }
        });
        cx.set_global(AppHub(hub));
        cx.on_app_quit(|cx| {
            if cx.has_global::<AppHub>() {
                cx.remove_global::<AppHub>();
            }
            std::future::ready(())
        })
        .detach();
    }
    let owner = &cx.global::<AppHub>().0;
    if owner.borrow().display != display as usize {
        return Err(Error::Unavailable);
    }
    Ok(Rc::clone(owner))
}

pub(super) struct KeyboardCapture {
    owner: Weak<RefCell<Hub>>,
    window: gpui::AnyWindowHandle,
}

impl KeyboardCapture {
    pub(super) fn start(window: &gpui::Window, cx: &mut gpui::App) -> Result<Self, Error> {
        let owner = app_hub(window, cx)?;
        owner.borrow_mut().request_keyboard()?;
        Ok(Self {
            owner: Rc::downgrade(&owner),
            window: window.window_handle(),
        })
    }

    pub(super) fn poll(&self, window: &gpui::Window) -> Result<(), Error> {
        if self.window != window.window_handle() {
            return Err(Error::Unavailable);
        }
        self.owner
            .upgrade()
            .ok_or(Error::Unavailable)?
            .borrow_mut()
            .poll_keyboard(window)
    }
}

impl Drop for KeyboardCapture {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.upgrade() {
            owner.borrow_mut().release_keyboard();
        }
    }
}

pub(super) struct Capture {
    owner: Weak<RefCell<Hub>>,
    window: gpui::AnyWindowHandle,
    order: Option<ClickOrder>,
}

impl Capture {
    pub(super) fn start(
        window: &gpui::Window,
        cx: &mut gpui::App,
        absolute: bool,
        send: InputSink,
    ) -> Result<Self, Error> {
        let owner = app_hub(window, cx)?;
        let mouse = (!absolute).then(|| DeviceMouse::new(send));
        let order = mouse.as_ref().map(DeviceMouse::order);
        owner.borrow_mut().request(mouse)?;
        Ok(Self {
            owner: Rc::downgrade(&owner),
            window: window.window_handle(),
            order,
        })
    }

    pub(super) fn poll(&self, window: &gpui::Window) -> Result<(), Error> {
        if self.window != window.window_handle() {
            return Err(Error::Unavailable);
        }
        self.owner
            .upgrade()
            .ok_or(Error::Unavailable)?
            .borrow_mut()
            .poll(window)
    }

    fn with_request<T>(&self, f: impl FnOnce(&mut Request) -> T) -> Option<T> {
        let owner = self.owner.upgrade()?;
        let mut hub = owner.borrow_mut();
        hub.client.active.as_mut().map(f)
    }

    pub(super) fn is_pending(&self) -> bool {
        self.with_request(|r| r.motion.phase == Phase::Pending)
            .unwrap_or(false)
    }

    pub(super) fn locked(&self) -> bool {
        self.with_request(|r| r.motion.active().is_some())
            .unwrap_or(false)
    }

    pub(super) fn click_order(&self) -> Option<&ClickOrder> {
        self.order.as_ref()
    }

    /// A request advances and a release is noticed in `poll`, which needs a
    /// frame to run in.
    pub(super) fn needs_poll(&self) -> bool {
        let Some(owner) = self.owner.upgrade() else {
            return true;
        };
        let mut hub = owner.borrow_mut();
        // The graphics driver reads the same socket while it presents. Nothing
        // wakes the event loop for events of this queue that arrive that way.
        hub.dispatch().is_err()
            || hub
                .client
                .active
                .as_ref()
                .is_none_or(|request| request.motion.phase != Phase::Active)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.upgrade() {
            owner.borrow_mut().release();
        }
    }
}

/// Keeps the display on while the window can be seen on it. Each stream has its
/// own, also if several share a window.
pub(super) struct IdleInhibitor {
    owner: Weak<RefCell<Hub>>,
    inhibitor: Option<idle::ZwpIdleInhibitorV1>,
}

impl IdleInhibitor {
    pub(super) fn start(window: &gpui::Window, cx: &mut gpui::App) -> Result<Self, Error> {
        let owner = app_hub(window, cx)?;
        owner.borrow().flush()?;
        Ok(Self {
            owner: Rc::downgrade(&owner),
            inhibitor: None,
        })
    }

    /// Returns whether the compositor has the request.
    pub(super) fn poll(&mut self, window: &gpui::Window) -> Result<bool, Error> {
        if self.inhibitor.is_none() {
            let owner = self.owner.upgrade().ok_or(Error::Unavailable)?;
            self.inhibitor = owner.borrow_mut().inhibit_idle(window)?;
        }
        Ok(self.inhibitor.is_some())
    }
}

impl Drop for IdleInhibitor {
    fn drop(&mut self) {
        // After the hub is gone, so is the connection to the compositor.
        if let Some(owner) = self.owner.upgrade()
            && let Some(inhibitor) = self.inhibitor.take()
        {
            inhibitor.destroy();
            let _ = owner.borrow().flush();
        }
    }
}

// GPUI retains its own wl_pointer and keeps routing scroll, absolute positions
// and cursor changes. This second pointer requests the seat constraint, and
// reports buttons in one queue with the unaccelerated motion.
impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(active) = &mut state.active
            && active.pointer.as_ref() == Some(pointer)
            && let Some(mouse) = active.motion.active()
        {
            match event {
                wl_pointer::Event::Button {
                    button,
                    state: WEnum::Value(state),
                    ..
                } => {
                    if let Some(button) = mouse_button(button) {
                        let action = match state {
                            wl_pointer::ButtonState::Pressed => ButtonAction::Press,
                            _ => ButtonAction::Release,
                        };
                        mouse.button(button, action);
                    }
                }
                wl_pointer::Event::Axis { time, .. } => mouse.window_step(time),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        state: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(active) = &mut state.active
            && active.keyboard.as_ref() == Some(keyboard)
            && let Some(mouse) = active.motion.active()
            && let wl_keyboard::Event::Key { time, .. } = event
        {
            mouse.window_step(time);
        }
    }
}

delegate_noop!(Client: ignore ZwpPointerConstraintsV1);
delegate_noop!(Client: ignore ZwpRelativePointerManagerV1);
delegate_noop!(Client: ignore ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Client: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(Client: ignore idle::ZwpIdleInhibitorV1);

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                state.globals.add(name, &interface, version);
            }
            wl_registry::Event::GlobalRemove { name } => state.globals.remove(name),
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(
        state: &mut Self,
        callback: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.listing.as_ref() == Some(callback) {
            state.listing = None;
        }
        if let Some(active) = &mut state.active
            && active.sync.as_ref() == Some(callback)
        {
            active.sync = None;
        }
        if let Some(keyboard) = &mut state.keyboard
            && keyboard.sync.as_ref() == Some(callback)
        {
            keyboard.sync = None;
        }
    }
}

impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()> for Client {
    fn event(
        state: &mut Self,
        current: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        event: inhibitor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(keyboard) = &mut state.keyboard
            && keyboard.inhibitor.as_ref() == Some(current)
        {
            match event {
                inhibitor::Event::Active => keyboard.phase = Phase::Active,
                inhibitor::Event::Inactive => keyboard.phase = Phase::Released,
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Client {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let Some(active) = &mut state.active
            && active
                .seat
                .as_ref()
                .is_some_and(|(_, current)| current == seat)
            && let wl_seat::Event::Capabilities { capabilities } = event
        {
            let present =
                |wanted| matches!(capabilities, WEnum::Value(flags) if flags.contains(wanted));
            active.pointer_present = Some(present(wl_seat::Capability::Pointer));
            if !present(wl_seat::Capability::Keyboard) {
                if let Some(keyboard) = active.keyboard.take() {
                    keyboard.release();
                }
            } else if active.keyboard.is_none() && active.motion.mouse.is_some() {
                active.keyboard = Some(seat.get_keyboard(queue, ()));
            }
        }
    }
}

impl Dispatch<locked::ZwpLockedPointerV1, ()> for Client {
    fn event(
        state: &mut Self,
        lock: &locked::ZwpLockedPointerV1,
        event: locked::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(active) = &mut state.active
            && active.lock.as_ref() == Some(lock)
        {
            match event {
                locked::Event::Locked => active.motion.activate(),
                locked::Event::Unlocked => active.motion.release(),
                _ => {}
            }
        }
    }
}

impl Dispatch<confined::ZwpConfinedPointerV1, ()> for Client {
    fn event(
        state: &mut Self,
        confine: &confined::ZwpConfinedPointerV1,
        event: confined::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(active) = &mut state.active
            && active.confine.as_ref() == Some(confine)
        {
            match event {
                confined::Event::Confined => active.motion.activate(),
                confined::Event::Unconfined => active.motion.release(),
                _ => {}
            }
        }
    }
}

impl Dispatch<relative::ZwpRelativePointerV1, ()> for Client {
    fn event(
        state: &mut Self,
        relative: &relative::ZwpRelativePointerV1,
        event: relative::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(active) = &mut state.active
            && active.relative.as_ref() == Some(relative)
            && let Some(mouse) = active.motion.active()
            && let relative::Event::RelativeMotion {
                dx_unaccel,
                dy_unaccel,
                ..
            } = event
        {
            mouse.moved(dx_unaccel, dy_unaccel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::device_motion::tests::{distance, recorded},
        *,
    };
    use wayland_client::{
        globals::{GlobalListContents, registry_queue_init},
        protocol::wl_compositor::WlCompositor,
    };

    struct Owner;
    delegate_noop!(Owner: ignore WlCompositor);
    delegate_noop!(Owner: ignore wl_surface::WlSurface);

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Owner {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    /// Exercise the actual libwayland guest queue with a second, independent
    /// client. The surface has no buffer or role and never appears on-screen.
    #[test]
    #[ignore = "requires an isolated Wayland compositor with pointer constraints"]
    fn wayland_guest_queue_keeps_its_owners_display_and_surface_alive() {
        use raw_window_handle::{WaylandWindowHandle, WindowHandle};
        use std::ptr::NonNull;
        let owner = Connection::connect_to_env().unwrap();
        let (globals, mut primary) = registry_queue_init::<Owner>(&owner).unwrap();
        let compositor: WlCompositor = globals.bind(&primary.handle(), 1..=4, ()).unwrap();
        let surface = compositor.create_surface(&primary.handle(), ());
        primary.roundtrip(&mut Owner).unwrap();
        {
            let raw = WaylandWindowHandle::new(NonNull::new(surface.id().as_ptr().cast()).unwrap());
            // SAFETY: the owner holds both objects until after this scope.
            let window = unsafe { WindowHandle::borrow_raw(raw.into()) };
            // SAFETY: the owner keeps its connection open for the whole test.
            let backend = unsafe { Backend::from_foreign_display(owner.backend().display_ptr()) };
            let mut guest = Hub::new(Connection::from_backend(backend));
            assert!(guest.inhibit_idle(&window).unwrap().is_none(), "too early");
            primary.roundtrip(&mut Owner).unwrap();
            // Two streams in one window.
            for _ in 0..2 {
                let inhibitor = guest.inhibit_idle(&window);
                assert_eq!(inhibitor.is_ok(), guest.client.globals.idle.is_some());
                if let Ok(inhibitor) = inhibitor {
                    inhibitor.expect("everything is listed").destroy();
                } else {
                    assert!(std::env::var_os("MARSLIGHT_REQUIRE_IDLE").is_none());
                }
            }
            for absolute in [false, true, false] {
                guest.request_keyboard().unwrap();
                assert!(guest.request_keyboard().is_err());
                let mouse = || (!absolute).then(|| recorded().0);
                guest.request(mouse()).unwrap();
                assert!(guest.request(mouse()).is_err());
                primary.roundtrip(&mut Owner).unwrap();
                guest.poll(&window).unwrap();
                let keyboard = guest.poll_keyboard(&window);
                if guest.client.globals.shortcuts.is_some() {
                    keyboard.unwrap();
                    assert!(guest.client.keyboard.as_ref().unwrap().inhibitor.is_some());
                } else {
                    assert!(keyboard.is_err());
                    assert!(std::env::var_os("MARSLIGHT_REQUIRE_SHORTCUTS").is_none());
                }
                assert!(guest.client.active.as_ref().unwrap().seat.is_some());
                primary.roundtrip(&mut Owner).unwrap();
                let result = guest.poll(&window);
                let active = guest.client.active.as_ref().unwrap();
                match active.pointer_present {
                    Some(true) => {
                        result.unwrap();
                        assert_eq!(active.lock.is_some(), !absolute);
                        assert_eq!(active.relative.is_some(), !absolute);
                        assert_eq!(active.confine.is_some(), absolute);
                        if std::env::var_os("MARSLIGHT_REQUIRE_KEYBOARD").is_some() {
                            assert_eq!(active.keyboard.is_some(), !absolute);
                        }
                    }
                    Some(false) => {
                        assert!(result.is_err());
                        assert!(active.pointer.is_none());
                        assert!(std::env::var_os("MARSLIGHT_REQUIRE_POINTER").is_none());
                    }
                    None => panic!("missing wl_seat capabilities"),
                }
                guest.release();
                assert!(guest.client.keyboard.is_some());
                guest.release_keyboard();
                primary.roundtrip(&mut Owner).unwrap();
                assert!(surface.is_alive());
            }
        }
        surface.commit();
        primary.roundtrip(&mut Owner).unwrap();
        assert!(surface.is_alive());
        surface.destroy();
    }

    #[test]
    fn shortcut_inhibition_is_independent_of_pointer_extensions() {
        let mut globals = Globals::default();
        globals.add(11, "wl_seat", 7);
        assert!(globals.keyboard_requirements().is_err());
        globals.add(14, "zwp_keyboard_shortcuts_inhibit_manager_v1", 1);
        assert_eq!(globals.keyboard_requirements().unwrap(), (11, 14));
        assert!(globals.requirements(true).is_err());
        globals.remove(14);
        assert!(globals.keyboard_requirements().is_err());
    }

    #[test]
    fn shortcut_inhibition_never_silently_assumes_compositor_approval() {
        assert!(keyboard_status(&Phase::Pending, Duration::ZERO).is_ok());
        assert!(keyboard_status(&Phase::Pending, Duration::from_secs(30)).is_err());
        assert!(keyboard_status(&Phase::Active, Duration::from_secs(30)).is_ok());
        assert!(keyboard_status(&Phase::Released, Duration::ZERO).is_err());
    }

    #[test]
    fn absolute_mode_needs_constraints_but_no_relative_pointer_manager() {
        let mut globals = Globals::default();
        globals.add(11, "wl_seat", 7);
        assert!(globals.requirements(true).is_err());
        globals.add(12, "zwp_pointer_constraints_v1", 1);
        assert!(globals.requirements(true).is_ok());
        assert!(globals.requirements(false).is_err());
        globals.add(13, "zwp_relative_pointer_manager_v1", 1);
        assert!(globals.requirements(false).is_ok());
        globals.remove(11);
        assert!(globals.requirements(false).is_err());
    }

    fn relative() -> (
        Motion,
        std::sync::Arc<std::sync::Mutex<Vec<crate::input::InputEvent>>>,
    ) {
        let (mouse, events) = recorded();
        let motion = Motion {
            phase: Phase::Pending,
            mouse: Some(mouse),
        };
        (motion, events)
    }

    #[test]
    fn pointer_input_is_only_forwarded_while_lock_is_confirmed() {
        let (mut state, events) = relative();
        assert!(state.active().is_none());
        state.activate();
        state.active().unwrap().moved(2., -4.);
        state.release();
        assert!(state.active().is_none());
        assert_eq!(distance(&events.lock().unwrap()), (2, -4));
        assert!(state.status(Duration::ZERO).is_err());
    }

    #[test]
    fn a_confined_pointer_never_doubles_as_a_relative_one() {
        let mut state = Motion::default();
        state.activate();
        assert!(state.active().is_none());
    }

    #[test]
    fn coalescing_preserves_fractional_unaccelerated_motion() {
        let (mut state, events) = relative();
        state.activate();
        let mut sent = |dx, dy| {
            state.active().unwrap().moved(dx, dy);
            distance(&events.lock().unwrap())
        };
        assert_eq!(sent(0.25, -0.5), (0, 0));
        assert_eq!(sent(1.5, -0.75), (1, -1));
        assert_eq!(sent(0.25, -0.75), (2, -2));
    }

    #[test]
    fn side_buttons_match_the_ones_gpui_reports() {
        let buttons = (0x10f..0x118).map(mouse_button).collect::<Vec<_>>();
        use MouseButton::*;
        assert_eq!(
            buttons,
            [
                None,
                Some(Left),
                Some(Right),
                Some(Middle),
                Some(X1),
                Some(X2),
                Some(X2),
                Some(X1),
                None
            ]
        );
    }

    #[test]
    fn denied_capture_times_out_but_confirmed_capture_remains_valid() {
        let mut state = Motion::default();
        assert!(state.status(Duration::ZERO).is_ok());
        assert!(state.status(Duration::from_secs(10)).is_err());
        state.activate();
        assert!(state.status(Duration::from_secs(10)).is_ok());
    }
}
