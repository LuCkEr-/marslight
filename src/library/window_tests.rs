//! The main window as someone with a keyboard meets it, with computers that
//! run in this process. Where the focus is after a frame shows only in a
//! window that is really drawn. Run through tests/linux-x11-input.sh, which
//! provides a private X server and an empty profile.

use super::*;
use crate::theme;
use gpui::{AnyWindowHandle, App, Application, AsyncApp, ElementId, WindowOptions};
use marslight::{
    backend::{ClientIdentity, HostAddress, MoonlightPorts},
    config::HostRecord,
    discovery::HostAvailability,
};
use std::{
    cell::Cell,
    io::Write,
    net::TcpListener,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

#[allow(dead_code)]
#[path = "../backend/test_host.rs"]
mod test_host;
mod updates;
use test_host::{TestHost, client_identity};

const APPS: [u32; 3] = [41, 42, 43];

/// A stream from here is a preview of this computer.
const HERE: &str = "127.0.0.1";
/// Linux connects this to the same place, but it counts as another computer.
#[cfg(video_player)]
const ELSEWHERE: &str = "0.0.0.0";

#[derive(Default)]
struct State {
    running: AtomicU32,
    /// How often it was asked for its state.
    asked: AtomicU32,
    /// Requests to this path wait for as long as it is set.
    held: Mutex<Option<&'static str>>,
    /// It turns requests to this path down.
    refused: Mutex<Option<&'static str>>,
}

/// A paired computer that starts and quits apps, but never sends a picture.
struct Computer {
    host: TestHost,
    address: String,
    state: Arc<State>,
    /// Its streams keep connecting until this is dropped.
    streams: Cell<Option<Sender<()>>>,
}

/// Takes the connections of streams and never finishes an answer. A stream gives
/// up after 15 seconds of silence, and a slow machine needs longer for a test.
fn answer_without_end(listener: TcpListener) -> Sender<()> {
    listener.set_nonblocking(true).unwrap();
    let (streams, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let mut connections = Vec::new();
        while ended.recv_timeout(Duration::from_secs(1)) == Err(RecvTimeoutError::Timeout) {
            connections.extend(listener.incoming().map_while(Result::ok));
            connections.retain(|mut connection| connection.write_all(b"R").is_ok());
        }
    });
    streams
}

impl Computer {
    fn start(name: String, address: &str) -> Self {
        let streams = TcpListener::bind((HERE, 0)).unwrap();
        let port = streams.local_addr().unwrap().port();
        let state = Arc::new(State::default());
        let shared = state.clone();
        let host = TestHost::start(move |secure, path| {
            let patience = Instant::now() + Duration::from_secs(30);
            while *shared.held.lock().unwrap() == Some(path) && Instant::now() < patience {
                std::thread::sleep(Duration::from_millis(5));
            }
            if *shared.refused.lock().unwrap() == Some(path) {
                return "<root status_code=\"500\" status_message=\"It does not react\"/>".into();
            }
            match path {
                "/serverinfo" => {
                    shared.asked.fetch_add(1, Ordering::Relaxed);
                    let info = test_host::server_info(&name, secure);
                    let game = shared.running.load(Ordering::Relaxed);
                    let state = if game == 0 { "FREE" } else { "BUSY" };
                    let more = format!(
                        "<state>SUNSHINE_SERVER_{state}</state><currentgame>{game}</currentgame></root>"
                    );
                    info.replace("</root>", &more)
                }
                "/applist" => {
                    let apps: String = APPS
                        .map(|id| format!("<App><AppTitle>App {id}</AppTitle><ID>{id}</ID></App>"))
                        .concat();
                    format!("<root status_code=\"200\">{apps}</root>")
                }
                "/launch" => {
                    shared.running.store(42, Ordering::Relaxed);
                    format!(
                        "<root status_code=\"200\"><sessionUrl0>rtsp://{HERE}:{port}</sessionUrl0></root>"
                    )
                }
                "/cancel" => {
                    shared.running.store(0, Ordering::Relaxed);
                    "<root status_code=\"200\"><cancel>1</cancel></root>".into()
                }
                _ => "<root status_code=\"404\" status_message=\"Not here\"/>".into(),
            }
        });
        Self {
            address: format!("{address}:{}", host.address.ports().http),
            host,
            state,
            streams: Cell::new(Some(answer_without_end(streams))),
        }
    }

    fn hold(&self, path: Option<&'static str>) {
        *self.state.held.lock().unwrap() = path;
    }

    #[cfg(video_player)]
    fn refuse(&self, path: &'static str) {
        *self.state.refused.lock().unwrap() = Some(path);
    }

    fn record(&self, name: &str) -> HostRecord {
        let mut record = HostRecord::new(name, self.address.clone());
        record.uuid = Some(name.into());
        record.https_port = Some(self.host.https_port());
        record.paired = true;
        record.set_server_certificate_der(&self.host.certificate);
        record
    }
}

impl Drop for Computer {
    /// The threads of the host end before it does.
    fn drop(&mut self) {
        self.hold(None);
    }
}

struct TestWindow {
    computers: Rc<Vec<Computer>>,
    handle: AnyWindowHandle,
    library: Entity<Library>,
    cx: AsyncApp,
    /// Nothing is left to check. If Marslight closes itself before that, the
    /// test ends with it and must not pass.
    done: Rc<Cell<bool>>,
}

impl TestWindow {
    fn update<R>(
        &mut self,
        change: impl FnOnce(&mut Library, &mut Window, &mut Context<Library>) -> R,
    ) -> R {
        let library = self.library.clone();
        self.handle
            .update(&mut self.cx, |_, window, cx| {
                library.update(cx, |library, cx| {
                    cx.notify();
                    change(library, window, cx)
                })
            })
            .expect("the window is open")
    }

    /// The focus can take a step after each of two frames.
    async fn frames(&mut self) {
        for _ in 0..4 {
            let (drawn, next) = smol::channel::bounded(1);
            self.update(|_, window, _| {
                window.on_next_frame(move |_, _| {
                    let _ = drawn.try_send(());
                });
            });
            let patience = self.cx.background_executor().timer(Duration::from_secs(5));
            smol::future::or(async { next.recv().await.expect("a frame") }, async {
                patience.await;
                panic!("the window is not drawn");
            })
            .await;
        }
    }

    async fn pause(&mut self, time: Duration) {
        self.cx.background_executor().timer(time).await;
        self.frames().await;
    }

    async fn until(&mut self, what: &str, reached: impl Fn(&Library) -> bool) {
        let patience = Instant::now() + Duration::from_secs(10);
        while !self.update(|library, _, _| reached(library)) {
            assert!(Instant::now() < patience, "still waiting until {what}");
            self.frames().await;
        }
        self.frames().await;
    }

    async fn must_close(&mut self) {
        self.done.set(true);
        self.until("Marslight has closed itself", |_| false).await;
    }

    fn key_down(&mut self, key: &str) {
        let key = gpui::Keystroke::parse(key).unwrap();
        self.handle
            .update(&mut self.cx, |_, window, cx| {
                window.dispatch_keystroke(key, cx);
            })
            .unwrap();
    }

    async fn key_up(&mut self, key: &str) {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        self.handle
            .update(&mut self.cx, |_, window, cx| {
                let up = gpui::KeyUpEvent { keystroke };
                window.dispatch_event(gpui::PlatformInput::KeyUp(up), cx);
            })
            .unwrap();
        self.frames().await;
    }

    async fn press(&mut self, key: &str) {
        self.key_down(key);
        self.key_up(key).await;
    }

    /// Whether the keyboard is on the control that the page wraps as `key`.
    fn is_on(&mut self, key: impl Into<ElementId>) -> bool {
        let key = key.into();
        self.update(|library, window, cx| library.page_scroll().is_on(key, window, cx))
    }

    async fn tab_to(&mut self, key: impl Into<ElementId>) {
        let key = key.into();
        for _ in 0..30 {
            if self.is_on(key.clone()) {
                return;
            }
            self.press("tab").await;
        }
        panic!("Tab does not reach {key:?}");
    }
}

/// Opens the window on the library of the first of the computers at these
/// addresses. Returns them after the test, or once Marslight has closed itself.
fn in_window_with(
    addresses: &[&str],
    test: impl AsyncFnOnce(&mut TestWindow) + 'static,
) -> Rc<Vec<Computer>> {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "Run tests/linux-x11-input.sh."
    );
    let computers = (1..).zip(addresses);
    let computers =
        computers.map(|(number, address)| Computer::start(format!("PC {number}"), address));
    let computers = Rc::new(computers.collect::<Vec<_>>());
    let shared = computers.clone();
    let done = Rc::new(Cell::new(false));
    let is_done = done.clone();
    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            theme::configure_theme(cx);
            let mut opened = None;
            let handle = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let library = cx.new(|cx| Library::new(window, cx));
                    opened = Some(library.clone());
                    cx.new(|cx| gpui_kit::Root::new(library.into(), window, cx))
                })
                .unwrap();
            let library = opened.unwrap();
            let mut profile = AppConfig::default();
            for (number, computer) in (1..).zip(shared.iter()) {
                profile.upsert_host(computer.record(&format!("PC {number}")));
            }
            library.update(cx, |library, cx| {
                assert!(library.startup_error.is_none() && library.hosts.is_empty());
                // A copy for the background never writes the profile.
                library.manager = HostManager::new(profile)
                    .with_identity(client_identity())
                    .background();
                library.hosts = library.manager.stored_hosts();
                for host in &mut library.hosts {
                    host.availability = HostAvailability::Online;
                }
                let first = library.hosts.iter().find(|host| host.name == "PC 1");
                library.selected_host = first.map(|host| host.id);
                // A GPU that is asked for its codecs while the test process ends
                // can crash it.
                library.settings.hardware_acceleration = false;
                library.probe_selected(cx);
            });
            cx.spawn(async move |cx| {
                let mut window = TestWindow {
                    computers: shared,
                    handle: handle.into(),
                    library,
                    cx: cx.clone(),
                    done: is_done,
                };
                window
                    .until("the apps are listed", |library| {
                        library.apps.len() == APPS.len() && !library.apps_loading
                    })
                    .await;
                test(&mut window).await;
                window.done.set(true);
                // Marslight waits for its streams, and they for an answer.
                for computer in window.computers.iter() {
                    computer.streams.take();
                }
                cx.update(|cx| cx.quit()).unwrap();
            })
            .detach();
        });
    assert!(done.get(), "Marslight closed itself during the test");
    computers
}

/// The same with computers that count as this one.
fn in_window(
    computers: usize,
    test: impl AsyncFnOnce(&mut TestWindow) + 'static,
) -> Rc<Vec<Computer>> {
    in_window_with(&vec![HERE; computers], test)
}

/// A disabled button loses the keyboard. The button was disabled while it
/// loaded, and a fast computer only hid that by answering before a frame.
#[test]
#[ignore = "requires a private X server"]
fn x11_refreshing_the_apps_keeps_the_keyboard_on_its_button() {
    in_window(1, async |window| {
        window.tab_to("reveal-reload").await;
        window.computers[0].hold(Some("/applist"));
        window.press("enter").await;
        window
            .until("the apps load", |library| library.apps_loading)
            .await;
        assert!(window.is_on("reveal-reload"));
        window.computers[0].hold(None);
        window
            .until("the apps are there", |library| !library.apps_loading)
            .await;
        assert!(window.is_on("reveal-reload"));
    });
}

#[cfg(video_player)]
mod streams {
    use super::*;
    use crate::{
        library::host_watch::{HostWatch, POLL_INTERVAL},
        player::Player,
        players::{Adjustments, Status, StreamEnd},
    };
    use gpui::{
        ClipboardItem, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
        PhysicalKeyEvent, Pixels, PlatformInput, Point, point,
    };
    #[cfg(feature = "audio-output")]
    use marslight::protocol::SoundMix;
    use marslight::{cli::StreamTarget, keymap::HostKey};
    use x11rb::{
        connection::Connection,
        protocol::{
            screensaver::{self, ConnectionExt as _},
            xproto::{self, ConnectionExt as _, InputFocus},
        },
        rust_connection::RustConnection,
    };

    /// The second app of a computer, with the settings the library has now.
    fn target(library: &Library, host: &str) -> Box<StreamTarget> {
        let host = library.hosts.iter().find(|known| known.name == host);
        Box::new(StreamTarget {
            host: host.unwrap().clone(),
            app: library.apps[1].clone(),
            settings: library.settings,
        })
    }

    /// The launch stays unanswered, so the stream does not end by itself.
    pub(super) async fn stream(window: &mut TestWindow, app: u32) {
        window.tab_to(("reveal-app", app)).await;
        window.press("enter").await;
        window
            .until("the board shows", |library| library.page == Page::Streams)
            .await;
    }

    /// Leaves the only stream.
    pub(super) async fn disconnect(window: &mut TestWindow) {
        window.press("ctrl-alt-shift-q").await;
        window
            .until("the library is back", |library| {
                library.page == Page::Library
            })
            .await;
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_the_keyboard_goes_on_at_the_app_whose_stream_has_ended() {
        in_window(1, async |window| {
            window.computers[0].hold(Some("/launch"));
            for (key, reached) in [
                ("tab", ElementId::from(("reveal-app", 42_u32))),
                ("right", ("reveal-app", 43_u32).into()),
                ("left", ("reveal-app", 41_u32).into()),
                ("down", "reveal-test".into()),
                ("up", "reveal-reload".into()),
            ] {
                window.update(|library, window, cx| {
                    let id = library.selected_host.unwrap();
                    library.launch(id, 42, "App 42".into(), window, cx);
                });
                window.frames().await;
                disconnect(window).await;
                window.press(key).await;
                assert!(window.is_on(reached), "{key} leads elsewhere");
            }
        });
    }

    /// Whoever was typing or playing goes on for a moment.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_keys_that_were_meant_for_a_stream_start_no_app_after_it() {
        in_window(1, async |window| {
            window.computers[0].hold(Some("/launch"));
            stream(window, 42).await;
            window.key_down("space");
            disconnect(window).await;
            window.key_up("space").await;
            let streams = |library: &mut Library, _: &mut Window, _: &mut Context<Library>| {
                library.players.len()
            };
            assert_eq!(window.update(streams), 0, "letting go of a key");
            for key in ["space", "enter"] {
                window.press(key).await;
                assert_eq!(window.update(streams), 0, "{key}");
            }
        });
    }

    /// A shortcut can start an app that the page shows only after scrolling.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_tab_brings_the_app_of_a_shortcut_into_view() {
        in_window(1, async |window| {
            window.computers[0].hold(Some("/launch"));
            window.update(|library, window, cx| {
                window.resize(gpui::size(px(920.), px(480.)));
                let target = target(library, "PC 1");
                library.open_startup(Startup::Target(target), window, cx);
            });
            window
                .until("the board shows", |library| library.page == Page::Streams)
                .await;
            disconnect(window).await;
            assert!(!window.update(|library, _, _| library.page_scroll().is_scrolled()));
            window.press("tab").await;
            assert!(window.is_on(("reveal-app", 42_u32)));
            assert!(window.update(|library, _, _| library.page_scroll().is_scrolled()));
        });
    }

    fn computer<'a>(library: &'a mut Library, name: &str) -> &'a mut Host {
        let mut hosts = library.hosts.iter_mut();
        hosts.find(|host| host.name == name).unwrap()
    }

    fn is_online(library: &Library, name: &str) -> bool {
        let online = HostAvailability::Online;
        let mut hosts = library.hosts.iter();
        hosts.any(|host| host.name == name && host.availability == online)
    }

    /// A shortcut opens a stream before anyone has asked the other computers.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_the_library_over_a_stream_asks_the_other_computers() {
        in_window(2, async |window| {
            window.computers[0].hold(Some("/launch"));
            stream(window, 42).await;
            // A round that began before the stream ends in this time.
            window.pause(Duration::from_secs(1)).await;
            window.update(|library, _, _| {
                library.watch = HostWatch::default();
                computer(library, "PC 2").availability = HostAvailability::Offline;
            });
            let computers = window.computers.clone();
            let asked = || {
                let asked = |computer: &Computer| computer.state.asked.load(Ordering::Relaxed);
                computers.iter().map(asked).collect::<Vec<_>>()
            };
            let before = asked();
            let round = POLL_INTERVAL + Duration::from_secs(1);
            window.pause(round).await;
            assert_eq!(asked(), before, "nobody sees the library");

            window.update(|library, window, cx| {
                library.leave_board(window, cx);
                let other = computer(library, "PC 2").clone();
                assert!(library.is_checking(&other));
            });
            let opened = Instant::now();
            window
                .until("PC 2 is online", |library| is_online(library, "PC 2"))
                .await;
            assert!(opened.elapsed() < POLL_INTERVAL, "it waited for a round");
            let after = asked();
            assert_eq!(after[0], before[0], "PC 1 streams");
            window.pause(round).await;
            assert_eq!(asked(), after, "the rounds are too close");
        });
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_an_offline_computer_is_checked_when_it_is_selected() {
        in_window(2, async |window| {
            window.computers[0].hold(Some("/launch"));
            stream(window, 42).await;
            window.update(|library, window, cx| library.leave_board(window, cx));
            window.pause(Duration::from_secs(1)).await;
            for answers in [true, false] {
                if !answers {
                    window.computers[1].refuse("/serverinfo");
                }
                window.computers[1].hold(Some("/serverinfo"));
                window.update(|library, _, cx| {
                    let other = computer(library, "PC 2");
                    other.availability = HostAvailability::Offline;
                    let other = other.clone();
                    assert!(!library.is_checking(&other));
                    library.select_host(other.id, cx);
                    assert!(library.is_checking(&other));
                });
                window.computers[1].hold(None);
                window
                    .until("PC 2 was checked", |library| {
                        !library.is_checking(library.selected().unwrap())
                    })
                    .await;
                window.update(|library, _, _| {
                    assert_eq!(is_online(library, "PC 2"), answers);
                    assert_eq!(library.notice, None, "nobody asked");
                });
            }
        });
    }

    /// Otherwise its page offers to resume an app that is no longer there.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_computer_that_ended_its_stream_is_checked_at_once() {
        in_window_with(&[ELSEWHERE, HERE], async |window| {
            go_live(window, "PC 2").await;
            for (selected, page) in [
                ("PC 1", Page::Library),
                ("PC 1", Page::Preferences),
                ("PC 2", Page::Library),
                ("PC 2", Page::Streams),
            ] {
                go_live(window, "PC 1").await;
                window.computers[0]
                    .state
                    .running
                    .store(0, Ordering::Relaxed);
                window.update(|library, _, cx| {
                    let ended = computer(library, "PC 1");
                    assert_eq!(ended.current_game, Some(42));
                    let id = ended.id;
                    library.selected_host = Some(computer(library, selected).id);
                    library.page = page;
                    // No round of the background answers in this time.
                    library.watch.finish_round(Instant::now());
                    let player = library.players.player(1).entity_id();
                    let ended = Status::Exited(StreamEnd::HostEnded);
                    library.player_reported(id, player, ended, cx);
                    assert_eq!(library.players.len(), 1);
                });
                let ended = Instant::now();
                window
                    .until("PC 1 is free", |library| {
                        let mut hosts = library.hosts.iter();
                        hosts.any(|host| host.name == "PC 1" && host.current_game.is_none())
                    })
                    .await;
                assert!(ended.elapsed() < POLL_INTERVAL, "{selected}, {page:?}");
                window.update(|library, _, _| {
                    assert_eq!(library.page, page);
                    assert_eq!(library.notice, None, "nobody asked");
                });
            }
        });
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_the_selected_stream_gets_the_keyboard_of_a_tile_that_ended() {
        in_window(2, async |window| {
            for computer in window.computers.iter() {
                computer.hold(Some("/launch"));
            }
            window.update(|library, window, cx| {
                for host in ["PC 1", "PC 2"] {
                    let target = target(library, host);
                    library.open_target(*target, window, cx);
                }
            });
            window.frames().await;
            let on_tile = |library: &mut Library, tile: usize, window: &Window, cx: &App| {
                library.players.has_keyboard(tile, window, cx)
            };
            assert!(window.update(|library, window, cx| on_tile(library, 1, window, cx)));

            // Disconnect is the last button of the first tile.
            let mut reached = false;
            for _ in 0..40 {
                window.press("shift-tab").await;
                reached = window.update(|library, window, cx| on_tile(library, 0, window, cx));
                if reached {
                    break;
                }
            }
            assert!(reached, "Shift + Tab does not reach the first tile");
            window.press("enter").await;
            window
                .until("the tile is gone", |library| library.players.len() == 1)
                .await;
            assert!(window.update(|library, window, cx| on_tile(library, 0, window, cx)));
            let fullscreen = window.update(|library, _, _| library.fullscreen.active(false));
            window.press("f11").await;
            let toggled = window.update(|library, _, _| library.fullscreen.active(false));
            assert_ne!(fullscreen, toggled, "F11 does nothing");
        });
    }

    /// Opens a stream. The computer has answered its launch and leaves the rest
    /// of the connection open until the test ends.
    async fn connect(window: &mut TestWindow, host: &str) -> Entity<Player> {
        let player = window.update(|library, window, cx| {
            let target = target(library, host);
            library.open_target(*target, window, cx);
            library.players.player(library.players.len() - 1).clone()
        });
        let patience = Instant::now() + Duration::from_secs(10);
        while !window.update(|_, _, cx| player.read(cx).is_connecting()) {
            assert!(Instant::now() < patience, "{host} does not answer");
            window.frames().await;
        }
        player
    }

    /// From here on the stream counts as live.
    async fn pretend_live(window: &mut TestWindow, player: &Entity<Player>) {
        window.update(|_, _, cx| player.update(cx, Player::pretend_live));
        window.frames().await;
    }

    async fn go_live(window: &mut TestWindow, host: &str) {
        let player = connect(window, host).await;
        pretend_live(window, &player).await;
    }

    /// The timer of the X server itself. Other tests need the display on.
    struct ScreenSaver(RustConnection);

    impl ScreenSaver {
        fn after(seconds: i16) -> Self {
            let saver = Self(x11rb::connect(None).unwrap().0);
            saver.set(seconds);
            saver
        }

        fn set(&self, seconds: i16) {
            let (blanking, exposures) = (xproto::Blanking::DEFAULT, xproto::Exposures::DEFAULT);
            let set = self.0.set_screen_saver(seconds, 0, blanking, exposures);
            set.unwrap().check().unwrap();
        }

        fn is_on(&self) -> bool {
            let root = self.0.setup().roots[0].root;
            let info = self.0.screensaver_query_info(root).unwrap();
            info.reply().unwrap().state == u8::from(screensaver::State::ON)
        }
    }

    impl Drop for ScreenSaver {
        fn drop(&mut self) {
            self.set(0);
            let reset = self.0.force_screen_saver(xproto::ScreenSaver::RESET);
            reset.unwrap().check().unwrap();
        }
    }

    /// Nobody touches the mouse or the keyboard in this time.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_the_display_stays_on_until_the_last_stream_has_ended() {
        in_window_with(&[ELSEWHERE, HERE], async |window| {
            for host in ["PC 1", "PC 2"] {
                go_live(window, host).await;
            }
            // The requests are made in the background.
            window.pause(Duration::from_secs(1)).await;
            let saver = ScreenSaver::after(1);
            for host in ["PC 1", "PC 2"] {
                window.pause(Duration::from_millis(2500)).await;
                assert!(!saver.is_on(), "{host} still streams");
                window.update(|library, _, cx| {
                    let ended = computer(library, host).id;
                    library.close_player(ended, cx);
                });
            }
            let patience = Instant::now() + Duration::from_secs(10);
            while !saver.is_on() {
                assert!(
                    Instant::now() < patience,
                    "the request outlasts the streams"
                );
                window.pause(Duration::from_millis(100)).await;
            }
        });
    }

    /// Whether the selected stream has the mouse and the system shortcuts. It is
    /// the one that was opened last.
    fn captures(window: &mut TestWindow) -> (bool, bool) {
        let last = window.update(|library, _, _| library.players.len() - 1);
        captures_of(window, last)
    }

    fn captures_of(window: &mut TestWindow, tile: usize) -> (bool, bool) {
        window.update(|library, _, cx| library.players.player(tile).read(cx).captures())
    }

    async fn click(window: &mut TestWindow, position: Point<Pixels>) {
        window.update(|_, window, cx| {
            let (button, modifiers) = (MouseButton::Left, Modifiers::default());
            for event in [
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers,
                }),
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                }),
            ] {
                window.dispatch_event(event, cx);
            }
        });
        window.frames().await;
    }

    /// Moves the pointer there and nothing else.
    fn point_at(window: &mut TestWindow, position: Point<Pixels>) {
        window.update(|_, window, cx| {
            let motion = MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            };
            window.dispatch_event(PlatformInput::MouseMove(motion), cx);
        });
    }

    const CAPTURE: &str = "ctrl-alt-shift-z";
    const TYPE_CLIPBOARD: &str = "ctrl-alt-shift-v";

    fn copy_text(window: &mut TestWindow) {
        let text = ClipboardItem::new_string("text ".repeat(100));
        window.update(|_, _, cx| cx.write_to_clipboard(text));
    }

    async fn types_the_clipboard(window: &mut TestWindow, tile: usize) -> bool {
        window.press(TYPE_CLIPBOARD).await;
        // Longer than the clipboard may take to answer.
        for _ in 0..30 {
            if window.update(|library, _, cx| library.players.player(tile).read(cx).is_typing()) {
                return true;
            }
            window.pause(Duration::from_millis(50)).await;
        }
        false
    }

    /// The host may never get that far, and nothing arrives there until it has.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_stream_takes_nothing_from_this_computer_until_it_is_connected() {
        in_window_with(&[ELSEWHERE], async |window| {
            copy_text(window);
            window.update(|library, window, _| {
                library.settings.capture_in_fullscreen = true;
                window.activate_window();
            });
            let player = connect(window, "PC 1").await;
            click(window, point(px(300.), px(400.))).await;
            for key in [CAPTURE, "f11"] {
                assert_eq!(captures(window), (false, false), "before {key}");
                window.press(key).await;
            }
            assert_eq!(captures(window), (false, false));
            assert!(!types_the_clipboard(window, 0).await);
            pretend_live(window, &player).await;
            assert_eq!(captures(window), (true, true));
            assert!(types_the_clipboard(window, 0).await);
        });
    }

    /// A computer may take two minutes to answer. Until then no message goes away
    /// by itself.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_shortcuts_leave_the_text_that_says_what_is_starting() {
        in_window_with(&[ELSEWHERE], async |window| {
            window.computers[0].hold(Some("/launch"));
            window.update(|library, window, cx| {
                window.activate_window();
                let target = target(library, "PC 1");
                library.open_target(*target, window, cx);
            });
            window.frames().await;
            let messages = |library: &mut Library, _: &mut Window, cx: &mut Context<Library>| {
                library.players.player(0).read(cx).messages()
            };
            let (text, cards) = window.update(messages);
            assert!(
                text.as_ref()
                    .is_some_and(|text| text.starts_with("Starting "))
            );
            for key in [TYPE_CLIPBOARD, CAPTURE] {
                window.press(key).await;
                assert_eq!(window.update(messages), (text.clone(), cards), "{key}");
            }
        });
    }

    /// Moves the keyboard back to a control of this tile, or without one to the
    /// bar above all tiles.
    async fn leave_the_picture(window: &mut TestWindow, tile: Option<usize>) {
        for _ in 0..40 {
            window.press("shift-tab").await;
            let reached = window.update(|library, window, cx| {
                let players = &library.players;
                let mut tiles = 0..players.len();
                tiles.find(|&tile| players.has_keyboard(tile, window, cx)) == tile
            });
            if reached {
                return;
            }
        }
        panic!("Shift + Tab does not reach {tile:?}");
    }

    /// A stream without the keyboard hears nothing, so it must not hold the
    /// mouse either. Behind another window nothing would take it back.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_shortcuts_on_a_control_bring_the_keyboard_to_the_stream_first() {
        in_window_with(&[ELSEWHERE; 2], async |window| {
            copy_text(window);
            window.update(|_, window, _| window.activate_window());
            for host in ["PC 1", "PC 2"] {
                go_live(window, host).await;
            }
            let right = window.update(|_, window, _| window.viewport_size().width - px(300.));
            for (control, stream, x) in [
                (Some(1), 1, right),
                (None, 1, right),
                (Some(0), 0, px(300.)),
            ] {
                point_at(window, point(x, px(400.)));
                leave_the_picture(window, control).await;
                assert_eq!(captures_of(window, stream), (false, false));
                window.press(CAPTURE).await;
                assert_eq!(captures_of(window, stream), (true, true), "{control:?}");
                assert_eq!(captures_of(window, 1 - stream), (false, false));
                window.press(CAPTURE).await;
                assert_eq!(captures_of(window, stream), (false, false));

                leave_the_picture(window, control).await;
                assert!(types_the_clipboard(window, stream).await, "{control:?}");
                window.press(TYPE_CLIPBOARD).await;
            }
            leave_the_picture(window, Some(0)).await;
            point_at(window, point(px(300.), px(400.)));
            window.press(CAPTURE).await;
            assert_eq!(captures_of(window, 0), (true, true));
            take_the_focus_away();
            window.frames().await;
            assert_eq!(captures_of(window, 0), (false, false));
        });
    }

    /// How far a stream has come.
    #[derive(Clone, Copy)]
    enum Stage {
        Launching,
        Connecting,
        Live,
    }

    /// Only the keyboard hook of Windows knows about the modifiers that it took
    /// for the last stream. The window reports that they come up.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_modifiers_from_the_last_stream_count_until_they_come_up() {
        const LETTER: (&str, u32) = ("s", 31);
        const MODIFIERS: [(&str, u32); 3] = [("control", 29), ("shift", 42), ("alt", 56)];
        for (case, (address, stage, enable_keyboard)) in [
            (ELSEWHERE, Stage::Live, true),
            (ELSEWHERE, Stage::Live, false),
            (ELSEWHERE, Stage::Connecting, true),
            (ELSEWHERE, Stage::Launching, true),
            (HERE, Stage::Live, true),
        ]
        .into_iter()
        .enumerate()
        {
            in_window_with(&[address, ELSEWHERE], async move |window| {
                window.update(|library, window, _| {
                    library.settings.enable_keyboard = enable_keyboard;
                    window.activate_window();
                });
                match stage {
                    Stage::Launching => {
                        window.computers[0].hold(Some("/launch"));
                        window.update(|library, window, cx| {
                            let target = target(library, "PC 1");
                            library.open_target(*target, window, cx);
                        });
                    }
                    Stage::Connecting => {
                        connect(window, "PC 1").await;
                    }
                    Stage::Live => go_live(window, "PC 1").await,
                }
                go_live(window, "PC 2").await;
                window.update(|library, _, cx| {
                    let held = MODIFIERS.map(|(_, code)| HostKey::from_physical(code).unwrap());
                    let [next, last] = [0, 1].map(|tile| library.players.player(tile).clone());
                    next.update(cx, |player, _| player.pretend_held(held.to_vec()));
                    last.update(cx, Player::disconnect);
                });
                window
                    .until("the last stream is gone", |library| {
                        library.players.len() == 1
                    })
                    .await;
                assert!(!shows_statistics(window));
                for pressed in [true, false] {
                    move_key(window, LETTER, pressed);
                }
                assert!(shows_statistics(window), "case {case}: they are down");
                for key in MODIFIERS {
                    move_key(window, key, false);
                }
                move_key(window, LETTER, true);
                assert!(shows_statistics(window), "case {case}: they are up");
            });
        }
    }

    fn shows_statistics(window: &mut TestWindow) -> bool {
        window.update(|library, _, cx| {
            let player = library.players.player(0).read(cx);
            player.adjustments().statistics
        })
    }

    /// The window itself knows of no modifier that is down.
    fn move_key(window: &mut TestWindow, (key, code): (&str, u32), pressed: bool) {
        let event = PhysicalKeyEvent {
            code,
            key: key.into(),
            modifiers: Modifiers::default(),
            pressed,
            is_held: false,
        };
        window.update(|_, window, cx| {
            window.dispatch_event(PlatformInput::PhysicalKey(event), cx);
        });
    }

    /// As another program does when it raises itself.
    fn take_the_focus_away() {
        let (connection, _) = x11rb::connect(None).unwrap();
        connection
            .set_input_focus(InputFocus::NONE, x11rb::NONE, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    /// The shortcut hands both back to this computer. A game that gets the
    /// mouse again without Alt + Tab would lose the screen to another program.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_the_mouse_never_returns_to_a_stream_without_the_system_shortcuts() {
        in_window_with(&[ELSEWHERE], async |window| {
            window.update(|library, window, _| {
                library.settings.capture_in_fullscreen = true;
                window.activate_window();
            });
            go_live(window, "PC 1").await;
            assert_eq!(captures(window), (false, true), "a stream in a window");
            for (step, (key, expected)) in [
                ("f11", (true, true)),
                (CAPTURE, (false, false)),
                ("f11", (false, false)),
                ("f11", (true, true)),
                ("f11", (false, true)),
            ]
            .into_iter()
            .enumerate()
            {
                window.press(key).await;
                assert_eq!(captures(window), expected, "step {step}, {key}");
            }
        });
    }

    /// With several tiles the pointer has to stay free to select another one.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_full_screen_captures_the_mouse_only_for_a_stream_that_fills_it() {
        in_window_with(&[ELSEWHERE; 2], async |window| {
            window.update(|library, window, _| {
                library.settings.capture_in_fullscreen = true;
                window.activate_window();
            });
            for host in ["PC 1", "PC 2"] {
                go_live(window, host).await;
            }
            for enlarged in [false, true] {
                if enlarged {
                    window.update(|library, _, _| library.players.toggle_zoom());
                }
                window.press("f11").await;
                assert_eq!(captures(window), (enlarged, true));
                window.press("f11").await;
                assert_eq!(captures(window), (false, true));
            }
        });
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_click_that_captures_the_mouse_also_takes_the_system_shortcuts() {
        in_window_with(&[ELSEWHERE], async |window| {
            window.update(|_, window, _| window.activate_window());
            go_live(window, "PC 1").await;
            let (picture, toolbar) = (point(px(300.), px(400.)), point(px(300.), px(4.)));
            click(window, picture).await;
            assert_eq!(captures(window), (false, true), "nobody asked for it");
            window.press(CAPTURE).await;
            assert_eq!(captures(window), (true, true));
            for _ in 0..2 {
                for key in ["f11", "f11"] {
                    window.press(key).await;
                }
                assert_eq!(captures(window), (false, true), "full screen has ended");
                click(window, picture).await;
                assert_eq!(captures(window), (true, true));
            }
            for key in ["f11", "f11"] {
                window.press(key).await;
            }
            // Beside the picture it cannot capture, but it still hands back.
            click(window, toolbar).await;
            window.press(CAPTURE).await;
            assert_eq!(captures(window), (false, false));
            click(window, picture).await;
            assert_eq!(captures(window), (true, true));
        });
    }

    /// The time of a message must not run out behind another window.
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_messages_count_as_read_only_in_front_of_someone() {
        in_window(2, async |window| {
            window.computers[1].refuse("/launch");
            window.update(|library, window, cx| {
                let target = target(library, "PC 2");
                library.open_target(*target, window, cx);
            });
            go_live(window, "PC 1").await;
            let read = |window: &mut TestWindow| {
                window.update(|library, _, cx| {
                    let players = &library.players;
                    let messages = players.player(0).read(cx).messages_are_read();
                    (messages, players.seen_failures())
                })
            };
            window
                .until("PC 2 has failed", |library| library.players.len() == 1)
                .await;
            assert_eq!(read(window), (false, vec![false]), "not the active window");
            window.update(|_, window, _| window.activate_window());
            window.frames().await;
            assert_eq!(read(window), (true, vec![true]));
            window.update(|library, window, cx| library.leave_board(window, cx));
            window.frames().await;
            assert!(!read(window).0, "the library covers the stream");
        });
    }

    #[cfg(feature = "audio-output")]
    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_live_preview_leaves_the_sound_with_the_other_stream() {
        in_window_with(&[ELSEWHERE, HERE, ELSEWHERE], async |window| {
            window.update(|library, _, _| library.settings.sound_mix = SoundMix::Selected);
            for (host, heard) in [("PC 1", 0), ("PC 2", 0), ("PC 3", 2)] {
                go_live(window, host).await;
                let tile = window.update(|library, _, _| library.players.heard_tile());
                assert_eq!(tile, Some(heard), "{host} is live");
            }
        });
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_reconnect_brings_a_stream_back_as_the_user_left_it() {
        in_window(2, async |window| {
            let changed = Adjustments {
                #[cfg(feature = "audio-output")]
                muted: true,
                statistics: true,
                pointer_hidden: true,
            };
            for computer in window.computers.iter() {
                computer.hold(Some("/launch"));
            }
            let failing = window.update(|library, window, cx| {
                let targets = ["PC 1", "PC 2"].map(|host| target(library, host));
                let id = targets[1].host.id;
                for target in targets {
                    library.open_target(*target, window, cx);
                }
                let player = library.players.player(1).clone();
                assert_eq!(player.read(cx).adjustments(), Adjustments::default());
                player.update(cx, |player, _| player.adjust(changed));
                id
            });
            window.computers[1].refuse("/launch");
            window.computers[1].hold(None);
            window
                .until("PC 2 has failed", |library| library.players.len() == 1)
                .await;
            window.computers[1].hold(Some("/launch"));
            window.update(|library, window, cx| {
                library.reconnect(failing, window, cx);
                let adjustments =
                    [0, 1].map(|tile| library.players.player(tile).read(cx).adjustments());
                assert_eq!(adjustments, [Adjustments::default(), changed]);
            });
        });
    }

    /// Leaves a stream before the computer has answered the launch.
    pub(super) async fn leave(window: &mut TestWindow, exit: bool) {
        window.update(|library, _, _| {
            library.settings.quit_host_app = true;
            library.settings.exit_after_stream = exit;
        });
        window.computers[0].hold(Some("/launch"));
        stream(window, 42).await;
        // The stream was opened with these settings and keeps them.
        window.update(|library, _, _| library.settings = StreamSettings::default());
        disconnect(window).await;
    }

    fn says(library: &Library, text: &str) -> bool {
        library
            .leaving()
            .is_some_and(|leaving| leaving.contains(text))
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_an_app_that_was_left_is_quit_before_its_computer_streams_again() {
        let computers = in_window(1, async |window| {
            leave(window, false).await;
            let id = window.update(|library, _, _| library.selected_host.unwrap());
            window.computers[0].hold(Some("/cancel"));
            window
                .until("the app quits", |library| {
                    library
                        .players
                        .left_app(id)
                        .is_some_and(|app| !app.starting)
                })
                .await;
            assert!(window.update(|library, _, _| library.leaving().is_none()));
            window.tab_to(("reveal-app", 41_u32)).await;
            window.press("enter").await;
            window.update(|library, _, _| {
                assert_eq!(library.players.len(), 0);
                let notice = library.notice.as_deref().unwrap();
                assert!(notice.contains("App 42 is still quitting"), "{notice}");
            });

            window.computers[0].hold(None);
            window
                .until("the computer is free", |library| {
                    library.players.is_settled()
                        && library.hosts[0].availability == HostAvailability::Online
                        && library.hosts[0].current_game.is_none()
                })
                .await;
            assert!(window.update(|library, _, _| library.notice.is_none()));
        });
        assert_eq!(computers[0].state.running.load(Ordering::Relaxed), 0);
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_marslight_exits_once_the_app_of_its_last_stream_has_quit() {
        let computers = in_window(1, async |window| {
            leave(window, true).await;
            window
                .until("it says so", |library| {
                    says(library, "Waiting for PC 1 to start App 42")
                })
                .await;
            window.computers[0].hold(Some("/cancel"));
            window
                .until("it says more", |library| {
                    says(library, "Quitting App 42 on PC 1…")
                })
                .await;
            window.computers[0].hold(None);
            window.must_close().await;
        });
        assert_eq!(computers[0].state.running.load(Ordering::Relaxed), 0);
    }

    /// PC 2 refuses to quit its app from now on. Returns once the window says so.
    async fn refuse(window: &mut TestWindow) {
        window.computers[1].refuse("/cancel");
        window.computers[1].hold(None);
        window
            .until("the failure is shown", |library| {
                let notice = library.notice.as_deref().unwrap_or_default();
                notice.contains("Could not quit App 42 on PC 2. ")
            })
            .await;
    }

    /// The window has said that the app of PC 2 did not quit, and stays open.
    fn stays(library: &mut Library, _: &mut Window, cx: &mut Context<Library>) {
        assert!(!library.busy && !library.closing);
        assert_eq!(library.page, Page::Library);
        let notice = library.notice.as_deref().unwrap();
        assert!(notice.contains("Could not quit App 42 on PC 2. "));
        let refusing = library.hosts.iter().find(|host| host.name == "PC 2");
        assert_eq!(refusing.unwrap().current_game, Some(42));
        assert!(library.close_window(cx), "the next time it closes at once");
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_closed_window_stays_to_say_that_an_app_did_not_quit() {
        in_window(2, async |window| {
            // The library shows PC 1, and a shortcut starts an app of PC 2.
            window.computers[0].refuse("/launch");
            window.computers[1].hold(Some("/launch"));
            window.update(|library, window, cx| {
                let failing = target(library, "PC 1");
                library.settings.quit_host_app = true;
                let target = target(library, "PC 2");
                library.open_startup(Startup::Target(target), window, cx);
                library.open_target(*failing, window, cx);
            });
            window
                .until("PC 1 fails on the board", |library| {
                    library.selected().unwrap().name == "PC 2" && library.players.len() == 1
                })
                .await;
            assert!(!window.update(|library, _, cx| library.close_window(cx)));
            window
                .until("the library is back", |library| {
                    library.page == Page::Library
                })
                .await;
            let shown = |library: &Library| {
                let shown = library.selected().unwrap();
                shown.name == "PC 2" && library.apps_host == Some(shown.id)
            };
            assert!(window.update(|library, _, _| shown(library)));
            refuse(window).await;
            window
                .until("the apps of PC 2 are listed", |library| {
                    shown(library) && library.apps.len() == APPS.len() && !library.apps_loading
                })
                .await;
            window.update(|library, window, cx| {
                let notice = library.notice.as_deref().unwrap();
                assert!(notice.contains("PC 1 · "), "{notice}");
                stays(library, window, cx);
            });
        });
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_a_stream_that_ends_last_does_not_hide_that_an_app_did_not_quit() {
        in_window(2, async |window| {
            for computer in window.computers.iter() {
                computer.hold(Some("/launch"));
            }
            window.update(|library, window, cx| {
                let slow = target(library, "PC 1");
                library.settings.quit_host_app = true;
                let target = target(library, "PC 2");
                let id = target.host.id;
                library.open_target(*target, window, cx);
                library.open_target(*slow, window, cx);
                library.close_player(id, cx);
                // The window was closed, and the native part of the stream from
                // PC 1 takes a moment to stop.
                library.closing = true;
                library.busy = true;
            });
            refuse(window).await;
            window.update(|library, _, cx| {
                assert!(library.closing);
                let slow = library.hosts.iter().find(|host| host.name == "PC 1");
                library.close_player(slow.unwrap().id, cx);
            });
            window
                .until("the window stays open", |library| !library.closing)
                .await;
            window.update(stays);
        });
    }

    #[test]
    #[ignore = "requires a private X server"]
    fn x11_closing_twice_does_not_wait_for_an_answer() {
        let closed = Rc::new(Cell::new(None));
        let at = closed.clone();
        in_window(1, async move |window| {
            leave(window, false).await;
            at.set(Some(Instant::now()));
            for _ in 0..2 {
                assert!(!window.update(|library, _, cx| library.close_window(cx)));
                window.frames().await;
            }
            assert!(window.update(|library, _, _| says(library, "closes in a moment")));
            window.must_close().await;
        });
        // The computer still owes the answer to the launch.
        assert!(closed.get().unwrap().elapsed() < Duration::from_secs(10));
    }
}
