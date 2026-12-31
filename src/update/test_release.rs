//! A project of its own for the tests: a key that nobody else has, and a server
//! on loopback in the place of GitHub.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use sha2::{Digest, Sha256};

use super::manifest::Keys;

pub(super) struct Signer(Ed25519KeyPair);

impl Signer {
    pub fn new() -> Self {
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Self(Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap())
    }

    pub fn keys(&self) -> Keys {
        Self::keys_of(&[self])
    }

    pub fn keys_of(signers: &[&Self]) -> Keys {
        let lines = signers
            .iter()
            .map(|signer| BASE64.encode(signer.0.public_key()) + "\n");
        Keys::parse(&lines.collect::<String>())
    }

    pub fn sign(&self, text: &str) -> Vec<u8> {
        Self::sign_with(&[self], text)
    }

    pub fn sign_with(signers: &[&Self], text: &str) -> Vec<u8> {
        let lines = signers.iter().map(|signer| {
            let signature = BASE64.encode(signer.0.sign(text.as_bytes()));
            format!("# signature: {signature}\n")
        });
        (lines.collect::<String>() + text).into_bytes()
    }

    /// The signed update information of a release with one package.
    pub fn release(&self, version: &str, kind: &str, file: &str, contents: &[u8]) -> Vec<u8> {
        let entry = entry(kind, file, contents);
        self.sign(&format!(
            "version = \"{version}\"\ndate = \"2027-01-15\"\n\n{entry}"
        ))
    }
}

pub(super) fn entry(kind: &str, file: &str, contents: &[u8]) -> String {
    let hash: String = Sha256::digest(contents)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "[[packages]]\nkind = \"{kind}\"\nfile = \"{file}\"\nsize = {}\nsha256 = \"{hash}\"\n",
        contents.len()
    )
}

#[derive(Debug, Clone)]
pub(super) enum Answer {
    Body(Vec<u8>),
    Status(u16),
    Redirect(String),
    /// Ends after these bytes, although more were announced.
    Truncated(Vec<u8>, usize),
    /// Goes on for as long as someone reads, without saying how much comes.
    Endless,
    /// Accepts the request and says nothing.
    Silent,
    /// Stops after these bytes and keeps the connection open.
    Stalled(Vec<u8>, usize),
    /// A byte now and then.
    Trickle(usize),
}

pub(super) struct Server {
    pub url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    listener: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub fn start(answer: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (Arc::clone(&requests), Arc::clone(&stop));
        let answer = Arc::new(answer);
        let listener = thread::spawn(move || {
            for connection in listener.incoming() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(connection) = connection else { continue };
                let (answer, seen) = (Arc::clone(&answer), Arc::clone(&seen));
                let stopped = Arc::clone(&stopped);
                thread::spawn(move || {
                    let Some(request) = read_request(&connection) else {
                        return;
                    };
                    let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
                    seen.lock().unwrap().push(request);
                    // The client may leave at any time.
                    let _ = reply(&connection, answer(&path), &stopped);
                });
            }
        });
        Self {
            url,
            requests,
            stop,
            listener: Some(listener),
        }
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the thread, which then closes the port.
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

fn read_request(mut connection: &TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        connection.read_exact(&mut byte).ok()?;
        request.push(byte[0]);
    }
    String::from_utf8(request).ok()
}

fn reply(mut connection: &TcpStream, answer: Answer, stop: &AtomicBool) -> std::io::Result<()> {
    let head = |status: u16, more: &str| {
        format!("HTTP/1.1 {status} Answer\r\nConnection: close\r\n{more}\r\n")
    };
    let sized = |bytes: usize| head(200, &format!("Content-Length: {bytes}\r\n"));
    let wait = || {
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(20));
        }
    };
    match answer {
        Answer::Body(body) => {
            connection.write_all(sized(body.len()).as_bytes())?;
            connection.write_all(&body)
        }
        Answer::Status(status) => {
            connection.write_all(head(status, "Content-Length: 0\r\n").as_bytes())
        }
        Answer::Redirect(to) => {
            let more = format!("Content-Length: 0\r\nLocation: {to}\r\n");
            connection.write_all(head(302, &more).as_bytes())
        }
        Answer::Truncated(body, announced) => {
            connection.write_all(sized(announced).as_bytes())?;
            connection.write_all(&body)
        }
        Answer::Endless => {
            connection.write_all(head(200, "").as_bytes())?;
            loop {
                connection.write_all(&[0; 4096])?;
            }
        }
        Answer::Silent => {
            wait();
            Ok(())
        }
        Answer::Stalled(body, announced) => {
            connection.write_all(sized(announced).as_bytes())?;
            connection.write_all(&body)?;
            wait();
            Ok(())
        }
        Answer::Trickle(announced) => {
            connection.write_all(sized(announced).as_bytes())?;
            loop {
                connection.write_all(&[0])?;
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Something to start in the place of Marslight.
#[cfg(target_os = "linux")]
pub(super) fn script(path: &std::path::Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
}
