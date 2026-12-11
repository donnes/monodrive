//! The platform suite's calls on macOS and Linux, through libc.

use super::FILE_BYTES;
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// The generated `node_modules` that whole-tree clones copy.
#[cfg(target_os = "macos")]
pub const TREE: &str = "node_modules";

pub const STAT: &str = "lstat";
pub const CLONE: (&str, &str) = ("clone", "Clone a file");

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

fn check(result: libc::c_int, what: &str, path: &Path) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        Err(io::Error::new(
            error.kind(),
            format!("{what} {}: {error}", path.display()),
        ))
    }
}

pub fn create(file: &Path, data: &[u8]) -> io::Result<()> {
    let c = c_path(file)?;
    // SAFETY: a NUL-terminated path; the fd is closed below.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o644,
        )
    };
    if fd < 0 {
        return check(-1, "create", file);
    }
    let wrote = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
    unsafe { libc::close(fd) };
    if wrote != data.len() as isize {
        return check(-1, "write", file);
    }
    Ok(())
}

pub fn stat(file: &Path) -> io::Result<()> {
    let c = c_path(file)?;
    // SAFETY: an all-zero stat is valid and lstat writes only into it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    check(unsafe { libc::lstat(c.as_ptr(), &mut st) }, "lstat", file)
}

pub fn read(file: &Path) -> io::Result<()> {
    let c = c_path(file)?;
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY) };
    if fd < 0 {
        return check(-1, "open", file);
    }
    let mut buf = [0u8; FILE_BYTES];
    let read = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    unsafe { libc::close(fd) };
    if read != FILE_BYTES as isize {
        return check(-1, "read", file);
    }
    Ok(())
}

pub fn symlink(target: &str, link: &Path) -> io::Result<()> {
    let target = CString::new(target).map_err(io::Error::other)?;
    let c = c_path(link)?;
    check(
        unsafe { libc::symlink(target.as_ptr(), c.as_ptr()) },
        "symlink",
        link,
    )
}

pub fn hard_link(file: &Path, link: &Path) -> io::Result<()> {
    let (from, to) = (c_path(file)?, c_path(link)?);
    check(
        unsafe { libc::link(from.as_ptr(), to.as_ptr()) },
        "link",
        link,
    )
}

pub fn clone_file(from: &Path, to: &Path) -> io::Result<()> {
    clone(from, to).map_err(|error| {
        if error.raw_os_error() == Some(libc::ENOTSUP) {
            io::Error::other(format!(
                "this volume can't clone files ({error}); run the platform suite on APFS or btrfs"
            ))
        } else {
            error
        }
    })
}

#[cfg(target_os = "macos")]
fn clone(from: &Path, to: &Path) -> io::Result<()> {
    let (a, b) = (c_path(from)?, c_path(to)?);
    let cloned = unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), crate::suites::CLONE_NOFOLLOW) };
    if cloned == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn clone(from: &Path, to: &Path) -> io::Result<()> {
    let input = std::fs::File::open(from)?;
    let output = std::fs::File::create_new(to)?;
    use std::os::fd::AsRawFd;
    // FICLONE: the whole file as a reflink, where the file system has them.
    const FICLONE: libc::c_ulong = 0x4004_9409;
    if unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn copy(file: &Path, to: &Path) -> io::Result<()> {
    let (from, dest) = (c_path(file)?, c_path(to)?);
    let input = unsafe { libc::open(from.as_ptr(), libc::O_RDONLY) };
    if input < 0 {
        return check(-1, "open", file);
    }
    let output = unsafe {
        libc::open(
            dest.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o644,
        )
    };
    if output < 0 {
        unsafe { libc::close(input) };
        return check(-1, "create", to);
    }
    let mut buf = [0u8; FILE_BYTES];
    let read = unsafe { libc::read(input, buf.as_mut_ptr().cast(), buf.len()) };
    let wrote = unsafe { libc::write(output, buf.as_ptr().cast(), read.max(0) as usize) };
    unsafe {
        libc::close(input);
        libc::close(output);
    }
    if read != FILE_BYTES as isize || wrote != read {
        return check(-1, "copy", to);
    }
    Ok(())
}

pub fn delete(item: &Path) -> io::Result<()> {
    let c = c_path(item)?;
    check(unsafe { libc::unlink(c.as_ptr()) }, "unlink", item)
}

pub fn remove_dir(dir: &Path) -> io::Result<()> {
    check(unsafe { libc::rmdir(c_path(dir)?.as_ptr()) }, "rmdir", dir)
}

/// A program that exits at once.
pub fn quick_binary() -> &'static Path {
    if Path::new("/usr/bin/true").exists() {
        Path::new("/usr/bin/true")
    } else {
        Path::new("/bin/true")
    }
}

pub fn write_at_start(file: &std::fs::File, block: &[u8]) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let wrote = unsafe { libc::pwrite(file.as_raw_fd(), block.as_ptr().cast(), block.len(), 0) };
    if wrote == block.len() as isize {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[derive(Clone, Copy)]
pub enum Flush {
    Fsync,
    #[cfg(target_os = "macos")]
    Full,
    #[cfg(target_os = "macos")]
    Barrier,
    #[cfg(target_os = "linux")]
    Data,
}

impl Flush {
    pub fn all() -> Vec<Flush> {
        #[cfg(target_os = "macos")]
        return vec![Flush::Fsync, Flush::Barrier, Flush::Full];
        #[cfg(target_os = "linux")]
        return vec![Flush::Fsync, Flush::Data];
    }

    pub fn name(self) -> &'static str {
        match self {
            Flush::Fsync => "fsync",
            #[cfg(target_os = "macos")]
            Flush::Full => "F_FULLFSYNC",
            #[cfg(target_os = "macos")]
            Flush::Barrier => "F_BARRIERFSYNC",
            #[cfg(target_os = "linux")]
            Flush::Data => "fdatasync",
        }
    }

    pub fn run(self, file: &std::fs::File) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: an open file descriptor.
        let result = unsafe {
            match self {
                Flush::Fsync => libc::fsync(fd),
                #[cfg(target_os = "macos")]
                Flush::Full => libc::fcntl(fd, libc::F_FULLFSYNC),
                #[cfg(target_os = "macos")]
                Flush::Barrier => libc::fcntl(fd, libc::F_BARRIERFSYNC),
                #[cfg(target_os = "linux")]
                Flush::Data => libc::fdatasync(fd),
            }
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// One call for the whole tree, against `copyfile`'s recursive clone, which
/// walks it: what plan 25's whole-folder clones choose between.
#[cfg(target_os = "macos")]
pub fn tree_clones(
    fixture: &Path,
    scratch: &Path,
    out: &mut Vec<crate::format::Measured>,
) -> Result<(), String> {
    let tree = fixture.join(TREE);
    let entries = crate::suites::walk_count(&tree).map_err(|e| e.to_string())?;
    let from = c_path(&tree).map_err(|e| e.to_string())?;
    for (id, title, flags) in [
        ("tree/clonefile", "clonefile on the folder", None),
        (
            "tree/copyfile",
            "copyfile with COPYFILE_CLONE and COPYFILE_RECURSIVE",
            Some(libc::COPYFILE_CLONE | libc::COPYFILE_ACL | libc::COPYFILE_RECURSIVE),
        ),
    ] {
        let to = scratch.join(id.replace('/', "-"));
        let dest = c_path(&to).map_err(|e| e.to_string())?;
        let (sample, done) = crate::measure::here(|| unsafe {
            match flags {
                None => {
                    libc::clonefile(from.as_ptr(), dest.as_ptr(), crate::suites::CLONE_NOFOLLOW)
                }
                Some(flags) => {
                    libc::copyfile(from.as_ptr(), dest.as_ptr(), std::ptr::null_mut(), flags)
                }
            }
        });
        check(done, id, &to).map_err(|e| e.to_string())?;
        let copied = crate::suites::walk_count(&to).map_err(|e| e.to_string())?;
        crate::suites::delete_fixture(&to)?;
        if copied != entries {
            return Err(format!("{id}: {copied} entries, not {entries}"));
        }
        out.push(super::measured(
            id.into(),
            title.into(),
            "Clone a node_modules folder",
            entries,
            sample,
            format!("{copied} entries"),
        ));
    }
    Ok(())
}
