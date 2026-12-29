//! Narrow bindings to the vendored `moonlight-common-c` streaming core.
//!
//! The `native-core` feature builds the upstream C library with its bundled
//! ENet fork. Keeping this module small makes it possible to move callback and
//! media ownership into Rust without leaking C layouts through the UI.

use std::ffi::{c_char, c_int, c_uchar, c_uint, c_ushort, c_void};

use crate::route::Route;

pub const STREAM_CFG_LOCAL: c_int = 0;
pub const STREAM_CFG_REMOTE: c_int = 1;
pub const AUDIO_CONFIGURATION_STEREO: c_int = (0x3 << 16) | (2 << 8) | 0xCA;
pub const AUDIO_CONFIGURATION_51_SURROUND: c_int = (0x3F << 16) | (6 << 8) | 0xCA;
pub const AUDIO_CONFIGURATION_71_SURROUND: c_int = (0x63F << 16) | (8 << 8) | 0xCA;
pub const VIDEO_FORMAT_H264: c_int = 0x0001;
pub const VIDEO_FORMAT_H264_HIGH8_444: c_int = 0x0004;
pub const VIDEO_FORMAT_H265: c_int = 0x0100;
pub const VIDEO_FORMAT_H265_MAIN10: c_int = 0x0200;
pub const VIDEO_FORMAT_H265_REXT8_444: c_int = 0x0400;
pub const VIDEO_FORMAT_H265_REXT10_444: c_int = 0x0800;
pub const VIDEO_FORMAT_AV1_MAIN8: c_int = 0x1000;
pub const VIDEO_FORMAT_AV1_MAIN10: c_int = 0x2000;
pub const VIDEO_FORMAT_AV1_HIGH8_444: c_int = 0x4000;
pub const VIDEO_FORMAT_AV1_HIGH10_444: c_int = 0x8000;
pub const CAPABILITY_DIRECT_SUBMIT: c_int = 0x0001;
pub const CAPABILITY_REFERENCE_FRAME_INVALIDATION_HEVC: c_int = 0x0004;
pub const CAPABILITY_REFERENCE_FRAME_INVALIDATION_AV1: c_int = 0x0040;
/// The CAPABILITY_SLICES_PER_FRAME macro of `Limelight.h`.
pub const fn capability_slices_per_frame(slices: u8) -> c_int {
    (slices as c_int) << 24
}
pub const CAPABILITY_SUPPORTS_ARBITRARY_AUDIO_DURATION: c_int = 0x0010;

pub const DR_OK: c_int = 0;
pub const DR_NEED_IDR: c_int = -1;
pub const BUTTON_ACTION_PRESS: c_char = 0x07;
pub const BUTTON_ACTION_RELEASE: c_char = 0x08;
pub const BUTTON_LEFT: c_int = 0x01;
pub const BUTTON_MIDDLE: c_int = 0x02;
pub const BUTTON_RIGHT: c_int = 0x03;
pub const BUTTON_X1: c_int = 0x04;
pub const BUTTON_X2: c_int = 0x05;
pub const KEY_ACTION_DOWN: c_char = 0x03;
pub const KEY_ACTION_UP: c_char = 0x04;
pub const MODIFIER_SHIFT: c_int = 0x01;
pub const MODIFIER_CTRL: c_int = 0x02;
pub const MODIFIER_ALT: c_int = 0x04;
pub const MODIFIER_META: c_int = 0x08;
pub const MODIFIER_EXTENDED: c_int = 0x10;
pub const SS_KBE_FLAG_NON_NORMALIZED: u8 = 0x01;
pub const LI_ERR_UNSUPPORTED: c_int = -5501;
pub const ML_PORT_FLAG_ALL: c_uint = 0xFFFF_FFFF;
pub const ML_PORT_FLAG_TCP_47984: c_uint = 0x0001;
pub const ML_PORT_FLAG_TCP_47989: c_uint = 0x0002;
pub const ML_PORT_FLAG_TCP_48010: c_uint = 0x0004;
pub const ML_PORT_FLAG_UDP_47998: c_uint = 0x0100;
pub const ML_PORT_FLAG_UDP_47999: c_uint = 0x0200;
pub const ML_PORT_FLAG_UDP_48000: c_uint = 0x0400;
pub const ML_PORT_FLAG_UDP_48010: c_uint = 0x0800;
pub const ML_PORT_FLAG_VALID_MASK: c_uint = ML_PORT_FLAG_TCP_47984
    | ML_PORT_FLAG_TCP_47989
    | ML_PORT_FLAG_TCP_48010
    | ML_PORT_FLAG_UDP_47998
    | ML_PORT_FLAG_UDP_47999
    | ML_PORT_FLAG_UDP_48000
    | ML_PORT_FLAG_UDP_48010;
pub const ML_TEST_RESULT_INCONCLUSIVE: c_uint = 0xFFFF_FFFF;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StreamConfiguration {
    pub width: c_int,
    pub height: c_int,
    pub fps: c_int,
    pub bitrate: c_int,
    pub packet_size: c_int,
    pub streaming_remotely: c_int,
    pub audio_configuration: c_int,
    pub supported_video_formats: c_int,
    pub client_refresh_rate_x100: c_int,
    pub color_space: c_int,
    pub color_range: c_int,
    pub encryption_flags: c_int,
    pub remote_input_aes_key: [c_char; 16],
    pub remote_input_aes_iv: [c_char; 16],
}

impl StreamConfiguration {
    /// The negotiated stream for the log. The type has no Debug output
    /// because it also carries the input encryption key.
    pub(crate) fn summary(&self) -> String {
        let codec = match self.supported_video_formats {
            VIDEO_FORMAT_H264 => "H.264",
            VIDEO_FORMAT_H264_HIGH8_444 => "H.264 4:4:4",
            VIDEO_FORMAT_H265 => "HEVC",
            VIDEO_FORMAT_H265_MAIN10 => "HEVC 10-bit",
            VIDEO_FORMAT_H265_REXT8_444 => "HEVC 4:4:4",
            VIDEO_FORMAT_H265_REXT10_444 => "HEVC 10-bit 4:4:4",
            VIDEO_FORMAT_AV1_MAIN8 => "AV1",
            VIDEO_FORMAT_AV1_MAIN10 => "AV1 10-bit",
            VIDEO_FORMAT_AV1_HIGH8_444 => "AV1 4:4:4",
            VIDEO_FORMAT_AV1_HIGH10_444 => "AV1 10-bit 4:4:4",
            _ => "unknown codec",
        };
        format!(
            "{codec}, {}x{} at {} fps, {} kbps, {} byte packets, {} audio channels",
            self.width,
            self.height,
            self.fps,
            self.bitrate,
            self.packet_size,
            self.audio_configuration >> 8 & 0xff,
        )
    }

    pub(crate) fn from_negotiated(
        settings: crate::protocol::StreamSettings,
        negotiated: crate::streaming::MediaNegotiation,
        route: Route,
    ) -> Self {
        use crate::protocol::VideoCodec::{Auto, Av1, H264, Hevc};
        let format = (negotiated.video_format, negotiated.hdr, negotiated.yuv444);
        let supported_video_formats = match format {
            (H264, _, false) => VIDEO_FORMAT_H264,
            (H264, _, true) => VIDEO_FORMAT_H264_HIGH8_444,
            (Hevc, false, false) => VIDEO_FORMAT_H265,
            (Hevc, true, false) => VIDEO_FORMAT_H265_MAIN10,
            (Hevc, false, true) => VIDEO_FORMAT_H265_REXT8_444,
            (Hevc, true, true) => VIDEO_FORMAT_H265_REXT10_444,
            (Av1, false, false) => VIDEO_FORMAT_AV1_MAIN8,
            (Av1, true, false) => VIDEO_FORMAT_AV1_MAIN10,
            (Av1, false, true) => VIDEO_FORMAT_AV1_HIGH8_444,
            (Av1, true, true) => VIDEO_FORMAT_AV1_HIGH10_444,
            (Auto, ..) => unreachable!("negotiation resolves Auto"),
        };
        let audio_configuration = match negotiated.audio {
            crate::protocol::AudioConfiguration::Stereo => AUDIO_CONFIGURATION_STEREO,
            crate::protocol::AudioConfiguration::Surround51 => AUDIO_CONFIGURATION_51_SURROUND,
            crate::protocol::AudioConfiguration::Surround71 => AUDIO_CONFIGURATION_71_SURROUND,
        };
        // common-c can choose these two as well, but it takes every private
        // address for a local one, also behind a VPN. For an IPv6 address it
        // asks a name server whether NAT64 leads to an IPv4 host, and leaving
        // the stream would have to wait for the answer. 1024 bytes fit through
        // NAT64 too. A profile can hold a size that no host accepts. It counts
        // as automatic.
        let (streaming_remotely, packet_size) = match (settings.packet_size, route) {
            (..1_024, Route::Local | Route::Routed) => (STREAM_CFG_LOCAL, 1_392),
            (..1_024, Route::Tunnel | Route::Internet) => (STREAM_CFG_REMOTE, 1_024),
            (chosen, _) => (STREAM_CFG_LOCAL, chosen as c_int),
        };
        Self {
            width: settings.width as c_int,
            height: settings.height as c_int,
            fps: settings.fps as c_int,
            // Limelight.h expects kilobits per second, while the UI stores
            // the user-facing value in megabits per second.
            bitrate: crate::protocol::negotiated_bitrate_mbps(settings, negotiated.yuv444) as c_int
                * 1_000,
            packet_size,
            streaming_remotely,
            audio_configuration,
            supported_video_formats,
            client_refresh_rate_x100: settings.fps as c_int * 100,
            color_space: if negotiated.hdr { 2 } else { 0 },
            color_range: 0,
            encryption_flags: -1,
            remote_input_aes_key: [0; 16],
            remote_input_aes_iv: [0; 16],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ServerInformation {
    pub address: *const c_char,
    pub server_info_app_version: *const c_char,
    pub server_info_gfe_version: *const c_char,
    pub rtsp_session_url: *const c_char,
    pub server_codec_mode_support: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ListEntry {
    pub next: *mut ListEntry,
    pub data: *mut c_char,
    pub length: c_int,
    pub buffer_type: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DecodeUnit {
    pub frame_number: c_int,
    pub frame_type: c_int,
    pub frame_host_processing_latency: c_ushort,
    pub receive_time_us: u64,
    pub enqueue_time_us: u64,
    pub presentation_time_us: u64,
    pub rtp_timestamp: c_uint,
    pub full_length: c_int,
    pub buffer_list: *mut ListEntry,
    pub hdr_active: bool,
    pub colorspace: c_uchar,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct OpusMultistreamConfiguration {
    pub sample_rate: c_int,
    pub channel_count: c_int,
    pub streams: c_int,
    pub coupled_streams: c_int,
    pub samples_per_frame: c_int,
    pub mapping: [c_uchar; 8],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtpAudioStats {
    pub packet_count_audio: c_uint,
    pub packet_count_fec: c_uint,
    pub packet_count_fec_recovered: c_uint,
    pub packet_count_fec_failed: c_uint,
    pub packet_count_oos: c_uint,
    pub packet_count_invalid: c_uint,
    pub packet_count_fec_invalid: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtpVideoStats {
    pub packet_count_video: c_uint,
    pub packet_count_fec: c_uint,
    pub packet_count_fec_recovered: c_uint,
    pub packet_count_fec_failed: c_uint,
    pub packet_count_oos: c_uint,
    pub packet_count_invalid: c_uint,
    pub packet_count_fec_invalid: c_uint,
}

pub type DecoderRendererSetup = unsafe extern "C" fn(
    video_format: c_int,
    width: c_int,
    height: c_int,
    redraw_rate: c_int,
    context: *mut c_void,
    decoder_flags: c_int,
) -> c_int;
pub type DecoderRendererStart = unsafe extern "C" fn();
pub type DecoderRendererStop = unsafe extern "C" fn();
pub type DecoderRendererCleanup = unsafe extern "C" fn();
pub type DecoderRendererSubmitDecodeUnit = unsafe extern "C" fn(*mut DecodeUnit) -> c_int;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DecoderRendererCallbacks {
    pub setup: Option<DecoderRendererSetup>,
    pub start: Option<DecoderRendererStart>,
    pub stop: Option<DecoderRendererStop>,
    pub cleanup: Option<DecoderRendererCleanup>,
    pub submit_decode_unit: Option<DecoderRendererSubmitDecodeUnit>,
    pub capabilities: c_int,
}

pub type AudioRendererInit = unsafe extern "C" fn(
    audio_configuration: c_int,
    opus_config: *const OpusMultistreamConfiguration,
    context: *mut c_void,
    audio_flags: c_int,
) -> c_int;
pub type AudioRendererStart = unsafe extern "C" fn();
pub type AudioRendererStop = unsafe extern "C" fn();
pub type AudioRendererCleanup = unsafe extern "C" fn();
pub type AudioRendererDecodeAndPlaySample = unsafe extern "C" fn(*mut c_char, c_int);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AudioRendererCallbacks {
    pub init: Option<AudioRendererInit>,
    pub start: Option<AudioRendererStart>,
    pub stop: Option<AudioRendererStop>,
    pub cleanup: Option<AudioRendererCleanup>,
    pub decode_and_play_sample: Option<AudioRendererDecodeAndPlaySample>,
    pub capabilities: c_int,
}

pub type ConnListenerStageStarting = unsafe extern "C" fn(c_int);
pub type ConnListenerStageComplete = unsafe extern "C" fn(c_int);
pub type ConnListenerStageFailed = unsafe extern "C" fn(c_int, c_int);
pub type ConnListenerConnectionStarted = unsafe extern "C" fn();
pub type ConnListenerConnectionTerminated = unsafe extern "C" fn(c_int);
pub type ConnListenerLogMessage = unsafe extern "C" fn(*const c_char, ...);
pub type ConnListenerRumble = unsafe extern "C" fn(c_ushort, c_ushort, c_ushort);
pub type ConnListenerConnectionStatusUpdate = unsafe extern "C" fn(c_int);
pub type ConnListenerSetHdrMode = unsafe extern "C" fn(bool);
pub type ConnListenerRumbleTriggers = unsafe extern "C" fn(c_ushort, c_ushort, c_ushort);
pub type ConnListenerSetMotionEventState = unsafe extern "C" fn(c_ushort, c_uchar, c_ushort);
pub type ConnListenerSetControllerLed = unsafe extern "C" fn(c_ushort, c_uchar, c_uchar, c_uchar);
pub type ConnListenerSetAdaptiveTriggers =
    unsafe extern "C" fn(c_ushort, c_uchar, c_uchar, c_uchar, *mut c_uchar, *mut c_uchar);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ConnectionListenerCallbacks {
    pub stage_starting: Option<ConnListenerStageStarting>,
    pub stage_complete: Option<ConnListenerStageComplete>,
    pub stage_failed: Option<ConnListenerStageFailed>,
    pub connection_started: Option<ConnListenerConnectionStarted>,
    pub connection_terminated: Option<ConnListenerConnectionTerminated>,
    /// Variadic, so only `marslight_log_callback` can supply one.
    pub log_message: Option<ConnListenerLogMessage>,
    pub rumble: Option<ConnListenerRumble>,
    pub connection_status_update: Option<ConnListenerConnectionStatusUpdate>,
    pub set_hdr_mode: Option<ConnListenerSetHdrMode>,
    pub rumble_triggers: Option<ConnListenerRumbleTriggers>,
    pub set_motion_event_state: Option<ConnListenerSetMotionEventState>,
    pub set_controller_led: Option<ConnListenerSetControllerLed>,
    pub set_adaptive_triggers: Option<ConnListenerSetAdaptiveTriggers>,
}

/// Receives one formatted message that is only valid during the call.
pub(crate) type LogSink = unsafe extern "C" fn(slot: c_int, text: *const c_char, length: usize);

// native/log_shim.c
unsafe extern "C" {
    pub(crate) fn marslight_log_callback(
        slot: c_int,
        sink: LogSink,
    ) -> Option<ConnListenerLogMessage>;
}

// moonlight-common-c keeps one stream in global variables, so the library is
// linked four times under different names. One declaration supplies all four
// signatures, including argument order.
macro_rules! prefixed_core {
    ($prefix:literal; $($name:ident $args:tt $(-> $ret:ty)?;)*) => {{
        unsafe extern "C" {
            $(
                #[link_name = concat!($prefix, stringify!($name))]
                fn $name $args $(-> $ret)?;
            )*
        }
        CoreApi { $($name,)* }
    }};
}

macro_rules! bind_cores {
    ($($(#[$attr:meta])* pub fn $name:ident $args:tt $(-> $ret:ty)?;)*) => {
        unsafe extern "C" {
            $(fn $name $args $(-> $ret)?;)*
        }

        // Match the names in the C headers for direct auditing of all calls.
        #[allow(non_snake_case)]
        pub(crate) struct CoreApi {
            $($(#[$attr])* pub(crate) $name: unsafe extern "C" fn $args $(-> $ret)?,)*
        }

        pub(crate) static CORES: [CoreApi; 4] = [
            CoreApi { $($name,)* },
            prefixed_core!("mars1_"; $($name $args $(-> $ret)?;)*),
            prefixed_core!("mars2_"; $($name $args $(-> $ret)?;)*),
            prefixed_core!("mars3_"; $($name $args $(-> $ret)?;)*),
        ];
    };
}

bind_cores! {
    pub fn LiStartConnection(
        server_info: *mut ServerInformation,
        stream_config: *mut StreamConfiguration,
        connection_callbacks: *mut ConnectionListenerCallbacks,
        decoder_callbacks: *mut DecoderRendererCallbacks,
        audio_callbacks: *mut AudioRendererCallbacks,
        render_context: *mut c_void,
        decoder_flags: c_int,
        audio_context: *mut c_void,
        audio_flags: c_int,
    ) -> c_int;
    pub fn LiStopConnection();
    pub fn LiInterruptConnection();
    pub fn LiGetStageName(stage: c_int) -> *const c_char;
    pub fn LiGetPortFlagsFromStage(stage: c_int) -> c_uint;
    pub fn LiGetPortFlagsFromTerminationErrorCode(error: c_int) -> c_uint;
    pub fn LiStringifyPortFlags(
        port_flags: c_uint,
        separator: *const c_char,
        output: *mut c_char,
        output_length: c_int,
    );
    pub fn LiSendMouseMoveEvent(delta_x: i16, delta_y: i16) -> c_int;
    pub fn LiSendMousePositionEvent(
        x: i16,
        y: i16,
        reference_width: i16,
        reference_height: i16,
    ) -> c_int;
    pub fn LiSendMouseButtonEvent(action: c_char, button: c_int) -> c_int;
    pub fn LiSendKeyboardEvent(key_code: i16, key_action: c_char, modifiers: c_char) -> c_int;
    pub fn LiSendKeyboardEvent2(
        key_code: i16,
        key_action: c_char,
        modifiers: c_char,
        flags: c_char,
    ) -> c_int;
    pub fn LiSendUtf8TextEvent(text: *const c_char, length: u32) -> c_int;
    pub fn LiSendHighResScrollEvent(scroll_amount: i16) -> c_int;
    pub fn LiSendHighResHScrollEvent(scroll_amount: i16) -> c_int;
    pub fn LiSendMultiControllerEvent(
        controller_number: c_uchar,
        active_gamepad_mask: c_ushort,
        button_flags: c_int,
        left_trigger: c_uchar,
        right_trigger: c_uchar,
        left_stick_x: i16,
        left_stick_y: i16,
        right_stick_x: i16,
        right_stick_y: i16,
    ) -> c_int;
    pub fn LiSendControllerArrivalEvent(
        controller_number: c_uchar,
        active_gamepad_mask: c_ushort,
        controller_type: c_uchar,
        supported_button_flags: c_uint,
        capabilities: c_ushort,
    ) -> c_int;
    pub fn LiSendControllerBatteryEvent(
        controller_number: c_uchar,
        battery_state: c_uchar,
        battery_percentage: c_uchar,
    ) -> c_int;
    // Shows the tests that every core has its own state.
    #[cfg_attr(not(test), expect(dead_code))]
    pub fn LiGetHostFeatureFlags() -> c_uint;
    /// Internal to common-c. `LiRequestIdrFrame` only asks the host, and with
    /// reference frame invalidation other pictures still come through.
    pub fn requestDecoderRefresh();
    pub fn LiGetEstimatedRttInfo(
        estimated_rtt: *mut c_uint,
        estimated_rtt_variance: *mut c_uint,
    ) -> bool;
    pub fn LiGetRTPAudioStats(stats: *mut RtpAudioStats);
    pub fn LiGetRTPVideoStats(stats: *mut RtpVideoStats);
    pub fn LiTestClientConnectivity(
        test_server: *const c_char,
        reference_port: c_ushort,
        test_port_flags: c_uint,
    ) -> c_uint;
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn current_limelight_layouts_match_the_vendored_header() {
        assert_eq!(size_of::<StreamConfiguration>(), 80);
        assert_eq!(size_of::<ListEntry>(), 24);
        assert_eq!(size_of::<DecodeUnit>(), 64);
        assert_eq!(size_of::<OpusMultistreamConfiguration>(), 28);
        assert_eq!(size_of::<DecoderRendererCallbacks>(), 48);
        assert_eq!(size_of::<AudioRendererCallbacks>(), 48);
        assert_eq!(size_of::<ConnectionListenerCallbacks>(), 104);
        assert_eq!(size_of::<ServerInformation>(), 40);
        assert_eq!(size_of::<RtpAudioStats>(), 28);
        assert_eq!(size_of::<RtpVideoStats>(), 28);
    }

    /// The configuration for a host that offers all of it.
    fn configuration(
        settings: crate::protocol::StreamSettings,
        route: Route,
    ) -> StreamConfiguration {
        let negotiated = crate::streaming::MediaNegotiation {
            video_format: settings.codec,
            audio: settings.audio,
            hdr: settings.hdr,
            yuv444: settings.enable_yuv444,
        };
        StreamConfiguration::from_negotiated(settings, negotiated, route)
    }

    #[test]
    fn the_log_summary_describes_the_negotiated_stream() {
        let settings = crate::protocol::StreamSettings {
            width: 3_840,
            height: 2_160,
            fps: 120,
            bitrate_mbps: 80,
            codec: crate::protocol::VideoCodec::Hevc,
            hdr: true,
            audio: crate::protocol::AudioConfiguration::Surround51,
            ..crate::protocol::StreamSettings::default()
        };
        assert_eq!(
            configuration(settings, Route::Local).summary(),
            "HEVC 10-bit, 3840x2160 at 120 fps, 80000 kbps, 1392 byte packets, 6 audio channels"
        );
    }

    #[test]
    fn a_distant_host_gets_smaller_packets_unless_the_user_chose_a_size() {
        for (chosen, route, expected) in [
            (0, Route::Local, (STREAM_CFG_LOCAL, 1_392)),
            (0, Route::Tunnel, (STREAM_CFG_REMOTE, 1_024)),
            (0, Route::Routed, (STREAM_CFG_LOCAL, 1_392)),
            (0, Route::Internet, (STREAM_CFG_REMOTE, 1_024)),
            (10, Route::Local, (STREAM_CFG_LOCAL, 1_392)),
            (1_023, Route::Tunnel, (STREAM_CFG_REMOTE, 1_024)),
            (1_024, Route::Local, (STREAM_CFG_LOCAL, 1_024)),
            (1_200, Route::Local, (STREAM_CFG_LOCAL, 1_200)),
            (1_200, Route::Tunnel, (STREAM_CFG_LOCAL, 1_200)),
            (1_200, Route::Internet, (STREAM_CFG_LOCAL, 1_200)),
        ] {
            let settings = crate::protocol::StreamSettings {
                packet_size: chosen,
                codec: crate::protocol::VideoCodec::H264,
                ..Default::default()
            };
            let configuration = configuration(settings, route);
            assert_eq!(
                (configuration.streaming_remotely, configuration.packet_size),
                expected,
                "{chosen} over {route:?}"
            );
        }
    }

    #[test]
    fn requested_slices_do_not_disturb_the_other_capabilities() {
        let capabilities = CAPABILITY_DIRECT_SUBMIT | capability_slices_per_frame(4);
        // The SDP generator reads them back with a shift by 24.
        assert_eq!(capabilities >> 24, 4);
        assert_eq!(capabilities & 0x00ff_ffff, CAPABILITY_DIRECT_SUBMIT);
    }

    #[test]
    fn every_format_asks_the_host_for_its_own_profile() {
        use crate::protocol::VideoCodec::{Av1, H264, Hevc};
        for (codec, hdr, enable_yuv444, expected) in [
            (H264, false, true, VIDEO_FORMAT_H264_HIGH8_444),
            (Hevc, false, false, VIDEO_FORMAT_H265),
            (Hevc, true, true, VIDEO_FORMAT_H265_REXT10_444),
            (Av1, true, false, VIDEO_FORMAT_AV1_MAIN10),
        ] {
            let settings = crate::protocol::StreamSettings {
                codec,
                hdr,
                enable_yuv444,
                ..Default::default()
            };
            let configuration = configuration(settings, Route::Local);
            assert_eq!(configuration.supported_video_formats, expected);
        }
    }
}
