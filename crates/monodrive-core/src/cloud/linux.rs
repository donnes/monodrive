//! Linux has no placeholders: every item's contents are on the disk, and
//! no folder belongs to a cloud provider.

use super::{Asked, Availability, CloudFolder, Progress, Quota};
use std::fs::Metadata;
use std::path::Path;

/// Whether this platform has cloud folders. Linux has no cloud folders that keep placeholders.
pub const HERE: bool = false;

pub fn folders(_home: &Path) -> Vec<CloudFolder> {
    Vec::new()
}

pub fn free_space(_folder: &CloudFolder) -> Option<Quota> {
    None
}

pub(super) fn availability(_meta: &Metadata) -> Availability {
    Availability::Local
}

pub fn fully_downloaded(_path: &Path) -> Option<bool> {
    None
}

pub fn without_downloads<T>(f: impl FnOnce() -> T) -> T {
    f()
}

pub fn download(path: &Path) -> Result<Asked, String> {
    std::fs::symlink_metadata(path)
        .map(|_| Asked::Unneeded)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn remove_download(path: &Path) -> Result<Asked, String> {
    Err(super::not_in_cloud(path))
}

pub fn progress(path: &Path) -> Progress {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Progress::Done,
        Err(e) => Progress::Failed(format!("{}: {e}", path.display())),
    }
}
