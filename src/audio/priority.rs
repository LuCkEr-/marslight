//! Ask the scheduler to run audio threads on time. Software video decoding
//! can occupy every core, and a device callback that starts ten
//! milliseconds late is an audible crackle. A refusal is never fatal.

/// Promote the calling thread, which must be the device callback's own.
/// Later calls on the same thread cost one thread-local read.
#[cfg(windows)]
pub(super) fn raise_callback() -> bool {
    use windows::{
        Win32::{
            Foundation::HANDLE,
            System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW},
        },
        core::w,
    };

    struct ProAudio(Option<HANDLE>);

    impl Drop for ProAudio {
        fn drop(&mut self) {
            if let Some(task) = self.0 {
                // SAFETY: the handle came from this thread's registration
                // below, and thread-local destructors run on that thread.
                let _ = unsafe { AvRevertMmThreadCharacteristics(task) };
            }
        }
    }

    thread_local! {
        static TASK: ProAudio = {
            let mut index = 0;
            // SAFETY: the task name is a static, terminated string and the
            // index outlives the call. The registration affects only the
            // calling thread.
            ProAudio(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok())
        };
    }
    TASK.with(|task| task.0.is_some())
}

/// PulseAudio and PipeWire schedule their own realtime threads. Promoting
/// CPAL's thread risks a priority inversion with the server it talks to.
#[cfg(not(windows))]
pub(super) fn raise_callback() -> bool {
    true
}

/// Promote the calling thread above the video decoders. It decodes a few
/// milliseconds of sound at a time and sleeps in between.
#[cfg(windows)]
pub(crate) fn raise_worker() -> bool {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    // SAFETY: the pseudo handle always refers to the calling thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) }.is_ok()
}

#[cfg(not(windows))]
pub(crate) fn raise_worker() -> bool {
    // Needs a privilege that desktop sessions rarely grant.
    true
}

#[cfg(all(test, windows))]
mod tests {
    use windows::{
        Win32::System::Threading::{
            AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, GetCurrentThread,
            GetThreadPriority,
        },
        core::w,
    };

    fn priority() -> i32 {
        // SAFETY: the pseudo handle always refers to the calling thread.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }

    #[test]
    fn audio_threads_outrank_ordinary_ones_without_changing_their_neighbours() {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(priority(), 0);
                assert!(super::raise_worker());
                assert_eq!(priority(), 2);
            });
        });
        assert_eq!(priority(), 0);
    }

    /// Whether the multimedia scheduler accepts this thread for a task that
    /// every Windows has. The service can be disabled.
    fn join_plain_audio_task() -> bool {
        let mut index = 0;
        // SAFETY: the task name is a static, terminated string and the index
        // outlives the call.
        let task = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index) };
        // SAFETY: the handle comes from this thread's registration above.
        task.is_ok_and(|task| unsafe { AvRevertMmThreadCharacteristics(task) }.is_ok())
    }

    #[test]
    fn a_callback_thread_is_scheduled_as_pro_audio_until_it_exits() {
        std::thread::spawn(|| {
            let available = join_plain_audio_task();
            assert_eq!(super::raise_callback(), available);
            assert_eq!(super::raise_callback(), available, "asked again");
            // A thread can belong to one task only.
            assert!(!join_plain_audio_task());
        })
        .join()
        .unwrap();
    }
}
