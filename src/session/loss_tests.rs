//! What common-c hands over after lost video, on its real depacketizer. No
//! socket and no host: the packets are made here.

use std::ffi::{c_int, c_void};

use super::{tests::EVENT_CALLBACK_TEST_LOCK, *};

// The first copy of common-c keeps the names of its sources.
#[allow(non_upper_case_globals)]
mod core {
    use super::*;

    unsafe extern "C" {
        pub static mut AppVersionQuad: [c_int; 4];
        pub static mut NegotiatedVideoFormat: c_int;
        pub static mut ReferenceFrameInvalidationSupported: bool;
        pub static mut VideoCallbacks: ffi::DecoderRendererCallbacks;
        pub fn initializeControlStream() -> c_int;
        pub fn destroyControlStream();
        pub fn initializeVideoDepacketizer(packet_size: c_int);
        pub fn destroyVideoDepacketizer();
        pub fn queueRtpPacket(packet: *mut QueueEntry);
        pub fn malloc(size: usize) -> *mut c_void;
    }
}

/// RTPV_QUEUE_ENTRY in RtpVideoQueue.h.
#[repr(C)]
struct QueueEntry {
    links: [*mut c_void; 2],
    packet: *mut c_void,
    receive_time_us: u64,
    presentation_time_us: u64,
    rtp_timestamp: u32,
    length: c_int,
    is_parity: bool,
}

/// The types in the frame header that a host sends in front of each picture.
const NORMAL: u8 = 1;
const KEYFRAME: u8 = 2;
/// It refers to none of the pictures that the client reported as lost.
const REPAIR: u8 = 5;

/// How the units of an HEVC picture start: three parameter sets and a slice,
/// or a slice alone.
const HEVC_KEYFRAME: &[u8] = &[0x40, 0x42, 0x44, 0x26];
const HEVC_PICTURE: &[u8] = &[0x02];

/// Room for four units. The queue entry behind the packet needs a multiple of 8.
const BODY: usize = 32;
/// The RTP header with its extension, NV_VIDEO_PACKET, the frame header and
/// some video. A frame fits into one packet here.
const PACKET: usize = 16 + 16 + 8 + BODY;

/// A connected session as far as the depacketizer is concerned.
struct Stream {
    session: NativeSession,
    units: mpsc::Receiver<NativeEvent>,
    hevc: bool,
    next: u32,
}

impl Stream {
    /// The caller holds the lock, so the first core is free.
    fn new(format: c_int, continues_after_loss: bool) -> Self {
        let mut session = NativeSession::new(super::tests::parameters(Default::default()), 1)
            .expect("valid parameters");
        let lease = CoreLease::acquire().unwrap();
        assert!(std::ptr::eq(lease.api(), &ffi::CORES[0]));
        let units = lease.subscribe().1.take_video().units;
        let mut decoder = lease.callbacks().decoder;
        decoder.capabilities |= session.decoder_capabilities(DecoderTraits {
            slices_per_frame: 1,
            continues_after_loss,
        });
        session.core = Some(lease);
        // SAFETY: The lease and the lock keep every other user of this core
        // away, and no thread of common-c runs without a connection.
        unsafe {
            core::AppVersionQuad = [7, 1, 431, -1];
            core::NegotiatedVideoFormat = format;
            core::ReferenceFrameInvalidationSupported = true;
            core::VideoCallbacks = decoder;
            assert_eq!(core::initializeControlStream(), 0);
            core::initializeVideoDepacketizer(1024);
        }
        Self {
            session,
            units,
            hevc: format == ffi::VIDEO_FORMAT_H265,
            next: 1,
        }
    }

    fn lose(&mut self, frames: u32) {
        self.next += frames;
    }

    /// Whether the picture reaches the decoder.
    fn send(&mut self, kind: u8) -> bool {
        let number = self.next;
        self.next += 1;
        let mut packet = [0_u8; PACKET];
        packet[0] = 0x10; // FLAG_EXTENSION
        packet[16..20].copy_from_slice(&(number << 8).to_ne_bytes());
        packet[20..24].copy_from_slice(&number.to_ne_bytes());
        packet[24] = 7; // picture data, start and end of the frame
        packet[32] = 1; // a short frame header
        packet[35] = kind;
        packet[36..38].copy_from_slice(&((8 + BODY) as u16).to_le_bytes());
        if self.hevc {
            let keyframe = kind == KEYFRAME;
            let units = if keyframe {
                HEVC_KEYFRAME
            } else {
                HEVC_PICTURE
            };
            packet[40..].fill(0xaf);
            for (unit, first) in packet[40..].chunks_mut(8).zip(units) {
                unit[..6].copy_from_slice(&[0, 0, 0, 1, *first, 1]);
            }
        }
        let entry = QueueEntry {
            links: [std::ptr::null_mut(); 2],
            packet: std::ptr::null_mut(),
            receive_time_us: 1,
            presentation_time_us: 1,
            rtp_timestamp: 1,
            length: PACKET as c_int,
            is_parity: false,
        };
        // SAFETY: As in the receive thread, one allocation holds the packet and
        // then its entry, both aligned to 8. common-c frees it. The core was
        // set up above.
        unsafe {
            let memory = core::malloc(PACKET + size_of::<QueueEntry>()).cast::<u8>();
            assert!(!memory.is_null());
            memory.copy_from_nonoverlapping(packet.as_ptr(), PACKET);
            let queued = memory.add(PACKET).cast::<QueueEntry>();
            queued.write(QueueEntry {
                packet: memory.cast(),
                ..entry
            });
            core::queueRtpPacket(queued);
        }
        match self.units.try_recv() {
            Ok(NativeEvent::VideoFrame {
                frame_number,
                frame_type,
                ..
            }) => {
                assert_eq!(frame_number, number as i32);
                assert_eq!(frame_type == 1, kind == KEYFRAME);
                true
            }
            _ => false,
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: Set up in `new`, and no packet is on its way.
        unsafe {
            core::destroyVideoDepacketizer();
            core::destroyControlStream();
            core::ReferenceFrameInvalidationSupported = false;
        }
    }
}

#[test]
fn a_loss_ends_with_a_repaired_picture_only_if_the_decoder_copes_with_it() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    for (format, invalidation) in [
        (ffi::VIDEO_FORMAT_H265, false),
        (ffi::VIDEO_FORMAT_H265, true),
        (ffi::VIDEO_FORMAT_AV1_MAIN8, false),
        (ffi::VIDEO_FORMAT_AV1_MAIN8, true),
    ] {
        let mut stream = Stream::new(format, invalidation);
        // There is nothing to repair before the first keyframe.
        assert!(!stream.send(REPAIR));
        assert!(stream.send(KEYFRAME));
        assert!(stream.send(NORMAL));
        stream.lose(2);
        assert!(!stream.send(NORMAL), "it refers to a lost picture");
        assert_eq!(stream.send(REPAIR), invalidation);
        assert_eq!(stream.send(NORMAL), invalidation);
        assert!(stream.send(KEYFRAME));
        assert!(stream.send(NORMAL));
    }
}

#[test]
fn a_requested_keyframe_is_not_replaced_by_a_repaired_picture() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    for format in [ffi::VIDEO_FORMAT_H265, ffi::VIDEO_FORMAT_AV1_MAIN8] {
        let mut stream = Stream::new(format, true);
        assert!(stream.send(KEYFRAME));
        // A new decoder has none of the pictures that a repaired one refers to.
        stream.session.request_idr().unwrap();
        assert!(!stream.send(NORMAL));
        // The keyframe gets lost, which is what the host would repair otherwise.
        stream.lose(1);
        assert!(!stream.send(NORMAL));
        assert!(!stream.send(REPAIR));
        assert!(stream.send(KEYFRAME));
        assert!(stream.send(NORMAL));
    }
}

#[test]
fn a_repair_is_asked_for_only_where_it_can_arrive_in_time() {
    const HEVC: c_int = ffi::CAPABILITY_REFERENCE_FRAME_INVALIDATION_HEVC;
    const AV1: c_int = ffi::CAPABILITY_REFERENCE_FRAME_INVALIDATION_AV1;
    // Too long for a name, so the way there stays unknown.
    let elsewhere = "a".repeat(64);
    for (host, fps, expected) in [
        ("127.0.0.1", 60, HEVC | AV1),
        ("127.0.0.1", 120, HEVC),
        (elsewhere.as_str(), 60, 0),
    ] {
        let settings = crate::protocol::StreamSettings {
            fps,
            ..Default::default()
        };
        let parameters = NativeSessionParameters {
            host,
            ..super::tests::parameters(settings)
        };
        let session = NativeSession::new(parameters, 1).unwrap();
        let capabilities = |continues_after_loss| {
            session.decoder_capabilities(DecoderTraits {
                slices_per_frame: 4,
                continues_after_loss,
            })
        };
        let slices = ffi::capability_slices_per_frame(4);
        assert_eq!(capabilities(true), slices | expected, "{host} {fps}");
        assert_eq!(capabilities(false), slices, "{host} {fps}");
    }
}
