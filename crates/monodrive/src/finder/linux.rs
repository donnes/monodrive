//! Linux's default file browser is the app `mimeapps.list` names for
//! `inode/directory`: what opens a folder from a browser's downloads, an
//! editor or a terminal's `xdg-open`.

use super::{Blocked, Request, Status, Viewer};
use monodrive_core::apps;
use std::path::PathBuf;

/// Monodrive's desktop entry, as `scripts/install-linux` installs it.
const DESKTOP_ID: &str = "monodrive.desktop";

/// Settings' group for the switch, and what it offers before the status loads.
pub const GROUP: &str = "File Browser";
pub const OFFER: &str = "Folders other apps open, open here.";

/// Who opens folders now, read each time: another app may have taken it.
pub fn status() -> Status {
    let viewer = match apps::default_for(&crate::home()) {
        Some(app) if app.bundle_id.as_deref() == Some(DESKTOP_ID) => Viewer::Monodrive,
        Some(app) => Viewer::Other(app.name),
        None => Viewer::Finder,
    };
    let blocked = (viewer != Viewer::Monodrive).then(blocker).flatten();
    Status {
        viewer,
        blocked,
        failed: None,
    }
}

impl Status {
    /// Who opens folders now, or why that can't change, in a sentence.
    pub fn summary(&self) -> String {
        if let Some(why) = &self.failed {
            return why.clone();
        }
        match (&self.blocked, &self.viewer) {
            (Some(Blocked::DevBuild), _) => {
                "Only Monodrive installed from a release can open your folders.".into()
            }
            (Some(Blocked::NoDesktopEntry), _) => {
                "Install Monodrive's desktop entry to open your folders here.".into()
            }
            (None, Viewer::Monodrive) => "Folders other apps open, open here.".into(),
            (None, Viewer::Other(name)) => {
                format!("Folders other apps open, open here instead of {name}.")
            }
            (None, Viewer::Finder) => "Folders other apps open, open here.".into(),
        }
    }
}

fn blocker() -> Option<Blocked> {
    if monodrive_core::DEV {
        return Some(Blocked::DevBuild);
    }
    apps::with_bundle_id(DESKTOP_ID)
        .is_none()
        .then_some(Blocked::NoDesktopEntry)
}

/// Makes Monodrive what opens folders, or hands that back to the app that
/// had it, and says who has it after. Call it off the UI thread.
pub fn set(on: bool) -> Status {
    let now = status();
    let home = crate::home();
    let mut failed = None;
    match (on, &now.viewer) {
        (true, Viewer::Monodrive) | (false, Viewer::Other(_) | Viewer::Finder) => {}
        (true, _) if now.blocked.is_some() => {}
        (true, _) => {
            if let Some(before) = apps::default_for(&home).and_then(|app| app.bundle_id) {
                remember(&before);
            }
            let result = apps::with_bundle_id(DESKTOP_ID)
                .ok_or_else(|| "Monodrive's desktop entry isn't installed.".to_string())
                .and_then(|app| apps::make_default(&app.path, &home));
            failed = result.err();
        }
        (false, Viewer::Monodrive) => {
            let back = remembered()
                .and_then(|id| apps::with_bundle_id(&id))
                .or_else(|| {
                    apps::can_open(&home)
                        .into_iter()
                        .find(|app| app.bundle_id.as_deref() != Some(DESKTOP_ID))
                });
            if let Some(app) = back {
                failed = apps::make_default(&app.path, &home).err();
            }
        }
    }
    Status { failed, ..status() }
}

fn before_path() -> Option<PathBuf> {
    Some(monodrive_core::support_dir()?.join("file-browser-before"))
}

fn remember(id: &str) {
    if id == DESKTOP_ID {
        return;
    }
    if let Some(path) = before_path() {
        let _ = std::fs::write(path, id);
    }
}

fn remembered() -> Option<String> {
    let id = std::fs::read_to_string(before_path()?).ok()?;
    Some(id.trim().to_owned()).filter(|id| !id.is_empty())
}

/// Linux file browsers have no menu of other apps' services to answer.
pub(super) fn offer_service(_requests: async_channel::Sender<Request>) {}

/// The path a `file://` URL names.
pub(super) fn path_of(url: &str) -> Option<PathBuf> {
    url::Url::parse(url).ok()?.to_file_path().ok()
}
