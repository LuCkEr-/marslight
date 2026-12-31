//! Where updates come from: the releases of the project on GitHub. This needs
//! no account and tells the server nothing but the version of this program.
//! What arrives is only as good as its signature, see `manifest.rs`.

use std::{
    env,
    io::Read,
    net::IpAddr,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
    redirect::Policy,
};

use super::{
    Cancel, UpdateError, Version,
    manifest::{MAX_MANIFEST_BYTES, Package},
};
use crate::backend::http::causes;

/// The page with all releases. A person reads it and the updates lie below it.
const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");
const MAX_REDIRECTS: usize = 5;
const CHUNK_BYTES: usize = 64 * 1024;

/// The page of the newest release.
pub fn download_page() -> String {
    format!("{RELEASES}/latest")
}

/// The page that says what is new in a version.
pub fn release_page(version: Version) -> String {
    format!("{RELEASES}/tag/v{version}")
}

#[derive(Debug, Clone)]
pub(super) struct Source {
    releases: String,
    patience: Patience,
}

/// A server that stops in the middle must not keep an update waiting for ever,
/// and neither must one that sends a byte now and then.
#[derive(Debug, Clone, Copy)]
struct Patience {
    /// For a connection, for the answer to a request and between two pieces.
    answer: Duration,
    /// At least so many bytes have to arrive in each of these periods.
    least: usize,
    period: Duration,
}

impl Source {
    /// Tests put a server of their own in the place of GitHub. That is safe,
    /// because it cannot sign anything.
    pub fn from_environment() -> Self {
        let other = env::var("MARSLIGHT_UPDATE_URL").ok();
        Self::at(
            other
                .as_deref()
                .filter(|url| !url.is_empty())
                .unwrap_or(RELEASES),
        )
    }

    pub fn at(releases: &str) -> Self {
        Self {
            releases: releases.trim_end_matches('/').to_owned(),
            patience: Patience {
                answer: Duration::from_secs(30),
                least: 64 * 1024,
                period: Duration::from_secs(60),
            },
        }
    }

    pub fn manifest(&self, cancel: &Cancel) -> Result<Vec<u8>, UpdateError> {
        let mut file = Vec::new();
        let path = "latest/download/update.toml";
        self.fetch(path, MAX_MANIFEST_BYTES, cancel, &mut |bytes| {
            file.extend_from_slice(bytes);
            Ok(())
        })?;
        Ok(file)
    }

    /// Passes the package on as it arrives. Nobody has checked it by then.
    pub fn package(
        &self,
        version: Version,
        package: &Package,
        cancel: &Cancel,
        take: &mut dyn FnMut(&[u8]) -> Result<(), UpdateError>,
    ) -> Result<(), UpdateError> {
        let path = format!("download/v{version}/{}", package.file);
        self.fetch(&path, package.size, cancel, take)
    }

    /// The request runs on a thread of its own, so that cancelling it takes no
    /// longer than a moment even if the server is silent. The thread notices
    /// at the next piece, or when its patience ends.
    fn fetch(
        &self,
        path: &str,
        most: u64,
        cancel: &Cancel,
        take: &mut dyn FnMut(&[u8]) -> Result<(), UpdateError>,
    ) -> Result<(), UpdateError> {
        let url = Url::parse(&format!("{}/{path}", self.releases));
        let url = url
            .ok()
            .filter(|url| is_permitted(url, None))
            .ok_or(UpdateError::Insecure)?;
        let client = client(&url, self.patience)?;
        let (sender, pieces) = mpsc::sync_channel(4);
        thread::Builder::new()
            .name("marslight-update".into())
            .spawn(move || {
                if let Err(error) = receive(&client, url, most, &sender) {
                    let _ = sender.send(Err(error));
                }
            })
            .map_err(|_| UpdateError::Interrupted)?;

        let mut received = 0;
        let (mut period, mut in_period) = (Instant::now(), 0);
        loop {
            let piece = pieces.recv_timeout(Duration::from_millis(50));
            if cancel.is_cancelled() {
                return Err(UpdateError::Cancelled);
            }
            match piece {
                Ok(piece) => {
                    let piece: Vec<u8> = piece?;
                    received += piece.len() as u64;
                    if received > most {
                        return Err(UpdateError::Damaged);
                    }
                    in_period += piece.len();
                    take(&piece)?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                // Whether that was everything is for the signature or the hash
                // to decide.
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if period.elapsed() > self.patience.period {
                if in_period < self.patience.least {
                    return Err(UpdateError::Interrupted);
                }
                (period, in_period) = (Instant::now(), 0);
            }
        }
    }
}

fn client(url: &Url, patience: Patience) -> Result<Client, UpdateError> {
    let mut client = Client::builder()
        .user_agent(concat!("marslight/", env!("CARGO_PKG_VERSION")))
        // The next server has no business knowing the address before it.
        .referer(false)
        .redirect(Policy::custom(|attempt| {
            let before = attempt.previous();
            if before.len() > MAX_REDIRECTS || !is_permitted(attempt.url(), before.last()) {
                attempt.error("not permitted")
            } else {
                attempt.follow()
            }
        }))
        .connect_timeout(patience.answer)
        // reqwest applies this to the answer and then to each read.
        .timeout(patience.answer);
    if is_loopback(url) {
        client = client.no_proxy();
    }
    client.build().map_err(|_| UpdateError::Unreachable)
}

/// Only HTTPS, except on this computer. A secure server cannot lead back to an
/// address without it.
fn is_permitted(url: &Url, from: Option<&Url>) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => is_loopback(url) && from.is_none_or(|from| from.scheme() == "http"),
        _ => false,
    }
}

fn is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let address = host.trim_start_matches('[').trim_end_matches(']');
        host == "localhost" || address.parse().is_ok_and(|ip: IpAddr| ip.is_loopback())
    })
}

type Piece = Result<Vec<u8>, UpdateError>;

fn receive(
    client: &Client,
    url: Url,
    most: u64,
    pieces: &mpsc::SyncSender<Piece>,
) -> Result<(), UpdateError> {
    let mut response = client.get(url).send().map_err(|error| failure(&error))?;
    check_answer(&response, most)?;
    loop {
        let mut piece = vec![0; CHUNK_BYTES];
        let read = response
            .read(&mut piece)
            .map_err(|_| UpdateError::Interrupted)?;
        piece.truncate(read);
        // Nobody listens any more once the download has been cancelled.
        if read == 0 || pieces.send(Ok(piece)).is_err() {
            return Ok(());
        }
    }
}

fn check_answer(response: &Response, most: u64) -> Result<(), UpdateError> {
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Err(UpdateError::NotFound),
        status => return Err(UpdateError::Server(status.as_u16())),
    }
    if response.content_length().is_some_and(|bytes| bytes > most) {
        return Err(UpdateError::Damaged);
    }
    Ok(())
}

fn failure(error: &reqwest::Error) -> UpdateError {
    if error.is_redirect() {
        return UpdateError::Insecure;
    }
    let rejected = causes(error).any(|cause| {
        let cause = cause.downcast_ref();
        matches!(cause, Some(rustls::Error::InvalidCertificate(_)))
    });
    if rejected {
        UpdateError::Untrusted
    } else {
        UpdateError::Unreachable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::test_release::{Answer, Server};
    use std::sync::Arc;

    fn source(server: &Server) -> Source {
        Source {
            patience: Patience {
                answer: Duration::from_millis(500),
                least: 1_000,
                period: Duration::from_millis(800),
            },
            ..Source::at(&server.url)
        }
    }

    fn package(size: u64) -> Package {
        Package {
            file: "marslight.exe".into(),
            size,
            sha256: [0; 32],
        }
    }

    /// What arrives of a package that should have `size` bytes.
    fn download(source: &Source, size: u64, cancel: &Cancel) -> Result<usize, UpdateError> {
        let mut received = 0;
        let version = "0.2.0".parse().unwrap();
        source.package(version, &package(size), cancel, &mut |bytes| {
            received += bytes.len();
            Ok(())
        })?;
        Ok(received)
    }

    #[test]
    fn both_files_come_from_the_releases_page_of_the_project() {
        let server = Server::start(|path| Answer::Body(path.as_bytes().to_vec()));
        let source = Source::at(&format!("{}/", server.url));
        let manifest = source.manifest(&Cancel::default()).unwrap();
        assert_eq!(manifest, b"/latest/download/update.toml");
        let path = "/download/v0.2.0/marslight.exe";
        let received = download(&source, 100, &Cancel::default());
        assert_eq!(received, Ok(path.len()));

        let requests = server.requests();
        assert!(requests[1].starts_with(&format!("GET {path} ")));
        let agent = format!("user-agent: marslight/{}\r\n", env!("CARGO_PKG_VERSION"));
        for request in requests {
            let request = request.to_lowercase();
            assert!(request.contains(&agent), "{request}");
            // Nothing that tells users apart.
            let names: Vec<_> = request
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(':').map(|(name, _)| name))
                .collect();
            assert!(
                names
                    .iter()
                    .all(|name| ["user-agent", "accept", "host"].contains(name)),
                "{names:?}"
            );
        }
        let version = "1.2.3".parse().unwrap();
        assert!(release_page(version).ends_with("/releases/tag/v1.2.3"));
        assert!(download_page().starts_with("https://"));
    }

    #[test]
    fn only_https_is_permitted_except_on_this_computer() {
        let url = |text: &str| Url::parse(text).unwrap();
        for (address, permitted) in [
            ("https://github.com/a", true),
            ("https://127.0.0.1/a", true),
            ("http://127.0.0.1:8000/a", true),
            ("http://127.9.8.7/a", true),
            ("http://[::1]:8000/a", true),
            ("http://localhost:8000/a", true),
            ("http://github.com/a", false),
            ("http://localhost.example.com/a", false),
            ("http://127.0.0.1.example.com/a", false),
            ("http://127.0.0.1@example.com/a", false),
            ("http://192.168.1.10/a", false),
            ("http://[::]/a", false),
            ("http://0.0.0.0/a", false),
            ("ftp://127.0.0.1/a", false),
            ("file:///etc/passwd", false),
        ] {
            assert_eq!(is_permitted(&url(address), None), permitted, "{address}");
        }
        let (secure, local) = (url("https://github.com/a"), url("http://127.0.0.1/a"));
        assert!(is_permitted(&secure, Some(&local)));
        assert!(is_permitted(&local, Some(&local)));
        assert!(!is_permitted(&local, Some(&secure)));
        for address in ["http://github.com/a/releases", "releases", ""] {
            let result = Source::at(address).manifest(&Cancel::default());
            assert_eq!(result, Err(UpdateError::Insecure), "{address}");
        }
    }

    #[test]
    fn a_redirect_is_followed_only_to_a_permitted_address() {
        let file = Server::start(|_| Answer::Body(b"file".to_vec()));
        let target = file.url.clone();
        let server = Server::start(move |path| match path {
            "/ok/latest/download/update.toml" => Answer::Redirect(target.clone()),
            "/far/latest/download/update.toml" => {
                Answer::Redirect("http://example.invalid/update.toml".into())
            }
            _ => Answer::Redirect(path.into()),
        });
        for (folder, expected) in [
            ("ok", Ok(b"file".to_vec())),
            ("far", Err(UpdateError::Insecure)),
            ("circle", Err(UpdateError::Insecure)),
        ] {
            let source = Source::at(&format!("{}/{folder}", server.url));
            assert_eq!(source.manifest(&Cancel::default()), expected, "{folder}");
        }
        // The next server does not learn where the request came from.
        let requests = file.requests();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].to_lowercase().contains("referer"));
    }

    #[test]
    fn an_answer_that_is_no_file_is_explained() {
        for (answer, expected) in [
            (Answer::Status(404), UpdateError::NotFound),
            (Answer::Status(503), UpdateError::Server(503)),
            (Answer::Status(206), UpdateError::Server(206)),
            (Answer::Truncated(vec![0; 10], 20), UpdateError::Interrupted),
            // Announced as too large, and too large without saying so.
            (Answer::Body(vec![0; 101]), UpdateError::Damaged),
            (Answer::Endless, UpdateError::Damaged),
        ] {
            let case = format!("{answer:?}");
            let server = Server::start(move |_| answer.clone());
            let result = download(&source(&server), 100, &Cancel::default());
            assert_eq!(result, Err(expected), "{case}");
        }
        let server = Server::start(|_| Answer::Endless);
        let result = source(&server).manifest(&Cancel::default());
        assert_eq!(result, Err(UpdateError::Damaged));

        let url = server.url.clone();
        drop(server);
        let result = Source::at(&url).manifest(&Cancel::default());
        assert_eq!(result, Err(UpdateError::Unreachable));
    }

    /// Someone in between can answer, but has no certificate for the address.
    /// A wrong clock looks the same.
    #[test]
    fn a_server_with_an_unknown_certificate_is_not_asked() {
        use rustls::{ServerConfig, ServerConnection, pki_types::PrivatePkcs8KeyDer};
        let tls = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(tls.key_pair.serialize_der());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![tls.cert.der().clone()], key.into())
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut connection = ServerConnection::new(Arc::new(config)).unwrap();
            while connection.is_handshaking() {
                if connection.complete_io(&mut socket).is_err() {
                    return false;
                }
            }
            true
        });
        let result = Source::at(&format!("https://{address}")).manifest(&Cancel::default());
        assert_eq!(result, Err(UpdateError::Untrusted));
        assert!(!server.join().unwrap());
    }

    #[test]
    fn a_server_that_stalls_or_trickles_does_not_hold_up_an_update_for_ever() {
        for answer in [
            Answer::Silent,
            Answer::Stalled(vec![0; 10], 5_000),
            Answer::Trickle(5_000),
        ] {
            let case = format!("{answer:?}");
            let server = Server::start(move |_| answer.clone());
            let began = Instant::now();
            let error = download(&source(&server), 5_000, &Cancel::default()).unwrap_err();
            assert!(
                matches!(error, UpdateError::Interrupted | UpdateError::Unreachable),
                "{case}: {error:?}"
            );
            assert!(began.elapsed() < Duration::from_secs(5), "{case}");
        }
    }

    #[test]
    fn cancelling_does_not_wait_for_the_server() {
        for answer in [Answer::Silent, Answer::Stalled(vec![0; 10], 5_000)] {
            let server = Server::start(move |_| answer.clone());
            let cancel = Cancel::default();
            let user = cancel.clone();
            let clicks = thread::spawn(move || {
                thread::sleep(Duration::from_millis(200));
                user.cancel();
            });
            let began = Instant::now();
            // With the patience of a real update.
            let result = download(&Source::at(&server.url), 5_000, &cancel);
            assert_eq!(result, Err(UpdateError::Cancelled));
            assert!(began.elapsed() < Duration::from_secs(5));
            clicks.join().unwrap();
        }
    }

    #[test]
    fn an_error_while_saving_ends_the_download() {
        let server = Server::start(|_| Answer::Body(vec![0; 100_000]));
        let version = "0.2.0".parse().unwrap();
        let result = Source::at(&server.url).package(
            version,
            &package(100_000),
            &Cancel::default(),
            &mut |_| Err(UpdateError::NoSpace),
        );
        assert_eq!(result, Err(UpdateError::NoSpace));
    }
}
