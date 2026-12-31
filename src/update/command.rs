//! `marslight update`, and the hidden command that runs as root.

use std::{
    io::{IsTerminal, Write},
    path::Path,
};

use super::{Cancel, Next, Release, UpdateError, Updater, Version, download_page, release_page};

/// Look for a new version and, unless `only_check`, install it. The preference
/// for automatic updates does not matter here.
pub(crate) fn run(only_check: bool) -> Result<(), String> {
    let updater = Updater::new().ok_or_else(|| {
        format!(
            "This copy of Marslight does not come from a package, so it cannot update itself. New versions are at {}",
            download_page()
        )
    })?;
    let cancel = Cancel::default();
    let release = updater.check(&cancel).map_err(|error| error.to_string())?;
    let current = updater.current();
    let Some(Release { version, size, .. }) = release else {
        println!("Marslight {current} is up to date.");
        return Ok(());
    };
    println!("Marslight {version} is available. This is {current}.");
    println!("What's new: {}", release_page(version));
    if only_check {
        return Ok(());
    }
    if let Some(obstacle) = updater.obstacle() {
        return Err(format!("{obstacle} Get it from {}", download_page()));
    }
    // The size is missing if there is no package. The error says so then.
    let next =
        download(&updater, size.unwrap_or_default(), &cancel).map_err(|error| error.to_string())?;
    match next {
        Next::Restart => println!("{}", installed(version)),
        Next::Install => {
            updater.install().map_err(|error| error.to_string())?;
            println!("{}", installed(version));
        }
        #[cfg(windows)]
        Next::Close => {
            updater
                .start_setup(false)
                .map_err(|error| error.to_string())?;
            println!("Marslight {version} is being installed. This takes a few seconds.");
        }
        #[cfg(not(windows))]
        Next::Close => {}
    }
    Ok(())
}

fn installed(version: Version) -> String {
    format!("Marslight {version} is installed. If Marslight is open, start it again.")
}

/// Says nothing if the package is here already.
fn download(updater: &Updater, size: u64, cancel: &Cancel) -> Result<Next, UpdateError> {
    let mut output = std::io::stdout();
    // Only a terminal can write over a line. A file would collect them all.
    let terminal = output.is_terminal();
    let mut began = false;
    let next = updater.prepare(
        &mut |percent| {
            if !began {
                began = true;
                println!("Downloading {}", megabytes(size));
            }
            if terminal {
                let _ = write!(output, "\r{percent:3} %");
                let _ = output.flush();
            }
        },
        cancel,
    );
    if began && terminal {
        println!();
    }
    next
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

/// Install the package in `folder` as root. See `deb.rs` for whom it trusts.
#[cfg(target_os = "linux")]
pub(crate) fn install_update(folder: &Path) -> Result<(), String> {
    use super::deb::Root;
    let kind = option_env!("MARSLIGHT_PACKAGE").filter(|kind| kind.starts_with("deb-"));
    let current = env!("CARGO_PKG_VERSION").parse().ok();
    let (Some(kind), Some(current)) = (kind, current) else {
        return Err(NOT_HERE.into());
    };
    let version = Root::new(kind, current)
        .install(folder)
        .map_err(|error| error.to_string())?;
    println!("Marslight {version} is installed.");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn install_update(_folder: &Path) -> Result<(), String> {
    Err(NOT_HERE.into())
}

/// tests/steam-deck.sh looks for this text.
const NOT_HERE: &str = "This copy of Marslight was not installed by a package manager.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_rounded_up_to_whole_megabytes() {
        for (bytes, text) in [(1, "1 MB"), (24_000_000, "24 MB"), (24_000_001, "25 MB")] {
            assert_eq!(megabytes(bytes), text);
        }
    }
}
