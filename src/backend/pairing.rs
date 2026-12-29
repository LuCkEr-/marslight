//! Pairing orchestration for the GameStream pairing protocol.
//!
//! The protocol uses a client certificate, a PIN-derived AES key, and several
//! signed challenge exchanges. This module owns the state machine, request
//! shapes and the exchange itself. `crypto` holds the primitives.

use std::sync::atomic::{AtomicU8, Ordering};

use rand::{RngCore, thread_rng};

use super::{
    ClientIdentity, HostAddress, HttpError, MoonlightHttpClient, ServerInfo, hex, valid_unique_id,
};

mod crypto;
use crypto::*;
pub use crypto::{
    HashAlgorithm, PairingCipher, hash_algorithm_for_server, sign_client_message,
    verify_server_signature,
};

pub fn validate_pin(pin: &str) -> Result<(), PairingError> {
    if pin.len() == 4 && pin.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(PairingError::InvalidPin)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingState {
    Idle,
    AwaitingServerCertificate,
    AwaitingChallengeResponse,
    AwaitingServerChallengeResponse,
    AwaitingPairingSecretResponse,
    AwaitingPairChallengeRequest,
    AwaitingPairChallengeResponse,
    Paired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingTransport {
    Http,
    Https,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingPhase {
    GetServerCertificate,
    ClientChallenge,
    ServerChallengeResponse,
    ClientPairingSecret,
    PairChallenge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingRequest {
    pub phase: PairingPhase,
    pub transport: PairingTransport,
    pub params: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingResult {
    pub identity: ClientIdentity,
    pub server_certificate_der: Vec<u8>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PairingError {
    #[error("Pairing was cancelled.")]
    Cancelled,
    #[error("This pairing attempt has already been approved.")]
    AlreadyCommitted,
    #[error(
        "A request is already pending. Dismiss it on the host or wait for it to expire before trying again."
    )]
    AlreadyPending,
    #[error("The PIN expired before it was entered on the host.")]
    Expired,
    #[error("The PIN must be exactly four digits.")]
    InvalidPin,
    #[error("The client ID must be one to sixteen hexadecimal characters.")]
    InvalidUniqueId,
    #[error("The host did not report a GameStream version this client understands.")]
    InvalidServerVersion,
    #[error("The pairing salt must be 16 bytes.")]
    InvalidSalt,
    #[error("The client identity is incomplete.")]
    IncompleteIdentity,
    #[error("The pairing steps ran out of order ({0:?}).")]
    InvalidState(PairingState),
    #[error("The host sent an empty pairing reply.")]
    EmptyPayload,
    #[error("The host sent a pairing reply of the wrong length.")]
    InvalidBlockLength,
    #[error("Could not create the client identity: {0}.")]
    IdentityGeneration(String),
    #[error("The client certificate is invalid: {0}.")]
    InvalidCertificate(String),
    #[error("The host sent an invalid certificate: {0}.")]
    InvalidServerCertificate(String),
    #[error("The host could not prove its identity: {0}.")]
    Crypto(String),
    #[error("{0}")]
    Transport(String),
    #[error("The host sent an unexpected pairing reply: {0}.")]
    MalformedResponse(String),
    #[error("The host rejected the pairing request.")]
    HostRejected,
    #[error("The PIN entered on the host did not match.")]
    PinMismatch,
}

#[derive(Debug, Clone)]
pub struct PairingFlow {
    state: PairingState,
    algorithm: HashAlgorithm,
    device_name: &'static str,
    identity: ClientIdentity,
    server_certificate_der: Option<Vec<u8>>,
}

impl PairingFlow {
    pub fn new(
        server_version: &str,
        pin: &str,
        identity: ClientIdentity,
    ) -> Result<Self, PairingError> {
        validate_pin(pin)?;
        if !identity.is_complete() {
            return Err(PairingError::IncompleteIdentity);
        }
        if !valid_unique_id(&identity.unique_id) {
            return Err(PairingError::InvalidUniqueId);
        }

        Ok(Self {
            state: PairingState::Idle,
            algorithm: hash_algorithm_for_server(server_version)?,
            // Legacy NVIDIA servers use the Android client's compatibility name.
            device_name: if ServerInfo::is_sunshine_version(server_version) {
                "Marslight"
            } else {
                "roth"
            },
            identity,
            server_certificate_der: None,
        })
    }

    pub const fn hash_algorithm(&self) -> HashAlgorithm {
        self.algorithm
    }

    pub fn cipher(&self, salt: &[u8], pin: &str) -> Result<PairingCipher, PairingError> {
        PairingCipher::from_pin(salt, pin, self.algorithm)
    }

    pub fn begin(&mut self, salt: &[u8]) -> Result<PairingRequest, PairingError> {
        if self.state != PairingState::Idle {
            return Err(PairingError::InvalidState(self.state));
        }
        if salt.len() != PAIRING_SALT_BYTES {
            return Err(PairingError::InvalidSalt);
        }

        self.state = PairingState::AwaitingServerCertificate;
        let mut params = self.common_params();
        params.extend([
            ("phrase".into(), "getservercert".into()),
            ("salt".into(), hex::encode(salt)),
            (
                "clientcert".into(),
                // Sunshine expects the PEM serialization in this query value. It
                // decodes the hex bytes and parses them with OpenSSL's PEM
                // reader during the client-pairing-secret phase.
                hex::encode(self.identity.certificate_pem.as_bytes()),
            ),
        ]);
        Ok(PairingRequest {
            phase: PairingPhase::GetServerCertificate,
            transport: PairingTransport::Http,
            params,
        })
    }

    pub fn accept_server_certificate(
        &mut self,
        certificate_der: Vec<u8>,
    ) -> Result<(), PairingError> {
        self.require_state(PairingState::AwaitingServerCertificate)?;
        if certificate_der.is_empty() {
            return Err(PairingError::EmptyPayload);
        }
        self.server_certificate_der = Some(certificate_der);
        self.state = PairingState::AwaitingChallengeResponse;
        Ok(())
    }

    pub fn client_challenge(
        &mut self,
        encrypted_challenge_hex: &str,
    ) -> Result<PairingRequest, PairingError> {
        self.require_state(PairingState::AwaitingChallengeResponse)?;
        let challenge = non_empty_hex(encrypted_challenge_hex)?;
        self.state = PairingState::AwaitingServerChallengeResponse;
        Ok(self.request(
            PairingPhase::ClientChallenge,
            PairingTransport::Http,
            vec![("clientchallenge".into(), challenge)],
        ))
    }

    pub fn server_challenge_response(
        &mut self,
        encrypted_response_hex: &str,
    ) -> Result<PairingRequest, PairingError> {
        self.require_state(PairingState::AwaitingServerChallengeResponse)?;
        let response = non_empty_hex(encrypted_response_hex)?;
        self.state = PairingState::AwaitingPairingSecretResponse;
        Ok(self.request(
            PairingPhase::ServerChallengeResponse,
            PairingTransport::Http,
            vec![("serverchallengeresp".into(), response)],
        ))
    }

    pub fn client_pairing_secret(
        &mut self,
        secret_hex: &str,
    ) -> Result<PairingRequest, PairingError> {
        self.require_state(PairingState::AwaitingPairingSecretResponse)?;
        let secret = non_empty_hex(secret_hex)?;
        self.state = PairingState::AwaitingPairChallengeRequest;
        Ok(self.request(
            PairingPhase::ClientPairingSecret,
            PairingTransport::Http,
            vec![("clientpairingsecret".into(), secret)],
        ))
    }

    pub fn pair_challenge(&mut self) -> Result<PairingRequest, PairingError> {
        self.require_state(PairingState::AwaitingPairChallengeRequest)?;
        self.state = PairingState::AwaitingPairChallengeResponse;
        Ok(self.request(
            PairingPhase::PairChallenge,
            PairingTransport::Https,
            vec![("phrase".into(), "pairchallenge".into())],
        ))
    }

    pub fn complete(&mut self) -> Result<PairingResult, PairingError> {
        self.require_state(PairingState::AwaitingPairChallengeResponse)?;
        let Some(server_certificate_der) = self.server_certificate_der.take() else {
            return Err(PairingError::EmptyPayload);
        };
        self.state = PairingState::Paired;
        Ok(PairingResult {
            identity: self.identity.clone(),
            server_certificate_der,
        })
    }

    fn require_state(&self, expected: PairingState) -> Result<(), PairingError> {
        if self.state == expected {
            Ok(())
        } else {
            Err(PairingError::InvalidState(self.state))
        }
    }

    fn request(
        &self,
        phase: PairingPhase,
        transport: PairingTransport,
        mut params: Vec<(String, String)>,
    ) -> PairingRequest {
        let mut common = self.common_params();
        common.append(&mut params);
        PairingRequest {
            phase,
            transport,
            params: common,
        }
    }

    fn common_params(&self) -> Vec<(String, String)> {
        let mut uuid = [0u8; 16];
        thread_rng().fill_bytes(&mut uuid);
        vec![
            ("uniqueid".into(), self.identity.unique_id.clone()),
            ("uuid".into(), hex::encode(&uuid)),
            ("devicename".into(), self.device_name.into()),
            ("updateState".into(), "1".into()),
        ]
    }
}

/// Coordinates one PIN exchange across the UI and the network worker.
/// Share one instance for that exchange and use a fresh one for a retry.
#[derive(Debug, Default)]
pub struct PairingAttempt {
    state: AtomicU8,
}

impl PairingAttempt {
    const ACTIVE: u8 = 0;
    const CANCELLED: u8 = 1;
    const COMMITTED: u8 = 2;

    /// Once the worker has committed to sending the signed client secret,
    /// it must finish verifying and saving the pairing.
    #[must_use]
    pub fn cancel(&self) -> bool {
        self.state.compare_exchange(
            Self::ACTIVE,
            Self::CANCELLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) != Err(Self::COMMITTED)
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::CANCELLED
    }

    pub(crate) fn checkpoint(&self) -> Result<(), PairingError> {
        match self.state.load(Ordering::Acquire) {
            Self::ACTIVE => Ok(()),
            Self::CANCELLED => Err(PairingError::Cancelled),
            _ => Err(PairingError::AlreadyCommitted),
        }
    }

    fn commit(&self) -> Result<(), PairingError> {
        match self.state.compare_exchange(
            Self::ACTIVE,
            Self::COMMITTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(()),
            Err(Self::CANCELLED) => Err(PairingError::Cancelled),
            Err(_) => Err(PairingError::AlreadyCommitted),
        }
    }
}

/// Executes the complete five-stage GameStream pairing exchange.
///
/// The HTTP client is deliberately kept synchronous so callers can move this
/// operation to a worker thread without requiring a particular async runtime.
pub struct PairingClient {
    http: MoonlightHttpClient,
    server_version: String,
    pin: String,
    identity: ClientIdentity,
}

impl PairingClient {
    pub fn new(
        address: HostAddress,
        server_version: impl Into<String>,
        pin: impl Into<String>,
        identity: ClientIdentity,
    ) -> Result<Self, PairingError> {
        let http = MoonlightHttpClient::new(address)
            .map_err(|error| PairingError::Transport(error.to_string()))?;
        let http = http.with_unique_id(identity.unique_id.clone());
        Ok(Self {
            http,
            server_version: server_version.into(),
            pin: pin.into(),
            identity,
        })
    }

    pub fn pair_cancellable(
        &self,
        attempt: &PairingAttempt,
    ) -> Result<PairingResult, PairingError> {
        attempt.checkpoint()?;
        // A timeout, rejection or local cancellation does not authorize an
        // unpair. Another attempt may already be using this client identity.
        let salt = PairingCipher::random_challenge();
        let mut flow = PairingFlow::new(&self.server_version, &self.pin, self.identity.clone())?;
        let response = self.send(flow.begin(&salt)?)?;
        attempt.checkpoint()?;
        ensure_paired(&response)?;
        let server_certificate_der = certificate_der(&xml_hex(&response, "plaincert")?)?;
        flow.accept_server_certificate(server_certificate_der.clone())?;
        let pinned_http = MoonlightHttpClient::authenticated(
            self.http.address().clone(),
            std::time::Duration::from_secs(8),
            &server_certificate_der,
            &self.identity,
        )
        .map_err(|error| PairingError::Transport(error.to_string()))?;

        let cipher = flow.cipher(&salt, &self.pin)?;
        let random_challenge = PairingCipher::random_challenge();
        let encrypted_challenge = cipher.encrypt(&random_challenge)?;
        attempt.checkpoint()?;
        let response = Self::send_with(
            &pinned_http,
            flow.client_challenge(&hex::encode(&encrypted_challenge))?,
        )?;
        ensure_paired(&response)?;
        let challenge_response = cipher.decrypt(&xml_hex(&response, "challengeresponse")?)?;
        let digest_len = flow.hash_algorithm().digest_len();
        if challenge_response.len() < digest_len + 16 {
            return Err(PairingError::MalformedResponse(
                "challenge response is too short".into(),
            ));
        }
        let server_response = challenge_response[..digest_len].to_vec();
        let client_certificate_signature =
            certificate_signature(&self.identity.certificate_der()?)?;
        let server_certificate_signature = certificate_signature(&server_certificate_der)?;
        let client_secret = PairingCipher::random_challenge();
        let mut challenge_data = Vec::with_capacity(16 + client_certificate_signature.len() + 16);
        challenge_data.extend_from_slice(&challenge_response[digest_len..digest_len + 16]);
        challenge_data.extend_from_slice(&client_certificate_signature);
        challenge_data.extend_from_slice(&client_secret);
        let challenge_hash = digest_bytes(flow.hash_algorithm(), &challenge_data);
        let mut padded_hash = [0; 32];
        padded_hash[..challenge_hash.len()].copy_from_slice(&challenge_hash);
        let encrypted_hash = cipher.encrypt(&padded_hash)?;

        attempt.checkpoint()?;
        let response = Self::send_with(
            &pinned_http,
            flow.server_challenge_response(&hex::encode(&encrypted_hash))?,
        )?;
        ensure_paired(&response)?;
        let pairing_secret = xml_hex(&response, "pairingsecret")?;
        if pairing_secret.len() <= 16 {
            return Err(PairingError::MalformedResponse(
                "pairing secret is too short".into(),
            ));
        }
        let server_secret = &pairing_secret[..16];
        verify_server_signature(
            &server_certificate_der,
            server_secret,
            &pairing_secret[16..],
        )?;
        let mut expected_response =
            Vec::with_capacity(16 + server_certificate_signature.len() + 16);
        expected_response.extend_from_slice(&random_challenge);
        expected_response.extend_from_slice(&server_certificate_signature);
        expected_response.extend_from_slice(server_secret);
        if digest_bytes(flow.hash_algorithm(), &expected_response) != server_response {
            return Err(PairingError::PinMismatch);
        }

        // Sending the signed secret authorizes this client. Complete and save
        // the transaction once the host has received it.
        attempt.checkpoint()?;
        let client_signature = sign_client_message(&self.identity, &client_secret)?;
        let mut client_pairing_secret = Vec::with_capacity(16 + client_signature.len());
        client_pairing_secret.extend_from_slice(&client_secret);
        client_pairing_secret.extend_from_slice(&client_signature);
        let authorization = flow.client_pairing_secret(&hex::encode(&client_pairing_secret))?;
        attempt.commit()?;
        let response = Self::send_with(&pinned_http, authorization)?;
        ensure_paired(&response)?;

        let response = Self::send_with(&pinned_http, flow.pair_challenge()?)?;
        ensure_paired(&response)?;
        flow.complete()
    }

    fn send(&self, request: PairingRequest) -> Result<String, PairingError> {
        Self::send_with(&self.http, request)
    }

    fn send_with(
        http: &MoonlightHttpClient,
        request: PairingRequest,
    ) -> Result<String, PairingError> {
        http.pair(&request).map_err(|error| match error {
            HttpError::HostStatus { code: 409, .. }
                if request.phase == PairingPhase::GetServerCertificate =>
            {
                PairingError::AlreadyPending
            }
            // Current Sunshine versions answer 408 once the PIN is too old.
            // Others never answer, and the wait ends on this side.
            HttpError::HostStatus { code: 408, .. } | HttpError::TimedOut
                if request.phase == PairingPhase::GetServerCertificate =>
            {
                PairingError::Expired
            }
            other => PairingError::Transport(other.to_string()),
        })
    }
}

fn ensure_paired(xml: &str) -> Result<(), PairingError> {
    let document = super::xml::parse(xml).map_err(PairingError::MalformedResponse)?;
    let paired = document
        .descendants()
        .find(|node| node.has_tag_name("paired"))
        .and_then(|node| node.text())
        .map(str::trim);
    if paired == Some("1") {
        Ok(())
    } else {
        Err(PairingError::HostRejected)
    }
}

fn xml_hex(xml: &str, tag: &str) -> Result<Vec<u8>, PairingError> {
    let document = super::xml::parse(xml).map_err(PairingError::MalformedResponse)?;
    let value = document
        .descendants()
        .find(|node| node.has_tag_name(tag))
        .and_then(|node| node.text())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| PairingError::MalformedResponse(format!("missing {tag}")))?;
    hex_decode(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::test_host::rsa_identity as identity;

    fn param<'a>(request: &'a PairingRequest, name: &str) -> &'a str {
        let found = request.params.iter().find(|(key, _)| key == name);
        &found.unwrap_or_else(|| panic!("no {name}")).1
    }

    #[test]
    fn pending_pairing_returns_actionable_error_without_revoking_trust() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener
            .local_addr()
            .unwrap()
            .to_string()
            .parse::<HostAddress>()
            .unwrap();
        let client = PairingClient::new(addr, "7.1.431.-1", "1234", identity()).unwrap();
        let task = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0; 8192];
            let read = socket.read(&mut buf).unwrap();
            assert!(String::from_utf8_lossy(&buf[..read]).contains("getservercert"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<root status_code=\"409\"><paired>0</paired></root>").unwrap();
            listener
        });
        let result = client.pair_cancellable(&PairingAttempt::default());
        assert_eq!(result, Err(PairingError::AlreadyPending));
        let listener = task.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_err(),
            "unexpected cleanup request after rejection"
        );
    }

    #[test]
    fn a_pin_that_expired_on_the_host_is_not_a_connection_problem() {
        let host = crate::backend::test_host::TestHost::start(|_, _| {
            "<root status_code=\"408\" status_message=\"Pairing session expired\"><paired>0</paired></root>".into()
        });
        let client =
            PairingClient::new(host.address.clone(), "7.1.431.-1", "1234", identity()).unwrap();
        assert_eq!(
            client.pair_cancellable(&PairingAttempt::default()),
            Err(PairingError::Expired)
        );
    }

    #[test]
    fn a_pin_nobody_enters_expires() {
        let host = crate::backend::test_host::TestHost::start(|_, _| {
            std::thread::sleep(std::time::Duration::from_millis(600));
            String::new()
        });
        let mut client =
            PairingClient::new(host.address.clone(), "7.1.431.-1", "1234", identity()).unwrap();
        client
            .http
            .set_pin_entry_timeout(std::time::Duration::from_millis(100));
        assert_eq!(
            client.pair_cancellable(&PairingAttempt::default()),
            Err(PairingError::Expired)
        );
    }

    #[test]
    fn sunshine_displays_the_real_client_name() {
        for (version, name) in [("7.1.431.-1", "Marslight"), ("7.1.431.1", "roth")] {
            let mut flow = PairingFlow::new(version, "1234", identity()).unwrap();
            let request = flow.begin(&[0; 16]).unwrap();
            assert_eq!(param(&request, "devicename"), name);
        }
    }

    #[test]
    fn cancellation_before_authorization_prevents_commit() {
        let attempt = PairingAttempt::default();
        assert!(!attempt.is_cancelled());
        assert!(attempt.cancel());
        assert!(attempt.is_cancelled());
        assert!(attempt.cancel());
        assert_eq!(attempt.commit(), Err(PairingError::Cancelled));
    }

    #[test]
    fn authorization_blocks_cancellation_and_a_second_commit() {
        let attempt = PairingAttempt::default();
        assert_eq!(attempt.commit(), Ok(()));
        assert!(!attempt.cancel());
        assert!(!attempt.is_cancelled());
        assert!(attempt.commit().is_err());
    }

    #[test]
    fn simultaneous_cancel_and_authorization_have_one_winner() {
        let attempt = PairingAttempt::default();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let authorization = scope.spawn(|| {
                start.wait();
                attempt.commit()
            });
            start.wait();
            let cancelled = attempt.cancel();
            let committed = authorization.join().unwrap().is_ok();
            assert_ne!(cancelled, committed);
            assert_eq!(cancelled, attempt.is_cancelled());
        });
    }

    #[test]
    fn cancelled_pairing_never_contacts_the_host() {
        let client =
            PairingClient::new("127.0.0.1:1".parse().unwrap(), "7.1", "1234", identity()).unwrap();
        let cancelled = PairingAttempt::default();
        assert!(cancelled.cancel());
        assert!(matches!(
            client.pair_cancellable(&cancelled),
            Err(PairingError::Cancelled)
        ));
    }

    #[test]
    fn validates_four_digit_pins() {
        assert!(validate_pin("1234").is_ok());
        assert_eq!(validate_pin("123"), Err(PairingError::InvalidPin));
        assert_eq!(validate_pin("12a4"), Err(PairingError::InvalidPin));
    }

    #[test]
    fn builds_pairing_request_sequence() {
        let mut flow = PairingFlow::new("7.0.0", "1234", identity()).unwrap();
        let request = flow.begin(&[0xabu8; PAIRING_SALT_BYTES]).unwrap();
        assert_eq!(request.phase, PairingPhase::GetServerCertificate);
        assert_eq!(param(&request, "salt"), "ab".repeat(16));
        assert_eq!(param(&request, "uniqueid"), "0123456789abcdef");
        assert!(!param(&request, "uuid").is_empty());
        let certificate = hex_decode(param(&request, "clientcert")).unwrap();
        assert!(certificate.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert_eq!(
            request
                .params
                .iter()
                .find(|(key, _)| key == "uuid")
                .map(|(_, value)| value.len()),
            Some(32)
        );
        flow.accept_server_certificate(b"server cert".to_vec())
            .unwrap();
        let challenge = flow.client_challenge("aabb").unwrap();
        assert_eq!(challenge.phase, PairingPhase::ClientChallenge);
        let response = flow.server_challenge_response("ccdd").unwrap();
        assert_eq!(response.phase, PairingPhase::ServerChallengeResponse);
        let secret = flow.client_pairing_secret("eeff").unwrap();
        assert_eq!(secret.phase, PairingPhase::ClientPairingSecret);
        let pair_challenge = flow.pair_challenge().unwrap();
        assert_eq!(pair_challenge.transport, PairingTransport::Https);
        let result = flow.complete().unwrap();
        assert_eq!(flow.state, PairingState::Paired);
        assert_eq!(result.server_certificate_der, b"server cert".to_vec());
    }
}
