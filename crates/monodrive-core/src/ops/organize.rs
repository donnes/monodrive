//! Sorting one folder's files into folders directly inside it, by rules read
//! from names and extended attributes, without opening a file. `list` and
//! `propose` change nothing, and the owner checks every item again when it
//! runs. Folders, links and hidden files stay put, so a repository is never
//! taken apart, and a destination is always one validated name inside the
//! folder. The rules are `propose`'s, and Blood's own for its desktop
//! (`app/core_organize.blood`).

#[cfg(feature = "rules")]
mod propose;

#[cfg(feature = "rules")]
pub use propose::{Proposal, propose};

use crate::disk::{FileId, Stamp};
use crate::os_ext::OsStrExt;
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::path::{Path, PathBuf};

/// Items going to one folder inside the folder being sorted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub folder: PathBuf,
    /// Why, in words a person reads.
    pub reason: String,
    pub items: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub path: PathBuf,
    pub(super) id: FileId,
    pub(super) stamp: Stamp,
}

/// What could be sorted in a folder, and where to.
#[cfg(feature = "rules")]
pub struct Listing {
    /// The names of the folders in it, but hidden ones.
    pub folders: Vec<String>,
    /// The files in it, but hidden ones, by name.
    pub files: Vec<Loose>,
}

#[cfg(feature = "rules")]
pub struct Loose {
    /// The file's name as it shows.
    pub name: String,
    /// macOS marked it a screenshot.
    pub screenshot: bool,
    /// The file as it is now, or `None` when that can't be read, so it can't
    /// be moved.
    pub member: Option<Member>,
}

/// Reads `folder` and changes nothing.
#[cfg(feature = "rules")]
pub fn list(folder: &Path) -> Result<Listing, String> {
    let listed = std::fs::read_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for entry in listed.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if name.starts_with('.') {
            continue;
        }
        if meta.is_dir() {
            folders.push(name);
        } else if meta.is_file() {
            files.push((name, entry.path()));
        }
    }
    files.sort();
    let files = files
        .into_iter()
        .map(|(name, path)| Loose {
            name,
            screenshot: is_screenshot(&path),
            member: crate::disk::stamp(&path)
                .ok()
                .map(|(id, stamp)| Member { path, id, stamp }),
        })
        .collect();
    Ok(Listing { folders, files })
}

/// Whether Spotlight's attribute marks `path` a screenshot. Reading an
/// attribute opens nothing and downloads nothing.
pub fn is_screenshot(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    crate::disk::xattr(&path, c"com.apple.metadata:kMDItemIsScreenCapture", 64)
        .is_some_and(|value| !value.is_empty())
}
