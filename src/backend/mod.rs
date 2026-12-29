pub mod address;
pub mod apps;
pub mod cache;
mod hex;
pub mod http;
pub mod identity;
pub mod launch;
pub mod manager;
pub mod pairing;
pub mod server_info;
#[cfg(test)]
mod test_host;
mod tls;
pub mod wol;
mod xml;

pub use address::{AddressError, HostAddress, MoonlightPorts};
pub use apps::{AppListError, MoonlightApp};
pub use cache::LibraryCache;
pub use http::{HttpError, MoonlightHttpClient};
pub use identity::{
    ClientIdentity, FileIdentityStore, IdentityStoreError, generate_unique_id, valid_unique_id,
};
pub use launch::{LaunchOptions, RemoteInputSecrets};
pub use manager::{HostManager, HostManagerError, LaunchResult};
pub use pairing::{
    HashAlgorithm, PairingAttempt, PairingCipher, PairingClient, PairingError, PairingResult,
    sign_client_message, validate_pin, verify_server_signature,
};
pub use server_info::{PairingStatus, ServerInfo, ServerInfoError};
pub use wol::{WakeOnLanError, magic_packet, wake_on_lan};
