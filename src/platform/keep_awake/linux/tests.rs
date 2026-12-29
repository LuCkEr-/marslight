use super::*;
use std::{
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    sync::Mutex,
    time::Instant,
};

/// Asks nobody. The desktop of whoever runs the tests stays out of them.
fn nobody() -> Ways {
    Ways {
        login_service: Command::new("true"),
        session_bus: Err(zbus::Error::Failure("no bus".into())),
        x_display: None,
    }
}

fn on_bus(address: &str) -> Ways {
    Ways {
        session_bus: address.try_into(),
        ..nobody()
    }
}

fn on_display(display: String) -> Ways {
    Ways {
        x_display: Some(display),
        ..nobody()
    }
}

fn until<T>(what: &str, mut reached: impl FnMut() -> Option<T>) -> T {
    let patience = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = reached() {
            return value;
        }
        assert!(Instant::now() < patience, "still waiting until {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn answer(request: &Request) -> Answer {
    until("everybody has answered", || request.answer())
}

/// The stream starts and ends as usual with services that take a connection and
/// then say nothing.
#[test]
fn a_service_that_hangs_delays_neither_the_start_nor_the_end() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let begin = |ways| {
        let started = Instant::now();
        let request = Request::start(ways);
        let (service, _) = listener.accept().unwrap();
        let connected = Instant::now();
        assert!(request.answer().is_none());
        drop(request);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(connected.elapsed() < Duration::from_secs(1));
        service
    };
    let mut bus = begin(on_bus(&format!("tcp:host=127.0.0.1,port={port}")));
    // Its thread does not stay behind.
    bus.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    bus.read_to_end(&mut Vec::new()).unwrap();
    begin(on_display(format!("127.0.0.1:{}", port - 6000)));
}

#[test]
fn the_reasons_are_told_if_nobody_keeps_the_display_on() {
    let request = Request::start(on_display("/nowhere".into()));
    let refusal = answer(&request).unwrap_err();
    assert!(refusal.starts_with("X server: "), "{refusal}");
    assert!(refusal.ends_with(" Session bus: no bus."), "{refusal}");
}

#[test]
fn a_helper_that_ignores_the_end_of_the_stream_is_ended() {
    let mut helper = Command::new("sleep");
    helper.arg("30");
    let lock = IdleLock::start(helper);
    let process = format!("/proc/{}", lock.0.as_ref().unwrap().id());
    assert!(std::fs::exists(&process).unwrap());
    let ended = Instant::now();
    drop(lock);
    assert!(ended.elapsed() < Duration::from_secs(10));
    assert!(!std::fs::exists(&process).unwrap());
}

#[test]
#[ignore = "requires a Linux login session with idle inhibition"]
fn idle_lock_lasts_only_for_the_stream() {
    let lock = IdleLock::start(Ways::of_this_desktop(false).login_service);
    let id = lock.0.as_ref().unwrap().id().to_string();
    let is_listed = || {
        let output = Command::new("systemd-inhibit")
            .args(["--list", "--no-pager", "--no-legend"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).lines().any(|line| {
            line.starts_with("Marslight")
                && line.split_whitespace().any(|field| field == id)
                && line.split_whitespace().any(|field| field == "idle")
        })
    };
    until("the lock is listed", || is_listed().then_some(()));
    drop(lock);
    until("the lock is gone", || (!is_listed()).then_some(()));
}

/// A session bus of its own, which ends with the test.
struct PrivateBus {
    daemon: Child,
    address: String,
}

impl PrivateBus {
    fn start() -> Self {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is installed");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().into(),
        }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// Stands in for the desktop and writes down who asks it for what.
#[derive(Clone, Default)]
struct ScreenSaver(Arc<Mutex<Vec<(String, String)>>>);

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaver {
    fn inhibit(
        &self,
        application: &str,
        reason: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> u32 {
        let sender = header.sender().unwrap().to_string();
        let mut asked = self.0.lock().unwrap();
        asked.push((sender, format!("{application}: {reason}")));
        asked.len() as u32
    }

    fn un_inhibit(&self, cookie: u32) {
        self.0.lock().unwrap()[cookie as usize - 1].1 = "ended".into();
    }
}

#[test]
#[ignore = "requires dbus-daemon"]
fn x11_the_desktop_is_asked_once_for_each_stream_and_told_when_it_ends() {
    let bus = PrivateBus::start();
    let request = Request::start(on_bus(&bus.address));
    let refusal = answer(&request).unwrap_err();
    assert!(refusal.contains("ServiceUnknown"), "{refusal}");

    let desktop = ScreenSaver::default();
    let service = smol::block_on(async {
        let path = "/org/freedesktop/ScreenSaver";
        zbus::connection::Builder::address(bus.address.as_str())?
            .name(SCREEN_SAVER)?
            .serve_at(path, desktop.clone())?
            .build()
            .await
    })
    .unwrap();
    let is_connected = |sender: &str| {
        let reply = smol::block_on(service.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &sender,
        ));
        reply.unwrap().body().deserialize::<bool>().unwrap()
    };

    let mut streams = [(); 2].map(|()| {
        let request = Request::start(on_bus(&bus.address));
        assert_eq!(answer(&request), Ok(()));
        Some(request)
    });
    let state = |stream: usize| desktop.0.lock().unwrap()[stream].clone();
    assert_eq!(desktop.0.lock().unwrap().len(), 2);
    for (stream, request) in streams.iter_mut().enumerate() {
        let (sender, asked) = state(stream);
        assert_eq!(asked, "Marslight: Streaming");
        assert!(is_connected(&sender));
        *request = None;
        // A desktop that forgets about it notices that the caller is gone.
        until("the stream has left the bus", || {
            (!is_connected(&sender)).then_some(())
        });
        assert_eq!(state(stream).1, "ended");
    }
}
