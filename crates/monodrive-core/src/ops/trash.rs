//! What the Trash holds: the home Trash and each volume's, as the window
//! lists them and Empty Trash counts them.

#[cfg(any(not(target_os = "linux"), feature = "rules"))]
use crate::disk;
use crate::disk::FileId;
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
use crate::volumes::Volume;
use serde::{Deserialize, Serialize};
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
use std::path::Path;
use std::path::PathBuf;

/// An item in the Trash as Empty Trash counted it. Only that same item is
/// erased, never another put there under its name since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashItem {
    pub path: PathBuf,
    pub id: FileId,
}

/// Every Trash the window lists and Empty Trash erases: `home`, then each
/// local volume's, where moving to the Trash puts what was on it.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn trashes(home: &Path, volumes: &[Volume]) -> Vec<PathBuf> {
    let local = volumes
        .iter()
        .filter(|volume| !volume.startup && !volume.network);
    std::iter::once(home.to_path_buf())
        .chain(local.flat_map(|volume| disk::volume_trashes(&volume.mount)))
        .collect()
}

/// What's in `trashes`, as Empty Trash would erase it. Finder's own
/// .DS_Store isn't counted or erased.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn trash_items(trashes: &[PathBuf]) -> Result<Vec<TrashItem>, String> {
    let mut items = Vec::new();
    for trash in trashes {
        items.extend(items_in(trash)?);
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

#[cfg(any(not(target_os = "linux"), feature = "rules"))]
fn items_in(trash: &Path) -> Result<Vec<TrashItem>, String> {
    let fail = |e: std::io::Error| {
        let why = match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                if cfg!(target_os = "macos") {
                    format!("{e}. Monodrive needs Full Disk Access to read the Trash.")
                } else {
                    e.to_string()
                }
            }
            _ => e.to_string(),
        };
        format!("{}: {why}", trash.display())
    };
    // A Recycle Bin's records sit beside its items.
    #[cfg(windows)]
    let records = disk::in_recycle_bin(trash);
    #[cfg(not(windows))]
    let records = false;
    Ok(std::fs::read_dir(trash)
        .map_err(fail)?
        .filter_map(Result::ok)
        .filter(|item| item.file_name() != ".DS_Store")
        .filter(|item| !records || item.file_name().as_encoded_bytes().starts_with(b"$R"))
        .filter_map(|item| {
            let path = item.path();
            let id = disk::id(&path)?;
            Some(TrashItem { path, id })
        })
        .collect())
}
