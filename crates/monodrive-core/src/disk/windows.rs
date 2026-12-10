//! Windows' side of `disk`: renames that never replace through
//! `MoveFileExW`, plain copies, and `LockFileEx` through std's file locks.
//! Moving to the Recycle Bin, extended attributes and clones aren't
//! available on Windows yet.

use super::{LOCK_NB, Lock, Meter};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, MOVEFILE_COPY_ALLOWED, MoveFileExW,
};

fn unavailable(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} isn't available on Windows yet"),
    )
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn path_of(c: &CString) -> &Path {
    Path::new(<OsStr as crate::os_ext::OsStrExt>::from_bytes(c.as_bytes()))
}

pub(super) fn trash(path: &Path) -> Result<PathBuf, String> {
    Err(format!(
        "{}: {}",
        path.display(),
        unavailable("Moving to the Recycle Bin")
    ))
}

pub fn home_trash() -> Option<PathBuf> {
    None
}

pub(super) fn find_in_trash(
    _id: super::FileId,
    _original: &Path,
    _taken: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    None
}

/// Without `MOVEFILE_REPLACE_EXISTING`, the move fails when `to` exists.
pub(super) fn rename_excl(from: &CString, to: &CString) -> io::Result<()> {
    let (from, to) = (wide(path_of(from)), wide(path_of(to)));
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_COPY_ALLOWED) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Copies `from` to the new path `to`, folders whole, never replacing `to`.
/// Links aren't copied yet. A `meter` can stop it partway and sees the bytes
/// copied so far.
pub fn copy(from: &Path, to: &Path, meter: Option<&Meter>) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meter.is_some_and(|m| m.cancel.load(Ordering::Relaxed)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if meta.is_dir() {
        std::fs::create_dir(to)?;
        for item in std::fs::read_dir(from)? {
            let item = item?;
            copy(&item.path(), &to.join(item.file_name()), meter)?;
        }
        std::fs::set_permissions(to, meta.permissions())
    } else if meta.is_file() {
        std::fs::File::create_new(to)?;
        let copied = std::fs::copy(from, to)?;
        if let Some(m) = meter {
            m.copied.fetch_add(copied, Ordering::Relaxed);
        }
        Ok(())
    } else {
        Err(unavailable("Copying links"))
    }
}

pub fn free(path: &Path) -> io::Result<u64> {
    let mut free = 0u64;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide(path).as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

/// NTFS, FAT and exFAT match names whatever their case.
pub fn ignores_case(_folder: &Path) -> bool {
    true
}

/// Opens `path` and locks it whole, until the `Lock` is dropped; with
/// `LOCK_NB` in `operation`, fails at once when it's held.
pub(crate) fn lock(path: &Path, operation: i32) -> io::Result<Lock> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if operation & LOCK_NB != 0 {
        file.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
            std::fs::TryLockError::Error(e) => e,
        })?;
    } else {
        file.lock()?;
    }
    Ok(Lock(file))
}

/// Calls `changed` on its own thread each time a file in `folder` changes.
/// Dropping it stops the thread.
pub struct Watch {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Watch {
    /// Watches the file `name` in `folder` by its size and date, every
    /// half second.
    pub(crate) fn start(
        folder: &Path,
        name: &OsStr,
        changed: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let path = folder.join(name);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let stamp = move || {
            std::fs::metadata(&path)
                .ok()
                .map(|m| (m.len(), m.modified().ok()))
        };
        std::thread::Builder::new()
            .name("monodrive-watch".into())
            .spawn(move || {
                let mut last = stamp();
                while !stopped.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let now = stamp();
                    if now != last {
                        last = now;
                        changed();
                    }
                }
            })?;
        Ok(Self { stop })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn barrier(file: &File) -> io::Result<()> {
    file.sync_data()
}

pub(crate) fn xattr(_path: &CString, _name: &std::ffi::CStr, _max: usize) -> Option<Vec<u8>> {
    None
}

pub(crate) fn set_xattr(_path: &CString, _name: &std::ffi::CStr, _value: &[u8]) -> io::Result<()> {
    Err(unavailable("Extended attributes"))
}

pub(crate) fn clones(_from: &Path, _into: &Path) -> bool {
    false
}

pub(crate) fn unshared(_path: &Path) -> Option<u64> {
    None
}
