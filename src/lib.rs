//! Core state and protocol boundaries for the Marslight client.
//!
//! The UI is intentionally kept at the edge of the crate. Discovery, pairing,
//! configuration, and streaming can therefore be tested without a display or
//! a GPU, which is important for both Linux CI and Windows builds.
//!
//! The interface is the program in `main.rs`. Its modules are in the same
//! folder, but only those declared below belong to this crate.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("Marslight supports Windows and Linux.");

// Keep the native EVP implementation linked for moonlight-common-c.
#[cfg(feature = "native-core")]
use aws_lc_sys as _;

#[cfg(all(test, feature = "native-core"))]
mod native_crypto_tests;

#[cfg(feature = "audio-output")]
pub mod audio;
#[cfg(feature = "gamepad-input")]
pub use gilrs;
pub mod backend;
pub mod cli;
pub mod config;
pub mod discovery;
#[cfg(feature = "native-core")]
pub mod ffi;
#[cfg(hardware_decoder)]
pub mod hardware_video;
pub mod input;
#[cfg(feature = "native-core")]
pub mod keymap;
pub mod logging;
#[cfg(video_player)]
pub mod media;
#[cfg(feature = "native-core")]
pub mod native_runtime;
pub mod platform;
pub mod protocol;
#[cfg(feature = "native-core")]
mod route;
#[cfg(feature = "native-core")]
pub mod session;
#[cfg(feature = "native-core")]
pub use session::{ConnectivityTestError, ConnectivityTestResult, test_client_connectivity};
pub mod streaming;
pub mod update;
