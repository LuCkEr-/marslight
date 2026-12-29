//! Stream lifecycle: native events, focus and teardown.

use super::{Player, diagnostics, notices, typing};
#[cfg(feature = "audio-output")]
use crate::sound_output::SOUND_OUTPUT;
use crate::{
    players::{self, StreamEnd},
    scene_images::decoded_frame_to_render_image,
};
use gpui::{Context, Timer, Window};
use marslight::{
    keymap::HostKey,
    native_runtime::{ControllerShortcut, NativeRuntimeEvent, NativeStreamRuntime},
    protocol::StreamSettings,
    session::NativeEvent,
    streaming::recommend_bitrate,
};
use std::time::{Duration, Instant};

/// Shown once no picture has arrived for a second.
const VIDEO_INTERRUPTED: &str = "The video stopped. Waiting for a new picture from the host.";

impl Player {
    pub(crate) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.end_stream(StreamEnd::Disconnect, cx);
    }

    /// Every stream has its own view, and the library removes that view once
    /// the stream has stopped. What happens next is up to the library.
    pub(super) fn end_stream(&mut self, reason: StreamEnd, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.keep_awake.take();
        #[cfg(feature = "audio-output")]
        self.save_volume(cx);
        self.report(players::Status::Phase(players::Phase::Closing), cx);
        // A launch that is still waiting for the host holds nothing worth
        // waiting for. A native stream must stop first.
        if self.native_stream.is_none() {
            if let Some(message) = reason.failure() {
                marslight::log!("{message}");
            }
            let end = reason.before_the_stream();
            self.report(players::Status::Exited(end), cx);
            return;
        }
        self.notice = reason.failure().map(str::to_owned);
        #[cfg(feature = "audio-output")]
        {
            self.audio_notice = None;
        }
        self.notices = Default::default();
        self.has_input = false;
        self.system_keyboard_capture.take();
        self.held_keys.reset();
        self.typing = Default::default();
        if let Some(stream) = self.native_stream.take() {
            log_stream_end(&stream, reason.log_text());
            cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .spawn(async move { stream.stop() })
                    .await;
                let _ = view.update(cx, |player, cx| {
                    player.report(players::Status::Exited(reason), cx);
                });
            })
            .detach();
        }
        self.scene_images.latest = None;
        self.last_presented_frame = None;
        self.tone_mapped = false;
        self.native_connection_status = None;
        self.diagnostics = diagnostics::Diagnostics::default();
        self.native_bitrate_recommendation = None;
        self.stream_mouse.reset();
        self.pointer_capture.take();
        self.capture_wish.withdraw();
        cx.notify();
    }

    fn poll_native_events(&mut self, cx: &mut Context<Self>) -> bool {
        // Captured keys arrive as they are pressed. This picks up those that
        // had to wait for older input which then went elsewhere.
        self.forward_captured_keys(false);
        if let Some(capture) = &self.pointer_capture {
            capture.send_overdue_clicks();
        }
        let now = Instant::now();
        let events = self.next_events();
        let sampled = self.sample_diagnostics(now, cx);
        // The capture sends its motion by itself. It only needs a frame to
        // finish a request or to report that it ended.
        let capturing = self
            .pointer_capture
            .as_ref()
            .is_some_and(marslight::platform::PointerCapture::needs_poll);
        if self.visible && (sampled || capturing || !events.is_empty()) {
            cx.notify();
        }
        let mut end = None;
        for event in events {
            match self.handle_event(event, cx) {
                // Why the host ended the stream matters more than that the
                // user was about to.
                Some(StreamEnd::Disconnect) if end.is_some() => {}
                Some(reason) => end = Some(reason),
                None => {}
            }
        }
        if let Some(end) = end {
            self.end_stream(end, cx);
        } else if self.update_notices(now) && self.visible {
            cx.notify();
        }
        self.native_stream.is_some()
    }

    fn next_events(&self) -> Vec<NativeRuntimeEvent> {
        let mut events = Vec::new();
        while let Some(event) = self.native_stream.as_ref().and_then(|s| s.try_recv()) {
            events.push(event);
            // Return control to GPUI after picking up the latest image,
            // even if the worker has already produced the next one.
            if matches!(events.last(), Some(NativeRuntimeEvent::DecodedFrame(_))) {
                break;
            }
        }
        events
    }

    /// Records one sample per second. Returns whether it did.
    fn sample_diagnostics(&mut self, now: Instant, _cx: &mut Context<Self>) -> bool {
        let Some(stream) = self.native_stream.as_ref() else {
            return false;
        };
        if !self.diagnostics.due(now) {
            return false;
        }
        let playback = stream.playback_stats();
        #[cfg(feature = "audio-output")]
        {
            let channels = playback.audio.map(|a| a.channels);
            if self.sound.channels != channels {
                self.sound.channels = channels;
                _cx.notify();
            }
        }
        let sample = self.diagnostics.record(diagnostics::Snapshot {
            at: now,
            playback,
            transport: stream.cached_stats(),
            painted: self.scene_images.painted,
            draws: self.scene_images.draws,
            visible: self.visible,
            local_preview: stream.is_loopback(),
            poor: self.native_connection_status == Some(1),
        });
        let bitrate_mbps = playback.bitrate_mbps.unwrap_or(self.settings.bitrate_mbps);
        let requested = StreamSettings {
            bitrate_mbps,
            ..self.settings
        };
        self.native_bitrate_recommendation = sample
            .and_then(|sample| recommend_bitrate(requested, sample))
            .filter(|advice| advice.recommended_mbps < advice.configured_mbps);
        true
    }

    /// What the worker reports once the host streams, for tests with a computer
    /// that cannot. Call once the computer has answered the launch.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn pretend_live(&mut self, cx: &mut Context<Self>) {
        assert!(self.is_connecting());
        self.handle_connection_event(NativeEvent::ConnectionStarted, cx);
    }

    /// What the hook of Windows would report once this stream gets the keyboard.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn pretend_held(&mut self, keys: Vec<HostKey>) {
        self.held_before = keys;
    }

    /// The computer has answered the launch, and more has not happened yet.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn is_connecting(&self) -> bool {
        self.native_stream.is_some() && !self.connected
    }

    /// Returns why the stream is over, if this event ends it.
    fn handle_event(
        &mut self,
        event: NativeRuntimeEvent,
        cx: &mut Context<Self>,
    ) -> Option<StreamEnd> {
        match event {
            NativeRuntimeEvent::Core(event) => return self.handle_connection_event(event, cx),
            NativeRuntimeEvent::StartFailed(error) => {
                return Some(StreamEnd::Failed(format!(
                    "Could not start the stream. {error}"
                )));
            }
            NativeRuntimeEvent::VideoStopped(reason) => return Some(StreamEnd::Failed(reason)),
            NativeRuntimeEvent::ControllerShortcut(ControllerShortcut::Disconnect) => {
                return Some(StreamEnd::Disconnect);
            }
            NativeRuntimeEvent::ControllerShortcut(ControllerShortcut::ToggleStatistics) => {
                self.show_native_stats = !self.show_native_stats;
            }
            NativeRuntimeEvent::InputFailed(error) => {
                self.log_once(&format!("Input was not sent: {error}"));
                self.notice =
                    Some("Some input did not reach the host. Reconnect if this continues.".into());
            }
            NativeRuntimeEvent::TextDropped => {
                self.notice = Some("The rest of the text was not typed.".into());
            }
            NativeRuntimeEvent::ControllerCapabilityUnavailable {
                controller_number,
                capability,
            } => {
                // Games ask for these many times a second, and playing
                // without them is normal. Keep it out of the picture.
                self.log_once(&format!(
                    "The host asked for {} on controller {}, which Marslight does not support",
                    capability.label(),
                    u32::from(controller_number) + 1
                ));
            }
            NativeRuntimeEvent::DecodedFrame(frame) => {
                let (number, tone_mapped) = (frame.frame_number, frame.hdr);
                if self.visible
                    && is_newer_frame(self.last_presented_frame, number)
                    && let Some(image) = decoded_frame_to_render_image(frame)
                {
                    self.scene_images.latest = Some(image);
                    self.last_presented_frame = Some(number);
                    self.tone_mapped = tone_mapped;
                }
            }
            NativeRuntimeEvent::HdrUnavailable => {
                self.notice =
                    Some("This host cannot send HDR with these settings. Showing SDR.".into());
            }
            NativeRuntimeEvent::MediaFailed(error) => {
                self.log_once(&format!("Video interrupted: {error}"));
                self.notices
                    .set(notices::Source::Video, Some(VIDEO_INTERRUPTED));
            }
            NativeRuntimeEvent::MediaRecovered => {
                self.notices.set(notices::Source::Video, None);
            }
            #[cfg(feature = "audio-output")]
            NativeRuntimeEvent::AudioFailed(failure) => {
                self.log(format_args!("Audio playback stopped: {}", failure.error));
                self.audio_notice = Some(SOUND_OUTPUT.failed(failure.fault).into());
            }
            #[cfg(feature = "audio-output")]
            NativeRuntimeEvent::AudioRecovered => {
                self.log(format_args!("Audio playback resumed"));
                self.audio_notice = None;
            }
        }
        None
    }

    fn handle_connection_event(
        &mut self,
        event: NativeEvent,
        cx: &mut Context<Self>,
    ) -> Option<StreamEnd> {
        match event {
            NativeEvent::ConnectionStarted => {
                self.connected = true;
                self.report(players::Status::Phase(players::Phase::Live), cx);
                self.enter_stream_fullscreen(cx);
            }
            NativeEvent::ConnectionTerminated(error) => {
                return Some(terminated(error, self.host_http_port()));
            }
            NativeEvent::Status(status) => {
                if self.native_connection_status != Some(status) {
                    let quality = if status == 0 { "good" } else { "poor" };
                    self.log(format_args!("Connection quality is {quality}"));
                }
                self.native_connection_status = Some(status);
            }
            _ => {}
        }
        None
    }

    /// Returns whether time or a new hint changed the messages on screen.
    fn update_notices(&mut self, now: Instant) -> bool {
        use notices::Source;
        #[cfg(feature = "audio-output")]
        let audio = self.audio_notice.as_deref();
        #[cfg(not(feature = "audio-output"))]
        let audio = None;
        let slow = self.native_connection_status == Some(1);
        self.typing.long = self.typing.long
            && self
                .native_stream
                .as_ref()
                .is_some_and(NativeStreamRuntime::is_typing);
        let typing = self.typing.long.then_some(typing::IN_PROGRESS);
        self.notices.set(Source::Typing, typing);
        self.notices.set(Source::Audio, audio);
        self.notices
            .set(Source::Network, slow.then_some("Slow connection"));
        let hinted = self
            .notice
            .take()
            .is_some_and(|text| self.notices.hint(Source::Hint, &text));
        let on_screen = self.visible && self.window_active;
        self.notices.tick(now, on_screen) || hinted
    }

    fn host_http_port(&self) -> u16 {
        use marslight::backend::{HostAddress, MoonlightPorts};
        self.host
            .address
            .parse::<HostAddress>()
            .map_or(MoonlightPorts::default(), |address| address.ports())
            .http
    }

    /// A local preview would only show itself, so it stays in its window.
    fn enter_stream_fullscreen(&mut self, cx: &mut Context<Self>) {
        if !self.settings.start_fullscreen || self.remote_stream().is_none() {
            return;
        }
        if self.in_board() {
            self.report(players::Status::Fullscreen, cx);
        } else {
            self.fullscreen.stream_started();
        }
    }

    fn log(&self, message: std::fmt::Arguments<'_>) {
        let stream = self.native_stream.as_ref().map_or(0, |stream| stream.id());
        marslight::logging::write(stream, message);
    }

    fn log_once(&mut self, message: &str) -> bool {
        let first = self.notices.first_report(message);
        if first {
            self.log(format_args!("{message}"));
        }
        first
    }

    /// Some desktops have no way to keep the display on.
    pub(super) fn poll_keep_awake(&mut self, window: &Window) {
        let refusal = self.keep_awake.as_mut().and_then(|g| g.poll(window));
        if let Some(refusal) = refusal {
            self.log(format_args!("The display may go dark. {refusal}"));
        }
    }

    pub(super) fn start_native_event_pump(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        let Some(stream) = self.native_stream.as_ref() else {
            return;
        };
        let ready = stream.frame_notifications();
        // Video wakes the UI immediately. The timer is a ceiling on latency
        // for input, audio and connection events between video frames.
        let idle_interval =
            Duration::from_millis((1_000_u64 / u64::from(self.settings.fps.max(1))).clamp(4, 16));
        cx.spawn(async move |view, cx| {
            loop {
                let connected = smol::future::or(async { ready.recv().await.is_ok() }, async {
                    Timer::after(idle_interval).await;
                    true
                })
                .await;
                if !connected {
                    break;
                }
                let Ok(Some(new_picture)) = view.update(cx, |player, cx| {
                    let shown = player.scene_images.latest.clone();
                    player
                        .poll_native_events(cx)
                        .then(|| player.scene_images.latest != shown)
                }) else {
                    break;
                };
                if new_picture {
                    // Do not let a finished picture wait for the next refresh.
                    let _ = window.update(cx, |_, window, _| window.draw_early());
                }
                if !ready.is_empty() {
                    smol::future::yield_now().await;
                }
            }
        })
        .detach();
    }
}

impl Player {
    // Occluded and minimized windows can stop rendering. Release input on
    // the activation event itself, and initialize capture at first paint.
    pub(super) fn update_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_active = window.is_window_active();
        // The controls above the picture still pass keys on to the player.
        if !self.window_active || (self.in_board() && !self.focus.contains_focused(window, cx)) {
            self.shortcuts.lose_focus();
        }
        let active = self.input_eligible
            && self.window_active
            && (!self.in_board() || self.focus.is_focused(window));
        if let Some(stream) = &self.native_stream {
            stream.set_window_active(active);
        }
        if self.stream_active != active {
            self.stream_active = active;
            if active {
                // Leaving with a shortcut has to work before the host answers.
                for key in self.keys_from_before() {
                    self.held_keys.already_down(key);
                }
            } else {
                self.give_up_reading();
                self.system_keyboard_capture.take();
                self.held_keys.reset();
                self.stream_mouse.reset();
                self.pointer_capture.take();
            }
        }
        // Alt+Tab has to work for whoever does not want to wait until the
        // stream is connected.
        let has_input = active && self.live_stream().is_some();
        if std::mem::replace(&mut self.has_input, has_input) || !has_input {
            return;
        }
        self.capture_system_shortcuts(window, cx);
        if let Some(chord) = self.shortcuts.take_waiting() {
            self.run_chord(chord, window, cx);
        }
        self.resume_mouse_capture(window, cx);
    }

    /// The modifiers that are still down from the stream before this one.
    fn keys_from_before(&mut self) -> Vec<HostKey> {
        #[cfg(all(test, target_os = "linux"))]
        return std::mem::take(&mut self.held_before);
        #[cfg(not(all(test, target_os = "linux")))]
        marslight::platform::SystemKeyboardCapture::take_over()
    }

    pub(super) fn capture_system_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live_stream().is_none()
            || !self.settings.system_shortcuts
            || !self.settings.enable_keyboard
        {
            return;
        }
        match marslight::platform::SystemKeyboardCapture::start_for_window(window, cx) {
            Ok(capture) => {
                if let Some(ready) = capture.key_notifications() {
                    // Ends with the capture, which owns the sender.
                    cx.spawn(async move |view, cx| {
                        while ready.recv().await.is_ok()
                            && view
                                .update(cx, |player, _| player.forward_captured_keys(false))
                                .is_ok()
                        {}
                    })
                    .detach();
                }
                self.system_keyboard_capture = Some(capture);
            }
            Err(error) => {
                // Every return to the window tries again. Say it once.
                if self.log_once(&format!("System shortcut capture unavailable: {error}")) {
                    self.notice = Some("System shortcuts will stay on this computer.".into());
                }
            }
        }
    }
}

/// How a session ended that the host says is over.
fn terminated(error: i32, http_port: u16) -> StreamEnd {
    marslight::session::termination_message(error, http_port)
        .map_or(StreamEnd::HostEnded, StreamEnd::Failed)
}

fn log_stream_end(stream: &NativeStreamRuntime, reason: &str) {
    let playback = stream.playback_stats();
    marslight::logging::write(
        stream.id(),
        format_args!(
            "Ended: {} ({} frames decoded by {}, {} lost, {} decode errors)",
            reason,
            playback.decoded_frames,
            playback.decoder.unwrap_or("no decoder"),
            playback.video.missing_frames,
            playback.video.decode_errors,
        ),
    );
}

/// The host counts frames with a number that wraps in a long stream, so
/// compare the distance. One unit can release several pictures.
fn is_newer_frame(last: Option<i32>, number: i32) -> bool {
    last.is_none_or(|last| number.wrapping_sub(last) >= 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exits_with_last_stream(end: &StreamEnd, exit_after_stream: bool, remaining: usize) -> bool {
        let settings = StreamSettings {
            exit_after_stream,
            ..Default::default()
        };
        players::exits_with_last_stream(&settings, end.failure().is_some(), remaining)
    }

    #[test]
    fn stream_errors_stay_visible_even_with_exit_after_stream_enabled() {
        let failure = StreamEnd::Failed("Video transport closed".into());
        assert!(!exits_with_last_stream(&failure, true, 0));
        assert_eq!(failure.failure(), Some("Video transport closed"));
        assert!(exits_with_last_stream(&StreamEnd::Disconnect, true, 0));
        assert!(!exits_with_last_stream(&StreamEnd::Disconnect, false, 0));
        assert_eq!(StreamEnd::Disconnect.failure(), None);
    }

    #[test]
    fn exit_after_stream_waits_for_the_last_stream() {
        for remaining in 1..players::LIMIT {
            assert!(!exits_with_last_stream(
                &StreamEnd::Disconnect,
                true,
                remaining
            ));
        }
    }

    #[test]
    fn a_stream_the_host_ends_normally_is_not_an_error() {
        let ended = terminated(0, 47_989);
        assert_eq!(ended.failure(), None);
        assert!(exits_with_last_stream(&ended, true, 0));
        assert!(!exits_with_last_stream(&ended, false, 0));
        for error in [-1, -100, -101, -102, -103, -104, 0x8003_0023_u32 as i32] {
            let failed = terminated(error, 47_989);
            assert!(failed.failure().is_some());
            assert!(!exits_with_last_stream(&failed, true, 0));
        }
    }

    #[test]
    fn frames_stay_in_order_when_their_number_wraps() {
        for (last, number, expected) in [
            (None, i32::MIN, true),
            (Some(7), 8, true),
            (Some(7), 7, true),
            (Some(7), 6, false),
            (Some(i32::MAX), i32::MIN, true),
            (Some(i32::MIN), i32::MAX, false),
            (Some(-1), 0, true),
        ] {
            assert_eq!(is_newer_frame(last, number), expected, "{last:?} {number}");
        }
    }
}
