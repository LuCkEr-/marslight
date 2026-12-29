//! The ciphers, hashes, signatures and encodings of the pairing protocol.

use aes::{
    Aes128,
    cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray},
};
use rand::{RngCore, thread_rng};
use rsa::{
    RsaPrivateKey, RsaPublicKey,
    pkcs1::DecodeRsaPublicKey,
    pkcs1v15::{Signature as RsaSignature, SigningKey, VerifyingKey},
    pkcs8::DecodePrivateKey,
    signature::{SignatureEncoding, Signer, Verifier},
};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::{ClientIdentity, PairingError, validate_pin};

pub(super) const PAIRING_SALT_BYTES: usize = 16;

#[derive(Clone)]
pub struct PairingCipher {
    key: [u8; 16],
}

impl PairingCipher {
    pub fn from_pin(
        salt: &[u8],
        pin: &str,
        algorithm: HashAlgorithm,
    ) -> Result<Self, PairingError> {
        validate_pin(pin)?;
        if salt.len() != PAIRING_SALT_BYTES {
            return Err(PairingError::InvalidSalt);
        }
        let mut input = Vec::with_capacity(salt.len() + pin.len());
        input.extend_from_slice(salt);
        input.extend_from_slice(pin.as_bytes());
        let digest = match algorithm {
            HashAlgorithm::Sha1 => Sha1::digest(input).to_vec(),
            HashAlgorithm::Sha256 => Sha256::digest(input).to_vec(),
        };
        let mut key = [0; 16];
        key.copy_from_slice(&digest[..16]);
        Ok(Self { key })
    }

    pub fn random_challenge() -> [u8; 16] {
        let mut challenge = [0; 16];
        thread_rng().fill_bytes(&mut challenge);
        challenge
    }

    /// Encrypt a block-aligned GameStream pairing payload with AES-128-ECB.
    pub fn encrypt(&self, payload: &[u8]) -> Result<Vec<u8>, PairingError> {
        crypt_blocks(&self.key, payload, true)
    }

    /// Decrypt a block-aligned GameStream pairing payload with AES-128-ECB.
    pub fn decrypt(&self, payload: &[u8]) -> Result<Vec<u8>, PairingError> {
        crypt_blocks(&self.key, payload, false)
    }
}

fn crypt_blocks(key: &[u8; 16], payload: &[u8], encrypt: bool) -> Result<Vec<u8>, PairingError> {
    if payload.is_empty() || !payload.len().is_multiple_of(16) {
        return Err(PairingError::InvalidBlockLength);
    }
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut output = payload.to_vec();
    let (blocks, remainder) = output.as_chunks_mut::<16>();
    debug_assert!(remainder.is_empty());
    for block in blocks {
        let block = GenericArray::from_mut_slice(block);
        if encrypt {
            cipher.encrypt_block(block);
        } else {
            cipher.decrypt_block(block);
        }
    }
    Ok(output)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgorithm {
    Sha1,
    Sha256,
}

impl HashAlgorithm {
    pub const fn digest_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }
}

/// Moonlight generation 7 and later switched pairing hashes to SHA-256.
pub fn hash_algorithm_for_server(version: &str) -> Result<HashAlgorithm, PairingError> {
    let major = version
        .split('.')
        .next()
        .ok_or(PairingError::InvalidServerVersion)?
        .parse::<u16>()
        .map_err(|_| PairingError::InvalidServerVersion)?;

    Ok(if major >= 7 {
        HashAlgorithm::Sha256
    } else {
        HashAlgorithm::Sha1
    })
}

pub fn sign_client_message(
    identity: &ClientIdentity,
    message: &[u8],
) -> Result<Vec<u8>, PairingError> {
    let private_key = RsaPrivateKey::from_pkcs8_pem(&identity.private_key_pem)
        .map_err(|error| PairingError::Crypto(error.to_string()))?;
    let signer = SigningKey::<Sha256>::new(private_key);
    Ok(signer.sign(message).to_vec())
}

pub fn verify_server_signature(
    server_certificate_der: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<(), PairingError> {
    let (_, certificate) = x509_parser::parse_x509_certificate(server_certificate_der)
        .map_err(|error| PairingError::InvalidServerCertificate(error.to_string()))?;
    let public_key =
        RsaPublicKey::from_pkcs1_der(certificate.public_key().subject_public_key.data.as_ref())
            .map_err(|error| PairingError::InvalidServerCertificate(error.to_string()))?;
    let verifier = VerifyingKey::<Sha256>::new(public_key);
    let signature = RsaSignature::try_from(signature)
        .map_err(|error| PairingError::Crypto(error.to_string()))?;
    verifier
        .verify(message, &signature)
        .map_err(|error| PairingError::Crypto(error.to_string()))
}

pub(super) fn digest_bytes(algorithm: HashAlgorithm, bytes: &[u8]) -> Vec<u8> {
    match algorithm {
        HashAlgorithm::Sha1 => Sha1::digest(bytes).to_vec(),
        HashAlgorithm::Sha256 => Sha256::digest(bytes).to_vec(),
    }
}

pub(super) fn certificate_signature(certificate_der: &[u8]) -> Result<Vec<u8>, PairingError> {
    let (_, certificate) = x509_parser::parse_x509_certificate(certificate_der)
        .map_err(|error| PairingError::InvalidServerCertificate(error.to_string()))?;
    Ok(certificate.signature_value.data.to_vec())
}

pub(super) fn certificate_der(payload: &[u8]) -> Result<Vec<u8>, PairingError> {
    if payload.starts_with(b"-----BEGIN") {
        pem::parse(payload)
            .map(|certificate| certificate.into_contents())
            .map_err(|error| PairingError::InvalidServerCertificate(error.to_string()))
    } else if payload.is_empty() {
        Err(PairingError::InvalidServerCertificate(
            "certificate is empty".into(),
        ))
    } else {
        Ok(payload.to_vec())
    }
}

pub(super) fn hex_decode(value: &str) -> Result<Vec<u8>, PairingError> {
    if value.is_empty() || !value.len().is_multiple_of(2) {
        return Err(PairingError::MalformedResponse(
            "invalid hexadecimal payload".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    debug_assert!(remainder.is_empty());
    for pair in pairs {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| PairingError::MalformedResponse("invalid hexadecimal payload".into()))?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| PairingError::MalformedResponse("invalid hexadecimal payload".into()))?;
        bytes.push(((high << 4) | low) as u8);
    }
    Ok(bytes)
}

pub(super) fn non_empty_hex(value: &str) -> Result<String, PairingError> {
    if value.is_empty()
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        Err(PairingError::EmptyPayload)
    } else {
        Ok(value.to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_hash_algorithm_by_server_generation() {
        assert_eq!(
            hash_algorithm_for_server("7.1.0").unwrap(),
            HashAlgorithm::Sha256
        );
        assert_eq!(
            hash_algorithm_for_server("6.1.0").unwrap(),
            HashAlgorithm::Sha1
        );
        assert_eq!(
            hash_algorithm_for_server("Sunshine").unwrap_err(),
            PairingError::InvalidServerVersion
        );
    }

    #[test]
    fn generated_rsa_identity_can_sign_and_verify_pairing_data() {
        let identity = ClientIdentity::generate("marslight-test").expect("identity generation");
        let message = b"client secret";
        let signature = sign_client_message(&identity, message).expect("signature");
        verify_server_signature(&identity.certificate_der().unwrap(), message, &signature)
            .expect("certificate public key should verify the signature");
    }

    #[test]
    fn pairing_cipher_round_trips_block_aligned_payloads() {
        let cipher =
            PairingCipher::from_pin(&[0xabu8; PAIRING_SALT_BYTES], "1234", HashAlgorithm::Sha256)
                .expect("valid pairing key");
        let plaintext = [0x42u8; 32];
        let encrypted = cipher.encrypt(&plaintext).expect("encrypt");
        assert_ne!(encrypted, plaintext);
        assert_eq!(cipher.decrypt(&encrypted).expect("decrypt"), plaintext);
        assert_eq!(
            cipher.encrypt(&[0; 15]),
            Err(PairingError::InvalidBlockLength)
        );
    }
}
