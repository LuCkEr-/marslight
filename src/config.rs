use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};

use crate::discovery::{HostPlatform, canonical_endpoint, usable_mac};
use crate::protocol::{RENAMED, StreamSettings, default_bitrate_mbps_for_profile};

/// Copy only the fields that differ between two versions of a record. Naming
/// every field makes a new one fail to compile until it is merged as well.
macro_rules! adopt_changes {
    ($target:expr, $before:expr, $after:expr, $record:ident { $($field:ident),+ $(,)? }) => {
        let $record { $($field),+ } = $target;
        $(
            if $before.$field != $after.$field {
                $field.clone_from(&$after.$field);
            }
        )+
    };
}

/// A host entry that survives application restarts.
///
/// Runtime availability and latency are intentionally kept out of this type.
/// Those values are discovered each time a host is probed, while the identity
/// and pairing material can be reused between launches.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostRecord {
    /// A user-facing name learned from `/serverinfo` or entered manually.
    #[serde(default)]
    pub name: String,
    /// Hostname or address accepted by [`crate::backend::HostAddress`].
    #[serde(default)]
    pub address: String,
    /// Other endpoints previously observed with this same GameStream UUID.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternate_addresses: Vec<String>,
    /// HTTPS port advertised by `/serverinfo`, when it differs from the
    /// default derived from the HTTP port.
    #[serde(default)]
    pub https_port: Option<u16>,
    /// Stable GameStream UUID, when the host exposes one.
    #[serde(default)]
    pub uuid: Option<String>,
    /// Operating system reported by the host when available.
    #[serde(default)]
    pub platform: HostPlatform,
    #[serde(default)]
    pub sunshine: bool,
    #[serde(default)]
    pub nvidia_server_software: bool,
    /// Whether this client has completed pairing with the host.
    #[serde(default)]
    pub paired: bool,
    /// The host certificate saved during pairing, encoded as PEM or base64.
    #[serde(default)]
    pub server_cert: Option<String>,
    /// MAC address used for Wake-on-LAN, when it is available.
    #[serde(default)]
    pub mac_address: Option<String>,
    /// Loudness of streams from this host in percent. Unset means 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<u8>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HostCertificateError {
    #[error("invalid base64 server certificate: {0}")]
    Base64(String),
    #[error("invalid PEM server certificate: {0}")]
    Pem(String),
    #[error("server certificate is empty")]
    Empty,
}

impl HostRecord {
    pub fn new(name: impl Into<String>, address: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            address: address.into(),
            ..Self::default()
        }
    }

    pub fn identity(&self) -> &str {
        self.uuid.as_deref().unwrap_or(&self.address)
    }

    pub(crate) fn add_alternate(&mut self, address: &str) {
        let endpoint = canonical_endpoint(address);
        if !endpoint.is_empty()
            && endpoint != self.address
            && !self.alternate_addresses.contains(&endpoint)
        {
            self.alternate_addresses.push(endpoint);
        }
    }

    pub(crate) fn has_uuid(&self, uuid: &str) -> bool {
        self.uuid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(uuid))
    }

    fn is_same_host(&self, other: &Self) -> bool {
        match other.uuid.as_deref() {
            Some(uuid) if self.uuid.is_some() => self.has_uuid(uuid),
            _ => self.identity() == other.identity(),
        }
    }

    fn adopt_changes(&mut self, before: &Self, after: &Self) {
        adopt_changes!(
            self,
            before,
            after,
            HostRecord {
                name,
                address,
                alternate_addresses,
                https_port,
                uuid,
                platform,
                sunshine,
                nvidia_server_software,
                paired,
                server_cert,
                mac_address,
                volume,
            }
        );
    }

    /// Pairing leaves a certificate, and a computer that has answered left its
    /// ID, a port or a MAC address. A record that calls itself paired without
    /// any of them cannot be paired with anything.
    fn is_paired_with_nothing(&self) -> bool {
        self.paired
            && self.server_cert.is_none()
            && self.uuid.is_none()
            && self.https_port.is_none()
            && self.mac_address.is_none()
    }

    /// Store a paired host certificate in the portable config format.
    ///
    /// DER is encoded as base64 so the config remains valid TOML on both
    /// Windows and Linux. Existing PEM records are still accepted when
    /// reading through [`Self::server_certificate_der`].
    pub fn set_server_certificate_der(&mut self, certificate_der: &[u8]) {
        self.server_cert = Some(BASE64.encode(certificate_der));
    }

    pub fn server_certificate_der(&self) -> Result<Option<Vec<u8>>, HostCertificateError> {
        let Some(encoded) = self.server_cert.as_deref() else {
            return Ok(None);
        };
        if encoded.trim().is_empty() {
            return Err(HostCertificateError::Empty);
        }
        if encoded.contains("BEGIN") {
            return pem::parse(encoded)
                .map(|certificate| Some(certificate.into_contents()))
                .map_err(|error| HostCertificateError::Pem(error.to_string()));
        }
        let certificate = BASE64
            .decode(encoded)
            .map_err(|error| HostCertificateError::Base64(error.to_string()))?;
        if certificate.is_empty() {
            return Err(HostCertificateError::Empty);
        }
        Ok(Some(certificate))
    }
}

impl StreamSettings {
    /// Apply the difference between two versions of the preferences to these.
    pub fn adopt_changes(&mut self, before: &Self, after: &Self) {
        adopt_changes!(
            self,
            before,
            after,
            StreamSettings {
                width,
                height,
                fps,
                bitrate_mbps,
                packet_size,
                auto_adjust_bitrate,
                game_optimizations,
                hdr,
                enable_yuv444,
                codec,
                hardware_acceleration,
                audio,
                enable_gamepad,
                enable_keyboard,
                system_shortcuts,
                f11_fullscreen,
                play_audio_on_host,
                persist_gamepads,
                reverse_scroll,
                show_stats,
                absolute_mouse_mode,
                capture_in_fullscreen,
                swap_mouse_buttons,
                swap_face_buttons,
                gamepad_mouse,
                multi_controller,
                background_gamepad,
                separate_windows,
                sound_mix,
                exit_after_stream,
                quit_host_app,
                start_fullscreen,
                keep_awake,
            }
        );
        // An automatic bitrate belongs to one picture format. Two processes
        // that each changed a part of it calculated it for another one.
        let format = |s: &Self| (s.width, s.height, s.fps, s.enable_yuv444);
        if self.auto_adjust_bitrate
            && format(before) != format(after)
            && format(self) != format(after)
        {
            self.bitrate_mbps = default_bitrate_mbps_for_profile(
                self.width,
                self.height,
                self.fps,
                self.enable_yuv444,
            );
        }
    }
}

/// How much Marslight does about a new version of itself without being asked.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Updates {
    /// Download it, and install it if that needs no password.
    #[default]
    Automatic,
    /// Look for it and offer it.
    Notify,
    /// Not even look.
    Off,
}

/// A later version may know more choices. Losing one of them must not cost
/// someone who goes back to this version the whole profile.
fn updates<'de, D: serde::Deserializer<'de>>(profile: D) -> Result<Updates, D::Error> {
    Ok(toml::Value::deserialize(profile)?
        .try_into()
        .unwrap_or_default())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppConfig {
    #[serde(default)]
    pub last_host: Option<String>,
    #[serde(default, deserialize_with = "updates")]
    pub updates: Updates,
    /// Known hosts are retained between runs so users do not need to re-enter
    /// addresses or pair certificates every time the application starts.
    #[serde(default)]
    pub hosts: Vec<HostRecord>,
    #[serde(default)]
    pub stream: StreamSettings,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read configuration: {0}")]
    Read(#[from] std::io::Error),
    #[error("could not write configuration: {0}")]
    Write(std::io::Error),
    #[error("could not decode configuration: {0}")]
    Decode(#[from] toml::de::Error),
    #[error("could not encode configuration: {0}")]
    Encode(#[from] toml::ser::Error),
}

/// The `portable` directory beside the program.
enum Portable {
    Missing,
    Usable(PathBuf),
    /// It exists, but nothing can be saved there.
    Refused(PathBuf),
}

impl Portable {
    /// Decided once, so that one run never mixes two profiles when the
    /// directory appears, or when its drive is pulled out.
    fn get() -> &'static Self {
        static PORTABLE: OnceLock<Portable> = OnceLock::new();
        PORTABLE.get_or_init(|| {
            let program = env::current_exe().ok();
            let image = program.as_deref().and_then(appimage);
            let found = [image, program]
                .into_iter()
                .flatten()
                .map(|file| file.with_file_name("portable"))
                .find(|directory| directory.is_dir());
            match found {
                None => Self::Missing,
                Some(directory) if refuses_files(&directory) => Self::Refused(directory),
                Some(directory) => Self::Usable(directory),
            }
        })
    }
}

/// The AppImage that `program` runs from. The program itself is then in a
/// read-only mount with a new name each time. Programs started by another
/// AppImage inherit its variables, so they only count for what is inside.
pub(crate) fn appimage(program: &Path) -> Option<PathBuf> {
    let mount = fs::canonicalize(env::var_os("APPDIR")?).ok()?;
    let image = PathBuf::from(env::var_os("APPIMAGE")?);
    program.starts_with(mount).then_some(image)
}

/// Permissions do not tell whether a file can be made, so try it. A full or
/// failing drive is not a refusal: it must not send the pairings elsewhere.
pub(crate) fn refuses_files(directory: &Path) -> bool {
    let probe = directory.join(format!("{:016x}.tmp", rand::random::<u64>()));
    match fs::File::create_new(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(probe);
            false
        }
        Err(error) => matches!(
            error.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
        ),
    }
}

impl AppConfig {
    /// A folder that holds everything this client writes, if one was chosen.
    fn chosen_directory() -> Option<PathBuf> {
        if let Some(directory) = env::var_os("MARSLIGHT_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            return Some(PathBuf::from(directory));
        }
        match Portable::get() {
            Portable::Usable(directory) => Some(directory.clone()),
            Portable::Missing | Portable::Refused(_) => None,
        }
    }

    /// Someone made the `portable` directory on purpose, so they have to know
    /// when their computers and preferences are kept somewhere else.
    pub fn portable_warning() -> Option<String> {
        if Self::chosen_directory().is_some() {
            return None;
        }
        let Portable::Refused(portable) = Portable::get() else {
            return None;
        };
        let profile = Self::default_path()?;
        Some(format!(
            "Marslight cannot write to {} and uses your profile in {} instead.",
            portable.display(),
            profile.parent()?.display()
        ))
    }

    pub fn default_path() -> Option<PathBuf> {
        if let Some(directory) = Self::chosen_directory() {
            return Some(directory.join("config.toml"));
        }
        #[cfg(windows)]
        let root = env::var_os("APPDATA").map(PathBuf::from);
        #[cfg(not(windows))]
        let root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        root.map(|path| path.join("marslight").join("config.toml"))
    }

    /// Where app lists and covers are kept.
    pub(crate) fn cache_directory() -> Option<PathBuf> {
        match Self::chosen_directory() {
            Some(directory) => Some(directory.join("cache")),
            None => Self::local_directory("library"),
        }
    }

    /// Where a new version of Marslight waits until it is installed.
    pub(crate) fn update_directory() -> Option<PathBuf> {
        match Self::chosen_directory() {
            Some(directory) => Some(directory.join("cache").join("update")),
            None => Self::local_directory("update"),
        }
    }

    /// Where data that can be fetched again belongs. Unlike the profile it is
    /// neither roamed nor backed up.
    fn local_directory(name: &str) -> Option<PathBuf> {
        #[cfg(windows)]
        let root = env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(not(windows))]
        let root = env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
        root.map(|path| path.join("marslight").join(name))
    }

    /// Insert a host or replace the matching existing record.
    ///
    /// UUID is preferred as the identity because an address can change. For
    /// records without a UUID, the address is used instead.
    pub fn upsert_host(&mut self, mut host: HostRecord) {
        host.address = canonical_endpoint(&host.address);
        if let Some(index) = self.host_index(&host.address, host.uuid.as_deref()) {
            let old = &self.hosts[index];
            if old.address != host.address && self.last_host.as_deref() == Some(&old.address) {
                self.last_host = Some(host.address.clone());
            }
            self.hosts[index] = host.clone();
        } else {
            self.hosts.push(host.clone());
        }
        if host.address.is_empty() {
            return;
        }
        // A DHCP lease can move to a different machine. Keep any displaced
        // pairing by UUID without letting it authenticate the new occupant.
        self.hosts.retain_mut(|other| {
            if other.identity() == host.identity() {
                return true;
            }
            other
                .alternate_addresses
                .retain(|route| route != &host.address);
            if other.address == host.address {
                other.address = other.alternate_addresses.pop().unwrap_or_default();
                return !other.address.is_empty() || other.server_cert.is_some();
            }
            true
        });
    }

    pub fn host_by_address(&self, address: &str) -> Option<&HostRecord> {
        self.host_index(address, None)
            .map(|index| &self.hosts[index])
    }

    pub fn host_by_address_mut(&mut self, address: &str) -> Option<&mut HostRecord> {
        self.host_by_address_or_uuid_mut(address, None)
    }

    pub fn volume(&self, address: &str, uuid: Option<&str>) -> Option<u8> {
        self.host_index(address, uuid)
            .and_then(|index| self.hosts[index].volume)
    }

    /// Returns whether a stored host changed.
    pub fn set_volume(&mut self, address: &str, uuid: Option<&str>, percent: u8) -> bool {
        let volume = (percent < 100).then_some(percent);
        self.host_by_address_or_uuid_mut(address, uuid)
            .is_some_and(|host| std::mem::replace(&mut host.volume, volume) != volume)
    }

    pub fn host_by_address_or_uuid_mut(
        &mut self,
        address: &str,
        uuid: Option<&str>,
    ) -> Option<&mut HostRecord> {
        self.host_index(address, uuid)
            .map(|index| &mut self.hosts[index])
    }

    fn host_index(&self, address: &str, uuid: Option<&str>) -> Option<usize> {
        if let Some(uuid) = uuid
            && let Some(index) = self.hosts.iter().position(|host| host.has_uuid(uuid))
        {
            return Some(index);
        }
        let endpoint = canonical_endpoint(address);
        if endpoint.is_empty() {
            return None;
        }
        let primary = self.hosts.iter().position(|host| {
            (uuid.is_none() || host.uuid.is_none()) && canonical_endpoint(&host.address) == endpoint
        });
        if primary.is_some() || uuid.is_some() {
            return primary;
        }
        self.hosts
            .iter()
            .position(|host| host.alternate_addresses.contains(&endpoint))
    }

    /// Find a computer by its selected endpoint only. An alternate address is
    /// a hint about where the computer once was, not proof that it is there.
    pub(crate) fn host_by_primary_address(&self, address: &str) -> Option<&HostRecord> {
        let endpoint = canonical_endpoint(address);
        self.hosts
            .iter()
            .find(|host| !endpoint.is_empty() && canonical_endpoint(&host.address) == endpoint)
    }

    /// Drop an old route of every other computer once this one answers there.
    pub(crate) fn release_alternate(&mut self, address: &str, owner: &str) {
        for other in self
            .hosts
            .iter_mut()
            .filter(|host| host.identity() != owner)
        {
            other.alternate_addresses.retain(|route| route != address);
        }
    }

    #[cfg(test)]
    pub fn host(&self, identity: &str) -> Option<&HostRecord> {
        self.hosts.iter().find(|host| host.identity() == identity)
    }

    pub fn remove_host(&mut self, identity: &str) -> Option<HostRecord> {
        let index = self
            .hosts
            .iter()
            .position(|host| host.identity() == identity)?;
        let removed = self.hosts.remove(index);
        if self.last_host.as_deref() == Some(&removed.address) {
            self.last_host = None;
        }
        Some(removed)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let mut config = Self::decode(&fs::read_to_string(path)?)?;
        config.normalize_hosts();
        Ok(config)
    }

    /// Someone who edits an older profile can add a setting under its current
    /// name while the earlier one is still there. Then the current one counts.
    fn decode(contents: &str) -> Result<Self, toml::de::Error> {
        let mut profile: toml::Table = toml::from_str(contents)?;
        if let Some(stream) = profile.get_mut("stream").and_then(|s| s.as_table_mut()) {
            let written = stream.len();
            for (earlier, current) in RENAMED {
                if stream.contains_key(current) {
                    stream.remove(earlier);
                }
            }
            if stream.len() < written {
                return profile.try_into();
            }
        }
        // Straight from the text, an error names the line it is in.
        toml::from_str(contents)
    }

    /// Load a profile or initialize a first run in memory. An existing file
    /// that cannot be read or decoded must never be replaced with defaults.
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        match Self::load(path) {
            Err(ConfigError::Read(error)) if error.kind() == io::ErrorKind::NotFound => {
                Ok(Self::default())
            }
            result => result,
        }
    }

    /// Change the saved profile without undoing what another process saved
    /// since this one read it. `change` sees the profile as it is on disk.
    /// Returns the saved result. Never hold this across a network request.
    pub fn update(
        path: impl AsRef<Path>,
        change: impl FnOnce(&mut Self),
    ) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let _lock = lock_profile(path).map_err(ConfigError::Write)?;
        let mut config = Self::load_or_default(path)?;
        let before = config.clone();
        change(&mut config);
        if config != before {
            config.save(path)?;
        }
        Ok(config)
    }

    /// Apply the difference between two versions of a profile to this one.
    pub fn merge_changes(&mut self, before: &Self, after: &Self) {
        for removed in &before.hosts {
            if !after.hosts.iter().any(|host| host.is_same_host(removed)) {
                self.hosts.retain(|host| !host.is_same_host(removed));
            }
        }
        for host in &after.hosts {
            let previous = before.hosts.iter().find(|old| old.is_same_host(host));
            if previous == Some(host) {
                continue;
            }
            let mut record = match self.hosts.iter().find(|saved| saved.is_same_host(host)) {
                Some(saved) => saved.clone(),
                // Someone forgot this computer in the meantime. Only a new
                // pairing is a reason to bring it back.
                None if previous.is_some_and(|old| old.server_cert == host.server_cert) => continue,
                None => HostRecord::default(),
            };
            record.adopt_changes(previous.unwrap_or(&HostRecord::default()), host);
            self.upsert_host(record);
        }
        if before.last_host != after.last_host {
            self.last_host.clone_from(&after.last_host);
        }
        if before.updates != after.updates {
            self.updates = after.updates;
        }
        self.stream.adopt_changes(&before.stream, &after.stream);
    }

    fn normalize_hosts(&mut self) {
        self.last_host = self.last_host.as_deref().map(canonical_endpoint);
        let preferred = self.last_host.clone();
        for mut host in std::mem::take(&mut self.hosts) {
            if host.is_paired_with_nothing() {
                continue;
            }
            host.mac_address = host.mac_address.filter(|mac| usable_mac(mac));
            host.address = canonical_endpoint(&host.address);
            if let Some(index) = self.host_index(&host.address, host.uuid.as_deref()) {
                let existing = &mut self.hosts[index];
                // Prefer a saved pairing, then the last selected endpoint.
                if (
                    host.server_cert.is_some(),
                    preferred.as_ref() == Some(&host.address),
                ) > (
                    existing.server_cert.is_some(),
                    preferred.as_ref() == Some(&existing.address),
                ) {
                    std::mem::swap(existing, &mut host);
                }
                existing.uuid = existing.uuid.take().or(host.uuid);
                existing.mac_address = existing.mac_address.take().or(host.mac_address);
                existing.add_alternate(&host.address);
                for alias in host.alternate_addresses {
                    existing.add_alternate(&alias);
                }
                if preferred.as_ref() == Some(&host.address) {
                    self.last_host = Some(existing.address.clone());
                }
            } else {
                self.upsert_host(host);
            }
        }
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        write_private_file(path.as_ref(), toml::to_string_pretty(self)?.as_bytes())
            .map_err(ConfigError::Write)
    }
}

/// Saving replaces the profile by renaming, so the lock needs its own file.
pub(crate) fn lock_profile(path: &Path) -> io::Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path.with_extension("lock"))?;
    wait_for_lock(|| file.lock());
    Ok(file)
}

/// Some network folders have no locks and say so with all kinds of errors.
/// Saving still beats losing the change, and the write itself stays atomic.
fn wait_for_lock(lock: impl Fn() -> io::Result<()>) {
    while lock().is_err_and(|error| error.kind() == io::ErrorKind::Interrupted) {}
}

/// Publish only a complete file. Config and client keys live in the same
/// directory and need the same protection against a failed or partial write.
pub(crate) fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let staging = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staging)?;
    let write = file.write_all(contents).and_then(|_| file.sync_all());
    drop(file);
    let result = write.and_then(|_| fs::rename(&staging, path));
    if result.is_err() {
        let _ = fs::remove_file(staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SoundMix;

    #[test]
    fn startup_defaults_only_when_the_profile_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        assert_eq!(
            AppConfig::load_or_default(&path).unwrap(),
            AppConfig::default()
        );
        assert!(!path.exists());

        fs::write(&path, "[invalid").unwrap();
        assert!(matches!(
            AppConfig::load_or_default(&path),
            Err(ConfigError::Decode(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "[invalid");

        fs::write(&path, [0xff]).unwrap();
        assert!(
            matches!(AppConfig::load_or_default(&path), Err(ConfigError::Read(error))
            if error.kind() == io::ErrorKind::InvalidData)
        );
        assert_eq!(fs::read(&path).unwrap(), [0xff]);
        assert!(matches!(
            AppConfig::load_or_default(directory.path()),
            Err(ConfigError::Read(_))
        ));
    }

    #[test]
    fn startup_loads_and_normalizes_the_existing_profile() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let contents = "last_host = 'Studio.local:47989'\n[[hosts]]\nname = 'Studio'\naddress = 'Studio.local:47989'";
        fs::write(&path, contents).unwrap();
        let config = AppConfig::load_or_default(&path).unwrap();
        assert_eq!(config.last_host.as_deref(), Some("studio.local"));
        assert_eq!(config.hosts[0].address, "studio.local");
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
    }

    #[test]
    fn simultaneous_starts_see_only_complete_saved_profiles() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut first = AppConfig::default();
        first.upsert_host(HostRecord::new("Studio", "studio.local"));
        let mut second = first.clone();
        second.upsert_host(HostRecord::new("Spare", "spare.local"));
        first.save(&path).unwrap();
        let ready = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    ready.wait();
                    for _ in 0..16 {
                        let config = AppConfig::load_or_default(&path).unwrap();
                        assert!(config == first || config == second);
                    }
                });
            }
            ready.wait();
            for next in [&second, &first, &second] {
                next.save(&path).unwrap();
            }
        });
        assert_eq!(AppConfig::load_or_default(&path).unwrap(), second);
    }

    #[test]
    fn changes_from_two_processes_survive_each_other() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profile/config.toml");
        let mut shared = AppConfig::default();
        for (uuid, address) in [("one", "192.168.1.1"), ("two", "192.168.1.2")] {
            let mut host = HostRecord::new(uuid, address);
            host.uuid = Some(uuid.into());
            shared.upsert_host(host);
        }
        shared.save(&path).unwrap();

        // Both start from the same snapshot. One pairs a computer and forgets
        // another, and the other one changes a preference and renames both.
        let mut first = shared.clone();
        first.hosts[0].paired = true;
        first.hosts[0].set_server_certificate_der(&[1, 2]);
        first.remove_host("two").unwrap();
        let mut second = shared.clone();
        second.stream.fps = 90;
        second.hosts[0].name = "Studio".into();
        second.hosts[0].volume = Some(40);
        second.hosts[1].name = "Spare".into();
        AppConfig::update(&path, |saved| saved.merge_changes(&shared, &first)).unwrap();
        let merged =
            AppConfig::update(&path, |saved| saved.merge_changes(&shared, &second)).unwrap();

        assert_eq!(merged, AppConfig::load(&path).unwrap());
        assert_eq!(merged.stream.fps, 90);
        assert_eq!(merged.hosts.len(), 1, "a forgotten computer came back");
        assert_eq!(merged.hosts[0].name, "Studio");
        assert_eq!(merged.hosts[0].volume, Some(40));
        assert!(merged.hosts[0].paired);
        assert_eq!(
            merged.hosts[0].server_certificate_der().unwrap(),
            Some(vec![1, 2])
        );
    }

    #[test]
    fn preferences_changed_by_two_processes_are_combined() {
        let shared = AppConfig::default();
        let change = |change: fn(&mut StreamSettings)| {
            let mut config = shared.clone();
            change(&mut config.stream);
            config
        };
        let first = change(|stream| {
            stream.fps = 144;
            stream.bitrate_mbps = 31;
        });
        let mut saved = first.clone();
        let second = change(|stream| stream.exit_after_stream = true);
        saved.merge_changes(&shared, &second);
        assert!(saved.stream.exit_after_stream);
        assert_eq!((saved.stream.fps, saved.stream.bitrate_mbps), (144, 31));

        // Neither process knew the format that results from both changes.
        let third = change(|stream| {
            (stream.width, stream.height) = (3840, 2160);
            stream.bitrate_mbps = 80;
        });
        saved.merge_changes(&shared, &third);
        assert_eq!((saved.stream.width, saved.stream.fps), (3840, 144));
        let expected = default_bitrate_mbps_for_profile(3840, 2160, 144, false);
        assert_eq!(saved.stream.bitrate_mbps, expected);
    }

    #[test]
    fn the_choice_about_updates_is_kept_and_an_unknown_one_costs_nothing_else() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        for (written, expected) in [
            ("", Updates::Automatic),
            ("updates = \"automatic\"", Updates::Automatic),
            ("updates = \"notify\"", Updates::Notify),
            ("updates = \"off\"", Updates::Off),
            ("updates = \"weekly\"", Updates::Automatic),
            ("updates = \"Off\"", Updates::Automatic),
            ("updates = 3", Updates::Automatic),
            ("updates = { every = \"week\" }", Updates::Automatic),
        ] {
            let host = "[[hosts]]\nname = 'Tower'\naddress = 'tower.local'\n";
            fs::write(&path, format!("{written}\n{host}")).unwrap();
            let config = AppConfig::load(&path).unwrap();
            assert_eq!(config.updates, expected, "{written}");
            assert_eq!(config.hosts.len(), 1, "{written}");
            config.save(&path).unwrap();
            assert_eq!(AppConfig::load(&path).unwrap(), config, "{written}");
        }

        // Another window that changes something else does not turn them on.
        let shared = AppConfig::default();
        let off = AppConfig {
            updates: Updates::Off,
            ..shared.clone()
        };
        let mut faster = shared.clone();
        faster.stream.fps = 144;
        let mut saved = shared.clone();
        saved.merge_changes(&shared, &off);
        saved.merge_changes(&shared, &faster);
        assert_eq!((saved.updates, saved.stream.fps), (Updates::Off, 144));
    }

    #[test]
    fn a_folder_without_locks_does_not_stop_a_save() {
        // No locks available, no lock function, not supported on Linux.
        // Incorrect function, not supported on Windows.
        for code in [37, 38, 95, 1, 50] {
            wait_for_lock(|| Err(io::Error::from_raw_os_error(code)));
        }
        let attempts = std::cell::Cell::new(0);
        wait_for_lock(|| {
            attempts.set(attempts.get() + 1);
            match attempts.get() {
                3 => Ok(()),
                _ => Err(io::ErrorKind::Interrupted.into()),
            }
        });
        assert_eq!(attempts.get(), 3, "a signal must not skip the lock");
    }

    #[test]
    fn a_new_pairing_restores_a_computer_forgotten_elsewhere() {
        let mut before = AppConfig::default();
        let mut host = HostRecord::new("Tower", "tower.local");
        host.uuid = Some("host-id".into());
        before.upsert_host(host);
        let mut after = before.clone();
        after.hosts[0].uuid = Some("HOST-ID".into());
        after.hosts[0].set_server_certificate_der(&[7]);
        after.last_host = Some("tower.local".into());
        let mut saved = AppConfig::default();
        saved.merge_changes(&before, &after);
        assert_eq!(saved.hosts.len(), 1);
        assert!(saved.hosts[0].server_cert.is_some());
        assert_eq!(saved.last_host.as_deref(), Some("tower.local"));
    }

    #[test]
    fn concurrent_updates_are_never_lost() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::thread::scope(|scope| {
            for writer in 0..4 {
                let path = &path;
                scope.spawn(move || {
                    for index in 0..8 {
                        let address = format!("host-{writer}-{index}.local");
                        AppConfig::update(path, |saved| {
                            saved.upsert_host(HostRecord::new("Host", address))
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(AppConfig::load(&path).unwrap().hosts.len(), 32);
    }

    #[test]
    fn an_update_never_replaces_a_profile_it_cannot_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[invalid").unwrap();
        let result = AppConfig::update(&path, |config| config.stream.fps = 90);
        assert!(matches!(result, Err(ConfigError::Decode(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), "[invalid");
    }

    #[test]
    fn a_renamed_setting_keeps_its_value_and_leaves_no_second_name_behind() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let picture = "[stream]\nwidth = 1280\nheight = 720\nfps = 30\nbitrate_mbps = 8\n";
        let quiet = StreamSettings::default();
        let set = StreamSettings {
            play_audio_on_host: true,
            sound_mix: SoundMix::Placed,
            exit_after_stream: true,
            ..quiet
        };
        let values = |stream: &StreamSettings| {
            (
                stream.play_audio_on_host,
                stream.sound_mix,
                stream.exit_after_stream,
            )
        };
        let earlier = |on: bool| RENAMED.map(|(name, _)| format!("{name} = {on}\n")).concat();
        let current = |s: StreamSettings| {
            let (speakers, mix, exit) = values(&s);
            format!(
                "play_audio_on_host = {speakers}\nsound_mix = \"{mix:?}\"\nexit_after_stream = {exit}\n"
            )
        };
        for (written, expected) in [
            (earlier(true), set),
            (earlier(false), quiet),
            // The current name counts, whichever of them comes first.
            (earlier(true) + &current(quiet), quiet),
            (current(set) + &earlier(false), set),
        ] {
            fs::write(&path, format!("{picture}{written}")).unwrap();
            let loaded = AppConfig::load(&path).unwrap();
            assert_eq!(values(&loaded.stream), values(&expected), "{written}");
            AppConfig::update(&path, |config| config.stream.fps = 90).unwrap();
            let saved = fs::read_to_string(&path).unwrap();
            for (earlier, current) in RENAMED {
                assert!(
                    !saved.contains(earlier) && saved.contains(current),
                    "{saved}"
                );
            }
            let loaded = AppConfig::load(&path).unwrap();
            assert_eq!(values(&loaded.stream), values(&expected), "{written}");
        }
    }

    #[test]
    fn a_profile_that_cannot_be_read_says_which_line_is_wrong() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        for contents in ["last_host = 'a'\n[invalid", "last_host = 'a'\nhosts = 3"] {
            fs::write(&path, contents).unwrap();
            let error = AppConfig::load(&path).unwrap_err().to_string();
            assert!(error.contains("line 2"), "{error}");
        }
    }

    #[test]
    fn an_update_without_a_change_does_not_write() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        AppConfig::update(&path, |_| {}).unwrap();
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_profile_and_its_lock_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        AppConfig::update(&path, |config| config.stream.fps = 90).unwrap();
        for file in [path.clone(), path.with_extension("lock")] {
            let mode = fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_record_that_is_paired_with_nothing_is_dropped() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let load = |details: &str| {
            let record = format!("[[hosts]]\nname = 'Tower'\naddress = 'tower.local'\n{details}");
            fs::write(&path, record).unwrap();
            AppConfig::load(&path).unwrap().hosts.len()
        };
        assert_eq!(load("paired = true"), 0);
        for known in [
            "paired = false",
            "paired = true\nserver_cert = 'AQI='",
            "paired = true\nuuid = 'host-id'",
            "paired = true\nhttps_port = 47984",
            "paired = true\nmac_address = '02:01:02:03:04:05'",
        ] {
            assert_eq!(load(known), 1, "{known}");
        }
    }

    #[test]
    fn reading_a_profile_joins_records_of_one_computer_and_keeps_its_pairing() {
        let mut config = AppConfig::default();
        let mut other = HostRecord::new("Workshop", "192.168.1.57");
        other.paired = true;
        other.set_server_certificate_der(&[9]);
        let mut duplicate = HostRecord::new("Server", "192.168.1.11");
        duplicate.uuid = Some("host-id".into());
        let mut pinned = HostRecord::new("Server", "192.168.1.12");
        pinned.paired = true;
        pinned.uuid = Some("HOST-ID".into());
        pinned.set_server_certificate_der(&[1, 2]);
        config.last_host = Some(duplicate.address.clone());
        config.hosts = vec![other, duplicate, pinned];
        config.normalize_hosts();
        assert_eq!(config.hosts.len(), 2);
        assert_eq!(config.last_host.as_deref(), Some("192.168.1.12"));
        assert_eq!(config.hosts[1].alternate_addresses, ["192.168.1.11"]);
        assert_eq!(
            config.hosts[1].server_certificate_der().unwrap(),
            Some(vec![1, 2])
        );
        let original = config.clone();
        config.normalize_hosts();
        assert_eq!(config, original);
    }

    #[test]
    fn address_lookup_normalizes_default_port_and_distinguishes_instances() {
        let mut config = AppConfig::default();
        config.upsert_host(HostRecord::new("One", "Tower.local:47989"));
        config.upsert_host(HostRecord::new("Two", "tower.local:48000"));
        assert_eq!(config.host_by_address("tower.local").unwrap().name, "One");
        assert_eq!(
            config.host_by_address("TOWER.LOCAL:48000").unwrap().name,
            "Two"
        );
        assert!(config.host_by_address("tower.local:48001").is_none());
    }

    #[test]
    fn conflicting_uuid_cannot_inherit_the_previous_occupants_pairing() {
        let mut config = AppConfig::default();
        let mut first = HostRecord::new("Old", "192.168.1.10");
        first.uuid = Some("old-id".into());
        first.paired = true;
        first.set_server_certificate_der(&[1, 2]);
        config.upsert_host(first);
        assert!(
            config
                .host_by_address_or_uuid_mut("192.168.1.10", Some("new-id"))
                .is_none()
        );
        let mut second = HostRecord::new("Next", "192.168.1.10");
        second.uuid = Some("new-id".into());
        config.upsert_host(second);
        let active = config.host_by_address("192.168.1.10").unwrap();
        assert_eq!(active.identity(), "new-id");
        assert!(active.server_cert.is_none());
        assert!(config.host("old-id").unwrap().server_cert.is_some());
    }

    #[test]
    fn uuid_match_takes_priority_over_an_unidentified_address() {
        let mut config = AppConfig::default();
        config.upsert_host(HostRecord::new("Unknown", "192.168.1.11"));
        let mut first = HostRecord::new("Existing", "192.168.1.10");
        first.uuid = Some("host-id".into());
        config.upsert_host(first);
        let found = config
            .host_by_address_or_uuid_mut("192.168.1.11", Some("HOST-ID"))
            .unwrap();
        assert_eq!(found.name, "Existing");
    }

    #[test]
    fn every_host_keeps_its_own_volume_and_full_volume_is_not_stored() {
        let mut config: AppConfig =
            toml::from_str("[[hosts]]\naddress = \"192.168.1.10\"\nuuid = \"one\"").unwrap();
        config.upsert_host(HostRecord::new("Two", "192.168.1.11"));
        assert_eq!(config.volume("192.168.1.10", Some("one")), None);
        // The address may have changed since the stream began.
        assert!(config.set_volume("192.168.1.99", Some("ONE"), 35));
        assert!(!config.set_volume("192.168.1.10", None, 35), "no change");
        assert!(!config.set_volume("192.168.1.50", None, 35), "unknown host");
        let saved = toml::to_string(&config).unwrap();
        let mut config: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(config.volume("192.168.1.10", None), Some(35));
        assert_eq!(config.volume("192.168.1.11", None), None);
        assert!(config.set_volume("192.168.1.10", None, 100));
        assert!(!toml::to_string(&config).unwrap().contains("volume"));
    }

    #[test]
    fn defaults_round_trip_through_toml() {
        let config = AppConfig::default();
        let encoded = toml::to_string(&config).expect("default config should encode");
        let decoded: AppConfig = toml::from_str(&encoded).expect("encoded config should decode");
        assert_eq!(config, decoded);
    }

    #[test]
    fn old_config_without_hosts_remains_readable() {
        let config: AppConfig =
            toml::from_str("last_host = 'sunshine.local'").expect("legacy config");
        assert_eq!(config.last_host.as_deref(), Some("sunshine.local"));
        assert!(config.hosts.is_empty());
        assert_eq!(config.stream, StreamSettings::default());
    }

    #[test]
    fn legacy_host_records_default_platform_to_unknown() {
        let config: AppConfig =
            toml::from_str("[[hosts]]\nname = 'Sunshine'\naddress = '192.168.1.10'\npaired = true")
                .expect("legacy host record");
        assert_eq!(config.hosts[0].platform, HostPlatform::Unknown);
    }

    #[test]
    fn legacy_stream_settings_default_reverse_scroll() {
        let config: AppConfig = toml::from_str(
            "[stream]\nwidth = 1280\nheight = 720\nfps = 60\nbitrate_mbps = 10\nhdr = false",
        )
        .expect("legacy stream settings");
        assert!(!config.stream.reverse_scroll);
        assert!(!config.stream.enable_yuv444);
    }

    #[test]
    fn legacy_stream_settings_default_input_preferences() {
        let config: AppConfig = toml::from_str(
            "[stream]\nwidth = 1280\nheight = 720\nfps = 60\nbitrate_mbps = 10\nhdr = false",
        )
        .expect("legacy stream settings");
        assert!(!config.stream.absolute_mouse_mode);
        assert!(!config.stream.enable_yuv444);
        assert!(!config.stream.swap_mouse_buttons);
        assert!(config.stream.system_shortcuts);
        assert!(!config.stream.swap_face_buttons);
        assert_eq!(config.stream.packet_size, 0);
        assert!(config.stream.auto_adjust_bitrate);
        assert!(config.stream.game_optimizations);
        assert!(config.stream.gamepad_mouse);
        assert!(config.stream.multi_controller);
        assert!(!config.stream.background_gamepad);
        assert!(!config.stream.exit_after_stream);
        assert!(!config.stream.quit_host_app);
        assert!(config.stream.keep_awake);
    }

    #[test]
    fn host_records_upsert_by_uuid_and_remove_by_identity() {
        let mut config = AppConfig::default();
        let mut first = HostRecord::new("Tower", "192.168.1.10");
        first.uuid = Some("host-uuid".into());
        config.upsert_host(first);

        let mut moved = HostRecord::new("Tower", "192.168.1.11");
        moved.uuid = Some("host-uuid".into());
        moved.paired = true;
        config.upsert_host(moved);

        assert_eq!(config.hosts.len(), 1);
        assert_eq!(
            config.host("host-uuid").map(|host| host.address.as_str()),
            Some("192.168.1.11")
        );
        assert!(config.remove_host("host-uuid").is_some());
        assert!(config.hosts.is_empty());
    }

    #[test]
    fn host_certificate_round_trips_as_base64() {
        let mut host = HostRecord::new("Tower", "192.168.1.10");
        host.set_server_certificate_der(&[1, 2, 3, 4]);
        assert_eq!(
            host.server_certificate_der().unwrap(),
            Some(vec![1, 2, 3, 4])
        );
    }

    #[test]
    fn host_certificate_accepts_legacy_pem() {
        let mut host = HostRecord::new("Tower", "192.168.1.10");
        host.server_cert = Some(pem::encode(&pem::Pem::new("CERTIFICATE", vec![1, 2, 3, 4])));
        assert_eq!(
            host.server_certificate_der().unwrap(),
            Some(vec![1, 2, 3, 4])
        );
    }

    #[test]
    fn host_certificate_rejects_invalid_encoding() {
        let mut host = HostRecord::new("Tower", "192.168.1.10");
        host.server_cert = Some("not-base64".into());
        assert!(matches!(
            host.server_certificate_der(),
            Err(HostCertificateError::Base64(_))
        ));
    }
}
