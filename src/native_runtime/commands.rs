//! Commands, coalesced input and playback state shared with the UI thread.

use super::*;

pub(super) enum NativeRuntimeCommand {
    Input(crate::input::InputEvent),
    ReleaseInput { include_controllers: bool },
    Stop,
}

pub(super) const INPUT_QUEUE_CAPACITY: usize = 512;

/// The time for one typed character. Sunshine on Linux types it as about 30
/// key events, and a program that reads them can fall 64 behind before it
/// loses some. So a desktop may be busy for one frame at 60 Hz.
pub(super) const TYPING_STEP: Duration = Duration::from_millis(8);
/// Sunshine on Windows can pass keys through a driver and text around it. A
/// key needs a head start to arrive first.
pub(super) const KEY_BEFORE_TEXT: Duration = Duration::from_millis(20);

/// Keeps a typed character apart from the one before it and from the last key,
/// which can have gone out long before the text was there.
#[derive(Default)]
pub(super) struct TypingPace {
    last_key: Option<Instant>,
    last_text: Option<Instant>,
}

impl TypingPace {
    pub(super) fn sent(&mut self, command: &NativeRuntimeCommand, now: Instant) {
        use crate::input::InputEvent::{Keyboard, KeyboardExtended, Text};
        match command {
            NativeRuntimeCommand::Input(Text(_)) => self.last_text = Some(now),
            NativeRuntimeCommand::Input(Keyboard(_) | KeyboardExtended { .. })
            | NativeRuntimeCommand::ReleaseInput { .. } => self.last_key = Some(now),
            _ => {}
        }
    }

    fn left(&self, now: Instant) -> Duration {
        let left = |last: Option<Instant>, pause: Duration| {
            last.map_or(Duration::ZERO, |last| {
                pause.saturating_sub(now.saturating_duration_since(last))
            })
        };
        left(self.last_key, KEY_BEFORE_TEXT).max(left(self.last_text, TYPING_STEP))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputStart {
    Window,
    Direct,
}

/// Cumulative video measurements from a single stream's decoder worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoCounters {
    /// Encoded units reaching the worker, including recovery skips.
    pub received_frames: u64,
    /// Encoded video payload only, excluding transport and FEC overhead.
    pub encoded_bytes: u64,
    /// Gaps between delivered frame numbers. Local queuing and host skips
    /// can cause gaps too, so this is not a network packet loss count.
    pub missing_frames: u64,
    /// Units that found the queue to the decoder full. Everything up to the
    /// next keyframe is lost with them.
    pub overflows: u64,
    /// Decode attempts, including errors and buffered frames without output.
    pub decode_calls: u64,
    /// From the first packet of a frame to the start of its decode attempt.
    pub queue_us: u64,
    pub decode_us: u64,
    /// Failed units, including those that triggered keyframe recovery.
    pub decode_errors: u64,
    /// Host processing time summed only over frames with a measurement.
    pub host_latency_us: u64,
    pub host_latency_samples: u64,
    /// Decoded outputs superseded before the client took them.
    pub replaced_frames: u64,
    /// The part of them that never got pixels, because the worker was late.
    pub skipped_frames: u64,
}

#[cfg(video_player)]
impl VideoCounters {
    pub(super) fn receive(
        &mut self,
        previous: &mut Option<i32>,
        number: i32,
        bytes: usize,
        latency: u16,
    ) {
        self.received_frames += 1;
        self.encoded_bytes += bytes as u64;
        // Serial number arithmetic handles both signed and unsigned wrap.
        // Rebase on backwards jumps without charging an enormous gap.
        if let Some(last) = previous.replace(number) {
            let step = number.wrapping_sub(last);
            if step > 1 {
                self.missing_frames += (step - 1) as u64;
            }
        }
        // DECODE_UNIT.frameHostProcessingLatency is in tenths of a
        // millisecond. Zero means unavailable or a repeated frame.
        if latency != 0 {
            self.host_latency_us += u64::from(latency) * 100;
            self.host_latency_samples += 1;
        }
    }
}

/// Per-session measurements collected after media and input are processed.
/// A decoder is reported only after it has delivered pixels.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackStats {
    pub codec: Option<&'static str>,
    /// What the host was asked for. It can differ from the stored setting.
    pub bitrate_mbps: Option<u16>,
    pub decoder: Option<&'static str>,
    pub decoded_frames: u64,
    pub video: VideoCounters,
    /// From a finished picture to the window content that first contains it,
    /// summed over the pictures that got that far.
    pub draw_us: u64,
    pub drawn_frames: u64,
    /// Pictures the window took, but replaced with a newer one before it was
    /// drawn again. They come on top of `VideoCounters::replaced_frames`.
    pub undrawn_frames: u64,
    pub input_events: u64,
    #[cfg(feature = "audio-output")]
    pub audio: Option<crate::audio::AudioPlaybackStats>,
}

/// Whole microseconds. A sum of these lasts for longer than any stream.
#[cfg(video_player)]
pub(super) fn micros(duration: Duration) -> u64 {
    duration.as_micros() as u64
}

pub(super) struct RuntimeCommandQueue {
    pub(super) commands: Mutex<VecDeque<NativeRuntimeCommand>>,
    pub(super) playback: Mutex<PlaybackStats>,
    #[cfg(feature = "audio-output")]
    pub(super) audio_notice: Mutex<audio_worker::AudioNotice>,
    #[cfg(feature = "audio-output")]
    pub(super) audio_muted: std::sync::atomic::AtomicBool,
    #[cfg(feature = "audio-output")]
    pub(super) audio_position: std::sync::atomic::AtomicU8,
    #[cfg(feature = "audio-output")]
    pub(super) audio_volume: std::sync::atomic::AtomicU8,
    pub(super) latest_stats: Mutex<Option<NativeStats>>,
    /// The newest picture and the time it was finished.
    #[cfg(video_player)]
    pub(super) latest_frame: Mutex<Option<(crate::media::DecodedVideoFrame, Instant)>>,
    /// When the picture that the client took last was finished.
    #[cfg(video_player)]
    pub(super) taken_frame: Mutex<Option<Instant>>,
    /// The last undelivered change in decoder health. A state, so a newer one
    /// replaces it. Losing a recovery would leave an error on screen.
    #[cfg(video_player)]
    pub(super) video_notice: Mutex<Option<NativeRuntimeEvent>>,
    // At most one wakeup per stream. The pixels stay in latest_frame so a
    // busy player always gets the newest image without queuing stale frames.
    pub(super) frame_ready: (smol::channel::Sender<()>, smol::channel::Receiver<()>),
    pub(super) waker: OnceLock<mpsc::SyncSender<()>>,
    pub(super) open: std::sync::atomic::AtomicBool,
    pub(super) window_active: std::sync::atomic::AtomicBool,
    #[cfg(feature = "gamepad-input")]
    pub(super) gamepad_focus: Mutex<GamepadFocus>,
    #[cfg(feature = "gamepad-input")]
    pub(super) rumble: Mutex<RumbleLevels>,
    #[cfg(feature = "gamepad-input")]
    pub(super) shortcuts: Mutex<VecDeque<ControllerShortcut>>,
    /// The reader has given up, and the player does not know it yet.
    #[cfg(feature = "gamepad-input")]
    pub(super) controllers_lost: std::sync::atomic::AtomicBool,
    /// A text was dropped before its end, and the player does not know it yet.
    pub(super) text_dropped: std::sync::atomic::AtomicBool,
    /// Three bits per controller, one for each kind of request.
    unsupported_requests: std::sync::atomic::AtomicU64,
    pub(super) stop_requested: std::sync::atomic::AtomicBool,
    pub(super) idr_requested: std::sync::atomic::AtomicBool,
    /// GeForce Experience wants a text in one piece. common-c splits it, and
    /// waits more than 50 ms before each one.
    pub(super) whole_text: std::sync::atomic::AtomicBool,
}

impl RuntimeCommandQueue {
    #[cfg(test)]
    pub(super) fn new() -> Arc<Self> {
        Self::for_stream(InputStart::Direct, false)
    }

    pub(super) fn for_stream(start: InputStart, _background_gamepad: bool) -> Arc<Self> {
        let active = start == InputStart::Direct;
        Arc::new(Self {
            commands: Mutex::new(VecDeque::with_capacity(INPUT_QUEUE_CAPACITY)),
            playback: Mutex::new(PlaybackStats::default()),
            #[cfg(feature = "audio-output")]
            audio_notice: Mutex::default(),
            #[cfg(feature = "audio-output")]
            audio_muted: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "audio-output")]
            audio_position: std::sync::atomic::AtomicU8::new(
                crate::audio::AudioPosition::Direct.code(),
            ),
            #[cfg(feature = "audio-output")]
            audio_volume: std::sync::atomic::AtomicU8::new(100),
            latest_stats: Mutex::new(None),
            #[cfg(video_player)]
            latest_frame: Mutex::new(None),
            #[cfg(video_player)]
            taken_frame: Mutex::new(None),
            #[cfg(video_player)]
            video_notice: Mutex::new(None),
            frame_ready: smol::channel::bounded(1),
            waker: OnceLock::new(),
            open: std::sync::atomic::AtomicBool::new(true),
            window_active: std::sync::atomic::AtomicBool::new(active),
            #[cfg(feature = "gamepad-input")]
            gamepad_focus: Mutex::new(GamepadFocus::new(active, _background_gamepad)),
            #[cfg(feature = "gamepad-input")]
            rumble: Mutex::default(),
            #[cfg(feature = "gamepad-input")]
            shortcuts: Mutex::default(),
            #[cfg(feature = "gamepad-input")]
            controllers_lost: std::sync::atomic::AtomicBool::new(false),
            text_dropped: std::sync::atomic::AtomicBool::new(false),
            unsupported_requests: std::sync::atomic::AtomicU64::new(0),
            stop_requested: std::sync::atomic::AtomicBool::new(false),
            idr_requested: std::sync::atomic::AtomicBool::new(false),
            whole_text: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[cfg(video_player)]
    pub(super) fn present(&self, batch: crate::media::DecodedBatch) -> u64 {
        let Some(frame) = batch.latest else {
            return batch.replaced;
        };
        let superseded = self
            .latest_frame
            .lock()
            .expect("frame lock")
            .replace((frame, Instant::now()));
        // Wake once per empty-to-ready transition. Both the wake and the
        // destruction of the previous pixels happen outside the frame lock.
        if superseded.is_none() {
            self.notify_frame_ready();
        }
        batch.replaced + u64::from(superseded.is_some())
    }

    #[cfg(video_player)]
    pub(super) fn set_video_notice(&self, notice: NativeRuntimeEvent) {
        *self.video_notice.lock().expect("video notice") = Some(notice);
        self.notify_frame_ready();
    }

    #[cfg(video_player)]
    pub(super) fn notify_frame_ready(&self) {
        let _ = self.frame_ready.0.try_send(());
    }

    /// True the first time a host asks this controller for this feature.
    pub(super) fn first_unsupported(
        &self,
        controller_number: u16,
        capability: ControllerCapability,
    ) -> bool {
        let bit = 1 << (u32::from(controller_number % 16) * 3 + capability as u32);
        self.unsupported_requests.fetch_or(bit, Ordering::Relaxed) & bit == 0
    }

    pub(super) fn wake_worker(&self) {
        if let Some(waker) = self.waker.get() {
            let _ = waker.try_send(());
        }
    }

    pub(super) fn close(&self) {
        self.open.store(false, Ordering::Release);
    }

    pub(super) fn push(&self, command: NativeRuntimeCommand) -> bool {
        match command {
            NativeRuntimeCommand::Input(input) => self.push_input(input),
            NativeRuntimeCommand::Stop => self.request_stop(),
            command => {
                let mut commands = self.commands.lock().expect("runtime command queue lock");
                if !self.open.load(Ordering::Acquire) || commands.len() >= INPUT_QUEUE_CAPACITY {
                    return false;
                }
                commands.push_back(command);
                self.wake_worker();
                true
            }
        }
    }

    pub(super) fn request_stop(&self) -> bool {
        if !self.open.load(Ordering::Acquire) {
            return false;
        }
        self.stop_requested.store(true, Ordering::Release);
        self.wake_worker();
        true
    }

    pub(super) fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::Acquire)
    }

    pub(super) fn release_input_locked(
        &self,
        commands: &mut VecDeque<NativeRuntimeCommand>,
        include_controllers: bool,
    ) {
        // A pointer-only reset can be queued after focus loss. Keep the
        // stronger release, without deleting later authorised gamepad input.
        let mut release_controllers = include_controllers;
        commands.retain(|command| match command {
            NativeRuntimeCommand::ReleaseInput {
                include_controllers,
            } => {
                release_controllers |= *include_controllers;
                false
            }
            NativeRuntimeCommand::Input(input) => {
                if matches!(input, crate::input::InputEvent::Text(_)) {
                    self.text_dropped.store(true, Ordering::Release);
                }
                !include_controllers && is_controller_input(input)
            }
            _ => true,
        });
        // Always reserve one place for this coalesced control command.
        commands.push_front(NativeRuntimeCommand::ReleaseInput {
            include_controllers: release_controllers,
        });
        self.wake_worker();
    }

    /// Lets go of all keys and buttons although the stream keeps the focus. A
    /// text that is being typed goes on, and so does what was done behind it.
    pub(super) fn release_input(&self) {
        let mut commands = self.commands.lock().expect("runtime command queue lock");
        if !commands.iter().any(is_text) || commands.len() + 2 > INPUT_QUEUE_CAPACITY {
            return self.release_input_locked(&mut commands, false);
        }
        // The one behind is for keys and buttons that still wait for the text.
        // Their own release does not come any more.
        let release = || NativeRuntimeCommand::ReleaseInput {
            include_controllers: false,
        };
        commands.push_front(release());
        commands.push_back(release());
        self.wake_worker();
    }

    pub(super) fn is_typing(&self) -> bool {
        let commands = self.commands.lock().expect("runtime command queue lock");
        commands.iter().any(is_text)
    }

    /// Drops only the text. Returns whether there was any left.
    pub(super) fn stop_typing(&self) -> bool {
        let mut commands = self.commands.lock().expect("runtime command queue lock");
        let queued = commands.len();
        commands.retain(|command| !is_text(command));
        commands.len() < queued
    }

    /// Drop what was typed and clicked while the host was still starting the
    /// stream. It would land on a desktop that the user has not seen yet.
    /// Controllers stay connected, each with its latest state only.
    pub(super) fn discard_early_input(&self) {
        use crate::input::InputEvent::Controller;

        let mut commands = self.commands.lock().expect("runtime command queue lock");
        self.release_input_locked(&mut commands, false);
        let mut seen = 0_u32;
        let newest_first = std::mem::take(&mut *commands).into_iter().rev();
        for command in newest_first {
            if let NativeRuntimeCommand::Input(Controller(state)) = &command {
                let controller = 1_u32
                    .checked_shl(state.controller_number.into())
                    .unwrap_or(0);
                if seen & controller != 0 {
                    continue;
                }
                seen |= controller;
            }
            commands.push_front(command);
        }
    }

    pub(super) fn push_input(&self, input: crate::input::InputEvent) -> bool {
        let commands = self.commands.lock().expect("runtime command queue lock");
        self.push_input_locked(commands, input)
    }

    /// For senders on other threads than the one that reports focus. Checking
    /// under the queue lock leaves no gap between a focus loss and its release.
    pub(super) fn push_window_input(&self, input: crate::input::InputEvent) -> bool {
        let commands = self.commands.lock().expect("runtime command queue lock");
        self.window_active.load(Ordering::Acquire) && self.push_input_locked(commands, input)
    }

    fn push_input_locked(
        &self,
        mut commands: std::sync::MutexGuard<'_, VecDeque<NativeRuntimeCommand>>,
        input: crate::input::InputEvent,
    ) -> bool {
        if !self.open.load(Ordering::Acquire) {
            return false;
        }
        if coalesce_input(&mut commands, &input) {
            self.wake_worker();
            return true;
        }
        while commands.len() >= INPUT_QUEUE_CAPACITY {
            if is_loss_tolerant_input(&input) {
                return true;
            }
            let Some(index) = commands.iter().position(|command| {
                matches!(
                    command,
                    NativeRuntimeCommand::Input(queued) if is_loss_tolerant_input(queued)
                )
            }) else {
                use crate::input::{ButtonAction::Release, InputEvent, KeyboardEvent};
                if let InputEvent::Controller(state) = &input {
                    return replace_controller_state(&mut commands, state);
                }
                if matches!(
                    input,
                    InputEvent::Keyboard(KeyboardEvent {
                        action: Release,
                        ..
                    }) | InputEvent::KeyboardExtended {
                        event: KeyboardEvent {
                            action: Release,
                            ..
                        },
                        ..
                    } | InputEvent::MouseButton {
                        action: Release,
                        ..
                    }
                ) {
                    self.release_input_locked(&mut commands, false);
                    return true;
                }
                return false;
            };
            commands.remove(index);
        }
        commands.push_back(NativeRuntimeCommand::Input(input));
        self.wake_worker();
        true
    }

    /// Queues a text behind the releases of the keys that would change it.
    /// Both go in together, so the worker sees that they belong together.
    pub(super) fn push_text(&self, releases: Vec<crate::input::InputEvent>, text: String) -> bool {
        let mut commands = self.commands.lock().expect("runtime command queue lock");
        if !self.open.load(Ordering::Acquire)
            || commands.len() + releases.len() >= INPUT_QUEUE_CAPACITY
        {
            return false;
        }
        let text = crate::input::InputEvent::Text(text);
        let inputs = releases.into_iter().chain([text]);
        commands.extend(inputs.map(NativeRuntimeCommand::Input));
        self.wake_worker();
        true
    }

    /// The next commands to carry out. A text comes one character at a time,
    /// each in a batch of its own. `type_character` decides what goes on
    /// meanwhile.
    pub(super) fn drain_batch(&self, limit: usize) -> Vec<NativeRuntimeCommand> {
        use crate::input::InputEvent::Text;
        let mut commands = self.commands.lock().expect("runtime command queue lock");
        let whole_text = self.whole_text.load(Ordering::Relaxed);
        let mut batch = Vec::new();
        while batch.len() < limit {
            match commands.pop_front() {
                Some(NativeRuntimeCommand::Input(Text(text))) if !whole_text => {
                    if batch.is_empty() {
                        type_character(text, &mut commands, &mut batch);
                    } else {
                        commands.push_front(NativeRuntimeCommand::Input(Text(text)));
                    }
                    break;
                }
                Some(command) => batch.push(command),
                None => break,
            }
        }
        if !commands.is_empty() {
            self.wake_worker();
        }
        batch
    }

    /// How long to wait before the next batch, if a character is next.
    pub(super) fn pause_before_text(&self, pace: &TypingPace, now: Instant) -> Duration {
        let commands = self.commands.lock().expect("runtime command queue lock");
        if self.whole_text.load(Ordering::Relaxed) || !commands.front().is_some_and(is_text) {
            return Duration::ZERO;
        }
        pace.left(now)
    }
}

fn is_text(command: &NativeRuntimeCommand) -> bool {
    use crate::input::InputEvent::Text;
    matches!(command, NativeRuntimeCommand::Input(Text(_)))
}

/// Moves the first character of a text into the batch and puts the rest back.
/// One at a time, because Sunshine 2025.924 on Linux garbles two characters
/// in one packet, and Windows can merge two equal ones.
///
/// Keys and clicks that came after the text wait for its end, because an Enter
/// in the middle could send half a command. The pointer and controllers go on.
fn type_character(
    mut text: String,
    commands: &mut VecDeque<NativeRuntimeCommand>,
    batch: &mut Vec<NativeRuntimeCommand>,
) {
    use crate::input::InputEvent::{Keyboard, KeyboardExtended, MouseMove, MousePosition, Text};
    let Some(character) = text.chars().next() else {
        return;
    };
    let rest = text.split_off(character.len_utf8());
    match crate::keymap::key_for(character) {
        Some(key) => batch.extend(key.map(NativeRuntimeCommand::Input)),
        None => batch.push(NativeRuntimeCommand::Input(Text(text))),
    }
    if rest.is_empty() {
        return;
    }
    // A click and a wheel step belong where the pointer was at that time. The
    // wheel also depends on the keys, such as Ctrl.
    let (mut pointer_waits, mut wheel_waits) = (false, false);
    for _ in 0..commands.len() {
        let Some(command) = commands.pop_front() else {
            break;
        };
        let goes_on = match &command {
            NativeRuntimeCommand::Input(input) => match input {
                MouseMove { .. } | MousePosition { .. } => !pointer_waits,
                input if is_loss_tolerant_input(input) => !wheel_waits,
                input => is_controller_input(input),
            },
            _ => false,
        };
        if goes_on {
            batch.push(command);
            continue;
        }
        wheel_waits = true;
        pointer_waits |= !matches!(
            command,
            NativeRuntimeCommand::Input(Keyboard(_) | KeyboardExtended { .. } | Text(_))
                | NativeRuntimeCommand::ReleaseInput { .. }
        );
        commands.push_back(command);
    }
    commands.push_front(NativeRuntimeCommand::Input(Text(rest)));
}

pub(super) struct RuntimeCommandQueueGuard(pub(super) Arc<RuntimeCommandQueue>);

impl Drop for RuntimeCommandQueueGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn is_controller_input(input: &crate::input::InputEvent) -> bool {
    use crate::input::InputEvent::{Controller, ControllerArrival, ControllerBattery};
    matches!(
        input,
        Controller(_) | ControllerArrival(_) | ControllerBattery(_)
    )
}

fn is_loss_tolerant_input(input: &crate::input::InputEvent) -> bool {
    matches!(
        input,
        crate::input::InputEvent::MouseMove { .. }
            | crate::input::InputEvent::MousePosition { .. }
            | crate::input::InputEvent::HighResScroll { .. }
            | crate::input::InputEvent::HighResHorizontalScroll { .. }
    )
}

fn coalesce_input(
    commands: &mut VecDeque<NativeRuntimeCommand>,
    input: &crate::input::InputEvent,
) -> bool {
    if let crate::input::InputEvent::Controller(state) = input {
        return coalesce_controller_state(commands, state);
    }
    let Some(NativeRuntimeCommand::Input(last)) = commands.back_mut() else {
        return false;
    };
    match input {
        crate::input::InputEvent::MouseMove { delta_x, delta_y } => {
            let crate::input::InputEvent::MouseMove {
                delta_x: previous_x,
                delta_y: previous_y,
            } = last
            else {
                return false;
            };
            // A sum past one packet starts a second one. Cutting it off here
            // would lose distance the hand has really travelled.
            let (Some(x), Some(y)) = (
                previous_x.checked_add(*delta_x),
                previous_y.checked_add(*delta_y),
            ) else {
                return false;
            };
            (*previous_x, *previous_y) = (x, y);
            true
        }
        crate::input::InputEvent::MousePosition {
            x,
            y,
            reference_width,
            reference_height,
        } => {
            let crate::input::InputEvent::MousePosition {
                reference_width: previous_width,
                reference_height: previous_height,
                ..
            } = last
            else {
                return false;
            };
            if *previous_width != *reference_width || *previous_height != *reference_height {
                return false;
            }
            *last = crate::input::InputEvent::MousePosition {
                x: *x,
                y: *y,
                reference_width: *reference_width,
                reference_height: *reference_height,
            };
            true
        }
        crate::input::InputEvent::HighResScroll { amount } => {
            let crate::input::InputEvent::HighResScroll { amount: previous } = last else {
                return false;
            };
            let Some(sum) = previous.checked_add(*amount) else {
                return false;
            };
            *previous = sum;
            true
        }
        crate::input::InputEvent::HighResHorizontalScroll { amount } => {
            let crate::input::InputEvent::HighResHorizontalScroll { amount: previous } = last
            else {
                return false;
            };
            let Some(sum) = previous.checked_add(*amount) else {
                return false;
            };
            *previous = sum;
            true
        }
        _ => false,
    }
}

/// Only the newest axes matter while a controller's buttons stay the same.
/// Other controllers and pointer motion in between are independent of it.
fn coalesce_controller_state(
    commands: &mut VecDeque<NativeRuntimeCommand>,
    state: &crate::input::ControllerEvent,
) -> bool {
    let queued = commands
        .iter_mut()
        .rev()
        .map_while(|command| match command {
            NativeRuntimeCommand::Input(crate::input::InputEvent::Controller(queued)) => {
                Some(Some(queued))
            }
            NativeRuntimeCommand::Input(input) if is_loss_tolerant_input(input) => Some(None),
            _ => None,
        })
        .flatten()
        .find(|queued| queued.controller_number == state.controller_number);
    match queued {
        Some(queued)
            if queued.button_flags == state.button_flags
                && queued.active_gamepad_mask == state.active_gamepad_mask =>
        {
            *queued = *state;
            true
        }
        _ => false,
    }
}

/// With no room left, give up the last button change instead of the present
/// state. A lost final state would leave a stick or button held on the host.
fn replace_controller_state(
    commands: &mut VecDeque<NativeRuntimeCommand>,
    state: &crate::input::ControllerEvent,
) -> bool {
    let queued = commands.iter_mut().rev().find_map(|command| match command {
        NativeRuntimeCommand::Input(crate::input::InputEvent::Controller(queued))
            if queued.controller_number == state.controller_number =>
        {
            Some(queued)
        }
        _ => None,
    });
    if let Some(queued) = queued {
        *queued = *state;
        return true;
    }
    false
}
