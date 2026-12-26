//! Extraction's writes by path on Windows, which has no folder descriptors.
//! `parts` already refused names that Windows would read as more than one
//! name, so each path is a folder extraction made, checked to be a real
//! folder rather than a link or junction, joined with one plain name.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_WRITE_ATTRIBUTES,
};

/// A folder that extraction writes into.
pub(super) struct Dir(PathBuf);

impl Dir {
    /// The destination folder itself, which may be a link the person chose.
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        if std::fs::metadata(path)?.is_dir() {
            Ok(Self(path.to_path_buf()))
        } else {
            Err(io::ErrorKind::NotADirectory.into())
        }
    }

    pub(super) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self(self.0.clone()))
    }

    /// Makes the folder `name` in it, unless it's there and needn't be
    /// `fresh`, refusing a link, a junction or a file there.
    pub(super) fn make(&self, name: &OsStr, fresh: bool) -> io::Result<Self> {
        let path = self.0.join(name);
        if let Err(e) = std::fs::create_dir(&path)
            && (fresh || e.kind() != io::ErrorKind::AlreadyExists)
        {
            return Err(e);
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self(path))
    }

    /// Creates the file `name` in it, never replacing or following
    /// anything there.
    pub(super) fn create(&self, name: &OsStr) -> io::Result<File> {
        File::options()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.0.join(name))
    }

    /// Making a link takes a privilege Windows gives few accounts, so
    /// `Entry::problem` refuses links before anything is written.
    pub(super) fn link(
        &self,
        _name: &OsStr,
        _target: Vec<u8>,
        _modified: Option<i64>,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Gives the folder the entry's modification time.
    pub(super) fn finish(&self, _mode: Option<u32>, modified: Option<i64>) -> io::Result<()> {
        let Some(modified) = modified else {
            return Ok(());
        };
        File::options()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.0)?
            .set_modified(at(modified))
    }
}

/// Gives a written file the entry's modification time, and makes it
/// read-only when its owner couldn't write it.
pub(super) fn finish_file(file: &File, mode: Option<u32>, modified: Option<i64>) -> io::Result<()> {
    if let Some(modified) = modified {
        file.set_modified(at(modified))?;
    }
    if mode.is_some_and(|mode| mode & 0o200 == 0) {
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)?;
    }
    Ok(())
}

fn at(seconds: i64) -> SystemTime {
    match u64::try_from(seconds) {
        Ok(after) => UNIX_EPOCH + Duration::from_secs(after),
        Err(_) => UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs()),
    }
}

/// What stopped an entry being written: a link or file in the way.
pub(super) fn blocked(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotADirectory => {
            "goes through a link or a file, so it wasn't extracted.".into()
        }
        io::ErrorKind::AlreadyExists => "appears twice in the archive.".into(),
        _ => format!("couldn't be written: {e}"),
    }
}

/// Whether Windows holds `part` as the one name it is: none of the
/// characters it reserves, which could name a drive, a stream or another
/// folder, no trailing dot or space, which it drops, and no device name.
pub(super) fn holds(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|port| {
        stem.strip_prefix(port)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    });
    !device
        && !part.ends_with(['.', ' '])
        && !part.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
}
