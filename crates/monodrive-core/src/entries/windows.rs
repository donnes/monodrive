//! Listing a folder on Windows.

use super::{Item, Kind};
use crate::os_ext::{MetadataExt, OsStrExt};
use std::os::windows::fs::MetadataExt as _;
use std::path::Path;

const HIDDEN: u32 = 0x2;

/// Calls `each` with every item in `dir`, or with why one couldn't be read,
/// so one bad item never hides the rest; `each` can stop the walk with an
/// error. Windows hands each item's metadata over with the listing.
pub(crate) fn each_item(
    dir: &Path,
    mut each: impl FnMut(std::io::Result<Item>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item.and_then(|item| Ok((item.file_name(), item.metadata()?)));
        match item {
            Err(error) => each(Err(error))?,
            Ok((name, meta)) => each(Ok(Item {
                flags: if meta.file_attributes() & HIDDEN != 0 {
                    super::UF_HIDDEN
                } else {
                    0
                },
                name: name.as_bytes(),
                kind: Kind::of(meta.file_type()),
                size: if meta.is_dir() { 0 } else { meta.size() },
                modified: (meta.mtime(), meta.mtime_nsec()),
                inode: meta.ino(),
            }))?,
        }
    }
    Ok(())
}
