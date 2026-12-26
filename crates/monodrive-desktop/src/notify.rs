//! System notifications on macOS (absent on Linux, as in GPUI).
//! Preferences, titles, quiet periods and `notified.json` live in
//! `app/notify_data.blood`; this module only talks to UserNotifications.

#[cfg(target_os = "macos")]
mod macos;

use crate::service::Sender;
use serde::Deserialize;
#[cfg(target_os = "macos")]
use serde::Serialize;

#[cfg(target_os = "macos")]
const NOTIFICATIONS_PANE: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
pub(crate) struct Action {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) id: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) label: String,
}

#[cfg(target_os = "macos")]
#[derive(Serialize)]
pub(crate) enum Event {
    Activated { tag: String, action: Option<String> },
}

/// Whether an agent runs this dev build unattended.
pub(crate) fn unattended() -> bool {
    monodrive_core::DEV && std::env::var_os("MONODRIVE_UNATTENDED").is_some()
}

/// Registers the macOS notification response delegate once the desktop service
/// attaches. No-op on Linux.
pub(crate) fn listen(tx: Sender) {
    #[cfg(target_os = "macos")]
    macos::listen(tx);
    #[cfg(not(target_os = "macos"))]
    let _ = tx;
}

/// Shows a notification unless Monodrive is frontmost. When `check_allowed` is
/// set, also requires system notification permission to return `true`.
pub(crate) fn show(
    tag: String,
    title: String,
    body: String,
    actions: Vec<Action>,
    check_allowed: bool,
) -> bool {
    #[cfg(target_os = "macos")]
    {
        if macos::in_front() {
            return false;
        }
        macos::show(tag, title, body, actions);
        !check_allowed || macos::allowed()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (tag, title, body, actions, check_allowed);
        false
    }
}

pub(crate) fn dismiss(tag: &str) {
    #[cfg(target_os = "macos")]
    macos::dismiss(tag);
    #[cfg(not(target_os = "macos"))]
    let _ = tag;
}

pub(crate) fn open_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    crate::platform::open_url(NOTIFICATIONS_PANE)?;
    Ok(())
}
