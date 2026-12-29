//! Pointer capture on X11.
//!
//! The pointer is fenced in with barriers instead of a grab. A grab would send
//! clicks and the wheel to the connection that owns it, and GPUI reads those
//! from its own. Relative motion comes from raw events, which the server
//! copies to every client that asks, before acceleration.

use super::{
    InputSink, PointerCaptureError as Error,
    capture_area::{CaptureArea, capture_area},
    click_order::ClickOrder,
    device_motion::{DeviceMouse, LastPosition},
};
use crate::input::{ButtonAction, MouseButton};
use gpui::{Bounds, Pixels, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    collections::{HashMap, HashSet},
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
    thread::{self, JoinHandle},
};
use x11rb::{
    connection::Connection as _,
    errors::{ConnectError, ConnectionError, ReplyError, ReplyOrIdError},
    protocol::{
        Event,
        xfixes::{Barrier, BarrierDirections, ConnectionExt as _},
        xinput::{
            ConnectionExt as _, Device, DeviceClassDataValuator, EventMask, Fp3232, RawMotionEvent,
            ValuatorMode, XIEventMask,
        },
        xproto::{self, ConnectionExt as _},
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

macro_rules! initialization_error {
    ($($source:ty),*) => {$(
        impl From<$source> for Error {
            fn from(error: $source) -> Self {
                Self::Initialization(error.to_string())
            }
        }
    )*};
}
initialization_error!(
    ConnectError,
    ConnectionError,
    ReplyError,
    ReplyOrIdError,
    std::io::Error
);

/// What decides where the picture is on the screen, without asking the server.
type Placement = (Bounds<Pixels>, f32, Option<Bounds<Pixels>>);

pub(super) struct Capture {
    // Declared first, so the reader stops before the pointer is put back.
    reader: Option<Reader>,
    fence: Fence,
    placement: Placement,
}

impl Capture {
    pub fn start(
        window: &Window,
        absolute: bool,
        region: Option<Bounds<Pixels>>,
        send: InputSink,
    ) -> Result<Self, Error> {
        let (connection, screen) = x11rb::connect(None)?;
        let mut fence = Fence::new(connection, screen, window_id(window)?, !absolute)?;
        fence.enclose(window.scale_factor(), region)?;
        let reader = if absolute {
            None
        } else {
            Some(Reader::start(DeviceMouse::new(send))?)
        };
        Ok(Self {
            reader,
            fence,
            placement: placement(window, region),
        })
    }

    pub fn reads_device(&self) -> bool {
        self.reader.is_some()
    }

    pub fn click_order(&self) -> Option<&ClickOrder> {
        self.reader.as_ref().map(|reader| &reader.order)
    }

    pub fn is_broken(&self) -> bool {
        self.reader
            .as_ref()
            .is_some_and(|reader| reader.worker.as_ref().is_none_or(JoinHandle::is_finished))
    }

    /// Follow the picture as the window moves, resizes or changes monitor.
    pub fn poll(&mut self, window: &Window, region: Option<Bounds<Pixels>>) -> Result<(), Error> {
        if self.is_broken() {
            return Err(Error::ReaderStopped);
        }
        let placement = placement(window, region);
        if placement != self.placement {
            self.fence.enclose(window.scale_factor(), region)?;
            self.placement = placement;
        }
        Ok(())
    }
}

fn placement(window: &Window, region: Option<Bounds<Pixels>>) -> Placement {
    (window.bounds(), window.scale_factor(), region)
}

fn window_id(window: &Window) -> Result<xproto::Window, Error> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| Error::Unavailable)?;
    let RawWindowHandle::Xcb(handle) = handle.as_raw() else {
        return Err(Error::Unavailable);
    };
    Ok(handle.window.get())
}

/// Four pointer barriers around the picture. The server removes them with the
/// connection, so even a crash cannot leave the pointer locked in.
struct Fence {
    connection: RustConnection,
    root: xproto::Window,
    window: xproto::Window,
    screen: [i32; 4],
    barriers: Vec<Barrier>,
    /// Where a relative capture found the pointer.
    restore: Option<(i16, i16)>,
}

impl Fence {
    fn new(
        connection: RustConnection,
        screen: usize,
        window: xproto::Window,
        relative: bool,
    ) -> Result<Self, Error> {
        if connection
            .xfixes_query_version(5, 0)?
            .reply()?
            .major_version
            < 5
        {
            return Err(Error::Initialization(
                "this X server cannot confine the pointer".into(),
            ));
        }
        let screen = &connection.setup().roots[screen];
        let (root, size) = (
            screen.root,
            [
                0,
                0,
                screen.width_in_pixels.into(),
                screen.height_in_pixels.into(),
            ],
        );
        let restore = if relative {
            let pointer = connection.query_pointer(root)?.reply()?;
            Some((pointer.root_x, pointer.root_y))
        } else {
            None
        };
        Ok(Self {
            connection,
            root,
            window,
            screen: size,
            barriers: Vec::new(),
            restore,
        })
    }

    fn enclose(&mut self, scale: f32, region: Option<Bounds<Pixels>>) -> Result<(), Error> {
        let connection = &self.connection;
        let origin = connection.translate_coordinates(self.window, self.root, 0, 0)?;
        let size = connection.get_geometry(self.window)?;
        let (origin, size) = (origin.reply()?, size.reply()?);
        let area = capture_area(
            (origin.dst_x.into(), origin.dst_y.into()),
            (size.width.into(), size.height.into()),
            scale,
            region,
        )
        .and_then(|area| area.within(self.screen))
        .ok_or(Error::OutOfReach)?;
        self.build(area)
    }

    fn build(&mut self, area: CaptureArea) -> Result<(), Error> {
        let parked = self.restore.is_some();
        let area = if parked { area.parked() } else { area };
        let connection = &self.connection;
        for barrier in self.barriers.drain(..) {
            connection.xfixes_delete_pointer_barrier(barrier)?;
        }
        // Each side spans the whole screen, which leaves no corner to slip
        // through. The allowed direction points back into the picture.
        const END: u16 = i16::MAX as u16;
        let [left, top, right, bottom] = area.clip.map(|edge| edge as u16);
        for ([x1, y1, x2, y2], inwards) in [
            ([left, 0, left, END], BarrierDirections::POSITIVE_X),
            ([right, 0, right, END], BarrierDirections::NEGATIVE_X),
            ([0, top, END, top], BarrierDirections::POSITIVE_Y),
            ([0, bottom, END, bottom], BarrierDirections::NEGATIVE_Y),
        ] {
            let barrier = connection.generate_id()?;
            connection
                .xfixes_create_pointer_barrier(barrier, self.root, x1, y1, x2, y2, inwards, &[])?
                .check()?;
            self.barriers.push(barrier);
        }
        let pointer = connection.query_pointer(self.root)?.reply()?;
        if !area.contains((pointer.root_x.into(), pointer.root_y.into())) {
            let (x, y) = area.center_screen;
            self.warp(x as i16, y as i16)?;
        }
        Ok(())
    }

    fn warp(&self, x: i16, y: i16) -> Result<(), Error> {
        self.connection
            .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, x, y)?;
        // The connection may close right after this.
        Ok(self.connection.sync()?)
    }

    fn owns_focus(&self) -> Result<bool, Error> {
        Ok(self.connection.get_input_focus()?.reply()?.focus == self.window)
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        // The pointer belongs to another application once focus has moved.
        if let Some((x, y)) = self.restore
            && self.owns_focus().unwrap_or(false)
        {
            let _ = self.warp(x, y);
        }
    }
}

/// Raw input on a connection and thread of its own, blocked until the server
/// has something to say.
struct Reader {
    order: ClickOrder,
    socket: UnixStream,
    worker: Option<JoinHandle<()>>,
}

impl Reader {
    fn start(mouse: DeviceMouse) -> Result<Self, Error> {
        let (connection, screen) = x11rb::connect(None)?;
        let input = RawInput::open(connection, screen)?;
        // Shutting the socket down is what unblocks the worker. This is a
        // plain socket call, so it holds for a TCP display as well.
        let socket = input.connection.stream().as_fd().try_clone_to_owned()?;
        Ok(Self {
            order: mouse.order(),
            socket: socket.into(),
            worker: Some(
                thread::Builder::new()
                    .name("marslight-raw-mouse".into())
                    .spawn(move || input.run(mouse))?,
            ),
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // Fails only if the server already closed the connection.
        let _ = self.socket.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct RawInput {
    connection: RustConnection,
    screen: (f64, f64),
    /// Logical button for each physical one, for left-handed setups.
    buttons: Vec<u8>,
    axes: HashMap<u16, [Axis; 2]>,
    /// Keys that are down, to leave out their repeats.
    keys: HashSet<u32>,
}

impl RawInput {
    fn open(connection: RustConnection, screen: usize) -> Result<Self, Error> {
        // Version 2.0 clients stop receiving raw events while any other client
        // has a grab, which includes every click on a GPUI window.
        let version = connection.xinput_xi_query_version(2, 1)?.reply()?;
        if (version.major_version, version.minor_version) < (2, 1) {
            return Err(Error::Initialization(
                "this X server does not report raw motion".into(),
            ));
        }
        let screen = &connection.setup().roots[screen];
        let size = (
            screen.width_in_pixels.into(),
            screen.height_in_pixels.into(),
        );
        let buttons = connection.get_pointer_mapping()?.reply()?.map;
        connection
            .xinput_xi_select_events(
                screen.root,
                &[
                    EventMask {
                        deviceid: Device::ALL_MASTER.into(),
                        mask: vec![
                            XIEventMask::RAW_MOTION
                                | XIEventMask::RAW_BUTTON_PRESS
                                | XIEventMask::RAW_BUTTON_RELEASE
                                | XIEventMask::RAW_KEY_PRESS
                                | XIEventMask::RAW_KEY_RELEASE,
                        ],
                    },
                    EventMask {
                        deviceid: Device::ALL.into(),
                        mask: vec![XIEventMask::HIERARCHY],
                    },
                ],
            )?
            .check()?;
        Ok(Self {
            connection,
            screen: size,
            buttons,
            axes: HashMap::new(),
            keys: HashSet::new(),
        })
    }

    fn run(mut self, mut mouse: DeviceMouse) {
        while let Ok(event) = self.connection.wait_for_event() {
            match event {
                Event::XinputRawMotion(event) => {
                    let [x, y] = self.travel(&event);
                    mouse.moved(x, y);
                }
                Event::XinputRawButtonPress(event) => match self.button(event.detail) {
                    Some(button) => mouse.button(button, ButtonAction::Press),
                    // The window sends the wheel, with finer steps.
                    None if self.is_wheel(event.detail) => mouse.window_step(event.time),
                    None => {}
                },
                Event::XinputRawButtonRelease(event) => {
                    if let Some(button) = self.button(event.detail) {
                        mouse.button(button, ButtonAction::Release);
                    }
                }
                Event::XinputRawKeyPress(event) => {
                    if self.keys.insert(event.detail) {
                        mouse.window_step(event.time);
                    }
                }
                Event::XinputRawKeyRelease(event) => {
                    self.keys.remove(&event.detail);
                    mouse.window_step(event.time);
                }
                // A new device can inherit the ID of an unplugged one.
                Event::XinputHierarchy(_) => self.axes.clear(),
                _ => {}
            }
        }
    }

    fn travel(&mut self, event: &RawMotionEvent) -> [f64; 2] {
        let source = event.sourceid;
        let axes = self.axes.entry(source).or_insert_with(|| {
            // A device that is gone again counts as an ordinary mouse.
            describe_axes(&self.connection, source, self.screen).unwrap_or_default()
        });
        let mut travel = [0., 0.];
        for (index, axis) in axes.iter_mut().enumerate() {
            if let Some(value) = raw_value(&event.valuator_mask, &event.axisvalues_raw, index) {
                travel[index] = axis.travel(value);
            }
        }
        travel
    }

    fn logical(&self, physical: u32) -> Option<u8> {
        let index = usize::try_from(physical).ok()?.checked_sub(1)?;
        Some(self.buttons.get(index).copied().unwrap_or(index as u8 + 1))
    }

    fn button(&self, physical: u32) -> Option<MouseButton> {
        match self.logical(physical)? {
            1 => Some(MouseButton::Left),
            2 => Some(MouseButton::Middle),
            3 => Some(MouseButton::Right),
            8 => Some(MouseButton::X1),
            9 => Some(MouseButton::X2),
            _ => None,
        }
    }

    fn is_wheel(&self, physical: u32) -> bool {
        matches!(self.logical(physical), Some(4..=7))
    }
}

fn describe_axes(
    connection: &RustConnection,
    device: u16,
    (width, height): (f64, f64),
) -> Result<[Axis; 2], ReplyError> {
    let info = connection.xinput_xi_query_device(device)?.reply()?;
    let mut axes = <[Axis; 2]>::default();
    for valuator in info
        .infos
        .iter()
        .flat_map(|info| &info.classes)
        .filter_map(|class| class.data.as_valuator())
    {
        match valuator.number {
            0 => axes[0] = Axis::new(valuator, width),
            1 => axes[1] = Axis::new(valuator, height),
            _ => {}
        }
    }
    Ok(axes)
}

#[derive(Debug, Default)]
enum Axis {
    #[default]
    Relative,
    /// A tablet or a virtual machine, scaled to pixels of the screen.
    Absolute { scale: f64, last: LastPosition },
}

impl Axis {
    fn new(valuator: &DeviceClassDataValuator, pixels: f64) -> Self {
        let range = fixed(valuator.max) - fixed(valuator.min);
        if valuator.mode == ValuatorMode::ABSOLUTE && range > 0. {
            Self::Absolute {
                scale: pixels / range,
                last: LastPosition::default(),
            }
        } else {
            Self::Relative
        }
    }

    fn travel(&mut self, value: f64) -> f64 {
        match self {
            Self::Relative => value,
            Self::Absolute { scale, last } => last.travel_to(value * *scale),
        }
    }
}

fn fixed(value: Fp3232) -> f64 {
    f64::from(value.integral) + f64::from(value.frac) / 4_294_967_296.
}

/// Values are packed: one for each bit set in the mask, in order.
fn raw_value(mask: &[u32], values: &[Fp3232], axis: usize) -> Option<f64> {
    let word = *mask.get(axis / 32)?;
    let bit = 1_u32 << (axis % 32);
    if word & bit == 0 {
        return None;
    }
    let before = mask[..axis / 32]
        .iter()
        .map(|word| word.count_ones())
        .sum::<u32>()
        + (word & (bit - 1)).count_ones();
    values.get(before as usize).copied().map(fixed)
}

#[cfg(test)]
mod tests;
