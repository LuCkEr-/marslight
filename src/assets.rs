//! The icons and the logo, which are part of the binary.

use gpui::{AssetSource, Image, ImageFormat, SharedString};
use std::{borrow::Cow, sync::Arc};

pub struct Assets;

pub fn logo() -> Arc<Image> {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!(concat!(env!("OUT_DIR"), "/marslight.png")).to_vec(),
    ))
}

macro_rules! embedded_icons {
    ($($name:literal),+ $(,)?) => {
        &[$((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")) as &[u8])),+]
    };
}

const ICONS: &[(&str, &[u8])] = embedded_icons!(
    "arrow-left",
    "arrow-right",
    "check",
    "chevron-down",
    "chevron-right",
    "chevron-up",
    "chevrons-up-down",
    "circle-check",
    "circle-x",
    "close",
    "copy",
    "ellipsis",
    "info",
    "loader-circle",
    "loader",
    "plus",
    "settings",
    "search",
    "triangle-alert",
    "inbox",
    "maximize",
    "minimize",
    "refresh",
    "monitor",
    "play",
    "grid",
    "list",
    "power",
    "link",
    "signal",
    "spatial-audio",
    "volume",
    "volume-2",
    "volume-selected",
    "volume-x"
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::IconName;

    #[test]
    fn navigation_and_dropdown_icons_are_bundled() {
        for name in [
            IconName::Settings,
            IconName::Plus,
            IconName::ChevronDown,
            IconName::ArrowLeft,
            IconName::ArrowRight,
            IconName::Check,
        ] {
            let bytes = Assets.load(&name.path()).unwrap().expect("embedded icon");
            assert!(std::str::from_utf8(&bytes).unwrap().contains("<svg"));
        }
        assert!(Assets.load("icons/refresh.svg").unwrap().is_some());
        assert!(Assets.load("icons/spatial-audio.svg").unwrap().is_some());
        assert!(Assets.load("not-an-asset").unwrap().is_none());
    }
}
