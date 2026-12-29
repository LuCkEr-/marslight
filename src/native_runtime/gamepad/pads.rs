//! The controllers of one stream: the slot each has on the host, the state
//! the host was last given, and the input that stays on this computer.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Instant, SystemTime},
};

use super::{
    super::{
        ControllerShortcut, GamepadSender, NativeRuntimeCommand, commands::RuntimeCommandQueue,
    },
    mouse::{self, PadMouse},
    rumble::MotorLevels,
};
use crate::input::{ControllerArrivalEvent, ControllerBatteryEvent, ControllerEvent, InputEvent};

pub(super) const A: i32 = 0x1000;
pub(super) const B: i32 = 0x2000;
const X: i32 = 0x4000;
const Y: i32 = 0x8000;
const START: i32 = 0x0010;
const SELECT: i32 = 0x0020;
const LEFT_BUMPER: i32 = 0x0100;
const RIGHT_BUMPER: i32 = 0x0200;
const GUIDE: i32 = 0x0400;

/// Every button above plus the D-pad and the stick clicks.
const ALL_BUTTONS: u32 = 0xf7ff;

const CAP_ANALOG_TRIGGERS: u16 = 0x01;
const CAP_RUMBLE: u16 = 0x02;
const CAP_BATTERY: u16 = 0x40;

const TYPE_XBOX: u8 = 0x01;
const TYPE_PLAYSTATION: u8 = 0x02;
const TYPE_NINTENDO: u8 = 0x03;

const BATTERY_UNKNOWN: (u8, u8) = (0x00, 0xff);

const MAX_SLOTS: u8 = 16;

/// A connected controller, described in the terms the host understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PadInfo {
    pub(super) id: usize,
    pub(super) controller_type: u8,
    pub(super) capabilities: u16,
    pub(super) buttons: u32,
    pub(super) battery: (u8, u8),
}

impl PadInfo {
    pub(super) fn new(id: gilrs::GamepadId, gamepad: &gilrs::Gamepad<'_>) -> Self {
        Self {
            id: id.into(),
            controller_type: controller_type(gamepad.name()),
            capabilities: capabilities(gamepad.is_ff_supported()),
            // Windows keeps the Guide button of Xbox controllers to itself.
            buttons: match gamepad.button_code(gilrs::Button::Mode) {
                Some(_) => ALL_BUTTONS,
                None => ALL_BUTTONS & !GUIDE as u32,
            },
            battery: battery_info(gamepad.power_info()),
        }
    }
}

fn capabilities(rumble: bool) -> u16 {
    CAP_ANALOG_TRIGGERS | CAP_BATTERY | if rumble { CAP_RUMBLE } else { 0 }
}

fn controller_type(name: &str) -> u8 {
    let name = name.to_ascii_lowercase();
    if name.contains("playstation")
        || name.contains("dualsense")
        || name.contains("dualshock")
        || name.contains("ps4")
        || name.contains("ps5")
    {
        TYPE_PLAYSTATION
    } else if name.contains("nintendo") || name.contains("switch") {
        TYPE_NINTENDO
    } else {
        TYPE_XBOX
    }
}

pub(in crate::native_runtime) fn battery_info(power_info: gilrs::PowerInfo) -> (u8, u8) {
    match power_info {
        gilrs::PowerInfo::Unknown => BATTERY_UNKNOWN,
        gilrs::PowerInfo::Wired => (0x01, 0xff),
        gilrs::PowerInfo::Discharging(percentage) => (0x02, percentage),
        gilrs::PowerInfo::Charging(percentage) => (0x03, percentage),
        gilrs::PowerInfo::Charged => (0x05, 100),
    }
}

/// The part of a gilrs event that changes controller state.
#[derive(Debug, Clone, Copy)]
pub(super) enum PadInput {
    Button(gilrs::Button, bool),
    Value(gilrs::Button, f32),
    Axis(gilrs::Axis, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::native_runtime) struct PadOptions {
    pub(in crate::native_runtime) swap_face_buttons: bool,
    pub(in crate::native_runtime) mouse: bool,
    pub(in crate::native_runtime) multiple: bool,
    pub(in crate::native_runtime) persist: bool,
}

impl From<crate::protocol::StreamSettings> for PadOptions {
    fn from(settings: crate::protocol::StreamSettings) -> Self {
        Self {
            swap_face_buttons: settings.swap_face_buttons,
            mouse: settings.gamepad_mouse,
            multiple: settings.multi_controller,
            persist: settings.persist_gamepads,
        }
    }
}

struct Pad {
    info: PadInfo,
    /// What the controller reads. The mask is filled in when it is sent.
    state: ControllerEvent,
    sent: Option<ControllerEvent>,
    /// Start went down alone and nothing else has been touched since.
    start_held: Option<Instant>,
    /// A local shortcut fired. The host sees a neutral controller until all
    /// buttons are up, so it never receives the rest of the combination.
    muted: bool,
    mouse: Option<PadMouse>,
}

impl Pad {
    fn new(slot: u8, info: PadInfo) -> Self {
        Self {
            info,
            state: neutral(slot, 0),
            sent: None,
            start_held: None,
            muted: false,
            mouse: None,
        }
    }

    fn slot(&self) -> u8 {
        self.state.controller_number
    }

    fn apply(&mut self, input: PadInput, swap_face_buttons: bool) {
        match input {
            PadInput::Button(button, pressed) => {
                if let Some(flag) = button_flag(button, swap_face_buttons) {
                    if pressed {
                        self.state.button_flags |= flag;
                    } else {
                        self.state.button_flags &= !flag;
                    }
                }
            }
            // Analog triggers also produce button events at a threshold. Only
            // the value counts, or a trigger would jump to its end stop there.
            PadInput::Value(button, value) => {
                let value = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                match button {
                    gilrs::Button::LeftTrigger2 => self.state.left_trigger = value,
                    gilrs::Button::RightTrigger2 => self.state.right_trigger = value,
                    _ => {}
                }
            }
            PadInput::Axis(axis, value) => {
                let value = (value.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                match axis {
                    gilrs::Axis::LeftStickX => self.state.left_stick_x = value,
                    gilrs::Axis::LeftStickY => self.state.left_stick_y = value,
                    gilrs::Axis::RightStickX => self.state.right_stick_x = value,
                    gilrs::Axis::RightStickY => self.state.right_stick_y = value,
                    _ => {}
                }
            }
        }
    }

    /// Handle the combinations that act on this computer.
    fn react(
        &mut self,
        before: i32,
        now: Instant,
        options: PadOptions,
        sender: &GamepadSender<'_>,
    ) -> Option<ControllerShortcut> {
        let flags = self.state.button_flags;
        if flags == 0 {
            self.muted = false;
        }
        if !self.muted
            && flags & !before != 0
            && let Some(shortcut) = shortcut(flags)
        {
            self.muted = true;
            self.start_held = None;
            return Some(shortcut);
        }
        if options.mouse && !self.muted {
            if let Some(mouse) = &mut self.mouse {
                send_all(sender, mouse.click(before, flags));
            }
            self.track_start(before, now, sender);
        }
        None
    }

    /// A long press on Start alone switches mouse mode when it ends. Until
    /// then the host sees an ordinary press, so games lose no time on Start.
    fn track_start(&mut self, before: i32, now: Instant, sender: &GamepadSender<'_>) {
        let flags = self.state.button_flags;
        let alone = flags & !START == 0
            && self.state.left_trigger < 0x20
            && self.state.right_trigger < 0x20
            && mouse::sticks_at_rest(&self.state);
        if !alone {
            self.start_held = None;
        } else if flags & !before == START {
            self.start_held = Some(now);
        } else if flags == 0
            && let Some(since) = self.start_held.take()
            && now.saturating_duration_since(since) >= mouse::LONG_PRESS
        {
            match self.mouse.take() {
                Some(mouse) => send_all(sender, mouse.release()),
                None => self.mouse = Some(PadMouse::new(now)),
            }
        }
    }

    /// Bring the host up to date if its view of this controller is stale.
    fn flush(&mut self, sender: &GamepadSender<'_>, mask: u16) {
        let mut state = if self.muted || self.mouse.is_some() {
            neutral(self.slot(), mask)
        } else {
            self.state
        };
        state.active_gamepad_mask = mask;
        if self.sent != Some(state) && send(sender, InputEvent::Controller(state)) {
            self.sent = Some(state);
        }
    }

    fn announce(&mut self, sender: &GamepadSender<'_>, mask: u16) {
        self.sent = None;
        announce(sender, self.slot(), mask, &self.info);
        self.flush(sender, mask);
    }
}

pub(super) struct StreamPads {
    queue: Arc<RuntimeCommandQueue>,
    options: PadOptions,
    revision: u64,
    pads: Vec<Pad>,
    /// Connected controllers without a slot, next in line first.
    waiting: Vec<PadInfo>,
    /// Slots that hold a controller on the host.
    announced: u16,
}

impl StreamPads {
    pub(super) fn new(
        queue: Arc<RuntimeCommandQueue>,
        options: PadOptions,
        connected: &[PadInfo],
    ) -> Self {
        Self::seated(queue, options, connected, 0)
    }

    /// Follow a new reader. The host sees every button released, and loses
    /// the controllers that the new reader does not find.
    pub(super) fn restart(&mut self, connected: &[PadInfo]) {
        let queue = Arc::clone(&self.queue);
        *self = Self::seated(queue, self.options, connected, self.announced);
    }

    /// Nobody reads the controllers any more.
    pub(super) fn lost_reader(&mut self) {
        self.queue.controllers_lost.store(true, Ordering::Release);
        self.restart(&[]);
    }

    fn seated(
        queue: Arc<RuntimeCommandQueue>,
        options: PadOptions,
        connected: &[PadInfo],
        announced: u16,
    ) -> Self {
        let mut stream = Self {
            revision: queue.gamepad_sender().revision(),
            queue: Arc::clone(&queue),
            options,
            pads: Vec::new(),
            waiting: Vec::new(),
            announced,
        };
        for info in connected {
            stream.seat(*info);
        }
        stream.announce_all(&queue.gamepad_sender());
        stream
    }

    /// Slots the host should show as connected. A kept slot counts even while
    /// no controller is attached to it.
    fn mask(&self) -> u16 {
        let kept = u16::from(self.options.persist);
        self.pads
            .iter()
            .fold(kept, |mask, pad| mask | 1 << pad.slot())
    }

    fn seat(&mut self, info: PadInfo) -> Option<usize> {
        let taken = self
            .pads
            .iter()
            .fold(0_u16, |mask, pad| mask | 1 << pad.slot());
        let Some(slot) = free_slot(taken, self.options.multiple) else {
            self.waiting.push(info);
            return None;
        };
        self.pads.push(Pad::new(slot, info));
        self.queue.rumble.lock().expect("rumble levels").clear(slot);
        Some(self.pads.len() - 1)
    }

    /// A revoke also queues the release of everything held on the host.
    /// Forget local state even if ownership came back in the same wait.
    fn follow_focus(&mut self, sender: &GamepadSender<'_>) {
        if sender.revision() == self.revision {
            return;
        }
        self.revision = sender.revision();
        for pad in &mut self.pads {
            *pad = Pad::new(pad.slot(), pad.info);
        }
        self.announce_all(sender);
    }

    fn announce_all(&mut self, sender: &GamepadSender<'_>) {
        if !sender.enabled() {
            return;
        }
        let mask = self.mask();
        for pad in &mut self.pads {
            pad.announce(sender, mask);
        }
        if self.options.persist && !self.pads.iter().any(|pad| pad.slot() == 0) {
            announce_persistent_gamepad(sender, mask);
        }
        // Controllers removed while another player had the input.
        let gone = self.announced & !mask;
        for slot in (0..MAX_SLOTS).filter(|slot| gone & 1 << slot != 0) {
            if send(sender, InputEvent::Controller(neutral(slot, mask))) {
                self.announced &= !(1 << slot);
            }
        }
        self.announced |= mask;
    }

    pub(super) fn connect(&mut self, info: PadInfo) {
        let known = self.pads.iter().map(|pad| pad.info.id);
        if known
            .chain(self.waiting.iter().map(|info| info.id))
            .any(|id| id == info.id)
        {
            return;
        }
        let queue = Arc::clone(&self.queue);
        let sender = queue.gamepad_sender();
        self.follow_focus(&sender);
        self.seat_and_announce(info, &sender);
    }

    fn seat_and_announce(&mut self, info: PadInfo, sender: &GamepadSender<'_>) {
        if let Some(index) = self.seat(info)
            && sender.enabled()
        {
            let mask = self.mask();
            self.pads[index].announce(sender, mask);
            self.announced |= mask;
        }
    }

    pub(super) fn disconnect(&mut self, id: usize) {
        self.waiting.retain(|info| info.id != id);
        let queue = Arc::clone(&self.queue);
        let sender = queue.gamepad_sender();
        self.follow_focus(&sender);
        let Some(index) = self.pads.iter().position(|pad| pad.info.id == id) else {
            return;
        };
        let pad = self.pads.remove(index);
        let slot = pad.slot();
        self.queue.rumble.lock().expect("rumble levels").clear(slot);
        if let Some(mouse) = pad.mouse {
            send_all(&sender, mouse.release());
        }
        // A successor or a kept slot leaves the bit set. The host then sees
        // released buttons instead of an unplugged controller.
        let successor = (!self.waiting.is_empty()).then(|| self.waiting.remove(0));
        let mut mask = self.mask();
        if successor.is_some() {
            mask |= 1 << slot;
        }
        if send(&sender, InputEvent::Controller(neutral(slot, mask))) {
            self.announced &= mask;
        }
        if let Some(info) = successor {
            self.seat_and_announce(info, &sender);
        }
    }

    pub(super) fn input(&mut self, id: usize, input: PadInput, time: SystemTime, now: Instant) {
        let queue = Arc::clone(&self.queue);
        let sender = queue.gamepad_sender();
        self.follow_focus(&sender);
        // Changes belong only to the player that owned the controller when
        // they were produced.
        if !sender.accepts(time) {
            return;
        }
        let mask = self.mask();
        let Some(pad) = self.pads.iter_mut().find(|pad| pad.info.id == id) else {
            return;
        };
        let before = pad.state.button_flags;
        pad.apply(input, self.options.swap_face_buttons);
        let shortcut = pad.react(before, now, self.options, &sender);
        // Every button edge must reach the host. Axes read together wait for
        // the tick that follows and travel as one state.
        if pad.state.button_flags != before {
            pad.flush(&sender, mask);
        }
        if let Some(shortcut) = shortcut {
            queue.request_shortcut(shortcut);
        }
    }

    pub(super) fn tick(&mut self, now: Instant) {
        let queue = Arc::clone(&self.queue);
        let sender = queue.gamepad_sender();
        self.follow_focus(&sender);
        if !sender.enabled() {
            return;
        }
        let mask = self.mask();
        for pad in &mut self.pads {
            if let Some(mouse) = &mut pad.mouse {
                send_all(&sender, mouse.step(&pad.state, now));
            }
            pad.flush(&sender, mask);
        }
    }

    pub(super) fn set_battery(&mut self, id: usize, battery: (u8, u8)) {
        if let Some(info) = self.waiting.iter_mut().find(|info| info.id == id) {
            info.battery = battery;
        }
        if let Some(pad) = self.pads.iter_mut().find(|pad| pad.info.id == id)
            && pad.info.battery != battery
        {
            pad.info.battery = battery;
            send_battery(&self.queue.gamepad_sender(), pad.slot(), battery);
        }
    }

    /// Whether the controllers belong to this stream right now.
    pub(super) fn has_input(&self) -> bool {
        self.queue.gamepad_sender().enabled()
    }

    pub(super) fn rumble(&self, id: usize) -> MotorLevels {
        let sender = self.queue.gamepad_sender();
        match self.pads.iter().find(|pad| pad.info.id == id) {
            Some(pad) if sender.enabled() && pad.info.capabilities & CAP_RUMBLE != 0 => self
                .queue
                .rumble
                .lock()
                .expect("rumble levels")
                .motors(sender.revision(), pad.slot()),
            _ => MotorLevels::default(),
        }
    }
}

/// The first controller always gets the first slot, even when that slot was
/// kept alive for it. Other controllers never move.
fn free_slot(taken: u16, multiple: bool) -> Option<u8> {
    let slots = if multiple { MAX_SLOTS } else { 1 };
    (0..slots).find(|slot| taken & 1 << slot == 0)
}

/// Exact combinations, the same as in Moonlight.
fn shortcut(flags: i32) -> Option<ControllerShortcut> {
    const LEAVE: i32 = START | SELECT | LEFT_BUMPER | RIGHT_BUMPER;
    const STATISTICS: i32 = SELECT | LEFT_BUMPER | RIGHT_BUMPER | X;
    match flags {
        LEAVE => Some(ControllerShortcut::Disconnect),
        STATISTICS => Some(ControllerShortcut::ToggleStatistics),
        _ => None,
    }
}

pub(in crate::native_runtime) fn button_flag(
    button: gilrs::Button,
    swap_face_buttons: bool,
) -> Option<i32> {
    let button = if swap_face_buttons {
        match button {
            gilrs::Button::South => gilrs::Button::East,
            gilrs::Button::East => gilrs::Button::South,
            gilrs::Button::West => gilrs::Button::North,
            gilrs::Button::North => gilrs::Button::West,
            button => button,
        }
    } else {
        button
    };
    Some(match button {
        gilrs::Button::South => A,
        gilrs::Button::East => B,
        gilrs::Button::West => X,
        gilrs::Button::North => Y,
        gilrs::Button::DPadUp => 0x0001,
        gilrs::Button::DPadDown => 0x0002,
        gilrs::Button::DPadLeft => 0x0004,
        gilrs::Button::DPadRight => 0x0008,
        gilrs::Button::Start => START,
        gilrs::Button::Select => SELECT,
        gilrs::Button::LeftThumb => 0x0040,
        gilrs::Button::RightThumb => 0x0080,
        gilrs::Button::LeftTrigger => LEFT_BUMPER,
        gilrs::Button::RightTrigger => RIGHT_BUMPER,
        gilrs::Button::LeftTrigger2 | gilrs::Button::RightTrigger2 => return None,
        gilrs::Button::Mode => GUIDE,
        gilrs::Button::C | gilrs::Button::Z | gilrs::Button::Unknown => return None,
    })
}

pub(super) fn neutral(controller_number: u8, active_gamepad_mask: u16) -> ControllerEvent {
    ControllerEvent {
        controller_number,
        active_gamepad_mask,
        button_flags: 0,
        left_trigger: 0,
        right_trigger: 0,
        left_stick_x: 0,
        left_stick_y: 0,
        right_stick_x: 0,
        right_stick_y: 0,
    }
}

fn send(sender: &GamepadSender<'_>, event: InputEvent) -> bool {
    sender.send(NativeRuntimeCommand::Input(event))
}

fn send_all(sender: &GamepadSender<'_>, events: impl IntoIterator<Item = InputEvent>) {
    for event in events {
        send(sender, event);
    }
}

fn send_battery(sender: &GamepadSender<'_>, controller_number: u8, battery: (u8, u8)) {
    send(
        sender,
        InputEvent::ControllerBattery(ControllerBatteryEvent {
            controller_number,
            battery_state: battery.0,
            battery_percentage: battery.1,
        }),
    );
}

fn announce(sender: &GamepadSender<'_>, slot: u8, mask: u16, info: &PadInfo) {
    send(
        sender,
        InputEvent::ControllerArrival(ControllerArrivalEvent {
            controller_number: slot,
            active_gamepad_mask: mask,
            controller_type: info.controller_type,
            supported_button_flags: info.buttons,
            capabilities: info.capabilities,
        }),
    );
    send_battery(sender, slot, info.battery);
}

/// Hold the first slot on the host while no controller is attached. The host
/// keeps this description for the controller that takes the slot later, so it
/// promises what most controllers can do.
pub(in crate::native_runtime) fn announce_persistent_gamepad(
    sender: &GamepadSender<'_>,
    mask: u16,
) {
    let placeholder = PadInfo {
        id: usize::MAX,
        controller_type: TYPE_XBOX,
        capabilities: capabilities(true),
        buttons: ALL_BUTTONS,
        battery: BATTERY_UNKNOWN,
    };
    announce(sender, 0, mask, &placeholder);
    send(sender, InputEvent::Controller(neutral(0, mask)));
}

#[cfg(test)]
mod tests;
