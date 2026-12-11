//! The platform suite's calls on Windows, through Win32. NTFS has no
//! clones, so the clone's place goes to `CopyFileW`, the system's own copy,
//! which std's and Monodrive's copies call.

use super::FILE_BYTES;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PRIVILEGE_NOT_HELD, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CopyFileW, CreateFileW, CreateHardLinkW, CreateSymbolicLinkW, DeleteFileW,
    FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, GetFileAttributesExW, GetFileExInfoStandard,
    OPEN_EXISTING, ReadFile, RemoveDirectoryW, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
    WIN32_FILE_ATTRIBUTE_DATA, WriteFile,
};

pub const STAT: &str = "GetFileAttributesExW";
pub const CLONE: (&str, &str) = ("copyfile", "Copy a file with CopyFileW");

fn wide(path: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    path.as_ref().encode_wide().chain([0]).collect()
}

fn check(done: bool, what: &str, path: &Path) -> io::Result<()> {
    if done {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        Err(io::Error::new(
            error.kind(),
            format!("{what} {}: {error}", path.display()),
        ))
    }
}

/// An open handle, closed when dropped.
struct Handle(HANDLE);

impl Handle {
    fn open(path: &Path, access: u32, disposition: u32) -> io::Result<Handle> {
        let path_w = wide(path);
        // SAFETY: a NUL-terminated path and no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                path_w.as_ptr(),
                access,
                FILE_SHARE_READ,
                std::ptr::null(),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            check(false, "CreateFileW", path)?;
        }
        Ok(Handle(handle))
    }

    fn write(&self, data: &[u8]) -> bool {
        let mut wrote = 0;
        let done = unsafe {
            WriteFile(
                self.0,
                data.as_ptr(),
                data.len() as u32,
                &mut wrote,
                std::ptr::null_mut(),
            )
        };
        done != 0 && wrote as usize == data.len()
    }

    fn read(&self, buf: &mut [u8]) -> Option<usize> {
        let mut read = 0;
        let done = unsafe {
            ReadFile(
                self.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        (done != 0).then_some(read as usize)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub fn create(file: &Path, data: &[u8]) -> io::Result<()> {
    let handle = Handle::open(file, GENERIC_WRITE, CREATE_NEW)?;
    check(handle.write(data), "WriteFile", file)
}

pub fn stat(file: &Path) -> io::Result<()> {
    let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    let done = unsafe {
        GetFileAttributesExW(
            wide(file).as_ptr(),
            GetFileExInfoStandard,
            (&raw mut data).cast(),
        )
    };
    check(done != 0, STAT, file)
}

pub fn read(file: &Path) -> io::Result<()> {
    let handle = Handle::open(file, GENERIC_READ, OPEN_EXISTING)?;
    let mut buf = [0u8; FILE_BYTES];
    check(handle.read(&mut buf) == Some(FILE_BYTES), "ReadFile", file)
}

pub fn symlink(target: &str, link: &Path) -> io::Result<()> {
    let done = unsafe {
        CreateSymbolicLinkW(
            wide(link).as_ptr(),
            wide(target).as_ptr(),
            SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
        )
    };
    check(done, "CreateSymbolicLinkW", link).map_err(|error| {
        if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) {
            io::Error::other(format!(
                "{error}; turn on Developer Mode or run the platform suite as an administrator"
            ))
        } else {
            error
        }
    })
}

pub fn hard_link(file: &Path, link: &Path) -> io::Result<()> {
    let done =
        unsafe { CreateHardLinkW(wide(link).as_ptr(), wide(file).as_ptr(), std::ptr::null()) };
    check(done != 0, "CreateHardLinkW", link)
}

pub fn clone_file(from: &Path, to: &Path) -> io::Result<()> {
    // Fails rather than replacing `to`.
    let done = unsafe { CopyFileW(wide(from).as_ptr(), wide(to).as_ptr(), 1) };
    check(done != 0, "CopyFileW", to)
}

pub fn copy(file: &Path, to: &Path) -> io::Result<()> {
    let input = Handle::open(file, GENERIC_READ, OPEN_EXISTING)?;
    let output = Handle::open(to, GENERIC_WRITE, CREATE_NEW)?;
    let mut buf = [0u8; FILE_BYTES];
    let read = input.read(&mut buf);
    check(read == Some(FILE_BYTES) && output.write(&buf), "copy", to)
}

pub fn delete(item: &Path) -> io::Result<()> {
    let done = unsafe { DeleteFileW(wide(item).as_ptr()) };
    check(done != 0, "DeleteFileW", item)
}

pub fn remove_dir(dir: &Path) -> io::Result<()> {
    let done = unsafe { RemoveDirectoryW(wide(dir).as_ptr()) };
    check(done != 0, "RemoveDirectoryW", dir)
}

/// A program that exits at once.
pub fn quick_binary() -> &'static Path {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Path::new(&root).join(r"System32\hostname.exe")
    })
}

pub fn write_at_start(file: &std::fs::File, block: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    let wrote = file.seek_write(block, 0)?;
    if wrote == block.len() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "wrote {wrote} of {} bytes",
            block.len()
        )))
    }
}

#[derive(Clone, Copy)]
pub enum Flush {
    FlushFileBuffers,
}

impl Flush {
    pub fn all() -> Vec<Flush> {
        vec![Flush::FlushFileBuffers]
    }

    pub fn name(self) -> &'static str {
        match self {
            Flush::FlushFileBuffers => "FlushFileBuffers",
        }
    }

    /// std's `sync_all` is `FlushFileBuffers`.
    pub fn run(self, file: &std::fs::File) -> io::Result<()> {
        match self {
            Flush::FlushFileBuffers => file.sync_all(),
        }
    }
}
