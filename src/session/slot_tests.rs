use std::sync::Mutex;

use super::{tests::EVENT_CALLBACK_TEST_LOCK, *};

fn four_cores() -> [CoreLease; 4] {
    std::array::from_fn(|_| CoreLease::acquire().expect("available native core"))
}

#[test]
fn four_slots_exclude_a_fifth_until_the_previous_lease_is_dropped() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let [first, second, third, fourth] = four_cores();
    assert!(CoreLease::acquire().is_none());
    assert_eq!(
        test_client_connectivity("unused", 443, ffi::ML_PORT_FLAG_ALL),
        Err(ConnectivityTestError::CoreBusy)
    );
    let (_, old_events) = second.subscribe();
    let callback = second.callbacks().listener.connection_started.unwrap();
    drop(second);
    // SAFETY: this callback takes no arguments.
    unsafe { callback() };
    assert_eq!(
        old_events.recv_for_worker(Duration::ZERO),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    let replacement = CoreLease::acquire().unwrap();
    assert!(std::ptr::eq(replacement.api(), &ffi::CORES[1]));
    let (_, current_events) = replacement.subscribe();
    assert_eq!(current_events.pending_event(), None);
    drop((first, third, fourth, replacement));
}

#[test]
fn a_panic_costs_no_stream_slot() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let panicked = std::panic::catch_unwind(|| {
        let _cores = four_cores();
        panic!("the transport of four streams");
    });
    assert!(panicked.is_err());
    for core in four_cores() {
        let (_, events) = core.subscribe();
        let status = core.callbacks().listener.connection_status_update;
        // SAFETY: this callback takes a number and keeps nothing.
        unsafe { status.unwrap()(1) };
        assert_eq!(events.pending_event(), Some(NativeEvent::Status(1)));
    }
}

#[test]
fn concurrent_callbacks_deliver_only_to_their_own_control_audio_video_and_wake_queues() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let cores = four_cores();
    let receivers = cores.each_ref().map(|core| core.subscribe().1);
    std::thread::scope(|scope| {
        for (i, core) in cores.iter().enumerate() {
            let callback = core.callbacks();
            let status = callback.listener.connection_status_update.unwrap();
            let terminate = callback.listener.connection_terminated.unwrap();
            let sample = callback.audio.decode_and_play_sample.unwrap();
            let frame = callback.decoder.submit_decode_unit.unwrap();
            scope.spawn(move || {
                let mut byte = i as c_char;
                let mut entry = ffi::ListEntry {
                    next: std::ptr::null_mut(),
                    data: &mut byte,
                    length: 1,
                    buffer_type: 0,
                };
                let mut unit = ffi::DecodeUnit {
                    full_length: 1,
                    buffer_list: &mut entry,
                    ..super::tests::empty_unit()
                };
                // SAFETY: Each callback borrows only this thread's valid
                // stack data, and the leases outlive the scoped workers.
                unsafe {
                    status(i as c_int);
                    sample(&mut byte, 1);
                    assert_eq!(frame(&mut unit), ffi::DR_OK);
                    terminate(100 + i as c_int);
                }
            });
        }
    });
    for (i, receiver) in receivers.into_iter().enumerate() {
        assert_eq!(receiver.wake.try_recv(), Ok(()));
        assert_eq!(
            receiver.pending_event(),
            Some(NativeEvent::ConnectionTerminated(100 + i as i32))
        );
        assert_eq!(
            receiver.pending_event(),
            Some(NativeEvent::Status(i as i32))
        );
        assert_eq!(
            receiver.pending_event(),
            Some(NativeEvent::AudioSamples(vec![i as u8]))
        );
        assert!(matches!(receiver.pending_event(),
            Some(NativeEvent::VideoFrame { data, .. }) if data == [i as u8]));
        assert_eq!(receiver.pending_event(), None);
    }
}

#[test]
fn core_messages_are_formatted_bounded_and_kept_apart_by_slot() {
    static LINES: Mutex<Vec<(c_int, String)>> = Mutex::new(Vec::new());
    unsafe extern "C" fn record(slot: c_int, text: *const c_char, length: usize) {
        // SAFETY: The shim passes a buffer of this length.
        let text = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
        let text = String::from_utf8(text.to_vec()).unwrap();
        LINES.lock().unwrap().push((slot, text));
    }

    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let cores = four_cores();
    let long = CString::new("x".repeat(5_000)).unwrap();
    for slot in 0..4 {
        // SAFETY: The leases keep every slot idle, and each argument matches
        // its conversion in the format string.
        unsafe {
            let message = ffi::marslight_log_callback(slot, record).unwrap();
            message(c"Received %d of %s\n".as_ptr(), 7 + slot, c"8%".as_ptr());
            message(c"%s".as_ptr(), long.as_ptr());
        }
    }
    let lines = std::mem::take(&mut *LINES.lock().unwrap());
    assert_eq!(lines.len(), 8);
    for (slot, pair) in lines.chunks(2).enumerate() {
        let slot = slot as c_int;
        assert_eq!(pair[0], (slot, format!("Received {} of 8%\n", 7 + slot)));
        assert_eq!(pair[1], (slot, "x".repeat(511)));
    }
    for slot in [-1, 4] {
        // SAFETY: An unknown slot is rejected before anything is stored.
        assert!(unsafe { ffi::marslight_log_callback(slot, record) }.is_none());
    }
    // Every later connection logs through its own slot again.
    for core in &cores {
        assert!(core.callbacks().listener.log_message.is_some());
    }
}

#[test]
fn interruption_cannot_hit_a_sibling_or_a_reused_core() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let cores = four_cores();
    let ids = cores.each_ref().map(|_| next_connection_id());
    let mut starts = Vec::new();
    for (core, id) in cores.iter().zip(ids) {
        starts.push(core.starting(id));
    }
    for (i, id) in ids.into_iter().enumerate() {
        let mut hits = 0;
        with_starting_core(id, |api| {
            hits += 1;
            assert!(std::ptr::eq(api, cores[i].api()));
        });
        assert_eq!(hits, 1);
    }
    drop(starts.remove(1));
    let _next = cores[1].starting(next_connection_id());
    with_starting_core(ids[1], |_| panic!("late interrupt reached another start"));
    with_starting_core(0, |_| panic!("zero is not a connection id"));
}

/// Connects with all four cores and cancels them once `waiting` returns.
/// Returns how long the slowest one took to give up.
#[cfg(video_player)]
fn cancel_all_cores(host: std::net::SocketAddr, waiting: impl FnOnce()) -> Duration {
    let url = format!("rtsp://{host}");
    let ids = [(); 4].map(|()| next_connection_id());
    std::thread::scope(|scope| {
        let starts = ids.map(|id| {
            let parameters = NativeSessionParameters {
                rtsp_session_url: &url,
                ..super::tests::parameters(Default::default())
            };
            scope.spawn(move || {
                let traits = DecoderTraits {
                    slices_per_frame: 1,
                    continues_after_loss: false,
                };
                let mut session = NativeSession::new(parameters, id).unwrap();
                assert!(session.start(traits).is_err());
                std::time::Instant::now()
            })
        });
        waiting();
        let cancelled = std::time::Instant::now();
        for id in ids {
            NativeSession::interrupt_start(id);
        }
        let ends = starts.map(|start| start.join().unwrap());
        ends.into_iter().max().unwrap() - cancelled
    })
}

/// Far below the 10 and 15 seconds after which common-c gives up by itself.
#[cfg(video_player)]
const SOON: Duration = Duration::from_secs(2);

#[test]
#[cfg(video_player)]
fn cancelling_does_not_wait_for_a_host_that_never_answers() {
    use std::io::Read;
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut connections = Vec::new();
    let took = cancel_all_cores(host.local_addr().unwrap(), || {
        for _ in 0..4 {
            let (mut connection, _) = host.accept().unwrap();
            connection.read_exact(&mut [0; 7]).unwrap();
            connections.push(connection);
        }
    });
    println!("cancelled after {took:?}");
    assert!(took < SOON, "{took:?}");
}

/// Linux ignores connections to a full listener, as a firewall would.
#[test]
#[cfg(all(video_player, target_os = "linux"))]
fn cancelling_does_not_wait_for_a_host_that_drops_packets() {
    use std::{net::TcpStream, os::fd::AsRawFd};
    unsafe extern "C" {
        fn listen(socket: c_int, backlog: c_int) -> c_int;
    }
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    // SAFETY: the socket is open, and this only shortens its queue.
    assert_eq!(unsafe { listen(host.as_raw_fd(), 0) }, 0);
    let address = host.local_addr().unwrap();
    let patience = Duration::from_millis(200);
    let mut queued = Vec::new();
    while let Ok(connection) = TcpStream::connect_timeout(&address, patience) {
        queued.push(connection);
    }
    let took = cancel_all_cores(address, || std::thread::sleep(patience));
    println!("cancelled after {took:?}");
    assert!(took < SOON, "{took:?}");
}

#[test]
fn a_cancelled_connection_does_not_spoil_the_next_connectivity_test() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let core = CoreLease::acquire().unwrap();
    // SAFETY: this only sets a flag of an idle core.
    unsafe { (core.api().LiInterruptConnection)() };
    drop(core);
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let result = test_client_connectivity("127.0.0.1", port, ffi::ML_PORT_FLAG_UDP_47998);
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn each_ffi_table_reads_its_own_native_host_state() {
    let _serial = EVENT_CALLBACK_TEST_LOCK.lock().unwrap();
    let cores = four_cores();
    // Test the actual C globals through a public native getter so a missing
    // prefix on a reference between C files fails even if the build links.
    unsafe extern "C" {
        static mut SunshineFeatureFlags: u32;
        static mut mars1_SunshineFeatureFlags: u32;
        static mut mars2_SunshineFeatureFlags: u32;
        static mut mars3_SunshineFeatureFlags: u32;
    }
    let flags = [
        &raw mut SunshineFeatureFlags,
        &raw mut mars1_SunshineFeatureFlags,
        &raw mut mars2_SunshineFeatureFlags,
        &raw mut mars3_SunshineFeatureFlags,
    ];
    // SAFETY: All four cores are leased exclusively and no transport is running.
    let observed = unsafe {
        let saved = flags.map(|value| value.read());
        for (i, value) in flags.iter().enumerate() {
            value.write(1 << i);
        }
        let result = cores
            .each_ref()
            .map(|core| (core.api().LiGetHostFeatureFlags)());
        for (value, original) in flags.into_iter().zip(saved) {
            value.write(original);
        }
        result
    };
    assert_eq!(observed, [1, 2, 4, 8]);
}
