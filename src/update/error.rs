//! What can go wrong with an update, in words for the user.

use std::{io, path::Path};

use super::Version;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    // tests/steam-deck.sh looks for "could not reach the download server".
    #[error("Marslight could not reach the download server. Check your internet connection.")]
    Unreachable,
    #[error(
        "The download server could not prove its identity. Check the date and time of this computer."
    )]
    Untrusted,
    #[error("The download server led to an address that is not secure, so Marslight stopped.")]
    Insecure,
    // packaging/linux/deb.sh looks for "no update information".
    #[error("There is no update information at the moment. Try again later.")]
    NotFound,
    #[error("The download server has a problem (status {0}). Try again later.")]
    Server(u16),
    #[error("The download stopped. Check your internet connection and try again.")]
    Interrupted,
    #[error(
        "The update information does not come from the Marslight project, so Marslight did not use it."
    )]
    NotSigned,
    #[error(
        "This version of Marslight cannot read the update information. Get the new version from the download page."
    )]
    Unreadable,
    #[error("Marslight {0} does not come as the kind of package you have. See the download page.")]
    NoPackage(Version),
    #[error("The downloaded update is damaged, so Marslight did not use it. Try again later.")]
    Damaged,
    #[error("There is not enough free space for the update.")]
    NoSpace,
    #[error("Marslight could not save the update in {folder}: {reason}")]
    NotSaved { folder: String, reason: String },
    /// This copy only tells about new versions. The text says why.
    #[error("{0}")]
    CannotUpdate(String),
    #[error("Another copy of Marslight is updating at the moment.")]
    Busy,
    #[error("Another copy of Marslight is open. Close it first.")]
    OtherCopyOpen,
    #[error("Marslight {0} does not start on this computer, so you keep the version you have.")]
    DoesNotStart(Version),
    #[error("Marslight was moved or deleted while it was open. Start it again, then update.")]
    Moved,
    #[error("Marslight is up to date.")]
    NothingToInstall,
    #[error("The setup program could not be started: {0}")]
    SetupNotStarted(String),
    #[error("{reason} To install the update yourself, run: {command}")]
    ByHand {
        reason: &'static str,
        command: String,
    },
    #[error("The system could not install the package: {0}")]
    PackageManager(String),
    #[error("The update was cancelled.")]
    Cancelled,
}

impl UpdateError {
    /// The user wanted it that way, or a stream did, so there is nothing to
    /// report.
    pub fn is_cancelled(&self) -> bool {
        *self == Self::Cancelled
    }

    /// It can work in an hour. A package that arrived damaged or could not be
    /// kept can too, but fetching it again and again would waste a lot of data.
    pub(super) fn may_pass(&self) -> bool {
        matches!(
            self,
            Self::Unreachable
                | Self::Untrusted
                | Self::NotFound
                | Self::Server(_)
                | Self::Interrupted
        )
    }

    pub(super) fn saving(file: &Path, error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::NoSpace,
            _ => Self::NotSaved {
                folder: file.parent().unwrap_or(file).display().to_string(),
                reason: error.to_string(),
            },
        }
    }
}
