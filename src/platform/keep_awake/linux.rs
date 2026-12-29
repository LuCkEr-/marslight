//! Linux has no single place that keeps a display on, so all of them are asked:
//!
//! - The desktop, over the session bus. GNOME, KDE and most others listen there,
//!   and GNOME also stops its own timer that puts the computer to sleep.
//! - The X server, whose screen saver has a timer of its own.
//! - The login service, which can put an idle computer to sleep. GNOME and the X
//!   server do not look at its locks, so this alone says nothing about the
//!   display.
//!
//! A Wayland compositor gets its request through `platform/wayland.rs`.

use smol::{
    Timer,
    channel::{Receiver, Sender},
    future::or,
};
use std::{
    process::{Child, Command, Stdio},
    sync::{Arc, OnceLock},
    thread,
    time::Duration,
};
use x11rb::{protocol::screensaver::ConnectionExt, rust_connection::RustConnection};

const SCREEN_SAVER: &str = "org.freedesktop.ScreenSaver";
/// As long as D-Bus itself waits for a service that has yet to start.
const PATIENCE: Duration = Duration::from_secs(25);
/// Closing the connection ends the request as well, only less politely.
const FAREWELL: Duration = Duration::from_secs(1);

/// Whom to ask. The tests put others in their place.
pub(super) struct Ways {
    login_service: Command,
    session_bus: zbus::Result<zbus::Address>,
    /// Only if the window is there. Under Wayland this would start Xwayland.
    x_display: Option<String>,
}

impl Ways {
    pub(super) fn of_this_desktop(on_x11: bool) -> Self {
        // Only idle inhibition is needed. Taking over the lid switch can
        // require additional authorization and invalidate the whole lock.
        let mut login_service = Command::new("systemd-inhibit");
        login_service.args([
            "--what=idle",
            "--who=Marslight",
            "--why=Streaming",
            "--mode=block",
            "cat",
        ]);
        Self {
            login_service,
            session_bus: zbus::Address::session(),
            x_display: on_x11.then(|| std::env::var("DISPLAY").unwrap_or_default()),
        }
    }
}

type Answer = Result<(), String>;

/// A thread of its own makes the requests and holds them, because each of the
/// services can hang. Dropping this ends the thread, but does not wait for it.
pub(super) struct Request {
    answer: Arc<OnceLock<Answer>>,
    _open: Sender<()>,
}

impl Request {
    pub(super) fn start(ways: Ways) -> Self {
        let (open, closed) = smol::channel::bounded(1);
        let answer = Arc::new(OnceLock::new());
        let reply = Arc::clone(&answer);
        let thread = thread::Builder::new()
            .name("marslight-awake".into())
            .spawn(move || hold(ways, &reply, &closed));
        if let Err(error) = thread {
            let _ = answer.set(Err(error.to_string()));
        }
        Self {
            answer,
            _open: open,
        }
    }

    /// Whether the desktop or the X server keeps the display on, as soon as
    /// both have answered.
    pub(super) fn answer(&self) -> Option<Answer> {
        self.answer.get().cloned()
    }
}

fn hold(ways: Ways, reply: &OnceLock<Answer>, closed: &Receiver<()>) {
    let _lock = IdleLock::start(ways.login_service);
    let x_server = ways.x_display.map(|display| {
        suspend_screen_saver(&display).map_err(|error| format!("X server: {error}."))
    });
    smol::block_on(async {
        let desktop = or(
            async { Some(Inhibition::start(ways.session_bus).await) },
            async {
                let _ = closed.recv().await;
                None
            },
        );
        let Some(desktop) = desktop.await else {
            return;
        };
        let _ = reply.set(match (&x_server, &desktop) {
            (Some(Ok(_)), _) | (_, Ok(_)) => Ok(()),
            (None, Err(bus)) => Err(format!("Session bus: {bus}.")),
            (Some(Err(x_server)), Err(bus)) => Err(format!("{x_server} Session bus: {bus}.")),
        });
        match desktop {
            Ok(desktop) => desktop.hold_until(closed.recv()).await,
            Err(_) => {
                let _ = closed.recv().await;
            }
        }
    });
}

/// The server forgets the request when the connection closes.
fn suspend_screen_saver(display: &str) -> Result<RustConnection, Box<dyn std::error::Error>> {
    let (connection, _) = x11rb::connect(Some(display))?;
    connection.screensaver_query_version(1, 1)?.reply()?;
    connection.screensaver_suspend(1)?.check()?;
    Ok(connection)
}

/// The desktop counts it for as long as the connection is open, so it also ends
/// if Marslight does.
struct Inhibition {
    connection: zbus::Connection,
    cookie: u32,
}

impl Inhibition {
    async fn start(bus: zbus::Result<zbus::Address>) -> zbus::Result<Self> {
        let request = async {
            let connection = zbus::connection::Builder::address(bus?)?
                .internal_executor(false)
                .build()
                .await?;
            let reason = ("Marslight", "Streaming");
            let reply = call(&connection, "Inhibit", &reason).await?;
            let cookie = reply.body().deserialize()?;
            Ok(Self { connection, cookie })
        };
        or(request, async {
            Timer::after(PATIENCE).await;
            Err(zbus::Error::Failure("no answer".into()))
        })
        .await
    }

    async fn hold_until(self, end: impl Future) {
        serve(&self.connection, end).await;
        let farewell = async {
            let _ = call(&self.connection, "UnInhibit", &self.cookie).await;
        };
        or(farewell, async {
            Timer::after(FAREWELL).await;
        })
        .await;
        let _ = self.connection.close().await;
    }
}

async fn call(
    connection: &zbus::Connection,
    method: &str,
    arguments: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> zbus::Result<zbus::Message> {
    let path = "/org/freedesktop/ScreenSaver";
    let call = connection.call_method(
        Some(SCREEN_SAVER),
        path,
        Some(SCREEN_SAVER),
        method,
        arguments,
    );
    serve(connection, call).await
}

/// Runs what the connection needs beside `work`, which saves it a thread.
async fn serve<T>(connection: &zbus::Connection, work: impl Future<Output = T>) -> T {
    or(work, async {
        loop {
            connection.executor().tick().await;
        }
    })
    .await
}

/// A lock of the login service. Its helper holds it until the pipe closes, also
/// if Marslight crashes.
struct IdleLock(Option<Child>);

impl IdleLock {
    fn start(mut helper: Command) -> Self {
        let helper = helper
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            // Not every system has a login service.
            .stderr(Stdio::null())
            .spawn();
        Self(helper.ok())
    }
}

impl Drop for IdleLock {
    fn drop(&mut self) {
        let Some(mut helper) = self.0.take() else {
            return;
        };
        drop(helper.stdin.take());
        // Let the helper release the lock normally, unless its service hangs.
        for _ in 0..100 {
            if matches!(helper.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = helper.kill();
        let _ = helper.wait();
    }
}

#[cfg(test)]
mod tests;
