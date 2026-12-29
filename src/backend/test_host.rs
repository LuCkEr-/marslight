//! A disposable GameStream host on loopback. Like Sunshine it answers public
//! requests over HTTP, asks for a client certificate over HTTPS, and closes
//! every connection.
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use rcgen::{CertificateParams, KeyPair};
use rustls::{
    DigitallySignedStruct, DistinguishedName, Error, ServerConfig, ServerConnection,
    SignatureScheme, StreamOwned,
    client::danger::HandshakeSignatureValid,
    crypto::ring,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime},
    server::{
        ClientHello, ResolvesServerCert,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::CertifiedKey,
};

use super::{ClientIdentity, HostAddress, MoonlightPorts};

type Reply = dyn Fn(bool, &str) -> String + Send + Sync;

pub(crate) struct TestHost {
    pub(crate) address: HostAddress,
    pub(crate) certificate: Vec<u8>,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

pub(crate) fn client_identity() -> ClientIdentity {
    let tls = rcgen::generate_simple_self_signed(vec!["marslight".to_owned()]).unwrap();
    ClientIdentity {
        unique_id: "0123456789abcdef".into(),
        certificate_pem: tls.cert.pem(),
        private_key_pem: tls.key_pair.serialize_pem(),
    }
}

/// An identity as this client makes it. The key takes a while, so there is one.
pub(crate) fn rsa_identity() -> ClientIdentity {
    static ID: std::sync::OnceLock<ClientIdentity> = std::sync::OnceLock::new();
    ID.get_or_init(|| ClientIdentity::generate("0123456789abcdef").expect("test identity"))
        .clone()
}

impl TestHost {
    /// `reply` receives whether the request came over HTTPS and its path, and
    /// returns the XML body.
    pub(crate) fn start(reply: impl Fn(bool, &str) -> String + Send + Sync + 'static) -> Self {
        Self::with_certificate(CertificateParams::default(), None, reply)
    }

    /// `signing_key` replaces the key that belongs to the certificate, as an
    /// impostor who copied only the certificate would.
    pub(crate) fn with_certificate(
        params: CertificateParams,
        signing_key: Option<KeyPair>,
        reply: impl Fn(bool, &str) -> String + Send + Sync + 'static,
    ) -> Self {
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap().der().to_vec();
        let key = PrivatePkcs8KeyDer::from(signing_key.unwrap_or(key).serialize_der());
        let config = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(Arc::new(AnyClient))
                .with_cert_resolver(Arc::new(OneCertificate(Arc::new(CertifiedKey::new(
                    vec![CertificateDer::from(certificate.clone())],
                    ring::sign::any_supported_type(&key.into()).unwrap(),
                ))))),
        );
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let https = TcpListener::bind("127.0.0.1:0").unwrap();
        let ports = MoonlightPorts {
            http: http.local_addr().unwrap().port(),
            https: https.local_addr().unwrap().port(),
            ..MoonlightPorts::default()
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reply: Arc<Reply> = Arc::new(reply);
        let workers = [(http, None), (https, Some(config))]
            .map(|(listener, config)| {
                let (seen, stop, reply) = (seen.clone(), stop.clone(), reply.clone());
                std::thread::spawn(move || {
                    listener.set_nonblocking(true).unwrap();
                    while !stop.load(Ordering::Relaxed) {
                        let Ok((socket, _)) = listener.accept() else {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        };
                        socket.set_nonblocking(false).unwrap();
                        let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                        match &config {
                            None => serve(socket, false, &seen, &*reply),
                            Some(config) => {
                                let connection = ServerConnection::new(config.clone()).unwrap();
                                let mut stream = StreamOwned::new(connection, socket);
                                serve(&mut stream, true, &seen, &*reply);
                                if stream.conn.peer_certificates().is_some() {
                                    seen.lock().unwrap().push("client certificate".into());
                                }
                                stream.conn.send_close_notify();
                                let _ = stream.flush();
                            }
                        }
                    }
                })
            })
            .into();
        Self {
            address: HostAddress::with_ports("127.0.0.1", ports).unwrap(),
            certificate,
            seen,
            stop,
            workers,
        }
    }

    /// Requests in order of arrival, such as `https /applist`.
    pub(crate) fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    pub(crate) fn endpoint(&self) -> String {
        format!("127.0.0.1:{}", self.address.ports().http)
    }

    pub(crate) fn https_port(&self) -> u16 {
        self.address.ports().https
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Sunshine reports a client as paired only once it has shown its certificate.
pub(crate) fn server_info(uuid: &str, paired: bool) -> String {
    let paired = u8::from(paired);
    format!(
        "<root status_code=\"200\"><hostname>{uuid}</hostname><uniqueid>{uuid}</uniqueid><PairStatus>{paired}</PairStatus><appversion>7.1.431.-1</appversion></root>"
    )
}

fn serve(mut stream: impl Read + Write, secure: bool, seen: &Mutex<Vec<String>>, reply: &Reply) {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => request.push(byte[0]),
            _ => return,
        }
    }
    let request = String::from_utf8_lossy(&request);
    let path = request
        .strip_prefix("GET ")
        .and_then(|line| line.split(['?', ' ']).next())
        .unwrap()
        .to_owned();
    let scheme = if secure { "https" } else { "http" };
    seen.lock().unwrap().push(format!("{scheme} {path}"));
    let body = reply(secure, &path);
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

#[derive(Debug)]
struct OneCertificate(Arc<CertifiedKey>);

impl ResolvesServerCert for OneCertificate {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// Sunshine completes the handshake with any client and checks it later.
#[derive(Debug)]
struct AnyClient;

impl ClientCertVerifier for AnyClient {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
