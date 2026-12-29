//! The certificate and key that this client pairs with, and their file.

use std::{
    fs,
    path::{Path, PathBuf},
};

use rand::{RngCore, thread_rng};
use rsa::{
    RsaPrivateKey,
    pkcs8::{EncodePrivateKey, LineEnding},
    rand_core::OsRng,
};
use serde::{Deserialize, Serialize};

use super::PairingError;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientIdentity {
    pub unique_id: String,
    pub certificate_pem: String,
    pub private_key_pem: String,
}

impl std::fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientIdentity").finish_non_exhaustive()
    }
}

impl ClientIdentity {
    pub fn generate(unique_id: impl Into<String>) -> Result<Self, PairingError> {
        let unique_id = unique_id.into();
        let rsa_key = RsaPrivateKey::new(&mut OsRng, 2048)
            .map_err(|error| PairingError::IdentityGeneration(error.to_string()))?;
        let private_key_der = rsa_key
            .to_pkcs8_der()
            .map_err(|error| PairingError::IdentityGeneration(error.to_string()))?;
        let private_key_pem = rsa_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|error| PairingError::IdentityGeneration(error.to_string()))?;
        let key_pair = rcgen::KeyPair::try_from(private_key_der.as_bytes())
            .map_err(|error| PairingError::IdentityGeneration(error.to_string()))?;
        let params = rcgen::CertificateParams::new(vec!["marslight".to_owned()])
            .map_err(|error| PairingError::IdentityGeneration(error.to_string()))?;
        let certificate = params
            .self_signed(&key_pair)
            .map_err(|error| PairingError::IdentityGeneration(error.to_string()))?;
        Ok(Self {
            unique_id,
            certificate_pem: certificate.pem(),
            private_key_pem: private_key_pem.to_string(),
        })
    }

    pub fn is_complete(&self) -> bool {
        !self.unique_id.trim().is_empty()
            && self.certificate_pem.contains("BEGIN CERTIFICATE")
            && self.private_key_pem.contains("PRIVATE KEY")
    }

    pub fn ensure_unique_id(&mut self) {
        if !valid_unique_id(&self.unique_id) {
            self.unique_id = generate_unique_id();
        }
    }

    pub fn certificate_der(&self) -> Result<Vec<u8>, PairingError> {
        pem::parse(&self.certificate_pem)
            .map(|certificate| certificate.into_contents())
            .map_err(|error| PairingError::InvalidCertificate(error.to_string()))
    }
}

pub fn valid_unique_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn generate_unique_id() -> String {
    format!("{:016x}", thread_rng().next_u64())
}

#[derive(Debug, Clone)]
pub struct FileIdentityStore {
    path: PathBuf,
}

impl FileIdentityStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn default_path() -> Option<PathBuf> {
        crate::config::AppConfig::default_path().map(|path| path.with_file_name("identity.toml"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The identity to pair with, created on the first use. The host can
    /// approve a client before this process sees the final reply, so a retry
    /// has to find the same key and ID in the file.
    ///
    /// Two processes can pair for the first time at once. The lock keeps one
    /// from replacing the key that the other has just used.
    pub fn load_or_create(&self) -> Result<ClientIdentity, IdentityStoreError> {
        let _lock = crate::config::lock_profile(&self.path)?;
        let saved = self.load()?;
        let mut identity = match &saved {
            Some(identity) => identity.clone(),
            None => ClientIdentity::generate(generate_unique_id())?,
        };
        identity.ensure_unique_id();
        if saved.as_ref() != Some(&identity) {
            self.save(&identity)?;
        }
        Ok(identity)
    }

    pub fn load(&self) -> Result<Option<ClientIdentity>, IdentityStoreError> {
        let contents = match fs::read_to_string(&self.path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some(toml::from_str(&contents)?))
    }

    pub fn save(&self, identity: &ClientIdentity) -> Result<(), IdentityStoreError> {
        let contents = toml::to_string_pretty(identity)?;
        crate::config::write_private_file(&self.path, contents.as_bytes())?;
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityStoreError {
    #[error("could not read identity: {0}")]
    Read(#[from] std::io::Error),
    /// The full text would quote a line of the file, which can be the key.
    #[error("could not decode identity: {}", .0.message())]
    Decode(#[from] toml::de::Error),
    #[error("could not encode identity: {0}")]
    Encode(#[from] toml::ser::Error),
    #[error("{0}")]
    Create(#[from] PairingError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::test_host::rsa_identity as identity;

    #[test]
    fn identity_debug_never_outputs_the_private_key() {
        let value = identity();
        let debug = format!("{value:?}");
        assert!(!debug.contains("PRIVATE KEY"));
        assert!(!debug.contains(value.private_key_pem.lines().nth(1).unwrap()));
    }

    #[test]
    fn validates_client_unique_ids() {
        assert!(valid_unique_id("0123456789abcdef"));
        assert!(valid_unique_id("a"));
        assert!(!valid_unique_id("marslight-test"));
        assert!(!valid_unique_id("0123456789abcdef0"));
    }

    #[test]
    fn repairs_legacy_non_hex_unique_ids() {
        let mut identity = ClientIdentity::generate("marslight-test").unwrap();
        identity.ensure_unique_id();
        assert!(valid_unique_id(&identity.unique_id));
        assert_eq!(identity.unique_id.len(), 16);
    }

    #[test]
    fn generated_identity_contains_pem_material() {
        let identity = ClientIdentity::generate("marslight-test").expect("identity generation");
        assert!(identity.is_complete());
        assert_eq!(identity.unique_id, "marslight-test");
    }

    #[test]
    fn a_damaged_identity_is_reported_without_its_key() {
        let directory = tempfile::tempdir().unwrap();
        let store = FileIdentityStore::new(directory.path().join("identity.toml"));
        let original = identity();
        let contents = toml::to_string_pretty(&original).unwrap();
        let key: Vec<_> = original.private_key_pem.lines().collect();
        let line = key[key.len() / 2];
        for damaged in [
            contents[..contents.find(line).unwrap() + 30].to_owned(),
            contents.replace(line, &format!("{}\u{1}{}", &line[..20], &line[20..])),
            contents.replace("private_key_pem = ", "private_key_pem "),
            contents.replace("unique_id = ", "unique_id = 5 #"),
        ] {
            fs::write(&store.path, damaged).unwrap();
            let error = store.load().unwrap_err().to_string();
            assert!(error.contains("could not decode"), "{error}");
            for part in key.iter().map(|line| &line[..line.len().min(16)]) {
                assert!(!error.contains(part), "{error}");
            }
        }
    }

    #[test]
    fn simultaneous_first_pairings_share_one_identity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profile/identity.toml");
        let start = std::sync::Barrier::new(3);
        let identities: Vec<_> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..3)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        FileIdentityStore::new(&path).load_or_create().unwrap()
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        let store = FileIdentityStore::new(&path);
        let saved = store.load().unwrap().unwrap();
        assert!(valid_unique_id(&saved.unique_id));
        assert!(identities.iter().all(|identity| *identity == saved));

        // An identity that is already there is only read.
        let noted = format!("# note\n{}", fs::read_to_string(&path).unwrap());
        fs::write(&path, &noted).unwrap();
        assert!(store.load_or_create().unwrap() == saved);
        assert_eq!(fs::read_to_string(&path).unwrap(), noted);
    }

    #[test]
    fn file_identity_store_round_trips() {
        let path =
            std::env::temp_dir().join(format!("marslight-identity-{}.toml", std::process::id()));
        let store = FileIdentityStore::new(&path);
        let original = identity();
        store.save(&original).unwrap();
        assert_eq!(store.load().unwrap(), Some(original.clone()));
        let mut changed = original;
        changed.unique_id = generate_unique_id();
        store.save(&changed).unwrap();
        assert_eq!(store.load().unwrap(), Some(changed));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_file(path);
    }
}
