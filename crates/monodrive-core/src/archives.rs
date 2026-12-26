//! ZIP, 7z and tar archives: reading what one holds without extracting
//! anything, extracting its entries, and compressing items into a new one. The
//! file operations owner runs extraction and compression as jobs; listing
//! changes nothing and runs anywhere.
//!
//! Entry names come from whoever made the archive. They're shown as stored
//! and checked before anything is written: no absolute paths, no `..`, no
//! two entries at one path, no link that could climb out of its folder, and
//! no writing through a link, whether the archive made it or it was already
//! there.

use crate::os_ext::OsStrExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[cfg(feature = "rules")]
mod create;
#[cfg(feature = "rules")]
mod listing;
mod pack;
#[cfg_attr(unix, path = "archives/unix.rs")]
#[cfg_attr(windows, path = "archives/windows.rs")]
mod platform;
mod stream;
mod write;
mod zip;

#[cfg(all(test, feature = "rules"))]
pub(crate) use listing::tests;
#[cfg(feature = "rules")]
pub use listing::*;
pub use pack::{Body, Item, seven as pack_seven, tar_zst as pack_tar};
pub use stream::{SevenItem, TarItem, TarKind, seven_items, tar_items};
pub use write::{Below, Folder, Held, Put, Run};
pub use zip::{Packed, Part, Source, pack as pack_zip, write_at};

/// The formats Compress makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Make {
    /// What every system opens, so it's the default.
    #[default]
    #[serde(rename = "zip")]
    Zip,
    /// Smaller, LZMA2 in solid blocks, and slower to make.
    #[serde(rename = "7z")]
    SevenZip,
    /// Zstandard over tar, the fastest, though macOS's own tools don't open it.
    #[serde(rename = "tar.zst")]
    TarZst,
}

impl Make {
    pub fn extension(self) -> &'static str {
        match self {
            Make::Zip => "zip",
            Make::SevenZip => "7z",
            Make::TarZst => "tar.zst",
        }
    }
}

/// Deflate shrinks data by at most about 1032 to 1. An archive that says it
/// expands by more reuses its own bytes, as zip bombs do.
const MAX_RATIO: u64 = 1_100;
const CHUNK: usize = 64 * 1024;

/// What an archive is, from its first bytes rather than its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Format {
    Zip,
    SevenZip,
    Tar { packing: Packing },
}

/// What a tar archive is compressed with as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Packing {
    None,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
}

/// The endings of the names Monodrive opens as archives, longest first.
const EXTENSIONS: &[&str] = &[
    ".tar.bz2", ".tar.zst", ".tar.gz", ".tar.xz", ".tbz2", ".tzst", ".tar", ".tbz", ".tgz", ".txz",
    ".zip", ".7z",
];

/// The ending of `path`'s name that makes it an archive, if one does.
fn ending(path: &Path) -> Option<usize> {
    let name = path.file_name()?.as_bytes();
    EXTENSIONS
        .iter()
        .find(|extension| {
            name.len() > extension.len()
                && name[name.len() - extension.len()..].eq_ignore_ascii_case(extension.as_bytes())
        })
        .map(|extension| extension.len())
}

/// Whether `path` is named as an archive Monodrive opens, which is how
/// Finder decides; what it holds is read from its first bytes.
pub fn named_archive(path: &Path) -> bool {
    ending(path).is_some()
}

/// The length of the archive at `path`, and up to `most` of its bytes from
/// `at`.
pub fn bytes(path: &Path, at: u64, most: u64) -> Result<(u64, Vec<u8>), String> {
    crate::cloud::refuse_placeholder(path)?;
    crate::cloud::without_downloads(|| {
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        let mut file = File::open(path).map_err(|e| crate::cloud::read_error(path, &e))?;
        let len = file.metadata().map_err(fail)?.len();
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(at)).map_err(fail)?;
        file.take(most).read_to_end(&mut bytes).map_err(fail)?;
        Ok((len, bytes))
    })
}
