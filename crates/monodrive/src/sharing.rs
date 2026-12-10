//! Sharing files through public AppKit: macOS's share menu, AirDrop's own
//! window, and who this Mac sends as and who can find it. Listing the people
//! nearby and changing who can find this Mac take Apple's private AirDrop
//! entitlements, which macOS grants only to apps Apple signs. Linux has
//! neither, so there AirDrop and Share… aren't offered.

use gpui::Global;

#[cfg_attr(target_os = "macos", path = "sharing/macos.rs")]
#[cfg_attr(target_os = "linux", path = "sharing/linux.rs")]
#[cfg_attr(windows, path = "sharing/windows.rs")]
mod platform;
pub use platform::*;

/// Whether this platform has AirDrop and a share menu. Where it doesn't,
/// nothing offers them, so the rest of this module is never reached.
pub const AVAILABLE: bool = cfg!(target_os = "macos");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Discoverable {
    NoOne,
    ContactsOnly,
    Everyone,
}

impl Discoverable {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoOne => "No One",
            Self::ContactsOnly => "Contacts Only",
            Self::Everyone => "Everyone",
        }
    }
}

/// What the AirDrop page shows. A global, so a headless snapshot can set it;
/// `live` false keeps the page from reading the system over it.
#[derive(Clone, Debug)]
pub struct AirDrop {
    pub me: String,
    pub discoverable: Option<Discoverable>,
    pub live: bool,
}

impl Global for AirDrop {}
