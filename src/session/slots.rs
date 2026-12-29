//! Each copy of common-c owns independent process globals. Its callbacks
//! receive no context pointer, so pair the library and callback instantiation
//! at compile time. Never use thread-local routing: C creates its own workers.
use std::{
    cell::Cell,
    ffi::{c_char, c_int},
    panic::catch_unwind,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
};

use super::{
    AUDIO_QUEUE_CAPACITY, CONTROL_QUEUE_CAPACITY, CRITICAL_QUEUE_CAPACITY, EventChannels,
    NativeEventReceiver, VIDEO_QUEUE_CAPACITY, VideoQueue, callbacks::Callbacks,
};
use crate::ffi;

struct CoreSlot {
    api: &'static ffi::CoreApi,
    callbacks: fn() -> Callbacks,
    exclusive: Mutex<()>,
    events: Mutex<Option<EventChannels>>,
    starting: Mutex<Option<u64>>,
    audio: AudioDelivery,
    /// Names the stream in the log. Kept after the start for later messages.
    stream: AtomicU64,
}

/// Totals of one connection. common-c counts FEC blocks it could not repair,
/// not the packets missing from them, and never learns about a full queue.
struct AudioDelivery {
    lost: AtomicU32,
    rejected: AtomicU32,
}

impl CoreSlot {
    const fn new<const SLOT: usize>() -> Self {
        Self {
            api: &ffi::CORES[SLOT],
            callbacks: Callbacks::new::<SLOT>,
            exclusive: Mutex::new(()),
            events: Mutex::new(None),
            starting: Mutex::new(None),
            audio: AudioDelivery {
                lost: AtomicU32::new(0),
                rejected: AtomicU32::new(0),
            },
            stream: AtomicU64::new(0),
        }
    }

    fn lease(&'static self) -> Option<CoreLease> {
        let exclusive = match self.exclusive.try_lock() {
            Ok(guard) => guard,
            // The last owner panicked. Dropping its lease stopped the core
            // before it unlocked the slot, so nothing is left of that stream.
            Err(TryLockError::Poisoned(guard)) => guard.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        Some(CoreLease {
            slot: self,
            connected: Cell::new(false),
            _exclusive: exclusive,
        })
    }
}

/// These locks guard single values that are replaced as a whole, so a panic
/// elsewhere cannot leave a broken one. Refusing them would cost the slot.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

static SLOTS: [CoreSlot; ffi::CORES.len()] = [
    CoreSlot::new::<0>(),
    CoreSlot::new::<1>(),
    CoreSlot::new::<2>(),
    CoreSlot::new::<3>(),
];

pub(super) fn event_channels<const SLOT: usize>() -> &'static Mutex<Option<EventChannels>> {
    &SLOTS[SLOT].events
}

pub(super) fn audio_packet_lost<const SLOT: usize>() {
    SLOTS[SLOT].audio.lost.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn audio_packet_rejected<const SLOT: usize>() {
    SLOTS[SLOT].audio.rejected.fetch_add(1, Ordering::Relaxed);
}

/// Held on the owning transport thread from reservation until after C has
/// stopped all its callbacks. No per-packet lifecycle lock is required.
///
/// The lease stops the connection it started, also when its owner panics. If
/// common-c never returns from that, the slot stays taken, because its threads
/// could still call into the next stream.
pub(super) struct CoreLease {
    slot: &'static CoreSlot,
    /// LiStartConnection succeeded and LiStopConnection has not been called.
    connected: Cell<bool>,
    // Unlocks after the code in `drop` below.
    _exclusive: MutexGuard<'static, ()>,
}

impl CoreLease {
    pub(super) fn acquire() -> Option<Self> {
        SLOTS.iter().find_map(CoreSlot::lease)
    }

    pub(super) fn api(&self) -> &ffi::CoreApi {
        self.slot.api
    }

    pub(super) fn callbacks(&self) -> Callbacks {
        (self.slot.callbacks)()
    }

    /// Audio packets lost by the network and rejected by a full queue.
    pub(super) fn audio_delivery(&self) -> (u32, u32) {
        let audio = &self.slot.audio;
        (
            audio.lost.load(Ordering::Relaxed),
            audio.rejected.load(Ordering::Relaxed),
        )
    }

    pub(super) fn subscribe(&self) -> (mpsc::SyncSender<()>, NativeEventReceiver) {
        let (critical, critical_rx) = mpsc::sync_channel(CRITICAL_QUEUE_CAPACITY);
        let (control, control_rx) = mpsc::sync_channel(CONTROL_QUEUE_CAPACITY);
        let (video, video_rx) = mpsc::sync_channel(VIDEO_QUEUE_CAPACITY);
        let video_overflows = Arc::<AtomicU64>::default();
        let (audio, audio_rx) = mpsc::sync_channel(AUDIO_QUEUE_CAPACITY);
        let (wake, wake_rx) = mpsc::sync_channel(1);
        self.slot.audio.lost.store(0, Ordering::Relaxed);
        self.slot.audio.rejected.store(0, Ordering::Relaxed);
        *lock(&self.slot.events) = Some(EventChannels {
            critical,
            control,
            video,
            video_overflows: video_overflows.clone(),
            audio,
            wake: wake.clone(),
        });
        (
            wake,
            NativeEventReceiver {
                critical: critical_rx,
                control: control_rx,
                video: Some(VideoQueue {
                    units: video_rx,
                    overflows: video_overflows,
                }),
                audio: Some(audio_rx),
                wake: wake_rx,
            },
        )
    }

    pub(super) fn starting(&self, id: u64) -> Starting<'_> {
        self.slot.stream.store(id, Ordering::Relaxed);
        let active = &self.slot.starting;
        *lock(active) = Some(id);
        Starting(active)
    }

    /// `connect` calls LiStartConnection of this core and returns its result.
    pub(super) fn start(&self, id: u64, connect: impl FnOnce(&ffi::CoreApi) -> c_int) -> c_int {
        let _starting = self.starting(id);
        let status = connect(self.api());
        // After an error common-c has already undone every stage by itself.
        self.connected.set(status == 0);
        status
    }

    /// Returns after the last callback of the connection.
    pub(super) fn stop(&self) {
        if self.connected.replace(false) {
            // SAFETY: this lease started the connection and stops it once.
            // Its owner is not a thread of common-c, which this call joins.
            unsafe { (self.api().LiStopConnection)() };
        }
    }
}

impl Drop for CoreLease {
    fn drop(&mut self) {
        self.stop();
        // Disconnect every old receiver before the slot can be reused,
        // including after LiStartConnection returns an error.
        *lock(&self.slot.events) = None;
    }
}

pub(super) struct Starting<'a>(&'a Mutex<Option<u64>>);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        *lock(self.0) = None;
    }
}

pub(super) fn with_starting_core(id: u64, interrupt: impl FnOnce(&ffi::CoreApi)) {
    for slot in &SLOTS {
        // Never take the lease or block on C startup. Hold the id lock
        // through the interrupt so it cannot race a later slot occupant.
        let active = lock(&slot.starting);
        if *active == Some(id) {
            interrupt(slot.api);
            return;
        }
    }
}

/// Called from common-c's own threads, some of which receive media. Queuing
/// the line never waits, and a full queue only loses the message.
pub(super) unsafe extern "C" fn log_core_message(slot: c_int, text: *const c_char, length: usize) {
    let _ = catch_unwind(|| {
        let Some(slot) = usize::try_from(slot).ok().and_then(|slot| SLOTS.get(slot)) else {
            return;
        };
        // SAFETY: The shim passes its own buffer and the length it wrote.
        let text = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
        let text = String::from_utf8_lossy(text);
        if !text.trim().is_empty() {
            crate::logging::write(
                slot.stream.load(Ordering::Relaxed),
                format_args!("common-c: {text}"),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::LazyLock, thread};

    /// A slot whose core only counts how often it is stopped, and whether the
    /// slot was still taken at that moment.
    static SLOT: LazyLock<CoreSlot> = LazyLock::new(|| CoreSlot {
        api: Box::leak(Box::new(ffi::CoreApi {
            LiStopConnection: count_stop,
            ..ffi::CORES[0]
        })),
        ..CoreSlot::new::<0>()
    });
    static STOPS: AtomicU32 = AtomicU32::new(0);
    static TAKEN: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn count_stop() {
        STOPS.fetch_add(1, Ordering::Relaxed);
        TAKEN.fetch_add(SLOT.lease().is_none().into(), Ordering::Relaxed);
    }

    #[test]
    fn a_slot_is_free_only_after_its_core_has_stopped_even_if_the_owner_panics() {
        let counts = || (STOPS.load(Ordering::Relaxed), TAKEN.load(Ordering::Relaxed));
        for stream in 1..=3 {
            let owner = thread::spawn(move || {
                let lease = SLOT.lease().expect("a free slot");
                let (_wake, _events) = lease.subscribe();
                assert_eq!(lease.start(stream.into(), |_| 0), 0);
                panic!("the owner of a running stream");
            });
            assert!(owner.join().is_err());
            assert_eq!(counts(), (stream, stream));
            assert!(lock(&SLOT.events).is_none());
        }
        // Stopped by hand, and not once more on drop.
        let lease = SLOT.lease().expect("a free slot");
        lease.start(4, |_| 0);
        lease.stop();
        drop(lease);
        assert_eq!(counts(), (4, 4));
        // LiStartConnection cleans up after itself when it fails.
        let lease = SLOT.lease().expect("a free slot");
        assert_eq!(lease.start(5, |_| -1), -1);
        drop(lease);
        assert_eq!(counts(), (4, 4));
        assert!(SLOT.lease().is_some());
    }
}
