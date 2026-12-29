//! The controller reader. One thread owns the only gilrs instance for the
//! life of the process. Streams and the pages of the window subscribe to it.
//! Several instances would poll every device several times and overwrite each
//! other's rumble.

use super::*;
use gilrs::{EventType, Filter, ev::filter::axis_dpad_to_button};
use std::sync::{Once, PoisonError, atomic::AtomicU32};

mod mouse;
mod navigation;
mod pads;
mod rumble;
use navigation::Pages;
pub use navigation::{NavKey, navigation_keys};
use pads::{PadInfo, PadInput, StreamPads};
pub(super) use pads::{PadOptions, battery_info};
#[cfg(test)]
pub(super) use pads::{announce_persistent_gamepad, button_flag};
pub(super) use rumble::RumbleLevels;
use rumble::RumbleOutput;

/// An event ends this wait at once, so it only bounds rumble and pointer motion.
/// Linux reports a change when it happens. Windows has to be asked, which
/// gilrs-core does about every 1.5 ms while a controller is in use.
const ACTIVE_WAIT: Duration = Duration::from_millis(4);
/// Without a stream, only drain events and keep the list of devices current.
const IDLE_WAIT: Duration = Duration::from_millis(100);
const BATTERY_INTERVAL: Duration = Duration::from_secs(60);
/// Windows lists controllers that are already attached shortly after the
/// first query. Linux finds them during the query.
const STARTUP_WAIT: Duration = Duration::from_millis(if cfg!(windows) { 250 } else { 0 });
/// A controller that is just being unplugged can fail several times in a row.
/// Without a pause it would use up every restart before it is gone.
const RESTART_WAIT: Duration = Duration::from_millis(100);

static READER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
/// Panics on the threads that gilrs reads the devices with.
static GILRS_PANICS: AtomicU32 = AtomicU32::new(0);

enum Request {
    Subscribe {
        id: u64,
        queue: Arc<RuntimeCommandQueue>,
        options: PadOptions,
    },
    /// The reply confirms that this stream's input and rumble have ended.
    Unsubscribe {
        id: u64,
        done: mpsc::Sender<()>,
    },
    Count(mpsc::Sender<usize>),
    Navigate(Pages),
    /// The streams that this reader serves.
    #[cfg(test)]
    Streams(mpsc::Sender<Vec<u64>>),
    #[cfg(test)]
    Panic,
}

/// Start the reader if it is not running and hand it a request. It exits only
/// if the system offers no controller support or if it keeps panicking, so a
/// later stream may retry.
fn ask_reader(request: Request) {
    let mut reader = READER.lock().unwrap_or_else(PoisonError::into_inner);
    let request = match &*reader {
        Some(reader) => match reader.send(request) {
            Ok(()) => return,
            Err(mpsc::SendError(request)) => request,
        },
        None => request,
    };
    let (sender, requests) = mpsc::channel();
    let _ = sender.send(request);
    let worker = thread::Builder::new()
        .name("marslight-pads".into())
        .spawn(move || read_controllers(requests));
    if worker.is_ok() {
        *reader = Some(sender);
    }
}

/// Driver data can make gilrs panic, also while it starts. The streams have
/// nobody else to read their controllers, so a new reader takes over whom the
/// last one served.
fn read_controllers(requests: mpsc::Receiver<Request>) {
    watch_gilrs();
    let mut restarts = Restarts::default();
    let (mut streams, mut pages) = (Vec::new(), None);
    for attempt in 0_u32.. {
        let mut reader = None;
        let finished = catch_unwind(AssertUnwindSafe(|| {
            reader = Reader::new();
            let Some(reader) = &mut reader else {
                // Without a panic before it, this system has no support.
                return attempt == 0;
            };
            reader.settle();
            reader.take_over(std::mem::take(&mut streams), pages.take());
            reader.run(&requests)
        }));
        if let Ok(true) = finished {
            return;
        }
        if let Some(mut reader) = reader {
            streams.append(&mut reader.streams);
            pages = pages.or(reader.pages.take());
            if reader.lost_a_thread() {
                // Only that thread could have withdrawn the callbacks that
                // Windows runs for a new controller. They end the program if
                // nobody can receive from them any more.
                std::mem::forget(reader.gilrs);
            }
        }
        if !restarts.allowed(Instant::now()) {
            crate::log!("The controller reader keeps stopping");
            return give_up(requests, streams);
        }
        crate::log!("The controller reader stopped. Starting it again.");
        thread::sleep(RESTART_WAIT);
    }
}

/// Lets go of everything the hosts still see as held, and tells every stream,
/// also one that has only just asked.
fn give_up(requests: mpsc::Receiver<Request>, streams: Vec<(u64, StreamPads)>) {
    for (_, mut stream) in streams {
        stream.lost_reader();
    }
    // Requests are sent under this lock. The next one starts a new reader.
    let _closing = READER.lock().unwrap_or_else(PoisonError::into_inner);
    for request in requests.try_iter() {
        if let Request::Subscribe { queue, .. } = request {
            queue.controllers_lost.store(true, Ordering::Release);
        }
    }
    drop(requests);
}

/// gilrs does not notice when one of its own threads panics. The reader would
/// go on without a single event, and buttons would stay held on the hosts.
fn watch_gilrs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            // The vendored gilrs names its rumble thread differently, because
            // without that one only the rumble is gone.
            if thread::current().name() == Some("gilrs") {
                GILRS_PANICS.fetch_add(1, Ordering::Release);
            }
            previous(panic);
        }));
    });
}

/// Count attached controllers without blocking the caller. The first use
/// starts the reader, so ask early and collect the answer when it is needed.
pub(crate) fn count_gamepads() -> mpsc::Receiver<usize> {
    let (reply, count) = mpsc::channel();
    ask_reader(Request::Count(reply));
    count
}

/// One stream's subscription to the reader.
pub(super) struct GamepadCapture {
    id: u64,
}

impl GamepadCapture {
    pub(super) fn start(id: u64, queue: Arc<RuntimeCommandQueue>, options: PadOptions) -> Self {
        ask_reader(Request::Subscribe { id, queue, options });
        Self { id }
    }
}

impl Drop for GamepadCapture {
    fn drop(&mut self) {
        let (done, ended) = mpsc::channel();
        let request = Request::Unsubscribe { id: self.id, done };
        let sent = match &*READER.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(reader) => reader.send(request).is_ok(),
            None => false,
        };
        // A stuck driver must not hold up the player for long.
        if sent {
            let _ = ended.recv_timeout(Duration::from_millis(500));
        }
    }
}

impl RuntimeCommandQueue {
    /// Keep the newest rumble for the reader. Returns false for other events.
    pub(super) fn record_rumble(&self, event: &NativeEvent) -> bool {
        if !matches!(
            event,
            NativeEvent::Rumble { .. } | NativeEvent::TriggerRumble { .. }
        ) {
            return false;
        }
        let sender = self.gamepad_sender();
        if sender.enabled() {
            self.rumble
                .lock()
                .expect("rumble levels")
                .record(sender.revision(), event);
        }
        true
    }

    pub(super) fn request_shortcut(&self, shortcut: ControllerShortcut) {
        self.shortcuts
            .lock()
            .expect("controller shortcuts")
            .push_back(shortcut);
    }

    pub(super) fn take_shortcut(&self) -> Option<ControllerShortcut> {
        self.shortcuts
            .lock()
            .expect("controller shortcuts")
            .pop_front()
    }
}

struct Reader {
    gilrs: gilrs::Gilrs,
    /// Connected controllers in the order they were found.
    pads: Vec<PadInfo>,
    streams: Vec<(u64, StreamPads)>,
    pages: Option<Pages>,
    rumble: RumbleOutput,
    battery_due: Instant,
    /// `GILRS_PANICS` before this reader started.
    gilrs_panics: u32,
}

impl Reader {
    fn new() -> Option<Self> {
        #[cfg(test)]
        tests::start();
        let gilrs_panics = GILRS_PANICS.load(Ordering::Acquire);
        // The default filters add a dead zone of up to 10% and drop changes
        // under 1%, on top of what the game does itself. `next_event` applies
        // the one filter we need, which is why it also updates the state.
        let gilrs = gilrs::GilrsBuilder::new()
            .with_default_filters(false)
            .set_update_state(false)
            .build()
            .ok()?;
        let pads = gilrs
            .gamepads()
            .map(|(id, gamepad)| PadInfo::new(id, &gamepad))
            .collect();
        Some(Self {
            gilrs,
            pads,
            streams: Vec::new(),
            pages: None,
            rumble: RumbleOutput::default(),
            battery_due: Instant::now() + BATTERY_INTERVAL,
            gilrs_panics,
        })
    }

    /// Wait until the first controller shows up, but not for long.
    fn settle(&mut self) {
        let settled = Instant::now() + STARTUP_WAIT;
        while self.pads.is_empty()
            && let Some(left) = settled.checked_duration_since(Instant::now())
            && !left.is_zero()
        {
            self.read(left);
        }
    }

    /// Serve whom a stopped reader left behind, if there was one.
    fn take_over(&mut self, streams: Vec<(u64, StreamPads)>, pages: Option<Pages>) {
        (self.streams, self.pages) = (streams, pages);
        for (_, stream) in &mut self.streams {
            stream.restart(&self.pads);
        }
        self.pages.iter_mut().for_each(Pages::forget);
    }

    fn lost_a_thread(&self) -> bool {
        GILRS_PANICS.load(Ordering::Acquire) != self.gilrs_panics
    }

    /// True once nobody can ask for anything any more. False if gilrs has
    /// lost a thread and somebody has to start over.
    fn run(&mut self, requests: &mpsc::Receiver<Request>) -> bool {
        while !self.lost_a_thread() {
            let request = if self.streams.is_empty() && self.pages.is_none() {
                let request = requests.recv_timeout(IDLE_WAIT);
                self.read(Duration::ZERO);
                match request {
                    Ok(request) => Some(request),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return true,
                }
            } else {
                self.read(self.wait());
                requests.try_recv().ok()
            };
            if let Some(request) = request {
                self.answer(request);
            }
            let now = Instant::now();
            for (_, stream) in &mut self.streams {
                stream.tick(now);
            }
            self.share_with_pages();
            if let Some(pages) = &mut self.pages {
                pages.tick(now);
            }
            self.refresh_batteries(now);
            self.play_rumble();
        }
        false
    }

    fn wait(&self) -> Duration {
        match &self.pages {
            Some(pages) if self.streams.is_empty() => pages.wait(Instant::now(), IDLE_WAIT),
            _ => ACTIVE_WAIT,
        }
    }

    /// The pages get the controllers only while no stream has them, so one
    /// press can never act in both places.
    fn share_with_pages(&mut self) {
        self.pages.take_if(|pages| !pages.open());
        if let Some(pages) = &mut self.pages {
            if self.streams.iter().any(|(_, stream)| stream.has_input()) {
                pages.forget();
            } else {
                pages.listen(&self.gilrs);
            }
        }
    }

    fn answer(&mut self, request: Request) {
        match request {
            Request::Subscribe { id, queue, options } => {
                let stream = StreamPads::new(queue, options, &self.pads);
                self.streams.push((id, stream));
            }
            Request::Unsubscribe { id, done } => {
                self.streams.retain(|(stream, _)| *stream != id);
                self.play_rumble();
                let _ = done.send(());
            }
            Request::Count(reply) => {
                let _ = reply.send(self.pads.len());
            }
            Request::Navigate(pages) => self.pages = Some(pages),
            #[cfg(test)]
            Request::Streams(reply) => {
                let _ = reply.send(self.streams.iter().map(|(id, _)| *id).collect());
            }
            #[cfg(test)]
            Request::Panic => panic!("a controller driver"),
        }
    }

    /// Wait for the first event, then take everything that came with it.
    fn read(&mut self, wait: Duration) {
        let mut event = self.next_event(Some(wait));
        while let Some(current) = event {
            self.handle(current);
            event = self.next_event(None);
        }
    }

    fn next_event(&mut self, wait: Option<Duration>) -> Option<gilrs::Event> {
        let event = match wait {
            Some(wait) => self.gilrs.next_event_blocking(Some(wait)),
            None => self.gilrs.next_event(),
        }
        .filter_ev(&axis_dpad_to_button, &mut self.gilrs)?;
        self.gilrs.update(&event);
        Some(event)
    }

    fn handle(&mut self, event: gilrs::Event) {
        let id = usize::from(event.id);
        let input = match event.event {
            EventType::Connected => return self.connect(event.id),
            EventType::Disconnected => return self.disconnect(id),
            EventType::ButtonPressed(button, _) => PadInput::Button(button, true),
            EventType::ButtonReleased(button, _) => PadInput::Button(button, false),
            EventType::ButtonChanged(button, value, _) => PadInput::Value(button, value),
            EventType::AxisChanged(axis, value, _) => PadInput::Axis(axis, value),
            _ => return,
        };
        let now = Instant::now();
        for (_, stream) in &mut self.streams {
            stream.input(id, input, event.time, now);
        }
        self.share_with_pages();
        if let Some(pages) = &mut self.pages {
            pages.input(input, event.id, &self.gilrs, now);
        }
    }

    fn connect(&mut self, id: gilrs::GamepadId) {
        let Some(gamepad) = self.gilrs.connected_gamepad(id) else {
            return;
        };
        let info = PadInfo::new(id, &gamepad);
        // Windows also reports the controllers found by the first query.
        if self.pads.iter().any(|pad| pad.id == info.id) {
            return;
        }
        self.pads.push(info);
        for (_, stream) in &mut self.streams {
            stream.connect(info);
        }
        self.pages.iter_mut().for_each(Pages::forget);
    }

    fn disconnect(&mut self, id: usize) {
        self.pads.retain(|pad| pad.id != id);
        for (_, stream) in &mut self.streams {
            stream.disconnect(id);
        }
        self.pages.iter_mut().for_each(Pages::forget);
        self.rumble
            .play(&mut self.gilrs, id, rumble::MotorLevels::default());
    }

    fn refresh_batteries(&mut self, now: Instant) {
        if self.streams.is_empty() || now < self.battery_due {
            return;
        }
        self.battery_due = now + BATTERY_INTERVAL;
        for (id, gamepad) in self.gilrs.gamepads() {
            let (id, battery) = (usize::from(id), battery_info(gamepad.power_info()));
            if let Some(pad) = self.pads.iter_mut().find(|pad| pad.id == id) {
                pad.battery = battery;
            }
            for (_, stream) in &mut self.streams {
                stream.set_battery(id, battery);
            }
        }
    }

    /// Only the stream that owns the controllers reports levels above zero.
    fn play_rumble(&mut self) {
        for pad in &self.pads {
            let levels = self
                .streams
                .iter()
                .map(|(_, stream)| stream.rumble(pad.id))
                .fold(rumble::MotorLevels::default(), rumble::MotorLevels::max);
            self.rumble.play(&mut self.gilrs, pad.id, levels);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: PadOptions = PadOptions {
        swap_face_buttons: false,
        mouse: true,
        multiple: true,
        persist: false,
    };

    /// Threads that read controllers or play rumble.
    #[cfg(target_os = "linux")]
    fn controller_threads() -> usize {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("comm")).ok())
            .filter(|name| matches!(name.trim(), "gilrs" | "gilrs-rumble" | "marslight-pads"))
            .count()
    }

    /// The tests would otherwise count each other's threads.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    thread_local! {
        /// Which readers of this thread panic while they start. The lowest
        /// bit stands for the next one.
        static BAD_STARTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn start() {
        let starts = BAD_STARTS.get();
        BAD_STARTS.set(starts >> 1);
        assert!(starts & 1 == 0, "a controller driver at the start");
    }

    /// Stream 7 and the reader that it has asked for.
    struct Rig {
        reader: mpsc::Sender<Request>,
        worker: thread::JoinHandle<()>,
        queue: Arc<RuntimeCommandQueue>,
    }

    impl Rig {
        /// Nothing if the system does not support controllers.
        fn new(bad_starts: u32) -> Option<Self> {
            Reader::new()?;
            let queue = RuntimeCommandQueue::new();
            let (reader, requests) = mpsc::channel();
            let subscribe = Request::Subscribe {
                id: 7,
                queue: Arc::clone(&queue),
                options: PadOptions {
                    persist: true,
                    ..OPTIONS
                },
            };
            assert!(reader.send(subscribe).is_ok());
            let worker = thread::spawn(move || {
                BAD_STARTS.set(bad_starts);
                read_controllers(requests);
            });
            Some(Self {
                reader,
                worker,
                queue,
            })
        }

        /// A reader has this stream, and the stream has heard of no trouble.
        fn is_served(&self) -> bool {
            let (reply, served) = mpsc::channel();
            self.reader.send(Request::Streams(reply)).is_ok()
                && served.recv_timeout(Duration::from_secs(5)) == Ok(vec![7])
                && !self.queue.controllers_lost.load(Ordering::Acquire)
        }

        /// The host sees the controller, and nothing on it is held.
        fn is_released(&self) -> bool {
            let commands = self.queue.drain_batch(usize::MAX);
            commands.iter().any(|command| {
                matches!(
                    command,
                    NativeRuntimeCommand::Input(crate::input::InputEvent::Controller(state))
                        if state.button_flags == 0 && state.active_gamepad_mask & 1 == 1
                )
            })
        }

        fn gave_up(self) -> bool {
            self.worker.join().unwrap();
            Arc::strong_count(&self.queue) == 1
                && self.queue.controllers_lost.load(Ordering::Acquire)
        }
    }

    #[test]
    fn a_panicking_reader_is_replaced_and_keeps_its_streams_until_it_gives_up() {
        let _serial = ONE_AT_A_TIME.lock();
        let Some(rig) = Rig::new(0) else { return };
        assert!(rig.is_served());
        for _ in 0..2 {
            rig.is_released();
            assert!(rig.reader.send(Request::Panic).is_ok());
            assert!(rig.is_served() && rig.is_released());
        }
        assert!(rig.reader.send(Request::Panic).is_ok());
        assert!(rig.gave_up());
    }

    #[test]
    fn a_reader_that_panics_while_it_starts_counts_like_one_that_panics_later() {
        let _serial = ONE_AT_A_TIME.lock();
        // The first one, while the stream still waits to be served.
        let Some(rig) = Rig::new(0b1) else { return };
        assert!(rig.is_served());
        // The successor, because the controller fails again in the same way.
        let rig = Rig::new(0b10).unwrap();
        assert!(rig.is_served());
        rig.is_released();
        assert!(rig.reader.send(Request::Panic).is_ok());
        assert!(rig.is_served() && rig.is_released());
        // Every successor.
        let rig = Rig::new(0b110).unwrap();
        assert!(rig.is_served());
        assert!(rig.reader.send(Request::Panic).is_ok());
        assert!(rig.gave_up());
        // No reader ever starts. The stream has to hear of that as well.
        assert!(Rig::new(0b111).unwrap().gave_up());
    }

    #[test]
    fn a_reader_starts_again_if_gilrs_loses_the_thread_that_reads_the_devices() {
        let _serial = ONE_AT_A_TIME.lock();
        let Some(rig) = Rig::new(0) else { return };
        assert!(rig.is_served());
        rig.is_released();
        let devices = thread::Builder::new()
            .name("gilrs".into())
            .spawn(|| panic!("a controller driver"))
            .unwrap();
        assert!(devices.join().is_err());
        let limit = Instant::now() + Duration::from_secs(5);
        while !rig.is_released() {
            assert!(Instant::now() < limit, "nobody noticed");
            thread::sleep(ACTIVE_WAIT);
        }
        assert!(rig.is_served());
    }

    #[test]
    fn streams_share_one_reader_and_leave_nothing_behind() {
        let _serial = ONE_AT_A_TIME.lock();
        let stream = |id| {
            let queue = RuntimeCommandQueue::new();
            let capture = GamepadCapture::start(id, Arc::clone(&queue), OPTIONS);
            (capture, queue)
        };
        let streams = [stream(1), stream(2)];
        let (reply, served) = mpsc::channel();
        ask_reader(Request::Streams(reply));
        // There is no answer if the system does not support controllers.
        if let Ok(served) = served.recv_timeout(Duration::from_secs(5)) {
            assert!(served.contains(&1) && served.contains(&2), "{served:?}");
        }
        #[cfg(target_os = "linux")]
        let threads = controller_threads();
        for (capture, queue) in streams {
            drop(capture);
            assert_eq!(Arc::strong_count(&queue), 1, "still read after leaving");
        }
        for id in 3..6 {
            drop(stream(id));
        }
        #[cfg(target_os = "linux")]
        assert!(controller_threads() <= threads);
    }
}
