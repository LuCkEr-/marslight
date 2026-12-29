//! Exercise the native decision made on receipt of the first audio packet.
#![cfg(feature = "native-core")]

use marslight as _; // Link the same common-c archive as the streaming client.
use std::ffi::c_int;

unsafe extern "C" {
    fn audioStartupPacketsToDrop(packet_duration_ms: c_int, sunshine: bool) -> u32;
}

fn startup_drop_count(packet_ms: c_int, sunshine: bool) -> u32 {
    // SAFETY: This pure C helper accepts the positive packet durations
    // negotiated by common-c. It neither touches sockets nor reads globals.
    unsafe { audioStartupPacketsToDrop(packet_ms, sunshine) }
}

#[test]
fn sunshine_keeps_the_first_sound_regardless_of_arrival_time() {
    for packet_ms in [5, 10] {
        assert_eq!(startup_drop_count(packet_ms, true), 0);
    }
}

#[test]
fn legacy_gfe_retains_its_startup_backlog_protection() {
    for (packet_ms, expected) in [(5, 100), (10, 50)] {
        assert_eq!(startup_drop_count(packet_ms, false), expected);
    }
}

mod fec {
    use super::*;
    use std::{ffi::c_void, sync::atomic::AtomicU32};

    // Test-local mirror of RTP_AUDIO_QUEUE in RtpAudioQueue.h. These cases
    // exercise only in-order packet delivery, duplicate rejection and initial
    // sync. They never need the Reed-Solomon matrix or a running connection.
    #[repr(C)]
    #[derive(Default)]
    struct NativeQueue {
        head: *mut c_void,
        tail: *mut c_void,
        rs: *mut c_void,
        free_head: *mut c_void,
        free_count: u16,
        next: u16,
        oldest: u16,
        last_oos: u16,
        received_oos: bool,
        synchronizing: bool,
        incompatible_server: bool,
        allow_aligned_start: bool,
        has_base_sequence: bool,
        stats: [AtomicU32; 7],
    }

    unsafe extern "C" {
        fn RtpaAddPacket(queue: *mut NativeQueue, packet: *mut u8, length: u16) -> c_int;
        fn RtpaCleanupQueue(queue: *mut NativeQueue);
    }

    struct Queue(NativeQueue);

    impl Queue {
        fn new(packet_ms: c_int, sunshine: bool) -> Self {
            Self(NativeQueue {
                synchronizing: true,
                allow_aligned_start: startup_drop_count(packet_ms, sunshine) == 0,
                ..Default::default()
            })
        }

        fn send(&mut self, sequence: u16, packet_type: u8, length: u16) -> c_int {
            // RtpaAddPacket takes a packed RTP header in host byte order.
            // FEC metadata inside the payload is still in network byte order.
            // The FEC header at offset 12 contains naturally aligned u32s.
            #[repr(align(4))]
            struct Datagram([u8; 28]);
            let mut datagram = Datagram([0; 28]);
            let packet = &mut datagram.0;
            packet[0] = 0x80;
            packet[1] = packet_type;
            packet[2..4].copy_from_slice(&sequence.to_ne_bytes());
            if packet_type == 127 {
                packet[13] = 97;
                packet[14..16].copy_from_slice(&sequence.to_be_bytes());
            }
            assert!((12..=28).contains(&length));
            // SAFETY: The queue is exclusively borrowed. The native queue
            // copies the contents of the supplied RTP header and payload.
            unsafe { RtpaAddPacket(&mut self.0, packet.as_mut_ptr(), length) }
        }

        fn data(&mut self, sequence: u16) -> c_int {
            self.send(sequence, 97, 16)
        }
    }

    impl Drop for Queue {
        fn drop(&mut self) {
            // SAFETY: Only the C implementation allocates or frees FEC blocks.
            // reed_solomon_release accepts the empty matrix used by these tests.
            unsafe { RtpaCleanupQueue(&mut self.0) }
        }
    }

    const HANDLE_NOW: c_int = 4;

    #[test]
    fn immediate_sunshine_keeps_aligned_audio_even_at_sequence_zero_and_wrap() {
        for packet_ms in [5, 10] {
            for base in [0u16, 104, 65532] {
                let mut queue = Queue::new(packet_ms, true);
                for offset in 0..8 {
                    let seq = base.wrapping_add(offset);
                    assert_eq!(queue.data(seq), HANDLE_NOW, "missing sequence {seq}");
                    if offset == 0 {
                        assert_eq!(queue.data(seq), 0, "duplicate first packet");
                    }
                }
            }
        }
    }

    #[test]
    fn partial_first_block_waits_for_the_next_boundary_including_wrap() {
        for base in [0u16, 104, 65532] {
            for first in 1..4 {
                let mut queue = Queue::new(5, true);
                for offset in first..4 {
                    assert_eq!(queue.data(base.wrapping_add(offset)), 0);
                }
                assert_eq!(queue.data(base.wrapping_add(4)), HANDLE_NOW);
            }
        }
    }

    #[test]
    fn parity_or_empty_payload_cannot_start_the_first_block() {
        for (packet_type, length) in [(127, 28), (97, 12)] {
            let mut queue = Queue::new(5, true);
            assert_eq!(queue.send(0, packet_type, length), 0);
            assert_eq!(queue.data(0), 0);
            assert_eq!(queue.data(4), HANDLE_NOW);
        }
    }

    #[test]
    fn gfe_keeps_original_fec_synchronization_after_the_startup_backlog() {
        for (packet_ms, first, aligned) in [(5, 100, 104), (10, 50, 52)] {
            let mut queue = Queue::new(packet_ms, false);
            assert_eq!(queue.data(first), 0);
            assert_eq!(queue.data(aligned), HANDLE_NOW);
        }
    }
}
