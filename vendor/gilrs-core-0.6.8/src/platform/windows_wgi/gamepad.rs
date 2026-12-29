// Modified for Marslight, 2026. See VENDOR_NOTICES.md.
// Copyright 2016-2018 Mateusz Sieczko and other GilRs Developers
//
// Licensed under the Apache License, Version 2.0, <LICENSE-APACHE or
// http://apache.org/licenses/LICENSE-2.0> or the MIT license <LICENSE-MIT or
// http://opensource.org/licenses/MIT>, at your option. This file may not be
// copied, modified, or distributed except according to those terms.

use super::FfDevice;
use crate::native_ev_codes as nec;
use crate::{utils, AxisInfo, Event, EventType, PlatformError, PowerInfo};

#[cfg(feature = "serde-serialize")]
use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter, Result as FmtResult};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;
use windows::core::HSTRING;
use windows::Devices::Power::BatteryReport;
use windows::Foundation::EventHandler;
use windows::Gaming::Input::{
    GameControllerSwitchPosition, Gamepad as WgiGamepad, GamepadButtons, GamepadReading,
    RawGameController,
};
use windows::System::Power::BatteryStatus;

const SDL_HARDWARE_BUS_USB: u32 = 0x03;
// const SDL_HARDWARE_BUS_BLUETOOTH: u32 = 0x05;

// The general consensus is that standard xbox controllers poll at ~125 hz which
// means 8 ms between updates.
// Seems like a good target for how often we update the background thread.
const EVENT_THREAD_SLEEP_TIME: u64 = 8;

// Marslight: many controllers report up to 1000 times per second. One in use is
// read as often as a sleep allows, which is about every 1.5 ms. The time above
// is for controllers that lie still. Without any, the thread waits for one.
const ACTIVE_SLEEP_TIME: Duration = Duration::from_millis(1);
/// Long enough for quiet moments in a game, because the press that ends one
/// should not be the slow one.
const ACTIVE_FOR: Duration = Duration::from_secs(60);
/// A new controller ends this wait. The limit only covers systems that do not
/// announce it.
const EMPTY_WAIT_TIME: Duration = Duration::from_secs(1);

const WGI_TO_GILRS_BUTTON_MAP: [(GamepadButtons, crate::EvCode); 14] = [
    (GamepadButtons::DPadUp, nec::BTN_DPAD_UP),
    (GamepadButtons::DPadDown, nec::BTN_DPAD_DOWN),
    (GamepadButtons::DPadLeft, nec::BTN_DPAD_LEFT),
    (GamepadButtons::DPadRight, nec::BTN_DPAD_RIGHT),
    (GamepadButtons::Menu, nec::BTN_START),
    (GamepadButtons::View, nec::BTN_SELECT),
    (GamepadButtons::LeftThumbstick, nec::BTN_LTHUMB),
    (GamepadButtons::RightThumbstick, nec::BTN_RTHUMB),
    (GamepadButtons::LeftShoulder, nec::BTN_LT),
    (GamepadButtons::RightShoulder, nec::BTN_RT),
    (GamepadButtons::A, nec::BTN_SOUTH),
    (GamepadButtons::B, nec::BTN_EAST),
    (GamepadButtons::X, nec::BTN_WEST),
    (GamepadButtons::Y, nec::BTN_NORTH),
];

/// This is similar to `gilrs_core::Event` but has a raw_game_controller that still needs to be
/// converted to a gilrs gamepad id.
#[derive(Debug)]
struct WgiEvent {
    raw_game_controller: RawGameController,
    event: EventType,
    pub time: SystemTime,
}

impl WgiEvent {
    fn new(raw_game_controller: RawGameController, event: EventType) -> Self {
        let time = utils::time_now();
        WgiEvent {
            raw_game_controller,
            event,
            time,
        }
    }
}

#[derive(Debug)]
pub struct Gilrs {
    gamepads: Vec<Gamepad>,
    rx: Receiver<WgiEvent>,
    join_handle: Option<JoinHandle<()>>,
    wake_tx: Sender<Wake>,
}

/// Marslight: what ends a wait of the thread early.
#[derive(Debug, PartialEq)]
enum Wake {
    Added,
    Stop,
}

/// Marslight: how long to wait before the next round.
fn pause(attached: bool, last_use: Option<Instant>, now: Instant) -> Duration {
    // Without a controller, only look for one that was announced just now.
    let active_for = if attached {
        ACTIVE_FOR
    } else {
        EMPTY_WAIT_TIME
    };
    if last_use.is_some_and(|used| now.duration_since(used) < active_for) {
        ACTIVE_SLEEP_TIME
    } else if attached {
        Duration::from_millis(EVENT_THREAD_SLEEP_TIME)
    } else {
        EMPTY_WAIT_TIME
    }
}

/// Marslight: a sleep is precise to about half a millisecond. A channel can be
/// interrupted, but its timeout is as coarse as the system timer, up to 16 ms.
fn wait(wakes: &Receiver<Wake>, pause: Duration) -> Option<Wake> {
    if pause < EMPTY_WAIT_TIME {
        thread::sleep(pause);
        wakes.try_recv().ok()
    } else {
        // The handler for new controllers owns a sender, so the channel stays
        // open for as long as the thread runs.
        wakes.recv_timeout(pause).ok()
    }
}

/// Marslight: what the loop below needs of a controller. Tests have a simple one.
trait Source {
    fn id(&self) -> windows::core::Result<HSTRING>;
    fn read(&self) -> windows::core::Result<Reading>;
    fn update(&self, reading: &mut Reading) -> windows::core::Result<()>;
}

impl Source for RawGameController {
    fn id(&self) -> windows::core::Result<HSTRING> {
        self.NonRoamableId()
    }

    fn read(&self) -> windows::core::Result<Reading> {
        match WgiGamepad::FromGameController(self) {
            Ok(wgi_gamepad) => wgi_gamepad.GetCurrentReading().map(Reading::Gamepad),
            _ => RawGamepadReading::new(self).map(Reading::Raw),
        }
    }

    fn update(&self, reading: &mut Reading) -> windows::core::Result<()> {
        reading.update(self)
    }
}

fn list_controllers(controllers: &mut Vec<RawGameController>) {
    // Avoiding using RawGameControllers().into_iter() here due to it causing an
    // unhandled exception when the app is running through steam.
    // https://gitlab.com/gilrs-project/gilrs/-/issues/132
    if let Ok(raw_game_controllers) = RawGameController::RawGameControllers() {
        let count = raw_game_controllers.Size().unwrap_or_default();
        for index in 0..count {
            if let Ok(controller) = raw_game_controllers.GetAt(index) {
                controllers.push(controller);
            }
        }
    }
}

/// Marslight: the loop of the thread, apart from it so that tests can run it.
/// `changed` gets the old and the new reading of a controller.
fn read_controllers<C: Source>(
    list: impl Fn(&mut Vec<C>),
    mut changed: impl FnMut(&Reading, &Reading, &C),
    mut wait: impl FnMut(Duration) -> Option<Wake>,
) {
    let mut controllers: Vec<C> = Vec::new();
    // To avoid allocating every update, store old and new readings for every controller
    // and swap their memory
    // Marslight: the third one is from when the controller was last used.
    let mut readings: Vec<(HSTRING, Reading, Reading, Reading)> = Vec::new();
    let mut last_failed_get_id: Option<Instant> = None;
    let mut last_use: Option<Instant> = None;
    loop {
        controllers.clear();
        list(&mut controllers);

        for controller in controllers.iter() {
            let id: HSTRING = match controller.id() {
                Ok(id) => id,
                Err(e) => {
                    if last_failed_get_id.map_or(true, |x| x.elapsed().as_secs() > 59) {
                        error!(
                            "Failed to get gamepad id: {e}! Skipping reading events for this \
                             gamepad."
                        );
                        last_failed_get_id = Some(Instant::now());
                    }

                    continue;
                }
            };
            // Find readings for this controller or insert new ones.
            let index = match readings.iter().position(|(other_id, ..)| id == *other_id) {
                None => {
                    // Marslight: a controller that is unplugged again right away must not
                    // end the thread for all others.
                    let Ok(reading) = controller.read() else {
                        continue;
                    };

                    readings.push((id, reading.clone(), reading.clone(), reading));
                    readings.len() - 1
                }
                Some(i) => i,
            };

            let (_, old_reading, new_reading, used_reading) = &mut readings[index];

            // Make last update's reading the old reading and get a new one.
            std::mem::swap(old_reading, new_reading);
            if let Err(e) = controller.update(new_reading) {
                if e.code().is_err() {
                    error!("Reading::update() function failed with {e}");
                }
                // Marslight: undo the swap. The older reading would otherwise count as
                // new input, back and forth in every round.
                std::mem::swap(old_reading, new_reading);
                continue;
            }

            // Skip if this is the same reading as the last one.
            if old_reading.time() == new_reading.time() {
                continue;
            }

            changed(old_reading, new_reading, controller);
            if new_reading.in_use(used_reading) {
                used_reading.clone_from(new_reading);
                last_use = Some(Instant::now());
            }
        }
        match wait(pause(!controllers.is_empty(), last_use, Instant::now())) {
            Some(Wake::Stop) => break,
            // The list may show the new controller a moment later.
            Some(Wake::Added) => last_use = Some(Instant::now()),
            None => {}
        }
    }
}

impl Gilrs {
    pub(crate) fn new() -> Result<Self, PlatformError> {
        let raw_game_controllers = RawGameController::RawGameControllers()
            .map_err(|e| PlatformError::Other(Box::new(e)))?;
        let count = raw_game_controllers
            .Size()
            .map_err(|e| PlatformError::Other(Box::new(e)))?;
        // Intentionally avoiding using RawGameControllers.into_iter() as it triggers a crash when
        // the app is run through steam.
        // https://gitlab.com/gilrs-project/gilrs/-/issues/132
        let gamepads = (0..count)
            .map(|i| {
                let controller = raw_game_controllers
                    .GetAt(i)
                    .map_err(|e| PlatformError::Other(Box::new(e)))?;
                Gamepad::new(i, controller)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let (tx, rx) = mpsc::channel();
        let (wake_tx, wake_rx) = mpsc::channel();
        let join_handle = Some(Self::spawn_thread(tx, wake_tx.clone(), wake_rx));
        Ok(Gilrs {
            gamepads,
            rx,
            join_handle,
            wake_tx,
        })
    }

    fn spawn_thread(
        tx: Sender<WgiEvent>,
        wake_tx: Sender<Wake>,
        wake_rx: Receiver<Wake>,
    ) -> JoinHandle<()> {
        let added_tx = tx.clone();
        let added_handler = EventHandler::<RawGameController>::new(move |_, g| {
            if let Some(g) = g.as_ref() {
                added_tx
                    .send(WgiEvent::new(g.clone(), EventType::Connected))
                    .expect("should be able to send to main thread");
                let _ = wake_tx.send(Wake::Added);
            }
            Ok(())
        });
        let controller_added_token =
            RawGameController::RawGameControllerAdded(&added_handler).unwrap();

        let removed_tx = tx.clone();
        let removed_handler = EventHandler::<RawGameController>::new(move |_, g| {
            if let Some(g) = g.as_ref() {
                removed_tx
                    .send(WgiEvent::new(g.clone(), EventType::Disconnected))
                    .expect("should be able to send to main thread");
            }
            Ok(())
        });
        let controller_removed_token =
            RawGameController::RawGameControllerRemoved(&removed_handler).unwrap();

        std::thread::Builder::new()
            .name("gilrs".to_owned())
            .spawn(move || {
                read_controllers(
                    list_controllers,
                    |old, new, controller| {
                        Reading::send_events_for_differences(old, new, controller, &tx)
                    },
                    |pause| wait(&wake_rx, pause),
                );

                if let Err(e) =
                    RawGameController::RemoveRawGameControllerAdded(controller_added_token)
                {
                    error!("Failed to remove RawGameControllerAdded event handler: {e}");
                }

                if let Err(e) =
                    RawGameController::RemoveRawGameControllerRemoved(controller_removed_token)
                {
                    error!("Failed to remove RawGameControllerRemoved event handler: {e}");
                }
            })
            .expect("failed to spawn thread")
    }

    pub(crate) fn next_event(&mut self) -> Option<Event> {
        self.rx
            .try_recv()
            .ok()
            .and_then(|wgi_event: WgiEvent| self.handle_event(wgi_event))
    }

    pub(crate) fn next_event_blocking(&mut self, timeout: Option<Duration>) -> Option<Event> {
        if let Some(timeout) = timeout {
            self.rx
                .recv_timeout(timeout)
                .ok()
                .and_then(|wgi_event: WgiEvent| self.handle_event(wgi_event))
        } else {
            self.rx
                .recv()
                .ok()
                .and_then(|wgi_event: WgiEvent| self.handle_event(wgi_event))
        }
    }

    fn handle_event(&mut self, wgi_event: WgiEvent) -> Option<Event> {
        // Find the index of the gamepad in our vec or insert it
        let id = match self.gamepads.iter().position(|gamepad| {
            match wgi_event.raw_game_controller.NonRoamableId() {
                Ok(id) => id == gamepad.non_roamable_id,
                _ => false,
            }
        }) {
            Some(id) => id,
            None => match Gamepad::new(self.gamepads.len() as u32, wgi_event.raw_game_controller) {
                Ok(gamepad) => {
                    self.gamepads.push(gamepad);
                    self.gamepads.len() - 1
                }
                Err(_) => {
                    return None;
                }
            },
        };

        match wgi_event.event {
            EventType::Connected => self.gamepads[id].is_connected = true,
            EventType::Disconnected => self.gamepads[id].is_connected = false,
            _ => (),
        }
        Some(Event {
            id,
            event: wgi_event.event,
            time: wgi_event.time,
        })
    }

    pub fn gamepad(&self, id: usize) -> Option<&Gamepad> {
        self.gamepads.get(id)
    }

    pub fn last_gamepad_hint(&self) -> usize {
        self.gamepads.len()
    }
}

impl Drop for Gilrs {
    fn drop(&mut self) {
        if let Err(e) = self.wake_tx.send(Wake::Stop) {
            warn!("Failed to send stop signal to thread: {e:?}");
        }
        if let Err(e) = self.join_handle.take().unwrap().join() {
            warn!("Failed to join thread: {e:?}");
        }
    }
}

#[derive(Debug, Clone)]
struct RawGamepadReading {
    axes: Vec<f64>,
    buttons: Vec<bool>,
    switches: Vec<GameControllerSwitchPosition>,
    time: u64,
}

impl RawGamepadReading {
    fn new(raw_game_controller: &RawGameController) -> windows::core::Result<Self> {
        let axis_count = raw_game_controller.AxisCount()? as usize;
        let button_count = raw_game_controller.ButtonCount()? as usize;
        let switch_count = raw_game_controller.SwitchCount()? as usize;
        let mut new = Self {
            axes: vec![0.0; axis_count],
            buttons: vec![false; button_count],
            switches: vec![GameControllerSwitchPosition::default(); switch_count],
            time: 0,
        };
        new.time = raw_game_controller.GetCurrentReading(
            &mut new.buttons,
            &mut new.switches,
            &mut new.axes,
        )?;
        Ok(new)
    }

    fn update(&mut self, raw_game_controller: &RawGameController) -> windows::core::Result<()> {
        self.time = raw_game_controller.GetCurrentReading(
            &mut self.buttons,
            &mut self.switches,
            &mut self.axes,
        )?;
        Ok(())
    }
}

/// Treats switches like a two axes similar to a Directional pad.
/// Returns a tuple containing the values of the x and y axis.
/// Value's range is -1 to 1.
fn direction_from_switch(switch: GameControllerSwitchPosition) -> (i32, i32) {
    match switch {
        GameControllerSwitchPosition::Up => (0, 1),
        GameControllerSwitchPosition::Down => (0, -1),
        GameControllerSwitchPosition::Right => (1, 0),
        GameControllerSwitchPosition::Left => (-1, 0),
        GameControllerSwitchPosition::UpLeft => (-1, 1),
        GameControllerSwitchPosition::UpRight => (1, 1),
        GameControllerSwitchPosition::DownLeft => (-1, -1),
        GameControllerSwitchPosition::DownRight => (1, -1),
        _ => (0, 0),
    }
}

#[derive(Clone)]
enum Reading {
    Raw(RawGamepadReading),
    Gamepad(GamepadReading),
}

impl Reading {
    fn time(&self) -> u64 {
        match self {
            Reading::Raw(r) => r.time,
            Reading::Gamepad(r) => r.Timestamp,
        }
    }

    fn update(&mut self, controller: &RawGameController) -> windows::core::Result<()> {
        match self {
            Reading::Raw(raw_reading) => {
                raw_reading.update(controller)?;
            }
            Reading::Gamepad(gamepad_reading) => {
                let gamepad: WgiGamepad = WgiGamepad::FromGameController(controller)?;
                *gamepad_reading = gamepad.GetCurrentReading()?;
            }
        }
        Ok(())
    }

    fn send_events_for_differences(
        old: &Self,
        new: &Self,
        controller: &RawGameController,
        tx: &Sender<WgiEvent>,
    ) {
        match (old, new) {
            // WGI RawGameController
            (Reading::Raw(old), Reading::Raw(new)) => {
                // Axis changes
                for index in 0..new.axes.len() {
                    if old.axes.get(index) != new.axes.get(index) {
                        // https://github.com/libsdl-org/SDL/blob/6af17369ca773155bd7f39b8801725c4a6d52e4f/src/joystick/windows/SDL_windows_gaming_input.c#L863
                        let value = ((new.axes[index] * 65535.0) - 32768.0) as i32;
                        let event_type = EventType::AxisValueChanged(
                            value,
                            crate::EvCode(EvCode {
                                kind: EvCodeKind::Axis,
                                index: index as u32,
                            }),
                        );
                        tx.send(WgiEvent::new(controller.clone(), event_type))
                            .unwrap()
                    }
                }
                for index in 0..new.buttons.len() {
                    if old.buttons.get(index) != new.buttons.get(index) {
                        let event_type = match new.buttons[index] {
                            true => EventType::ButtonPressed(crate::EvCode(EvCode {
                                kind: EvCodeKind::Button,
                                index: index as u32,
                            })),
                            false => EventType::ButtonReleased(crate::EvCode(EvCode {
                                kind: EvCodeKind::Button,
                                index: index as u32,
                            })),
                        };
                        tx.send(WgiEvent::new(controller.clone(), event_type))
                            .unwrap()
                    }
                }

                for index in 0..old.switches.len() {
                    let (old_x, old_y) = direction_from_switch(old.switches[index]);
                    let (new_x, new_y) = direction_from_switch(new.switches[index]);
                    if old_x != new_x {
                        let event_type = EventType::AxisValueChanged(
                            new_x,
                            crate::EvCode(EvCode {
                                kind: EvCodeKind::Switch,
                                index: (index * 2) as u32,
                            }),
                        );
                        tx.send(WgiEvent::new(controller.clone(), event_type))
                            .unwrap()
                    }
                    if old_y != new_y {
                        let event_type = EventType::AxisValueChanged(
                            -new_y,
                            crate::EvCode(EvCode {
                                kind: EvCodeKind::Switch,
                                index: (index * 2) as u32 + 1,
                            }),
                        );
                        tx.send(WgiEvent::new(controller.clone(), event_type))
                            .unwrap()
                    }
                }
            }
            // WGI Gamepad
            (Reading::Gamepad(old), Reading::Gamepad(new)) => {
                #[rustfmt::skip]
                let axes = [
                    (new.LeftTrigger, old.LeftTrigger, nec::AXIS_LT2, 1.0),
                    (new.RightTrigger, old.RightTrigger, nec::AXIS_RT2, 1.0),
                    (new.LeftThumbstickX, old.LeftThumbstickX, nec::AXIS_LSTICKX, 1.0),
                    (new.LeftThumbstickY, old.LeftThumbstickY, nec::AXIS_LSTICKY, -1.0),
                    (new.RightThumbstickX, old.RightThumbstickX, nec::AXIS_RSTICKX, 1.0),
                    (new.RightThumbstickY, old.RightThumbstickY, nec::AXIS_RSTICKY, -1.0),
                ];
                for (new, old, code, multiplier) in axes {
                    if new != old {
                        let _ = tx.send(WgiEvent::new(
                            controller.clone(),
                            EventType::AxisValueChanged(
                                (multiplier * new * i32::MAX as f64) as i32,
                                code,
                            ),
                        ));
                    }
                }

                for (current_button, ev_code) in WGI_TO_GILRS_BUTTON_MAP {
                    if (new.Buttons & current_button) != (old.Buttons & current_button) {
                        let _ = match new.Buttons & current_button != GamepadButtons::None {
                            true => tx.send(WgiEvent::new(
                                controller.clone(),
                                EventType::ButtonPressed(ev_code),
                            )),
                            false => tx.send(WgiEvent::new(
                                controller.clone(),
                                EventType::ButtonReleased(ev_code),
                            )),
                        };
                    }
                }
            }
            (a, b) => {
                warn!(
                    "WGI Controller changed from gamepad: {} to gamepad: {}. Could not compare \
                     last update.",
                    a.is_gamepad(),
                    b.is_gamepad()
                );
                #[cfg(debug_assertions)]
                panic!(
                    "Controllers shouldn't change type between updates, likely programmer error"
                );
            }
        }
    }

    fn is_gamepad(&self) -> bool {
        matches!(self, Reading::Gamepad(_))
    }

    /// Marslight: whether the controller was used since an earlier reading.
    /// Many sticks flicker by a step or two when nobody touches them.
    fn in_use(&self, earlier: &Self) -> bool {
        const FLICKER: f64 = 0.02;
        let moved = |(new, old): (&f64, &f64)| (new - old).abs() > FLICKER;
        match (self, earlier) {
            (Reading::Raw(new), Reading::Raw(old)) => {
                new.buttons != old.buttons
                    || new.switches != old.switches
                    || new.axes.iter().zip(&old.axes).any(moved)
            }
            (Reading::Gamepad(new), Reading::Gamepad(old)) => {
                let axes = |reading: &GamepadReading| {
                    [
                        reading.LeftTrigger,
                        reading.RightTrigger,
                        reading.LeftThumbstickX,
                        reading.LeftThumbstickY,
                        reading.RightThumbstickX,
                        reading.RightThumbstickY,
                    ]
                };
                new.Buttons != old.Buttons || axes(new).iter().zip(&axes(old)).any(moved)
            }
            _ => true,
        }
    }
}

#[derive(Debug)]
pub struct Gamepad {
    id: u32,
    name: String,
    uuid: Uuid,
    is_connected: bool,
    /// This is the generic controller handle without any mappings
    /// https://learn.microsoft.com/en-us/uwp/api/windows.gaming.input.rawgamecontroller
    raw_game_controller: RawGameController,
    /// An ID for this device that will survive disconnects and restarts.
    /// [NonRoamableIds](https://learn.microsoft.com/en-us/uwp/api/windows.gaming.input.rawgamecontroller.nonroamableid)
    ///
    /// Changes if plugged into a different port and is not the same between different applications
    /// or PCs.
    non_roamable_id: HSTRING,
    /// If the controller has a [Gamepad](https://learn.microsoft.com/en-us/uwp/api/windows.gaming.input.gamepad?view=winrt-22621)
    /// mapping, this is used to access the mapped values.
    wgi_gamepad: Option<WgiGamepad>,
    axes: Option<Vec<EvCode>>,
    buttons: Option<Vec<EvCode>>,
}

impl Gamepad {
    fn new(id: u32, raw_game_controller: RawGameController) -> Result<Gamepad, PlatformError> {
        let is_connected = true;

        let non_roamable_id = raw_game_controller
            .NonRoamableId()
            .map_err(|e| PlatformError::Other(Box::new(e)))?;

        // See if we can cast this to a windows definition of a gamepad
        let wgi_gamepad = WgiGamepad::FromGameController(&raw_game_controller).ok();
        let name = match raw_game_controller.DisplayName() {
            Ok(hstring) => hstring.to_string_lossy(),
            Err(_) => "unknown".to_string(),
        };

        let uuid = match wgi_gamepad.is_some() {
            true => Uuid::nil(),
            false => {
                let vendor_id = raw_game_controller.HardwareVendorId().unwrap_or(0).to_be();
                let product_id = raw_game_controller.HardwareProductId().unwrap_or(0).to_be();
                let version = 0;

                // SDL uses the SDL_HARDWARE_BUS_BLUETOOTH bustype for IsWireless devices:
                // https://github.com/libsdl-org/SDL/blob/294ccba0a23b37fffef62189423444f93732e565/src/joystick/windows/SDL_windows_gaming_input.c#L335-L338
                // In my testing though, it caused my controllers to not find mappings.
                // SDL only uses their WGI implementation for UWP apps so I guess it hasn't been
                // used enough for people to submit mappings with the different bustype.
                let bustype = SDL_HARDWARE_BUS_USB.to_be();

                Uuid::from_fields(
                    bustype,
                    vendor_id,
                    0,
                    &[
                        (product_id >> 8) as u8,
                        product_id as u8,
                        0,
                        0,
                        (version >> 8) as u8,
                        version as u8,
                        0,
                        0,
                    ],
                )
            }
        };

        let mut gamepad = Gamepad {
            id,
            name,
            uuid,
            is_connected,
            raw_game_controller,
            non_roamable_id,
            wgi_gamepad,
            axes: None,
            buttons: None,
        };

        if gamepad.wgi_gamepad.is_none() {
            gamepad.collect_axes_and_buttons();
        }

        Ok(gamepad)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn uuid(&self) -> Uuid {
        self.uuid
    }

    pub fn vendor_id(&self) -> Option<u16> {
        self.raw_game_controller.HardwareVendorId().ok()
    }

    pub fn product_id(&self) -> Option<u16> {
        self.raw_game_controller.HardwareProductId().ok()
    }

    pub fn is_connected(&self) -> bool {
        self.is_connected
    }

    pub fn power_info(&self) -> PowerInfo {
        self.power_info_err().unwrap_or(PowerInfo::Unknown)
    }

    /// Using this function so we can easily map errors to unknown
    fn power_info_err(&self) -> windows::core::Result<PowerInfo> {
        if !self.raw_game_controller.IsWireless()? {
            return Ok(PowerInfo::Wired);
        }
        let report: BatteryReport = self.raw_game_controller.TryGetBatteryReport()?;
        let status: BatteryStatus = report.Status()?;

        let power_info = match status {
            BatteryStatus::Discharging | BatteryStatus::Charging => {
                let full = report.FullChargeCapacityInMilliwattHours()?.GetInt32()? as f32;
                let remaining = report.RemainingCapacityInMilliwattHours()?.GetInt32()? as f32;
                let percent: u8 = ((remaining / full) * 100.0) as u8;
                match status {
                    _ if percent == 100 => PowerInfo::Charged,
                    BatteryStatus::Discharging => PowerInfo::Discharging(percent),
                    BatteryStatus::Charging => PowerInfo::Charging(percent),
                    _ => unreachable!(),
                }
            }
            BatteryStatus::NotPresent => PowerInfo::Wired,
            BatteryStatus::Idle => PowerInfo::Charged,
            BatteryStatus(_) => PowerInfo::Unknown,
        };
        Ok(power_info)
    }

    pub fn is_ff_supported(&self) -> bool {
        self.wgi_gamepad.is_some()
            && self
                .raw_game_controller
                .ForceFeedbackMotors()
                .ok()
                .map(|motors| motors.First())
                .is_some()
    }

    pub fn ff_device(&self) -> Option<FfDevice> {
        Some(FfDevice::new(self.id, self.wgi_gamepad.clone()))
    }

    pub fn buttons(&self) -> &[EvCode] {
        match &self.buttons {
            None => &native_ev_codes::BUTTONS,
            Some(buttons) => buttons,
        }
    }

    pub fn axes(&self) -> &[EvCode] {
        match &self.axes {
            None => &native_ev_codes::AXES,
            Some(axes) => axes,
        }
    }

    pub(crate) fn axis_info(&self, nec: EvCode) -> Option<&AxisInfo> {
        // If it isn't a Windows "Gamepad" then return what we want SDL mappings to be able to use
        if self.wgi_gamepad.is_none() {
            return match nec.kind {
                EvCodeKind::Button => None,
                EvCodeKind::Axis => Some(&AxisInfo {
                    min: i16::MIN as i32,
                    max: i16::MAX as i32,
                    deadzone: None,
                }),
                EvCodeKind::Switch => Some(&AxisInfo {
                    min: -1,
                    max: 1,
                    deadzone: None,
                }),
            };
        }

        // For Windows Gamepads, the triggers are 0.0 to 1.0 and the thumbsticks are -1.0 to 1.0
        // https://learn.microsoft.com/en-us/uwp/api/windows.gaming.input.gamepadreading#fields
        // Since Gilrs processes axis data as integers, the input has already been multiplied by
        // i32::MAX in the joy_value method.
        match nec {
            native_ev_codes::AXIS_LT2 | native_ev_codes::AXIS_RT2 => Some(&AxisInfo {
                min: 0,
                max: i32::MAX,
                deadzone: None,
            }),
            _ => Some(&AxisInfo {
                min: i32::MIN,
                max: i32::MAX,
                deadzone: None,
            }),
        }
    }

    fn collect_axes_and_buttons(&mut self) {
        let axis_count = self.raw_game_controller.AxisCount().unwrap() as u32;
        let button_count = self.raw_game_controller.ButtonCount().unwrap() as u32;
        let switch_count = self.raw_game_controller.SwitchCount().unwrap() as u32;
        self.buttons = Some(
            (0..button_count)
                .map(|index| EvCode {
                    kind: EvCodeKind::Button,
                    index,
                })
                .collect(),
        );
        self.axes = Some(
            (0..axis_count)
                .map(|index| EvCode {
                    kind: EvCodeKind::Axis,
                    index,
                })
                .chain(
                    // Treat switches as two axes
                    (0..switch_count).flat_map(|index| {
                        [
                            EvCode {
                                kind: EvCodeKind::Switch,
                                index: index * 2,
                            },
                            EvCode {
                                kind: EvCodeKind::Switch,
                                index: (index * 2) + 1,
                            },
                        ]
                    }),
                )
                .collect(),
        );
    }
}

#[cfg_attr(feature = "serde-serialize", derive(Serialize, Deserialize))]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
enum EvCodeKind {
    Button = 0,
    Axis,
    Switch,
}

impl Display for EvCodeKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            EvCodeKind::Button => "Button",
            EvCodeKind::Axis => "Axis",
            EvCodeKind::Switch => "Switch",
        }
        .fmt(f)
    }
}

#[cfg_attr(feature = "serde-serialize", derive(Serialize, Deserialize))]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct EvCode {
    kind: EvCodeKind,
    index: u32,
}

impl EvCode {
    pub fn into_u32(self) -> u32 {
        ((self.kind as u32) << 16) | self.index
    }
}

impl Display for EvCode {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "{}({})", self.kind, self.index)
    }
}

pub mod native_ev_codes {
    use super::{EvCode, EvCodeKind};

    pub const AXIS_LSTICKX: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 0,
    };
    pub const AXIS_LSTICKY: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 1,
    };
    pub const AXIS_RSTICKX: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 2,
    };
    pub const AXIS_LT2: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 3,
    };
    pub const AXIS_RT2: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 4,
    };
    pub const AXIS_RSTICKY: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 5,
    };
    pub const AXIS_RT: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 6,
    };
    pub const AXIS_LT: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 7,
    };
    pub const AXIS_LEFTZ: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 8,
    };
    pub const AXIS_RIGHTZ: EvCode = EvCode {
        kind: EvCodeKind::Axis,
        index: 9,
    };

    pub const AXIS_DPADX: EvCode = EvCode {
        kind: EvCodeKind::Switch,
        index: 0,
    };
    pub const AXIS_DPADY: EvCode = EvCode {
        kind: EvCodeKind::Switch,
        index: 1,
    };

    pub const BTN_WEST: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 0,
    };
    pub const BTN_SOUTH: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 1,
    };
    pub const BTN_EAST: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 2,
    };
    pub const BTN_NORTH: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 3,
    };
    pub const BTN_LT: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 4,
    };
    pub const BTN_RT: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 5,
    };
    pub const BTN_LT2: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 6,
    };
    pub const BTN_RT2: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 7,
    };
    pub const BTN_SELECT: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 8,
    };
    pub const BTN_START: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 9,
    };
    pub const BTN_LTHUMB: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 10,
    };
    pub const BTN_RTHUMB: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 11,
    };
    pub const BTN_MODE: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 12,
    };
    pub const BTN_C: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 13,
    };
    pub const BTN_Z: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: 14,
    };

    // The DPad for DS4 controllers is a hat/switch that gets mapped to the DPad native event
    // code buttons. These "buttons" don't exist on the DS4 controller, so it doesn't matter
    // what the index is, but if it overlaps with an existing button it will send the event
    // for the overlapping button as a dpad button instead of unknown.
    // By using a large index it should avoid this.
    pub const BTN_DPAD_UP: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: u32::MAX - 3,
    };
    pub const BTN_DPAD_RIGHT: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: u32::MAX - 2,
    };
    pub const BTN_DPAD_DOWN: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: u32::MAX - 1,
    };
    pub const BTN_DPAD_LEFT: EvCode = EvCode {
        kind: EvCodeKind::Button,
        index: u32::MAX,
    };

    pub(super) static BUTTONS: [EvCode; 14] = [
        BTN_WEST,
        BTN_SOUTH,
        BTN_EAST,
        BTN_NORTH,
        BTN_LT,
        BTN_RT,
        BTN_SELECT,
        BTN_START,
        BTN_LTHUMB,
        BTN_RTHUMB,
        BTN_DPAD_UP,
        BTN_DPAD_RIGHT,
        BTN_DPAD_DOWN,
        BTN_DPAD_LEFT,
    ];

    pub(super) static AXES: [EvCode; 6] = [
        AXIS_LSTICKX,
        AXIS_LSTICKY,
        AXIS_RSTICKX,
        AXIS_LT2,
        AXIS_RT2,
        AXIS_RSTICKY,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::core::{Error, HRESULT};

    /// A controller with buttons that a test presses and a cable that it cuts.
    #[derive(Default)]
    struct TestPad {
        id: &'static str,
        buttons: Cell<GamepadButtons>,
        time: Cell<u64>,
        broken: Cell<bool>,
    }

    impl TestPad {
        fn named(id: &'static str) -> Self {
            Self {
                id,
                ..Default::default()
            }
        }

        fn hold(&self, buttons: GamepadButtons) {
            self.buttons.set(buttons);
            self.time.set(self.time.get() + 1);
        }
    }

    impl Source for &TestPad {
        fn id(&self) -> windows::core::Result<HSTRING> {
            Ok(self.id.into())
        }

        fn read(&self) -> windows::core::Result<Reading> {
            if self.broken.get() {
                return Err(Error::from_hresult(HRESULT(-1)));
            }
            Ok(Reading::Gamepad(GamepadReading {
                Timestamp: self.time.get(),
                Buttons: self.buttons.get(),
                ..Default::default()
            }))
        }

        fn update(&self, reading: &mut Reading) -> windows::core::Result<()> {
            *reading = self.read()?;
            Ok(())
        }
    }

    /// Runs the loop of the thread. `between` takes the place of each wait and is
    /// told how many came before. Returns the waits that the loop asked for, and
    /// which controller changed to which buttons.
    fn run<'a>(
        pads: &[&'a TestPad],
        mut between: impl FnMut(usize) -> Option<Wake>,
    ) -> (Vec<Duration>, Vec<(&'a str, GamepadButtons)>) {
        let (mut waits, mut changes) = (Vec::new(), Vec::new());
        read_controllers(
            |controllers| controllers.extend_from_slice(pads),
            // Events come from the difference, so an equal pair is no change.
            |old, new, pad: &&TestPad| match (old, new) {
                (Reading::Gamepad(old), Reading::Gamepad(new)) if old.Buttons != new.Buttons => {
                    changes.push((pad.id, new.Buttons))
                }
                _ => {}
            },
            |pause| {
                waits.push(pause);
                between(waits.len() - 1)
            },
        );
        (waits, changes)
    }

    #[test]
    fn a_press_makes_the_thread_read_more_often() {
        let still = Duration::from_millis(EVENT_THREAD_SLEEP_TIME);
        let pad = TestPad::named("pad");
        let (waits, changes) = run(&[&pad], |round| {
            match round {
                0 => {}
                1 => pad.hold(GamepadButtons::A),
                _ => return Some(Wake::Stop),
            }
            None
        });
        assert_eq!(waits, [still, still, ACTIVE_SLEEP_TIME]);
        assert_eq!(changes, [("pad", GamepadButtons::A)]);

        let (waits, _) = run(&[], |round| match round {
            0 => Some(Wake::Added),
            _ => Some(Wake::Stop),
        });
        assert_eq!(waits, [EMPTY_WAIT_TIME, ACTIVE_SLEEP_TIME]);
    }

    #[test]
    fn a_controller_that_cannot_be_read_does_not_stop_the_others() {
        let (broken, pad) = (TestPad::named("broken"), TestPad::named("pad"));
        broken.broken.set(true);
        let (_, changes) = run(&[&broken, &pad], |round| {
            match round {
                0 => pad.hold(GamepadButtons::A),
                // It is read like any other once it answers.
                1 => broken.broken.set(false),
                2 => broken.hold(GamepadButtons::B),
                _ => return Some(Wake::Stop),
            }
            None
        });
        assert_eq!(
            changes,
            [("pad", GamepadButtons::A), ("broken", GamepadButtons::B)]
        );
    }

    #[test]
    fn failed_readings_neither_repeat_nor_lose_a_change() {
        let pad = TestPad::named("pad");
        let (_, changes) = run(&[&pad], |round| {
            match round {
                0 => pad.hold(GamepadButtons::A),
                1 => pad.broken.set(true),
                // An odd number of rounds, because each one swaps the readings.
                2..=3 => {}
                4 => {
                    pad.broken.set(false);
                    pad.hold(GamepadButtons::None);
                }
                _ => return Some(Wake::Stop),
            }
            None
        });
        assert_eq!(
            changes,
            [("pad", GamepadButtons::A), ("pad", GamepadButtons::None)]
        );
    }

    #[test]
    fn the_thread_waits_longer_when_nothing_moves() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let still = Duration::from_millis(EVENT_THREAD_SLEEP_TIME);
        assert_eq!(pause(false, None, start), EMPTY_WAIT_TIME);
        assert_eq!(pause(true, None, start), still);
        // A quiet moment in a game does not make the next press slow.
        assert_eq!(pause(true, Some(start), after(59)), ACTIVE_SLEEP_TIME);
        assert_eq!(pause(true, Some(start), after(60)), still);
        // A new controller counts as used before the list shows it. One that is
        // gone does not.
        assert_eq!(pause(false, Some(start), after(0)), ACTIVE_SLEEP_TIME);
        assert_eq!(pause(false, Some(start), after(1)), EMPTY_WAIT_TIME);
    }

    #[test]
    fn a_new_controller_ends_the_long_wait() {
        let (wake_tx, wake_rx) = mpsc::channel();
        let start = Instant::now();
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            wake_tx.send(Wake::Added).unwrap();
            wake_tx
        });
        assert_eq!(wait(&wake_rx, EMPTY_WAIT_TIME), Some(Wake::Added));
        assert!(start.elapsed() < EMPTY_WAIT_TIME);
        sender.join().unwrap().send(Wake::Stop).unwrap();
        assert_eq!(wait(&wake_rx, ACTIVE_SLEEP_TIME), Some(Wake::Stop));
    }

    #[test]
    fn a_flickering_stick_does_not_count_as_use() {
        let raw = |axis, button| {
            Reading::Raw(RawGamepadReading {
                axes: vec![0.5, axis],
                buttons: vec![false, button],
                switches: vec![GameControllerSwitchPosition::Center],
                time: 0,
            })
        };
        let step = 1.0 / 255.0;
        assert!(!raw(0.5 + 2.0 * step, false).in_use(&raw(0.5, false)));
        assert!(raw(0.5 + 8.0 * step, false).in_use(&raw(0.5, false)));
        assert!(raw(0.5, true).in_use(&raw(0.5, false)));

        let gamepad = |stick, buttons| {
            Reading::Gamepad(GamepadReading {
                RightThumbstickY: stick,
                Buttons: buttons,
                ..Default::default()
            })
        };
        let rest = gamepad(0.0, GamepadButtons::None);
        assert!(!gamepad(-0.01, GamepadButtons::None).in_use(&rest));
        assert!(gamepad(-0.05, GamepadButtons::None).in_use(&rest));
        assert!(gamepad(0.0, GamepadButtons::A).in_use(&rest));
    }
}
