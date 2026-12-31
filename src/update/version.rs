//! Versions of Marslight.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// `X.Y.Z`, as in `Cargo.toml`. There are no pre-releases, so this is all that
/// has to be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version([u32; 3]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a version consists of three numbers")]
pub struct NotAVersion;

impl FromStr for Version {
    type Err = NotAVersion;

    fn from_str(text: &str) -> Result<Self, NotAVersion> {
        let mut parts = text.split('.').map(number);
        let version = [(); 3].map(|()| parts.next().flatten());
        match (version, parts.next()) {
            ([Some(major), Some(minor), Some(patch)], None) => Ok(Self([major, minor, patch])),
            _ => Err(NotAVersion),
        }
    }
}

/// One spelling per number, because the version is a part of file names.
fn number(text: &str) -> Option<u32> {
    let plain = text.bytes().all(|byte| byte.is_ascii_digit());
    let padded = text.len() > 1 && text.starts_with('0');
    text.parse().ok().filter(|_| plain && !padded)
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(formatter, "{major}.{minor}.{patch}")
    }
}

impl TryFrom<String> for Version {
    type Error = NotAVersion;

    fn try_from(text: String) -> Result<Self, NotAVersion> {
        text.parse()
    }
}

impl From<Version> for String {
    fn from(version: Version) -> Self {
        version.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_their_numbers() {
        let sorted = ["0.1.0", "0.1.9", "0.1.10", "0.2.0", "0.10.0", "1.0.0"];
        for pair in sorted.windows(2) {
            let [older, newer] = [pair[0], pair[1]].map(|text| text.parse::<Version>().unwrap());
            assert!(older < newer, "{older} {newer}");
            assert_eq!(older.to_string(), pair[0]);
        }
    }

    #[test]
    fn anything_but_three_plain_numbers_is_refused() {
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.",
            ".1.2",
            "1..2",
            "v1.2.3",
            "1.2.3-rc1",
            "1.2.3+4",
            " 1.2.3",
            "1.2.3\n",
            "01.2.3",
            "1.2.+3",
            "-1.2.3",
            "1.2.4294967296",
            "1.2.\u{0663}",
        ] {
            assert_eq!(text.parse::<Version>(), Err(NotAVersion), "{text:?}");
        }
    }

    #[test]
    fn this_program_has_a_version_that_can_be_compared() {
        assert!(env!("CARGO_PKG_VERSION").parse::<Version>().is_ok());
    }
}
