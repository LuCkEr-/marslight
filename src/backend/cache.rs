//! App lists and covers from earlier visits. They fill the library at once,
//! and keep it readable while the computer is off.
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{MoonlightApp, MoonlightHttpClient};
use crate::config::write_private_file;

const MAX_COVER_BYTES: usize = 4 * 1024 * 1024;
const MAX_HOST_BYTES: u64 = 256 * 1024 * 1024;

/// The cached library of one computer. Every failure reads as a miss, because
/// the host itself remains the source of truth.
#[derive(Debug, Clone)]
pub struct LibraryCache {
    directory: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct AppList {
    apps: Vec<MoonlightApp>,
}

impl LibraryCache {
    /// `identity` is the host's UUID, or its address if it has none. The host
    /// chooses that text, so it never becomes part of a path.
    ///
    /// Without a root nothing is kept.
    pub(crate) fn new(root: Option<&Path>, identity: &str) -> Self {
        let digest = Sha256::digest(identity.to_ascii_lowercase());
        let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            directory: root.map(|root| root.join(name)),
        }
    }

    pub fn apps(&self) -> Option<Vec<MoonlightApp>> {
        let contents = fs::read_to_string(self.app_list()?).ok()?;
        toml::from_str::<AppList>(&contents)
            .ok()
            .map(|list| list.apps)
    }

    /// Save the current app list and drop covers that no longer belong to it.
    pub fn save_apps(&self, apps: &[MoonlightApp]) -> io::Result<()> {
        let Some(path) = self.app_list() else {
            return Ok(());
        };
        if self.apps().as_deref() != Some(apps) {
            let list = AppList {
                apps: apps.to_vec(),
            };
            let contents = toml::to_string(&list).map_err(io::Error::other)?;
            write_private_file(&path, contents.as_bytes())?;
        }
        self.prune(apps, MAX_HOST_BYTES)
    }

    pub fn cover(&self, app_id: u32) -> Option<Vec<u8>> {
        fs::read(self.cover_path(app_id)?)
            .ok()
            .filter(|bytes| !bytes.is_empty())
    }

    /// Ask the computer for a cover unless the saved one is younger than
    /// `max_age`. Returns the image only if it is not the saved one.
    pub fn refresh_cover(
        &self,
        client: &MoonlightHttpClient,
        app_id: u32,
        max_age: Duration,
    ) -> Option<Vec<u8>> {
        if self.is_fresh(app_id, max_age) {
            return None;
        }
        let cover = client.app_asset(app_id).ok()?;
        let changed = self.cover(app_id).as_ref() != Some(&cover);
        // Writing an unchanged cover again marks it as recent.
        let _ = self.save_cover(app_id, &cover);
        changed.then_some(cover)
    }

    fn is_fresh(&self, app_id: u32, max_age: Duration) -> bool {
        self.cover_path(app_id).is_some_and(|path| {
            fs::metadata(path)
                .and_then(|file| file.modified())
                .is_ok_and(|saved| saved.elapsed().is_ok_and(|age| age < max_age))
        })
    }

    fn save_cover(&self, app_id: u32, bytes: &[u8]) -> io::Result<()> {
        // Forgetting a computer removes its app list. A request that was
        // still running must not bring the folder back.
        let kept = self.app_list().is_some_and(|list| list.exists());
        match self.cover_path(app_id) {
            Some(path) if kept && bytes.len() <= MAX_COVER_BYTES => {
                write_private_file(&path, bytes)
            }
            _ => Ok(()),
        }
    }

    /// Drop a saved cover that turned out to be damaged.
    pub fn remove_cover(&self, app_id: u32) {
        if let Some(path) = self.cover_path(app_id) {
            let _ = fs::remove_file(path);
        }
    }

    pub(crate) fn remove(&self) {
        if let Some(directory) = &self.directory {
            let _ = fs::remove_dir_all(directory);
        }
    }

    fn app_list(&self) -> Option<PathBuf> {
        Some(self.directory.as_ref()?.join("apps.toml"))
    }

    fn cover_path(&self, app_id: u32) -> Option<PathBuf> {
        Some(self.directory.as_ref()?.join(format!("{app_id}.png")))
    }

    fn prune(&self, apps: &[MoonlightApp], limit: u64) -> io::Result<()> {
        let Some(directory) = &self.directory else {
            return Ok(());
        };
        let mut total = 0;
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "png") {
                continue;
            }
            let listed = path
                .file_stem()
                .and_then(|name| name.to_str()?.parse::<u32>().ok())
                .is_some_and(|id| apps.iter().any(|app| app.id == id));
            total += fs::metadata(&path).map_or(0, |file| file.len());
            if !listed || total > limit {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps(ids: &[u32]) -> Vec<MoonlightApp> {
        ids.iter()
            .map(|id| MoonlightApp {
                id: *id,
                name: format!("App \"{id}\""),
                hdr_supported: true,
                is_app_collector_game: false,
                hidden: false,
                direct_launch: false,
            })
            .collect()
    }

    #[test]
    fn a_library_is_remembered_for_its_own_computer_only() {
        let root = tempfile::tempdir().unwrap();
        let cache = LibraryCache::new(Some(root.path()), "HOST-ID");
        assert!(cache.apps().is_none());
        assert!(cache.cover(7).is_none());
        cache.save_apps(&apps(&[7, 9])).unwrap();
        cache.save_cover(7, b"cover").unwrap();

        let reopened = LibraryCache::new(Some(root.path()), "host-id");
        assert_eq!(reopened.apps(), Some(apps(&[7, 9])));
        assert_eq!(reopened.cover(7).as_deref(), Some(&b"cover"[..]));
        assert!(reopened.is_fresh(7, Duration::from_secs(60)));
        assert!(!reopened.is_fresh(7, Duration::ZERO));
        assert!(!reopened.is_fresh(9, Duration::from_secs(60)));
        let other = LibraryCache::new(Some(root.path()), "other-id");
        assert!(other.apps().is_none());
        assert!(other.cover(7).is_none());

        reopened.remove();
        assert!(cache.apps().is_none());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_damaged_app_list_is_a_miss() {
        let root = tempfile::tempdir().unwrap();
        let cache = LibraryCache::new(Some(root.path()), "host-id");
        cache.save_apps(&apps(&[7])).unwrap();
        fs::write(cache.app_list().unwrap(), "apps = [").unwrap();
        assert!(cache.apps().is_none());
    }

    #[test]
    fn covers_of_removed_apps_and_oversized_covers_take_no_space() {
        let root = tempfile::tempdir().unwrap();
        let cache = LibraryCache::new(Some(root.path()), "host-id");
        cache.save_apps(&apps(&[1, 2, 3])).unwrap();
        for id in 1..=3 {
            cache.save_cover(id, &[id as u8; 100]).unwrap();
        }
        cache.save_cover(1, &vec![0; MAX_COVER_BYTES + 1]).unwrap();
        assert_eq!(cache.cover(1), Some(vec![1; 100]));
        cache.save_apps(&apps(&[1, 3])).unwrap();
        assert!(cache.cover(1).is_some() && cache.cover(3).is_some());
        assert!(cache.cover(2).is_none());
        cache.prune(&apps(&[1, 3]), 150).unwrap();
        assert_eq!(
            [1, 3]
                .iter()
                .filter(|id| cache.cover(**id).is_some())
                .count(),
            1
        );
    }

    #[test]
    fn only_old_or_missing_covers_are_requested() {
        use crate::backend::test_host::{TestHost, client_identity};
        let host = TestHost::start(|_, _| "new cover".into());
        let client = MoonlightHttpClient::authenticated(
            host.address.clone(),
            Duration::from_secs(8),
            &host.certificate,
            &client_identity(),
        )
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        let cache = LibraryCache::new(Some(root.path()), "host-id");
        cache.save_apps(&apps(&[7, 8])).unwrap();
        cache.save_cover(7, b"old cover").unwrap();
        let day = Duration::from_secs(86_400);
        assert_eq!(cache.refresh_cover(&client, 7, day), None);
        assert!(host.take_requests().is_empty());

        let new = Some(b"new cover".to_vec());
        assert_eq!(cache.refresh_cover(&client, 8, day), new);
        assert_eq!(cache.refresh_cover(&client, 7, Duration::ZERO), new);
        assert_eq!(cache.cover(7), new);
        // The library keeps the picture it already shows.
        assert_eq!(cache.refresh_cover(&client, 7, Duration::ZERO), None);

        cache.remove();
        assert_eq!(cache.refresh_cover(&client, 7, day), new);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn without_a_folder_covers_still_load() {
        let cache = LibraryCache::new(None, "host-id");
        cache.save_apps(&apps(&[7])).unwrap();
        cache.save_cover(7, b"cover").unwrap();
        cache.remove_cover(7);
        cache.remove();
        assert!(cache.apps().is_none() && cache.cover(7).is_none());
    }

    #[test]
    fn a_hostile_uuid_cannot_choose_the_folder() {
        let root = tempfile::tempdir().unwrap();
        for identity in ["../../etc", "C:\\Windows", "a/b", ""] {
            let cache = LibraryCache::new(Some(root.path()), identity);
            let directory = cache.directory.unwrap();
            assert_eq!(directory.parent(), Some(root.path()));
            let name = directory.file_name().unwrap().to_str().unwrap();
            assert!(name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
}
