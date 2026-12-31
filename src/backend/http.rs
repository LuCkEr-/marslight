use std::{
    error::Error as StdError,
    io::{self, Read},
    net::SocketAddr,
    sync::OnceLock,
    time::{Duration, Instant},
};

use rand::{RngCore, rngs::OsRng};
use reqwest::blocking::{RequestBuilder, Response};

use super::{
    HostAddress, LaunchOptions, MoonlightApp, MoonlightPorts, ServerInfo, ServerInfoError, hex,
};
use crate::backend::{
    ClientIdentity,
    pairing::{PairingPhase, PairingRequest, PairingTransport},
};

const DEFAULT_UNIQUE_ID: &str = "0123456789ABCDEF";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_XML_BYTES: usize = 1024 * 1024;
const MAX_ARTWORK_BYTES: usize = 16 * 1024 * 1024;

/// The variants never carry a URL. Launch URLs contain the input key.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("No computer with that name was found on the network. Check the address.")]
    NameNotFound,
    #[error(
        "The computer refused the connection. Make sure Sunshine is running and check the port."
    )]
    Refused,
    #[error("There is no network route to the computer. Check your network or VPN connection.")]
    Unreachable,
    #[error("The computer did not answer in time. It may be asleep, off or behind a firewall.")]
    TimedOut,
    #[error(
        "The computer's identity has changed since it was paired. If Sunshine was reinstalled, pair it again."
    )]
    CertificateChanged,
    #[error("The connection to the computer failed: {0}")]
    Request(reqwest::Error),
    #[error("The saved pairing cannot be used: {0}. Pair the computer again.")]
    Credentials(String),
    #[error("The computer sent more data than expected.")]
    ResponseTooLarge,
    #[error("The computer sent a status this client does not understand: {0}.")]
    ServerInfo(#[from] ServerInfoError),
    #[error("The computer sent an app list this client does not understand: {0}.")]
    AppList(#[from] super::AppListError),
    #[error("The computer sent a reply this client does not understand: {0}.")]
    ResponseXml(String),
    #[error("The computer reported: {} (status {code}).", .message.trim_end_matches('.'))]
    HostStatus { code: i64, message: String },
    #[error("The computer accepted the stream but did not say where to find it.")]
    MissingSessionUrl,
}

impl HttpError {
    /// The host never produced a usable HTTP reply, so another route or
    /// protocol may still work.
    fn is_transport(&self) -> bool {
        matches!(
            self,
            Self::NameNotFound
                | Self::Refused
                | Self::Unreachable
                | Self::TimedOut
                | Self::CertificateChanged
                | Self::Request(_)
        )
    }

    /// Sunshine answers every HTTPS request with this status once the client
    /// is removed or disabled on the host.
    pub(crate) fn is_unauthorized(&self) -> bool {
        match self {
            Self::HostStatus { code, .. } => *code == 401,
            Self::Request(error) => error.status() == Some(reqwest::StatusCode::UNAUTHORIZED),
            _ => false,
        }
    }
}

impl From<reqwest::Error> for HttpError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            return Self::TimedOut;
        }
        let known = causes(&error).find_map(connection_failure);
        known.unwrap_or_else(|| Self::Request(error.without_url()))
    }
}

fn connection_failure(cause: &(dyn StdError + 'static)) -> Option<HttpError> {
    // hyper-util keeps its connector error private, so only the text
    // tells a failed lookup from a failed connection.
    if cause.to_string() == "dns error" {
        return Some(HttpError::NameNotFound);
    }
    if let Some(rustls::Error::InvalidCertificate(_)) = cause.downcast_ref() {
        return Some(HttpError::CertificateChanged);
    }
    match cause.downcast_ref::<io::Error>()?.kind() {
        io::ErrorKind::ConnectionRefused => Some(HttpError::Refused),
        io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
            Some(HttpError::Unreachable)
        }
        io::ErrorKind::TimedOut => Some(HttpError::TimedOut),
        _ => None,
    }
}

/// Follow the cause chain. `io::Error::source` skips the error it wraps, which
/// is where rustls reports a rejected certificate.
pub(crate) fn causes(error: &reqwest::Error) -> impl Iterator<Item = &(dyn StdError + 'static)> {
    std::iter::successors(error.source(), |&cause| {
        match cause
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
        {
            Some(inner) => Some(inner as &(dyn StdError + 'static)),
            None => cause.source(),
        }
    })
}

/// A launch waits for the host's preparation commands and display changes.
/// Everything else should answer within seconds.
#[derive(Debug, Clone, Copy)]
struct Timeouts {
    connect: Duration,
    request: Duration,
    launch: Duration,
    resume: Duration,
    cancel: Duration,
    pin_entry: Duration,
}

impl Timeouts {
    fn new(request: Duration) -> Self {
        Self {
            connect: request.min(Duration::from_secs(5)),
            request,
            launch: Duration::from_secs(120),
            resume: Duration::from_secs(30),
            cancel: Duration::from_secs(30),
            // Older Sunshine versions wait for the PIN without a limit. Newer
            // ones drop the request after five minutes and say so.
            pin_entry: Duration::from_secs(600),
        }
    }
}

/// How to reach a session that the host has started or resumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSession {
    /// The RTSP URL, as the host sent it.
    pub url: String,
    /// Where the host answered, as an address. The stream then needs no name
    /// lookup, which could take long and cannot be cancelled.
    pub host: String,
}

/// The system calls that take an address expect the zone of a link-local one
/// behind a percent sign.
fn numeric_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(address) if address.scope_id() != 0 => {
            format!("{}%{}", address.ip(), address.scope_id())
        }
        address => address.ip().to_string(),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Credentials {
    server_certificate_der: Vec<u8>,
    client_identity_pem: Vec<u8>,
}

impl Credentials {
    fn new(server_certificate_der: &[u8], identity: &ClientIdentity) -> Self {
        Self {
            server_certificate_der: server_certificate_der.to_owned(),
            client_identity_pem: [
                identity.certificate_pem.as_bytes(),
                identity.private_key_pem.as_bytes(),
            ]
            .concat(),
        }
    }
}

#[derive(Clone)]
pub struct MoonlightHttpClient {
    address: HostAddress,
    client: reqwest::blocking::Client,
    /// Both sides of a pairing, or none.
    credentials: Option<Credentials>,
    unique_id: String,
    timeouts: Timeouts,
}

impl MoonlightHttpClient {
    pub fn new(address: HostAddress) -> Result<Self, HttpError> {
        Self::new_with_timeout(address, REQUEST_TIMEOUT)
    }

    pub fn new_with_timeout(address: HostAddress, timeout: Duration) -> Result<Self, HttpError> {
        Ok(Self {
            address,
            client: public_client()?,
            timeouts: Timeouts::new(timeout),
            credentials: None,
            unique_id: DEFAULT_UNIQUE_ID.to_owned(),
        })
    }

    /// Create a mutually authenticated client in one pass. Each blocking
    /// reqwest client owns a runtime, so avoid rebuilding one per credential.
    pub(crate) fn authenticated(
        address: HostAddress,
        timeout: Duration,
        server_certificate_der: &[u8],
        identity: &ClientIdentity,
    ) -> Result<Self, HttpError> {
        let credentials = Credentials::new(server_certificate_der, identity);
        let timeouts = Timeouts::new(timeout);
        let client = pinned_client(&credentials, timeouts)?;
        Ok(Self {
            address,
            client,
            timeouts,
            credentials: Some(credentials),
            unique_id: identity.unique_id.clone(),
        })
    }

    /// Use a stable Moonlight client identifier for requests to a host.
    pub fn with_unique_id(&self, unique_id: impl Into<String>) -> Self {
        let mut client = self.clone();
        client.unique_id = unique_id.into();
        client
    }

    /// Keep the connection settings and limit how long a request may take.
    pub(crate) fn with_timeout(&self, timeout: Duration) -> Self {
        Self {
            timeouts: Timeouts::new(timeout),
            ..self.clone()
        }
    }

    #[cfg(test)]
    pub(crate) fn set_pin_entry_timeout(&mut self, timeout: Duration) {
        self.timeouts.pin_entry = timeout;
    }

    pub(crate) fn uses(
        &self,
        address: &HostAddress,
        server_certificate_der: &[u8],
        identity: &ClientIdentity,
    ) -> bool {
        self.address == *address
            && self.unique_id == identity.unique_id
            && self.credentials == Some(Credentials::new(server_certificate_der, identity))
    }

    pub fn address(&self) -> &HostAddress {
        &self.address
    }

    pub fn get_http(&self, path: &str) -> Result<String, HttpError> {
        self.get(self.address.http_url(path))
    }

    pub fn get_https(&self, path: &str) -> Result<String, HttpError> {
        self.get(self.address.https_url(path))
    }

    /// Apply a host-advertised HTTPS port discovered from `/serverinfo`.
    ///
    /// The HTTP client is reused so a pinned certificate remains attached to
    /// the request builder while only the destination port changes.
    pub fn set_https_port(&mut self, port: u16) {
        if port == 0 || self.address.ports().https == port {
            return;
        }
        let mut ports: MoonlightPorts = self.address.ports();
        ports.https = port;
        self.address = HostAddress::with_ports(self.address.host().to_owned(), ports)
            .expect("an existing host address must remain valid");
    }

    pub fn server_info(&self) -> Result<ServerInfo, HttpError> {
        let xml = if self.credentials.is_some() {
            self.get_https("/serverinfo")?
        } else {
            match self.get_http("/serverinfo") {
                Ok(xml) => xml,
                Err(http_error) if http_error.is_transport() => {
                    match self.get_https("/serverinfo") {
                        Err(error) if error.is_transport() => return Err(http_error),
                        result => result?,
                    }
                }
                Err(error) => return Err(error),
            }
        };
        verify_host_status(&xml)?;
        Ok(ServerInfo::from_xml(&xml)?)
    }

    pub fn app_list(&self) -> Result<Vec<MoonlightApp>, HttpError> {
        let xml = self.get_https("/applist")?;
        verify_host_status(&xml)?;
        Ok(MoonlightApp::from_xml(&xml)?)
    }

    pub fn app_asset(&self, app_id: u32) -> Result<Vec<u8>, HttpError> {
        let request = self
            .client
            .get(self.address.https_url("/appasset"))
            .query(&self.request_params())
            .query(&[("appid", app_id), ("AssetType", 2), ("AssetIdx", 0)]);
        let asset = send(request, self.timeouts.request, MAX_ARTWORK_BYTES)?;
        // A host that no longer recognizes this client sends an XML status
        // here too. No image format starts like that.
        if asset.starts_with(b"<") {
            verify_host_status(&String::from_utf8_lossy(&asset))?;
        }
        Ok(asset)
    }

    /// Send one step of the GameStream pairing exchange. Cryptographic
    /// challenge construction and response verification live in `pairing`.
    pub fn pair(&self, request: &PairingRequest) -> Result<String, HttpError> {
        let url = match request.transport {
            PairingTransport::Http => self.address.http_url("/pair"),
            PairingTransport::Https => self.address.https_url("/pair"),
        };
        let mut query = request.params.clone();
        if !query.iter().any(|(key, _)| key == "uniqueid") {
            query.push(("uniqueid".to_owned(), self.unique_id.clone()));
        }
        if !query.iter().any(|(key, _)| key == "uuid") {
            query.push(("uuid".to_owned(), self.request_params()[1].1.clone()));
        }
        // Sunshine holds the first response until someone enters the PIN.
        let timeout = if request.phase == PairingPhase::GetServerCertificate {
            self.timeouts.pin_entry
        } else {
            self.timeouts.request
        };
        let response = send_xml(self.client.get(url).query(&query), timeout)?;
        verify_host_status(&response)?;
        Ok(response)
    }

    /// Start an application. Additional parameters carry the negotiated
    /// stream settings.
    pub fn launch(
        &self,
        app_id: u32,
        mode: &str,
        parameters: &[(String, String)],
    ) -> Result<HostSession, HttpError> {
        self.start_session("/launch", app_id, mode, parameters, self.timeouts.launch)
    }

    pub fn resume_app(&self, options: LaunchOptions) -> Result<HostSession, HttpError> {
        self.start_session(
            "/resume",
            options.app_id,
            &options.mode(),
            &options.parameters(),
            self.timeouts.resume,
        )
    }

    fn start_session(
        &self,
        path: &str,
        app_id: u32,
        mode: &str,
        parameters: &[(String, String)],
        timeout: Duration,
    ) -> Result<HostSession, HttpError> {
        let mut query = self.request_params();
        query.push(("appid".to_owned(), app_id.to_string()));
        query.push(("mode".to_owned(), mode.to_owned()));
        query.extend(parameters.iter().cloned());
        let request = self.client.get(self.address.https_url(path)).query(&query);
        let (address, body) = exchange(request, timeout, MAX_XML_BYTES)?;
        let xml = String::from_utf8_lossy(&body);
        verify_host_status(&xml)?;
        let url = super::xml::parse(&xml)
            .map_err(HttpError::ResponseXml)?
            .descendants()
            .find(|node| node.has_tag_name("sessionUrl0"))
            .and_then(|node| node.text())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .ok_or(HttpError::MissingSessionUrl)?;
        let host = address.map_or_else(|| self.address.host().to_owned(), numeric_host);
        Ok(HostSession { url, host })
    }

    pub fn launch_app(&self, options: LaunchOptions) -> Result<HostSession, HttpError> {
        self.launch(options.app_id, &options.mode(), &options.parameters())
    }

    /// Quit the running application. The host answers once it has closed the
    /// application and run its undo commands.
    pub fn cancel(&self) -> Result<(), HttpError> {
        let request = self
            .client
            .get(self.address.https_url("/cancel"))
            .query(&self.request_params());
        verify_host_status(&send_xml(request, self.timeouts.cancel)?)
    }

    /// Remove this client from the host's paired-client list.
    pub fn unpair(&self) -> Result<(), HttpError> {
        self.control("/unpair")
    }

    fn control(&self, path: &str) -> Result<(), HttpError> {
        match self.get_http(path) {
            Ok(response) => {
                verify_host_status(&response)?;
                Ok(())
            }
            Err(http_error) if http_error.is_transport() => match self.get_https(path) {
                Err(error) if error.is_transport() => Err(http_error),
                response => verify_host_status(&response?),
            },
            Err(error) => Err(error),
        }
    }

    fn get(&self, url: String) -> Result<String, HttpError> {
        send_xml(
            self.client.get(url).query(&self.request_params()),
            self.timeouts.request,
        )
    }

    fn request_params(&self) -> Vec<(String, String)> {
        let mut uuid = [0u8; 16];
        OsRng.fill_bytes(&mut uuid);
        vec![
            ("uniqueid".to_owned(), self.unique_id.clone()),
            ("uuid".to_owned(), hex::encode(&uuid)),
        ]
    }
}

fn send_xml(request: RequestBuilder, timeout: Duration) -> Result<String, HttpError> {
    let body = send(request, timeout, MAX_XML_BYTES)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn send(request: RequestBuilder, timeout: Duration, limit: usize) -> Result<Vec<u8>, HttpError> {
    exchange(request, timeout, limit).map(|(_, body)| body)
}

/// Returns where the reply came from and its body.
fn exchange(
    request: RequestBuilder,
    timeout: Duration,
    limit: usize,
) -> Result<(Option<SocketAddr>, Vec<u8>), HttpError> {
    let deadline = Instant::now() + timeout;
    let response = request.timeout(timeout).send()?.error_for_status()?;
    let address = response.remote_addr();
    Ok((address, read_body(response, limit, deadline)?))
}

/// Read a reply without trusting its length or its pace. reqwest applies the
/// request timeout to each read, so a trickling host needs a deadline too.
fn read_body(
    mut response: Response,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>, HttpError> {
    let mut body = Vec::new();
    let mut chunk = [0; 16 * 1024];
    loop {
        let read = response.read(&mut chunk).map_err(body_error)?;
        if read == 0 {
            return Ok(body);
        }
        if body.len() + read > limit {
            return Err(HttpError::ResponseTooLarge);
        }
        if Instant::now() > deadline {
            return Err(HttpError::TimedOut);
        }
        body.extend_from_slice(&chunk[..read]);
    }
}

fn body_error(error: io::Error) -> HttpError {
    match error.downcast::<reqwest::Error>() {
        Ok(error) => error.into(),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => HttpError::TimedOut,
        Err(error) => HttpError::ResponseXml(format!("the reply ended early: {}", error.kind())),
    }
}

/// Asks a computer who it is and starts a pairing. That needs no trust, and the
/// certificate is not known yet. Everything after that uses `pinned_client`.
///
/// Such requests are the same for every computer. Each blocking client owns a
/// thread, so unpaired computers share one.
fn public_client() -> Result<reqwest::blocking::Client, HttpError> {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = client_builder(Timeouts::new(REQUEST_TIMEOUT))
        .danger_accept_invalid_certs(true)
        .build()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

fn pinned_client(
    credentials: &Credentials,
    timeouts: Timeouts,
) -> Result<reqwest::blocking::Client, HttpError> {
    let config = super::tls::pinned_config(
        &credentials.server_certificate_der,
        &credentials.client_identity_pem,
    )?;
    Ok(client_builder(timeouts)
        .use_preconfigured_tls(config)
        .build()?)
}

fn client_builder(timeouts: Timeouts) -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        // Sunshine closes every connection. One kept for another host could
        // outlive its sleep and stall the next request.
        .pool_max_idle_per_host(0)
        .connect_timeout(timeouts.connect)
        .timeout(timeouts.request)
}

fn verify_host_status(xml: &str) -> Result<(), HttpError> {
    let document = super::xml::parse(xml).map_err(HttpError::ResponseXml)?;
    let Some(root) = document.root_element().attribute("status_code") else {
        return Ok(());
    };
    let code = root
        .parse::<i64>()
        .map_err(|_| HttpError::ResponseXml(format!("invalid status_code {root}")))?;
    if code == 200 {
        return Ok(());
    }
    let message = document
        .root_element()
        .attribute("status_message")
        .unwrap_or("unknown host error")
        .to_owned();
    Err(HttpError::HostStatus { code, message })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        ClientIdentity,
        test_host::{TestHost, client_identity},
    };

    #[test]
    fn pin_entry_can_outlast_the_transport_timeout() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener
            .local_addr()
            .unwrap()
            .to_string()
            .parse::<HostAddress>()
            .unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0; 2048];
            let n = socket.read(&mut buf).unwrap();
            assert!(String::from_utf8_lossy(&buf[..n]).contains("uniqueid="));
            std::thread::sleep(Duration::from_millis(300));
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<root status_code=\"200\"><paired>1</paired></root>");
        });
        let client =
            MoonlightHttpClient::new_with_timeout(address, Duration::from_millis(100)).unwrap();
        let result = client.pair(&PairingRequest {
            phase: PairingPhase::GetServerCertificate,
            transport: PairingTransport::Http,
            params: Vec::new(),
        });
        assert!(result.unwrap().contains("<paired>1</paired>"));
        worker.join().unwrap();
    }

    fn paired_client(host: &TestHost, timeout: Duration) -> MoonlightHttpClient {
        let identity = client_identity();
        let address = host.address.clone();
        MoonlightHttpClient::authenticated(address, timeout, &host.certificate, &identity).unwrap()
    }

    #[test]
    fn a_slow_launch_resume_or_quit_outlasts_the_request_timeout() {
        let host = TestHost::start(|_, _| {
            std::thread::sleep(Duration::from_millis(1500));
            "<root status_code=\"200\"><sessionUrl0>rtsp://host</sessionUrl0></root>".into()
        });
        let client = paired_client(&host, Duration::from_millis(1000));
        assert!(matches!(client.app_list(), Err(HttpError::TimedOut)));
        assert_eq!(client.launch(1, "", &[]).unwrap().url, "rtsp://host");
        let options = LaunchOptions {
            app_id: 1,
            settings: Default::default(),
            secrets: super::super::RemoteInputSecrets::random(),
            play_audio_on_host: false,
            controller_mask: 0,
            persist_gamepads: false,
            gfe_server: false,
        };
        assert_eq!(client.resume_app(options).unwrap().url, "rtsp://host");
        client.cancel().unwrap();

        // The longer limits are limits too.
        let mut hurried = client;
        hurried.timeouts.launch = Duration::from_millis(500);
        assert!(matches!(
            hurried.launch(1, "", &[]),
            Err(HttpError::TimedOut)
        ));
    }

    #[test]
    fn a_stream_connects_to_the_address_that_answered_its_launch() {
        let host = TestHost::start(|_, _| {
            "<root status_code=\"200\"><sessionUrl0>rtsp://tower:48010</sessionUrl0></root>".into()
        });
        let mut client = paired_client(&host, REQUEST_TIMEOUT);
        client.address = HostAddress::with_ports("localhost", host.address.ports()).unwrap();
        let session = client.launch(1, "", &[]).unwrap();
        assert_eq!(session.host, "127.0.0.1");
        assert_eq!(session.url, "rtsp://tower:48010");
    }

    #[test]
    fn a_link_local_address_keeps_its_zone() {
        use std::net::{SocketAddrV6, ToSocketAddrs};
        let link_local = SocketAddrV6::new("fe80::1".parse().unwrap(), 47984, 0, 3);
        let host = numeric_host(link_local.into());
        assert_eq!(host, "fe80::1%3");
        let resolved = (host.as_str(), 47984).to_socket_addrs().unwrap().next();
        assert_eq!(resolved, Some(link_local.into()));
        for (address, expected) in [
            ("[2001:db8::1]:47984", "2001:db8::1"),
            ("192.0.2.7:47984", "192.0.2.7"),
        ] {
            assert_eq!(numeric_host(address.parse().unwrap()), expected);
        }
    }

    #[test]
    fn a_launch_takes_minutes_but_a_dead_host_fails_within_seconds() {
        let timeouts = Timeouts::new(REQUEST_TIMEOUT);
        assert_eq!(timeouts.launch, Duration::from_secs(120));
        assert_eq!(timeouts.resume, Duration::from_secs(30));
        assert_eq!(timeouts.cancel, Duration::from_secs(30));
        assert!(timeouts.connect <= Duration::from_secs(5));
        let hurried = Timeouts::new(Duration::from_millis(850));
        assert_eq!(hurried.connect, Duration::from_millis(850));
    }

    #[test]
    fn a_failed_connection_names_its_cause() {
        use std::net::TcpListener;
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_address = closed.local_addr().unwrap().to_string();
        drop(closed);
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent_address = silent.local_addr().unwrap().to_string();
        // A label this long is invalid, so the lookup fails without a network.
        let unknown = format!("{}.invalid", "a".repeat(64));
        let failure = |address: &str, timeout| {
            let client = MoonlightHttpClient::new_with_timeout(address.parse().unwrap(), timeout);
            client.unwrap().get_http("/serverinfo").unwrap_err()
        };
        let long = Duration::from_secs(20);
        assert!(matches!(failure(&closed_address, long), HttpError::Refused));
        assert!(matches!(failure(&unknown, long), HttpError::NameNotFound));
        assert!(matches!(
            failure(&silent_address, Duration::from_millis(200)),
            HttpError::TimedOut
        ));
    }

    #[test]
    fn an_endless_reply_is_cut_off() {
        let host = TestHost::start(|_, _| " ".repeat(MAX_XML_BYTES + 1));
        let client = paired_client(&host, Duration::from_secs(20));
        assert!(matches!(
            client.app_list(),
            Err(HttpError::ResponseTooLarge)
        ));
        assert!(client.app_asset(1).is_ok(), "covers may be larger");
    }

    #[test]
    fn a_trickling_reply_does_not_extend_the_timeout() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _ = socket.read(&mut [0; 2048]);
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            let mut sent = 0;
            while sent < 1000 && socket.write_all(b" ").is_ok() {
                sent += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            sent
        });
        let timeout = Duration::from_millis(400);
        let client =
            MoonlightHttpClient::new_with_timeout(address.parse().unwrap(), timeout).unwrap();
        assert!(matches!(
            client.get_http("/serverinfo"),
            Err(HttpError::TimedOut)
        ));
        drop(client);
        assert!(worker.join().unwrap() < 1000);
    }

    #[test]
    fn a_large_library_still_parses() {
        let app = "<App><AppTitle>Game</AppTitle><ID>7</ID></App>";
        let xml = format!("<root status_code=\"200\">{}</root>", app.repeat(5000));
        let host = TestHost::start(move |_, _| xml.clone());
        let client = paired_client(&host, Duration::from_secs(20));
        assert_eq!(client.app_list().unwrap().len(), 5000);
    }

    #[test]
    fn a_client_removed_on_the_host_is_recognized_for_xml_and_images() {
        let host = TestHost::start(|_, _| {
            "<root status_code=\"401\" status_message=\"The client is not authorized.\"/>".into()
        });
        let client = paired_client(&host, REQUEST_TIMEOUT);
        assert!(client.app_list().unwrap_err().is_unauthorized());
        assert!(client.app_asset(1).unwrap_err().is_unauthorized());
        assert!(!HttpError::TimedOut.is_unauthorized());
    }

    #[test]
    fn request_errors_do_not_expose_keys() {
        let address = "127.0.0.1:1".parse::<HostAddress>().unwrap();
        let client = MoonlightHttpClient::new(address).unwrap();
        let err = client
            .get("http://127.0.0.1:1/launch?rikey=private-key".into())
            .unwrap_err();
        assert!(!format!("{err:?}").contains("private-key"));
    }

    #[test]
    fn an_authenticated_client_needs_a_valid_host_certificate() {
        let identity = ClientIdentity::generate("0123456789abcdef").unwrap();
        let certificate = identity.certificate_der().unwrap();
        let connect = |certificate: &[u8]| {
            let address = HostAddress::new("localhost").unwrap();
            MoonlightHttpClient::authenticated(
                address,
                Duration::from_secs(1),
                certificate,
                &identity,
            )
        };
        let client = connect(&certificate).unwrap();
        assert_eq!(client.unique_id, identity.unique_id);
        assert!(connect(b"not a certificate").is_err());
    }

    #[test]
    fn advertised_https_port_retargets_only_secure_requests() {
        let address = HostAddress::new("localhost").expect("valid host");
        let mut client = MoonlightHttpClient::new(address).expect("HTTP client");
        client.set_https_port(48_123);
        assert_eq!(client.address().ports().http, 47_989);
        assert_eq!(client.address().ports().https, 48_123);
        assert_eq!(client.address().ports().rtsp, 48_010);
        assert_eq!(
            client.address().https_url("applist"),
            "https://localhost:48123/applist"
        );
    }

    #[test]
    fn every_request_has_unique_id_and_random_uuid() {
        let address = HostAddress::new("localhost").expect("valid host");
        let client = MoonlightHttpClient::new(address)
            .expect("HTTP client")
            .with_unique_id("abcdef0123456789");
        let first = client.request_params();
        let second = client.request_params();
        assert_eq!(
            first[0],
            ("uniqueid".to_owned(), "abcdef0123456789".to_owned())
        );
        assert_eq!(second[0], first[0]);
        assert_eq!(first[1].0, "uuid");
        assert_eq!(first[1].1.len(), 32);
        assert!(first[1].1.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first[1].1, second[1].1);
    }
}
