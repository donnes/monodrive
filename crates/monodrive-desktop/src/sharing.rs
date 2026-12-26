//! Sharing files through the platform: macOS's share menu, AirDrop's window,
//! and native file chooser. Linux chooser logic lives in Blood (`app/core_linux_platform.blood`).

#[cfg(target_os = "macos")]
#[path = "sharing/macos.rs"]
mod platform;

#[cfg(target_os = "macos")]
pub(crate) use platform::{choose_paths, open_airdrop_settings, read_airdrop, send_airdrop, share};

use serde::Serialize;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) enum Discoverable {
    NoOne,
    ContactsOnly,
    Everyone,
}

#[derive(Serialize)]
pub(crate) enum Event {
    #[cfg(target_os = "macos")]
    PickLocalSend { paths: Vec<PathBuf> },
    #[cfg(not(target_os = "macos"))]
    #[expect(dead_code)]
    PickLocalSend { paths: Vec<PathBuf> },
}
