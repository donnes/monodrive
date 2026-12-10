//! What Windows knows about an item beyond its metadata: the volume holding
//! it. Its kind's name isn't read yet.

use super::{OnVolume, Resources};
use std::path::Path;
use std::time::SystemTime;

impl Resources {
    pub(super) fn of(path: &Path) -> Self {
        let volumes = crate::volumes::all();
        Self {
            volume: crate::volumes::holding(&volumes, path).map(|volume| OnVolume {
                name: volume.name.clone(),
                mount: volume.mount.clone(),
            }),
            ..Self::default()
        }
    }
}

/// Windows' last-access time moves whenever anything reads an item.
pub(super) fn last_opened(_path: &Path) -> Option<SystemTime> {
    None
}

pub(super) const R_OK: i32 = 4;
pub(super) const W_OK: i32 = 2;

/// Whether the current user may read (`R_OK`) or write (`W_OK`) the item:
/// opening it says for reading, and its read-only attribute for writing.
/// ACLs that refuse writing aren't read yet.
pub(super) fn can(path: &Path, mode: i32) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if mode & W_OK != 0 && meta.permissions().readonly() {
        return false;
    }
    if meta.is_dir() {
        std::fs::read_dir(path).is_ok()
    } else {
        std::fs::File::open(path).is_ok()
    }
}

/// Windows has no user ids: everything reads as the user running Monodrive.
pub(super) fn user_name(_uid: u32) -> Option<String> {
    std::env::var("USERNAME").ok()
}

pub(super) fn group_name(_gid: u32) -> Option<String> {
    None
}
