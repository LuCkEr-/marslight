//! Loading the profile, and the page shown when a file in it is unreadable.

use super::{Library, launch::Startup};
use crate::{
    elements::{button, muted, row, stack, title},
    page_scroll::PageScroll,
    theme::{BORDER, SURFACE, WARNING},
};
use gpui::{Context, Window, div, prelude::*, px, rgb};
use gpui_kit::{IconName, button::ButtonVariants};
use marslight::{
    backend::{FileIdentityStore, HostManager, IdentityStoreError},
    config::{AppConfig, ConfigError},
};
use std::{
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// Computers and preferences.
    Config,
    /// The certificate that paired computers recognize.
    Identity,
}

impl Part {
    fn consequence(self) -> &'static str {
        match self {
            Self::Config => {
                "Marslight will forget your computers and preferences. Pair each computer again to use it."
            }
            Self::Identity => {
                "Your computers and preferences stay, but each computer must be paired again."
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct StartupError {
    /// The unreadable file. Missing when there is no place to keep a profile.
    file: Option<(Part, PathBuf)>,
    detail: String,
    /// Said again after a failed retry, which would otherwise look like a
    /// button that does nothing.
    retried: bool,
    confirming: bool,
}

impl StartupError {
    /// Leave the question whether to start fresh without doing so.
    pub(super) fn keep(&mut self) {
        self.confirming = false;
    }

    fn new(file: Option<(Part, PathBuf)>, detail: String) -> Self {
        Self {
            file,
            detail,
            retried: false,
            confirming: false,
        }
    }

    fn summary(&self) -> String {
        match &self.file {
            Some((_, path)) => format!("Marslight could not read {}.", path.display()),
            None => "Marslight could not find a folder for your profile.".to_owned(),
        }
    }

    fn details(&self) -> String {
        format!(
            "Marslight {}\n{}\n{}",
            env!("CARGO_PKG_VERSION"),
            self.summary(),
            self.detail
        )
    }
}

/// Say where decoding stopped without quoting the file. A line from it could
/// hold a private key, and this text is meant to be shared.
fn decode_detail(error: &toml::de::Error) -> String {
    let text = error.to_string();
    let position = text.lines().next().unwrap_or("TOML parse error");
    format!("{position}: {}", error.message())
}

fn config_detail(error: &ConfigError) -> String {
    match error {
        ConfigError::Decode(error) => decode_detail(error),
        error => error.to_string(),
    }
}

fn identity_detail(error: &IdentityStoreError) -> String {
    match error {
        IdentityStoreError::Decode(error) => decode_detail(error),
        error => error.to_string(),
    }
}

/// Load the profile, or explain which file is at fault. Nothing is written, so
/// a file that cannot be read stays as it was.
pub(super) fn load(path: Option<PathBuf>) -> Result<HostManager, StartupError> {
    let Some(path) = path else {
        return Err(StartupError::new(
            None,
            "Set MARSLIGHT_CONFIG_DIR to a folder you can write to.".to_owned(),
        ));
    };
    let config = AppConfig::load_or_default(&path).map_err(|error| {
        StartupError::new(Some((Part::Config, path.clone())), config_detail(&error))
    })?;
    let mut manager = HostManager::new(config);
    let store = FileIdentityStore::new(path.with_file_name("identity.toml"));
    if let Some(mut identity) = store.load().map_err(|error| {
        StartupError::new(
            Some((Part::Identity, store.path().to_owned())),
            identity_detail(&error),
        )
    })? {
        identity.ensure_unique_id();
        manager.set_identity(identity);
    }
    Ok(manager)
}

/// Rename an unreadable file so a new one can take its place. The old contents
/// may be the only copy of a pairing, so nothing is deleted or replaced.
fn set_aside(path: &Path) -> io::Result<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs());
    let mut backup = path.as_os_str().to_owned();
    backup.push(format!(".bak-{seconds}"));
    let mut target = PathBuf::from(&backup);
    // Renaming replaces an existing file on Unix.
    for copy in 2.. {
        if !target.try_exists()? {
            break;
        }
        let mut next = backup.clone();
        next.push(format!("-{copy}"));
        target = next.into();
    }
    std::fs::rename(path, &target)?;
    Ok(target)
}

impl Library {
    /// `new` returns early without a profile, so a retry builds a new view
    /// instead of patching this one. A task does it because X11 windows accept
    /// no new event handlers while they deliver a click or a key.
    fn reopen(window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |_, cx| {
            let _ = cx.update(|window, cx| {
                window.replace_root(cx, |window, cx| {
                    let view = cx.new(|cx| {
                        let mut library = Self::new(window, cx);
                        if let Some(error) = &mut library.startup_error {
                            error.retried = true;
                        }
                        library.open_startup(Startup::Library, window, cx);
                        library
                    });
                    gpui_kit::Root::new(view.into(), window, cx)
                });
            });
        })
        .detach();
    }

    fn start_fresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(error) = &mut self.startup_error else {
            return;
        };
        error.confirming = false;
        let Some((_, path)) = &error.file else {
            return;
        };
        match set_aside(path) {
            Ok(_) => Self::reopen(window, cx),
            Err(cause) => {
                error.detail = format!("The file could not be renamed. {cause}");
                cx.notify();
            }
        }
    }

    pub(super) fn startup_page(
        &self,
        error: &StartupError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focus = PageScroll::keyed("startup-page", window, cx);
        let mut page = stack()
            .size_full()
            .justify_center()
            .items_start()
            .mx_auto()
            .max_w(px(720.))
            .p_8()
            .gap_4()
            .child(title("Your profile could not be loaded"))
            .child(div().w_full().child(error.summary()))
            .child(
                muted(error.detail.clone())
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER)),
            );
        if error.retried {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(rgb(WARNING))
                    .child("The file still cannot be read."),
            );
        }
        if let Some((part, _)) = error.file.as_ref().filter(|_| error.confirming) {
            let question = Self::fresh_question(page, *part, cx);
            return focus.ask("startup-focus", question, window, cx);
        }
        page.when(error.file.is_some(), |page| {
            page.child(muted(
                "Nothing has been changed. Repair the file and try again, or start fresh and keep this one as a backup.",
            ))
        })
        .child(Self::startup_actions(error, &focus, window, cx))
    }

    /// Asks before a file of the profile is set aside.
    fn fresh_question(page: gpui::Div, part: Part, cx: &mut Context<Self>) -> gpui::Div {
        let cancel = button("keep-profile")
            .outline()
            .label("Cancel")
            .on_click(cx.listener(|library, _, _, cx| {
                if let Some(error) = &mut library.startup_error {
                    error.keep();
                }
                cx.notify();
            }));
        let confirm = button("confirm-fresh")
            .danger()
            .label("Start fresh")
            .on_click(cx.listener(|library, _, window, cx| library.start_fresh(window, cx)));
        page.child(div().w_full().child(part.consequence()))
            .child(muted(
                "The current file is renamed and stays in the same folder.",
            ))
            .child(row().gap_3().child(cancel).child(confirm))
    }

    fn startup_actions(
        error: &StartupError,
        focus: &PageScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let details = error.details();
        let retry = button("retry-profile")
            .primary()
            .label("Try again")
            .on_click(cx.listener(|_, _, window, cx| Self::reopen(window, cx)));
        let folder = error.file.as_ref().map(|(_, path)| {
            let path = path.clone();
            button("open-profile")
                .outline()
                .label("Open folder")
                .on_click(move |_, _, cx| cx.reveal_path(&path))
        });
        let copy = button("copy-startup-error")
            .outline()
            .icon(IconName::Copy)
            .label("Copy details")
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(details.clone()));
            });
        let actions = row()
            .gap_3()
            .flex_wrap()
            .child(retry)
            .children(folder)
            .child(copy);
        if error.file.is_none() {
            return actions;
        }
        let fresh = button("start-fresh")
            .ghost()
            .label("Start fresh…")
            .on_click(cx.listener(|library, _, _, cx| {
                if let Some(error) = &mut library.startup_error {
                    error.confirming = true;
                }
                cx.notify();
            }));
        actions.child(focus.reveal("reveal-start-fresh", fresh, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const DAMAGED: &str = "[stream]\nwidth = \"wide\"\nserver_cert = \"private\n";

    fn profile() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        (directory, path)
    }

    fn part(result: Result<HostManager, StartupError>) -> Option<Part> {
        result.err()?.file.map(|(part, _)| part)
    }

    #[test]
    fn a_repaired_file_loads_on_the_next_try() {
        let (_directory, path) = profile();
        fs::write(&path, DAMAGED).unwrap();
        assert_eq!(part(load(Some(path.clone()))), Some(Part::Config));
        AppConfig {
            last_host: Some("studio.local".to_owned()),
            ..Default::default()
        }
        .save(&path)
        .unwrap();
        let manager = load(Some(path)).expect("the repaired profile loads");
        assert_eq!(manager.config().last_host.as_deref(), Some("studio.local"));
    }

    #[test]
    fn starting_fresh_keeps_every_byte_of_the_old_file() {
        for name in ["config.toml", "identity.toml"] {
            let (directory, path) = profile();
            let damaged = directory.path().join(name);
            fs::write(&damaged, DAMAGED).unwrap();
            assert!(load(Some(path.clone())).is_err());
            assert_eq!(fs::read_to_string(&damaged).unwrap(), DAMAGED);

            let backup = set_aside(&damaged).unwrap();
            assert_eq!(fs::read_to_string(&backup).unwrap(), DAMAGED);
            assert!(!damaged.exists());
            assert!(load(Some(path)).is_ok());
        }
    }

    #[test]
    fn a_second_backup_never_replaces_the_first() {
        let (_directory, path) = profile();
        let mut backups = Vec::new();
        for contents in ["first", "second", "third"] {
            fs::write(&path, contents).unwrap();
            backups.push((set_aside(&path).unwrap(), contents));
        }
        for (backup, contents) in backups {
            assert_eq!(fs::read_to_string(backup).unwrap(), contents);
        }
    }

    #[test]
    fn details_name_the_file_and_line_but_never_quote_the_contents() {
        let (directory, path) = profile();
        let identity = directory.path().join("identity.toml");
        fs::write(&identity, "unique_id = \"a\"\nprivate_key_pem = \"SECRET\n").unwrap();
        let error = load(Some(path)).err().unwrap();
        let details = error.details();
        assert!(details.contains("identity.toml"), "{details}");
        assert!(details.contains("line 2"), "{details}");
        assert!(!details.contains("SECRET"), "{details}");
    }

    #[test]
    fn a_missing_profile_is_a_first_run_and_a_missing_folder_is_not() {
        let (_directory, path) = profile();
        assert!(load(Some(path.clone())).is_ok());
        assert!(!path.exists());
        let error = load(None).err().unwrap();
        assert!(error.file.is_none());
        assert!(error.details().contains("MARSLIGHT_CONFIG_DIR"));
    }
}
