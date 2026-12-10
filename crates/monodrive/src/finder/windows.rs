//! Explorer stays the default file browser on Windows, so nothing here
//! offers to take its place, and each launch runs its own copy.

use super::{Request, Status, Viewer};
use std::path::{Path, PathBuf};

pub const GROUP: &str = "File Browser";
pub const OFFER: &str = "Folders other apps open, open here.";

/// Never asked: `AVAILABLE` keeps the switch hidden on Windows.
pub fn status() -> Status {
    Status {
        viewer: Viewer::Finder,
        blocked: None,
        failed: None,
    }
}

impl Status {
    pub fn summary(&self) -> String {
        OFFER.into()
    }
}

/// Never asked: `AVAILABLE` keeps the switch hidden on Windows.
pub fn set(_on: bool) -> Status {
    status()
}

pub fn claim(_requests: &async_channel::Sender<Request>, _folder: Option<&Path>) {}

pub(super) fn offer_service(_requests: async_channel::Sender<Request>) {}

/// The path a `file://` URL names.
pub(super) fn path_of(url: &str) -> Option<PathBuf> {
    url::Url::parse(url).ok()?.to_file_path().ok()
}
