//! What GPUI reads from the clipboard of another program. Run through
//! tests/linux-x11-input.sh, which provides a private X server.
#![cfg(all(target_os = "linux", feature = "native-core"))]

use std::{
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use gpui::Application;
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME,
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
            SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, WindowClass,
        },
    },
    wrapper::ConnectionExt as _,
};

const TEXT: &str = "two\tcells \u{1f600}";

/// A program that offers a picture of its text too, and names it first. It
/// hangs once the other end of `answers` is gone.
fn own_clipboard(ready: mpsc::Sender<()>, answers: mpsc::Receiver<()>) {
    let (connection, screen) = x11rb::connect(None).unwrap();
    let root = connection.setup().roots[screen].root;
    let window = connection.generate_id().unwrap();
    connection
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .unwrap();
    let atom = |name: &str| {
        let cookie = connection.intern_atom(false, name.as_bytes()).unwrap();
        cookie.reply().unwrap().atom
    };
    let (targets, picture, text) = (atom("TARGETS"), atom("image/png"), atom("UTF8_STRING"));
    connection
        .set_selection_owner(window, atom("CLIPBOARD"), CURRENT_TIME)
        .unwrap();
    connection.sync().unwrap();
    ready.send(()).unwrap();
    // The process ends this thread with the test.
    while let Ok(event) = connection.wait_for_event() {
        let Event::SelectionRequest(request) = event else {
            continue;
        };
        if answers.try_recv() == Err(mpsc::TryRecvError::Disconnected) {
            continue;
        }
        let (to, property) = (request.requestor, request.property);
        let replace = PropMode::REPLACE;
        if request.target == targets {
            connection
                .change_property32(replace, to, property, AtomEnum::ATOM, &[picture, text])
                .unwrap();
        } else {
            let contents = if request.target == text {
                TEXT.as_bytes()
            } else {
                b"a picture"
            };
            connection
                .change_property8(replace, to, property, request.target, contents)
                .unwrap();
        }
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: to,
            selection: request.selection,
            target: request.target,
            property,
        };
        connection
            .send_event(false, to, EventMask::NO_EVENT, answer)
            .unwrap();
        connection.flush().unwrap();
    }
}

#[test]
#[ignore = "requires a private X server"]
fn x11_the_clipboard_is_read_as_text_and_a_hung_owner_holds_nothing_up() {
    assert!(
        std::env::var_os("MARSLIGHT_PRIVATE_X11").is_some(),
        "Run tests/linux-x11-input.sh."
    );
    let limit = Duration::from_millis(500);
    let (ready, owned) = mpsc::channel();
    let (answering, answers) = mpsc::channel();
    std::thread::spawn(|| own_clipboard(ready, answers));
    owned.recv().unwrap();
    let done = Arc::new(Mutex::new(false));
    let finished = Arc::clone(&done);
    Application::new().run(move |cx| {
        assert_eq!(cx.compositor_name(), "X11");
        // The loop only accepts the end once it runs.
        cx.spawn(async move |cx| {
            let copied = cx.update(|cx| cx.read_from_clipboard()).unwrap();
            // Not the picture of the cells.
            assert_eq!(copied.and_then(|item| item.text()).as_deref(), Some(TEXT));
            let text = cx.update(|cx| cx.read_clipboard_text(limit)).unwrap();
            assert_eq!(text.await.unwrap().as_deref(), Some(TEXT));

            drop(answering);
            let start = Instant::now();
            let text = cx.update(|cx| cx.read_clipboard_text(limit)).unwrap();
            assert!(start.elapsed() < limit / 2, "the window waited");
            assert!(text.await.is_err());
            assert!(start.elapsed() < limit * 3, "{:?}", start.elapsed());
            *finished.lock().unwrap() = true;
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    assert!(*done.lock().unwrap());
}
