//! Exercise the real CLI and sockets with a local, disposable GameStream host.
//! Each control request gets a new connection, as it does on Sunshine.
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use marslight::{
    backend::{
        ClientIdentity, HashAlgorithm, PairingCipher, sign_client_message, verify_server_signature,
    },
    config::AppConfig,
};
use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
};
use sha2::{Digest, Sha256};

const PIN: &str = "0318";

fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(30);
    listener.set_nonblocking(true).unwrap();
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                return socket;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "client did not contact the test host"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("test host failed to accept connection: {error}"),
        }
    }
}

fn request(socket: &mut impl Read, path: &str) -> HashMap<String, String> {
    let mut headers = BufReader::new(socket).lines();
    let first = headers.next().unwrap().unwrap();
    let target = first
        .strip_prefix("GET ")
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    for header in headers {
        if header.unwrap().is_empty() {
            break;
        }
    }
    let url = reqwest::Url::parse(&format!("http://localhost{target}")).unwrap();
    assert_eq!(url.path(), path);
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert!(!params["uniqueid"].is_empty());
    assert_eq!(params["uuid"].len(), 32);
    params
}

fn reply(socket: &mut impl Write, xml: &str) {
    let body = format!("<root status_code=\"200\">{xml}</root>");
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    socket.flush().unwrap();
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in data {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

fn response_hash(challenge: &[u8], cert: &[u8], secret: &[u8]) -> Vec<u8> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert).unwrap();
    Sha256::new()
        .chain_update(challenge)
        .chain_update(&parsed.signature_value.data)
        .chain_update(secret)
        .finalize()
        .to_vec()
}

fn serve(http: TcpListener, https: TcpListener, server: ClientIdentity) {
    let https_port = https.local_addr().unwrap().port();
    let mut socket = accept(&http);
    let client = request(&mut socket, "/serverinfo")["uniqueid"].clone();
    reply(
        &mut socket,
        &format!(
            "<hostname>Studio</hostname><uniqueid>studio-uuid</uniqueid><PairStatus>0</PairStatus><appversion>7.1.431.-1</appversion><HttpsPort>{https_port}</HttpsPort>"
        ),
    );
    let next = || {
        let mut socket = accept(&http);
        let params = request(&mut socket, "/pair");
        assert_eq!(params["uniqueid"], client);
        assert_eq!(params["devicename"], "Marslight");
        (socket, params)
    };

    let (mut socket, params) = next();
    assert_eq!(params["phrase"], "getservercert");
    let client_cert = pem::parse(bytes(&params["clientcert"]))
        .unwrap()
        .into_contents();
    let cipher =
        PairingCipher::from_pin(&bytes(&params["salt"]), PIN, HashAlgorithm::Sha256).unwrap();
    reply(
        &mut socket,
        &format!(
            "<paired>1</paired><plaincert>{}</plaincert>",
            hex(server.certificate_pem.as_bytes())
        ),
    );

    let (mut socket, params) = next();
    let client_challenge = cipher.decrypt(&bytes(&params["clientchallenge"])).unwrap();
    assert_eq!(client_challenge.len(), 16);
    let server_cert = server.certificate_der().unwrap();
    let secret = [0x51; 16];
    let challenge = [0xa7; 16];
    let mut response = response_hash(&client_challenge, &server_cert, &secret);
    response.extend(challenge);
    reply(
        &mut socket,
        &format!(
            "<paired>1</paired><challengeresponse>{}</challengeresponse>",
            hex(&cipher.encrypt(&response).unwrap())
        ),
    );

    let (mut socket, params) = next();
    let client_hash = cipher
        .decrypt(&bytes(&params["serverchallengeresp"]))
        .unwrap();
    let mut signed_secret = secret.to_vec();
    signed_secret.extend(sign_client_message(&server, &secret).unwrap());
    reply(
        &mut socket,
        &format!(
            "<paired>1</paired><pairingsecret>{}</pairingsecret>",
            hex(&signed_secret)
        ),
    );

    let (mut socket, params) = next();
    let authorization = bytes(&params["clientpairingsecret"]);
    let (secret, signature) = authorization.split_at(16);
    verify_server_signature(&client_cert, secret, signature).unwrap();
    assert_eq!(response_hash(&challenge, &client_cert, secret), client_hash);
    reply(&mut socket, "<paired>1</paired>");

    // The final confirmation and a fresh CLI process must both present the
    // exact client certificate received at the beginning of the exchange.
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(client_cert.clone()))
        .unwrap();
    let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
        .build()
        .unwrap();
    let key =
        PrivatePkcs8KeyDer::from(pem::parse(&server.private_key_pem).unwrap().into_contents());
    let config = Arc::new(
        ServerConfig::builder()
            .with_client_cert_verifier(verifier.clone())
            .with_single_cert(vec![CertificateDer::from(server_cert)], key.into())
            .unwrap(),
    );
    for path in ["/pair", "/applist"] {
        let conn = ServerConnection::new(config.clone()).unwrap();
        let mut socket = StreamOwned::new(conn, accept(&https));
        let params = request(&mut socket, path);
        assert_eq!(
            socket.conn.peer_certificates().unwrap()[0].as_ref(),
            client_cert
        );
        assert_eq!(params["uniqueid"], client);
        if path == "/pair" {
            assert_eq!(params["phrase"], "pairchallenge");
            reply(&mut socket, "<paired>1</paired>");
        } else {
            reply(
                &mut socket,
                "<App><AppTitle>Desktop</AppTitle><ID>42</ID></App>",
            );
        }
    }

    // Replace the server certificate on the very same endpoint. The client
    // must reject this peer before presenting its own certificate or request.
    let replacement = rcgen::generate_simple_self_signed(vec!["marslight".into()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(replacement.key_pair.serialize_der());
    let config = ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![replacement.cert.der().clone()], key.into())
        .unwrap();
    let conn = ServerConnection::new(Arc::new(config)).unwrap();
    let mut socket = StreamOwned::new(conn, accept(&https));
    let mut byte = [0; 1];
    assert!(!matches!(socket.read(&mut byte), Ok(1)));
    assert!(socket.conn.peer_certificates().is_none());
}

fn cli(profile: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_marslight"))
        .env("MARSLIGHT_CONFIG_DIR", profile)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn pairing_persists_both_credentials_and_custom_ports_across_restarts() {
    let profile = tempfile::tempdir().unwrap();
    let http = TcpListener::bind("127.0.0.1:0").unwrap();
    let https = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = http.local_addr().unwrap().to_string();
    let https_port = https.local_addr().unwrap().port();
    let server = ClientIdentity::generate("1234567890abcdef").unwrap();
    let cert = server.certificate_der().unwrap();
    let worker = std::thread::spawn(move || serve(http, https, server));
    cli(profile.path(), &["pair", &address, PIN]);
    let config = AppConfig::load(profile.path().join("config.toml")).unwrap();
    let record = config.host_by_address(&address).unwrap();
    assert_eq!(record.https_port, Some(https_port));
    assert_eq!(record.server_certificate_der().unwrap(), Some(cert));
    assert_eq!(record.uuid.as_deref(), Some("studio-uuid"));
    assert_eq!(
        cli(profile.path(), &["list"]),
        format!("Studio\t{address}\tpaired")
    );
    assert_eq!(cli(profile.path(), &["apps", &address]), "Desktop");
    let rejected = Command::new(env!("CARGO_BIN_EXE_marslight"))
        .env("MARSLIGHT_CONFIG_DIR", profile.path())
        .args(["apps", &address])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(
        AppConfig::load(profile.path().join("config.toml")).unwrap(),
        config
    );
    worker.join().unwrap();
}
