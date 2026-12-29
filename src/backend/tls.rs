//! Mutual TLS for paired hosts. Trust comes from the certificate saved during
//! pairing, never from an authority, a host name or a clock.
use std::sync::Arc;

use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
    client::{
        Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    server::ParsedCertificate,
};

use super::HttpError;

pub(super) fn pinned_config(
    server_certificate_der: &[u8],
    client_identity_pem: &[u8],
) -> Result<ClientConfig, HttpError> {
    let certificate = CertificateDer::from(server_certificate_der.to_vec());
    ParsedCertificate::try_from(&certificate).map_err(credentials)?;
    let provider = Arc::new(ring::default_provider());
    let chain = CertificateDer::pem_slice_iter(client_identity_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(credentials)?;
    let key = PrivateKeyDer::from_pem_slice(client_identity_pem).map_err(credentials)?;
    let mut config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(credentials)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertificate {
            certificate,
            provider,
        }))
        .with_client_auth_cert(chain, key)
        .map_err(credentials)?;
    // Sunshine asks for the client certificate on every connection. A resumed
    // session can fail with a TLS alert before the request reaches the host.
    config.resumption = Resumption::disabled();
    Ok(config)
}

fn credentials(error: impl std::fmt::Display) -> HttpError {
    HttpError::Credentials(error.to_string())
}

/// Accepts one certificate, byte for byte. Its dates, its subject and whether
/// it is marked as an authority say nothing about a host paired by PIN, and a
/// wrong clock on either computer must not break the pairing.
#[derive(Debug)]
struct PinnedCertificate {
    certificate: CertificateDer<'static>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if end_entity.as_ref() == self.certificate.as_ref() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    // The certificate itself is public. Only these signatures prove that the
    // peer also holds its private key.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, date_time_ymd};

    use super::*;
    use crate::backend::{
        MoonlightHttpClient,
        test_host::{TestHost, client_identity, server_info},
    };

    fn connect(host: &TestHost, pin: &[u8]) -> Result<(), HttpError> {
        MoonlightHttpClient::authenticated(
            host.address.clone(),
            std::time::Duration::from_secs(8),
            pin,
            &client_identity(),
        )
        .unwrap()
        .server_info()
        .map(|_| ())
    }

    #[test]
    fn a_pinned_certificate_needs_no_valid_dates_and_may_be_an_authority() {
        let mut expired = CertificateParams::default();
        expired.not_before = date_time_ymd(2001, 1, 1);
        expired.not_after = date_time_ymd(2002, 1, 1);
        let mut future = CertificateParams::default();
        future.not_before = date_time_ymd(3000, 1, 1);
        future.not_after = date_time_ymd(3001, 1, 1);
        let mut authority = CertificateParams::default();
        authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        for params in [expired, future, authority] {
            let host =
                TestHost::with_certificate(params, None, |secure, _| server_info("one", secure));
            connect(&host, &host.certificate).unwrap();
            assert_eq!(
                host.take_requests(),
                ["https /serverinfo", "client certificate"]
            );
        }
    }

    #[test]
    fn a_copied_certificate_without_its_key_is_refused() {
        let impostor = TestHost::with_certificate(
            CertificateParams::default(),
            Some(KeyPair::generate().unwrap()),
            |secure, _| server_info("one", secure),
        );
        let result = connect(&impostor, &impostor.certificate);
        assert!(matches!(result, Err(HttpError::CertificateChanged)));
        assert!(impostor.take_requests().is_empty());
    }

    #[test]
    fn another_certificate_is_refused_before_this_client_identifies_itself() {
        let host = TestHost::start(|secure, _| server_info("one", secure));
        let other = TestHost::start(|secure, _| server_info("one", secure));
        let result = connect(&host, &other.certificate);
        assert!(matches!(result, Err(HttpError::CertificateChanged)));
        assert!(host.take_requests().is_empty());
    }
}
