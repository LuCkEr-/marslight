//! `update.toml`: which version is the newest, and what its packages look like.
//! Nothing in it counts before its signature has been checked. After that the
//! size and the hash in it vouch for the package, so it does not matter which
//! server or folder either of them came from.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;

use super::{UpdateError, Version};

pub(super) const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const SIGNATURE: &[u8] = b"# signature: ";
/// More than anyone needs to replace a key, and few enough to check them all.
const MAX_SIGNATURES: usize = 8;

/// The public keys of those who may sign updates.
#[derive(Debug, Clone)]
pub(super) struct Keys(Vec<Vec<u8>>);

impl Keys {
    /// They are a part of the program. Only a build can choose others, because
    /// whoever could do that later could install anything.
    pub fn built_in() -> Self {
        Self::parse(
            option_env!("MARSLIGHT_UPDATE_KEY")
                .filter(|keys| !keys.trim().is_empty())
                .unwrap_or(include_str!("../../packaging/update-key.pub")),
        )
    }

    /// One key per line. Without a usable key no update is accepted.
    pub fn parse(text: &str) -> Self {
        let keys = text
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| BASE64.decode(line.trim()).ok())
            .filter(|key| key.len() == 32);
        Self(keys.collect())
    }

    fn accept(&self, signature: &[u8], message: &[u8]) -> bool {
        self.0.iter().any(|key| {
            UnparsedPublicKey::new(&ED25519, key)
                .verify(message, signature)
                .is_ok()
        })
    }
}

/// The part that is signed: everything after the signatures at the beginning.
/// One of them is enough, so two keys can overlap while one replaces the other.
fn signed_part<'a>(file: &'a [u8], keys: &Keys) -> Result<&'a [u8], UpdateError> {
    let mut signatures = Vec::new();
    let mut rest = file;
    while let Some(line) = rest.strip_prefix(SIGNATURE) {
        let end = line.iter().position(|byte| *byte == b'\n');
        let end = end.ok_or(UpdateError::NotSigned)?;
        signatures.push(&line[..end]);
        rest = &line[end + 1..];
    }
    let valid = signatures.len() <= MAX_SIGNATURES
        && signatures
            .iter()
            .filter_map(|signature| BASE64.decode(signature).ok())
            .any(|signature| keys.accept(&signature, rest));
    valid.then_some(rest).ok_or(UpdateError::NotSigned)
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Manifest {
    pub version: Version,
    /// A later version can describe packages of a kind that this one does not
    /// know, so only the one that is asked for has to make sense.
    #[serde(default)]
    packages: Vec<toml::Table>,
}

/// One file of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Package {
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

impl Manifest {
    pub fn open(file: &[u8], keys: &Keys) -> Result<Self, UpdateError> {
        let text = signed_part(file, keys)?;
        let text = std::str::from_utf8(text).map_err(|_| UpdateError::Unreadable)?;
        toml::from_str(text).map_err(|_| UpdateError::Unreadable)
    }

    /// The package of one kind. Its name has to end in `extension`, so it never
    /// takes the place of another file in the update folder.
    pub fn package(&self, kind: &str, extension: &str) -> Result<Package, UpdateError> {
        #[derive(Deserialize)]
        struct Entry {
            file: String,
            size: u64,
            sha256: String,
        }

        let entry = self
            .packages
            .iter()
            .find(|entry| entry.get("kind").and_then(|kind| kind.as_str()) == Some(kind))
            .ok_or(UpdateError::NoPackage(self.version))?;
        let entry: Entry = entry
            .clone()
            .try_into()
            .map_err(|_| UpdateError::Unreadable)?;
        let package = Package {
            sha256: sha256(&entry.sha256).ok_or(UpdateError::Unreadable)?,
            file: entry.file,
            size: entry.size,
        };
        let usable = is_plain_name(&package.file)
            && package.file.ends_with(extension)
            && (1..=MAX_PACKAGE_BYTES).contains(&package.size);
        usable.then_some(package).ok_or(UpdateError::Unreadable)
    }
}

/// The name becomes a part of a path and of a web address.
fn is_plain_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn sha256(text: &str) -> Option<[u8; 32]> {
    let digits = text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !digits {
        return None;
    }
    let mut hash = [0; 32];
    for (index, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::test_release::{Signer, entry};

    #[test]
    fn the_built_in_keys_can_all_be_used() {
        let text = include_str!("../../packaging/update-key.pub");
        let lines = text.lines().filter(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('#')
        });
        let keys = Keys::parse(text);
        assert!(!keys.0.is_empty());
        assert_eq!(keys.0.len(), lines.count());
    }

    /// `packaging/release.py` signs with this program. The key existed only for
    /// this test.
    #[test]
    fn a_signature_made_by_openssl_is_accepted() {
        let keys =
            Keys::parse("# a key for tests\r\nBqnL201eTJ2yfCb9x0qg4HgpWtAQscq5uYgE7lUxI5I=\r\n");
        let file = "# signature: UmXME7Sq3f5KCYWbIZw0cdD8rWJlx9p/i8J4kYb/ZZ9aFRd15za+CzkqPiKPFwtRLO2BaORo9QIFAju6MIEBDQ==\nversion = \"0.2.0\"\ndate = \"2027-01-15\"\n";
        let manifest = Manifest::open(file.as_bytes(), &keys).unwrap();
        assert_eq!(manifest.version, "0.2.0".parse().unwrap());
    }

    #[test]
    fn only_a_file_signed_by_a_known_key_is_read() {
        let (owner, stranger) = (Signer::new(), Signer::new());
        let text = "version = \"0.2.0\"\n";
        let good = owner.sign(text);
        assert!(Manifest::open(&good, &owner.keys()).is_ok());
        assert!(Manifest::open(&good, &Signer::keys_of(&[&stranger, &owner])).is_ok());

        let changed = |from: &str, to: &str| {
            let file = String::from_utf8(good.clone()).unwrap();
            assert!(file.contains(from), "{from}");
            file.replacen(from, to, 1).into_bytes()
        };
        for (case, file) in [
            ("nothing", Vec::new()),
            ("no signature", text.as_bytes().to_vec()),
            ("another version", changed("0.2.0", "9.2.0")),
            ("something added", [&good[..], b"\n"].concat()),
            ("something in front", [b"\n", &good[..]].concat()),
            ("another key", stranger.sign(text)),
            ("line ends of Windows", changed("\n", "\r\n")),
            (
                "no signature in the line",
                changed("# signature: ", "# signature: !"),
            ),
            (
                "only a signature",
                good[..good.len() - text.len() - 1].to_vec(),
            ),
            (
                "signature after a comment",
                changed("# signature", "#\n# signature"),
            ),
        ] {
            let result = Manifest::open(&file, &owner.keys());
            assert_eq!(result.unwrap_err(), UpdateError::NotSigned, "{case}");
        }
        let none = Keys::parse("# no key yet\n");
        assert!(Manifest::open(&good, &none).is_err());
    }

    #[test]
    fn a_new_key_can_replace_the_old_one_over_two_releases() {
        let (old, new) = (Signer::new(), Signer::new());
        let text = "version = \"0.2.0\"\n";
        for signers in [[&old, &new], [&new, &old]] {
            let file = Signer::sign_with(&signers, text);
            for reader in [&old, &new] {
                assert!(Manifest::open(&file, &reader.keys()).is_ok());
            }
            assert!(Manifest::open(&file, &Signer::new().keys()).is_err());
        }
        // Checking them takes time, so a file cannot bring any number of them.
        let many = Signer::sign_with(&[&old; MAX_SIGNATURES + 1], text);
        assert!(Manifest::open(&many, &old.keys()).is_err());
    }

    #[test]
    fn a_newer_release_may_say_more_than_this_version_understands() {
        let signer = Signer::new();
        let text = format!(
            "version = \"0.2.0\"\nchannel = 7\n\
             [[packages]]\nkind = \"windows-arm\"\nfile = [\"a\", \"b\"]\n\
             [[packages]]\nkind = 3\n{}delta = true\n[notes]\nlanguage = \"en\"\n",
            entry("windows", "marslight-0.2.0-setup.exe", b"setup"),
        );
        let manifest = Manifest::open(&signer.sign(&text), &signer.keys()).unwrap();
        let package = manifest.package("windows", ".exe").unwrap();
        assert_eq!(package.file, "marslight-0.2.0-setup.exe");
        assert_eq!(package.size, 5);
        for (kind, error) in [
            ("appimage", UpdateError::NoPackage(manifest.version)),
            ("windows-arm", UpdateError::Unreadable),
        ] {
            assert_eq!(manifest.package(kind, ".exe"), Err(error));
        }
    }

    #[test]
    fn a_package_needs_a_plain_name_a_possible_size_and_a_whole_hash() {
        let signer = Signer::new();
        let hash = "0f".repeat(32);
        let package = |file: &str, size: &str, sha256: &str| {
            let text = format!(
                "version = \"0.2.0\"\n[[packages]]\nkind = \"windows\"\n\
                 file = '{file}'\nsize = {size}\nsha256 = \"{sha256}\"\n"
            );
            Manifest::open(&signer.sign(&text), &signer.keys())
                .unwrap()
                .package("windows", ".exe")
        };
        let good = package("Mars_light-0.2.0.exe", "512", &hash).unwrap();
        assert_eq!(good.sha256, [0x0f; 32]);
        let long = format!("{}.exe", "a".repeat(200));
        for file in [
            "",
            ".exe",
            "../a.exe",
            "a/b.exe",
            "a\\b.exe",
            "C:a.exe",
            "a b.exe",
            "ä.exe",
            "a%2f.exe",
            "a?.exe",
            "a.exe#",
            "update.toml",
            "a.EXE",
            &long,
        ] {
            assert!(package(file, "512", &hash).is_err(), "{file}");
        }
        for size in ["0", "-1", "536870913", "1.5", "\"512\""] {
            assert!(package("a.exe", size, &hash).is_err(), "{size}");
        }
        for sha256 in [
            "",
            "0f",
            &hash.to_uppercase(),
            &"0g".repeat(32),
            &"0f".repeat(33),
        ] {
            assert!(package("a.exe", "512", sha256).is_err(), "{sha256}");
        }
    }
}
