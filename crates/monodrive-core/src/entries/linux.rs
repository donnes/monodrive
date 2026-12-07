//! Listing a folder on Linux.

use super::{Item, Kind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Calls `each` with every item in `dir`, or with why one couldn't be read,
/// so one bad item never hides the rest; `each` can stop the walk with an
/// error. Each item's metadata is read relative to the open folder.
pub(crate) fn each_item(
    dir: &Path,
    mut each: impl FnMut(std::io::Result<Item>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item.and_then(|item| Ok((item.file_name(), item.metadata()?)));
        match item {
            Err(error) => each(Err(error))?,
            Ok((name, meta)) => each(Ok(Item {
                name: name.as_bytes(),
                kind: Kind::of(meta.file_type()),
                size: if meta.is_dir() { 0 } else { meta.size() },
                modified: (meta.mtime(), meta.mtime_nsec()),
                flags: 0,
                inode: meta.ino(),
            }))?,
        }
    }
    Ok(())
}
