//! Extraction's writes through folder descriptors: each name is opened
//! relative to its folder with `O_NOFOLLOW`, so nothing is written through
//! a link, whatever changes on the disk meanwhile.

use super::Entry;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// An open folder that extraction writes into.
pub(super) struct Dir(OwnedFd);

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(io::Error::from)
}

impl Dir {
    /// The destination folder itself, which may be a link the person chose.
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let path = c_name(path.as_os_str())?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        // SAFETY: a NUL-terminated path; the descriptor is owned here.
        match unsafe { libc::open(path.as_ptr(), flags) } {
            -1 => Err(io::Error::last_os_error()),
            fd => Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) })),
        }
    }

    pub(super) fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    /// Makes the folder `name` in it, unless it's there and needn't be
    /// `fresh`, and opens it, refusing a link or a file there.
    pub(super) fn make(&self, name: &OsStr, fresh: bool) -> io::Result<Self> {
        let name = c_name(name)?;
        // SAFETY: `name` is NUL-terminated and the folder is open.
        if unsafe { libc::mkdirat(self.0.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
            let e = io::Error::last_os_error();
            if fresh || e.raw_os_error() != Some(libc::EEXIST) {
                return Err(e);
            }
        }
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: as above; the descriptor is owned here.
        match unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags) } {
            -1 => Err(io::Error::last_os_error()),
            fd => Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) })),
        }
    }

    /// Creates the file `name` in it, never replacing or following
    /// anything there.
    pub(super) fn create(&self, name: &OsStr) -> io::Result<File> {
        let name = c_name(name)?;
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `name` is NUL-terminated and the folder is open; the
        // descriptor is owned here.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Makes the link `name` to `target` in it, modified at `modified`.
    pub(super) fn link(
        &self,
        name: &OsStr,
        target: Vec<u8>,
        modified: Option<SystemTime>,
    ) -> io::Result<()> {
        let (name, target) = (c_name(name)?, CString::new(target)?);
        // SAFETY: both are NUL-terminated and outlive the call, and the
        // folder is open.
        if unsafe { libc::symlinkat(target.as_ptr(), self.0.as_raw_fd(), name.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some(modified) = modified {
            let times = [omit(), timespec(modified)];
            // SAFETY: as above; `times` holds two timespecs.
            unsafe {
                libc::utimensat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
        }
        Ok(())
    }

    /// Gives the folder the entry's permissions and modification time.
    pub(super) fn finish(&self, entry: &Entry) -> io::Result<()> {
        finish(self.0.as_fd(), entry)
    }
}

/// Gives a written file the entry's permissions and modification time.
pub(super) fn finish_file(file: &File, entry: &Entry) -> io::Result<()> {
    finish(file.as_fd(), entry)
}

fn finish(fd: BorrowedFd, entry: &Entry) -> io::Result<()> {
    if let Some(mode) = entry.mode {
        // SAFETY: `fd` is open.
        if unsafe { libc::fchmod(fd.as_raw_fd(), (mode & 0o777) as libc::mode_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if let Some(modified) = entry.modified {
        let times = [omit(), timespec(modified)];
        // SAFETY: `fd` is open and `times` holds two timespecs.
        if unsafe { libc::futimens(fd.as_raw_fd(), times.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// What stopped an entry being written: a link or file in the way.
pub(super) fn blocked(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ELOOP | libc::ENOTDIR) => {
            "goes through a link or a file, so it wasn't extracted.".into()
        }
        Some(libc::EEXIST) => "appears twice in the archive.".into(),
        _ => format!("couldn't be written: {e}"),
    }
}

fn omit() -> libc::timespec {
    libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_OMIT,
    }
}

fn timespec(time: SystemTime) -> libc::timespec {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        Err(before) => 0i64
            .checked_sub_unsigned(before.duration().as_secs())
            .unwrap_or(i64::MIN),
    };
    libc::timespec {
        tv_sec: seconds,
        tv_nsec: 0,
    }
}
