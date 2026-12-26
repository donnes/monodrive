//! The system calls behind each operation: the system's Trash, renames that
//! never replace, copies that clone where the filesystem can, file locks,
//! and watching a file for changes.

use crate::cloud::Availability;
use crate::entries::{Kind, each_item};
use crate::os_ext::MetadataExt;
use crate::os_ext::OsStrExt;
use caseless::Caseless;
use serde::{Deserialize, Serialize};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use unicode_normalization::UnicodeNormalization;

#[cfg_attr(target_os = "macos", path = "disk/macos.rs")]
#[cfg_attr(target_os = "linux", path = "disk/linux.rs")]
#[cfg_attr(windows, path = "disk/windows.rs")]
mod platform;
pub use platform::barrier;
#[cfg(any(windows, all(target_os = "linux", feature = "rules")))]
pub use platform::forget_trashed;
#[cfg(windows)]
pub use platform::in_recycle_bin;
#[cfg(unix)]
pub(crate) use platform::peer_uid;
#[cfg(all(target_os = "linux", feature = "rules"))]
pub(crate) use platform::percent_encode;
#[cfg(target_os = "macos")]
pub(crate) use platform::swap;
#[cfg(windows)]
pub(crate) use platform::trashed_name;
pub use platform::unshared;
#[cfg(all(target_os = "linux", feature = "rules"))]
pub use platform::user_dirs;
pub use platform::{Watch, copy, free, home_trash, ignores_case};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use platform::{clone_whole, copy_each};
pub(crate) use platform::{clones, set_xattr, xattr};

/// Watches the immediate contents of an open folder until the guard is dropped.
#[cfg(unix)]
pub fn watch_folder(folder: &Path, changed: impl Fn() + Send + 'static) -> io::Result<Watch> {
    Watch::start(folder, OsStr::new(""), changed)
}

/// `(total, free)` bytes on the filesystem holding `path`, via `statvfs`.
#[cfg(unix)]
pub fn capacity(path: &Path) -> Option<(u64, u64)> {
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: an all-zero statvfs is valid, and the call writes only into it.
    let mut fs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut fs) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let total = (fs.f_blocks as u64).saturating_mul(fs.f_frsize as u64);
    #[allow(clippy::unnecessary_cast)]
    let free = (fs.f_bavail as u64).saturating_mul(fs.f_frsize as u64);
    Some((total, free))
}

/// Current real user ID (`getuid`).
#[cfg(unix)]
pub fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

/// Whether `path` is writable by this user (`access(..., W_OK)`).
#[cfg(unix)]
pub fn writable(path: &Path) -> bool {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: access only reads the NUL-terminated path.
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK) == 0 }
}

/// Local wall-clock time as `(year, month, day, hour, minute, second)`.
#[cfg(unix)]
pub fn local_time() -> (i32, u32, u32, u32, u32, u32) {
    // SAFETY: time and localtime_r write only into what they're given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        libc::localtime_r(&now, &mut tm);
    }
    (
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
        tm.tm_sec as u32,
    )
}

/// Which item a path holds. Renames, including into the Trash, keep it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    /// The item `meta` describes. On Windows metadata holds no file index,
    /// so the ids it gives only tell apart what its size and dates do too:
    /// `lookup` reads the real one.
    pub(crate) fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }

    /// The device and the item's number on it, 0 when that isn't known.
    pub fn parts(self) -> (u64, u64) {
        (self.dev, self.ino)
    }

    /// Whether it tells items apart, which one from `of` doesn't on Windows.
    pub(crate) fn known(self) -> bool {
        self.ino != 0
    }
}

/// What an item was like, to tell whether it changed since. A folder's
/// covers everything inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    entries: u64,
    size: u64,
    /// Every item's inode, size and modification time, mixed so that one
    /// edit changes it whatever the other times are.
    digest: u64,
}

impl Stamp {
    /// Whether it covers items inside a folder, which only a walk reads.
    pub fn holds_items(&self) -> bool {
        self.entries > 0
    }

    /// The stamp once the item itself went from `before` to `now`, as a
    /// rename may change its own times but nothing inside it, so a folder
    /// needn't be walked again.
    pub fn moved(self, before: &std::fs::Metadata, now: &std::fs::Metadata) -> Self {
        Self {
            entries: self.entries,
            size: self
                .size
                .wrapping_sub(before.size())
                .wrapping_add(now.size()),
            digest: self.digest.wrapping_sub(mix(before)).wrapping_add(mix(now)),
        }
    }
}

/// The item at `path` itself, not what a link there points to.
pub fn id(path: &Path) -> Option<FileId> {
    lookup(path).ok()
}

/// Like `id`, keeping the OS's reason when there's no item.
#[cfg(unix)]
pub fn lookup(path: &Path) -> io::Result<FileId> {
    std::fs::symlink_metadata(path).map(|meta| FileId::of(&meta))
}

/// Like `id`, keeping the OS's reason when there's no item. Windows gives
/// a file's index only through an open handle.
#[cfg(windows)]
pub fn lookup(path: &Path) -> io::Result<FileId> {
    platform::file_id(path)
}

/// The item at `path` and its stamp.
pub fn stamp(path: &Path) -> io::Result<(FileId, Stamp)> {
    Ok(inspect(path)?.found)
}

pub struct Inspection {
    pub found: (FileId, Stamp),
    /// What `tally` counts, or `None` when an item couldn't be read.
    pub tally: Option<(u64, u64)>,
}

/// The item at `path`, its stamp and its tally, from one walk. A folder is
/// walked whole, without following links. For the stamp, a subfolder that
/// can't be read counts as empty, and so does a cloud placeholder folder,
/// which listing would download.
pub fn inspect(path: &Path) -> io::Result<Inspection> {
    let meta = std::fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let id = FileId::of(&meta);
    #[cfg(windows)]
    let id = lookup(path)?;
    let mut stamp = Stamp {
        entries: 0,
        size: meta.size(),
        digest: mix(&meta),
    };
    let mut bytes = if meta.is_file() { meta.len() } else { 0 };
    let mut complete = true;
    let mut folders = Vec::new();
    if listable(&meta) {
        folders.push(path.to_path_buf());
    }
    while let Some(folder) = folders.pop() {
        let listed = each_item(&folder, |item| {
            let Ok(item) = item else {
                complete = false;
                return Ok(());
            };
            let size = if item.kind == Kind::Dir {
                let inside = folder.join(OsStr::from_bytes(item.name));
                // Bulk listings omit folder sizes, and the journal keeps
                // stamps made with lstat's. Windows reports zero either way.
                let size = if cfg!(unix) {
                    match std::fs::symlink_metadata(&inside) {
                        Ok(meta) => meta.size(),
                        Err(_) => {
                            complete = false;
                            return Ok(());
                        }
                    }
                } else {
                    item.size
                };
                if Availability::from_flags(item.flags).is_local() {
                    folders.push(inside);
                }
                size
            } else {
                if item.kind == Kind::File {
                    bytes += item.size;
                }
                item.size
            };
            stamp.entries += 1;
            stamp.size += size;
            let (seconds, nanoseconds) = item.modified;
            stamp.digest = stamp.digest.wrapping_add(mix_parts(
                item.inode,
                size,
                seconds as u64,
                nanoseconds as u64,
            ));
            Ok(())
        });
        complete &= listed.is_ok();
    }
    Ok(Inspection {
        found: (id, stamp),
        tally: complete.then_some((stamp.entries, bytes)),
    })
}

/// A file's identity and stamp, read from what `file` has open, as
/// `stamp` reads them from a path.
pub fn stamp_open(file: &std::fs::File) -> io::Result<(FileId, Stamp)> {
    let meta = file.metadata()?;
    if meta.is_dir() {
        return Err(io::Error::other("a folder, not a file"));
    }
    let stamp = Stamp {
        entries: 0,
        size: meta.size(),
        digest: mix(&meta),
    };
    #[cfg(unix)]
    let id = FileId::of(&meta);
    #[cfg(windows)]
    let id = platform::open_file_id(file)?;
    Ok((id, stamp))
}

/// One item's share of a stamp's digest. Summed, so the order a folder lists
/// in doesn't matter; std's hasher isn't stable across releases, and the
/// journal keeps stamps.
fn mix(meta: &std::fs::Metadata) -> u64 {
    mix_parts(
        meta.ino(),
        meta.size(),
        meta.mtime() as u64,
        meta.mtime_nsec() as u64,
    )
}

fn mix_parts(inode: u64, size: u64, seconds: u64, nanoseconds: u64) -> u64 {
    [inode, size, seconds, nanoseconds]
        .into_iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, part| {
            (hash ^ part).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

/// Moves `path` to its volume's Trash and returns where it landed. Fails
/// rather than deleting when the volume has no Trash.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn trash(path: &Path) -> Result<PathBuf, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(landed) = test_trash(path) {
        return landed;
    }
    platform::trash(path)
}

/// The Trashes at the top of the volume mounted at `top` that hold the
/// user's items, as the platform names them.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn volume_trashes(top: &Path) -> Vec<PathBuf> {
    #[cfg(test)]
    if let Some(trash) = test_trashes(&top.join("item")).find(|trash| trash.starts_with(top)) {
        return vec![trash];
    }
    platform::volume_trashes(top)
}

/// Whether `dir` is a Trash `volume_trashes` names at the top of its volume.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn in_volume_trash(dir: &Path) -> bool {
    dir.ancestors()
        .skip(1)
        .take(3)
        .any(|top| volume_trashes(top).iter().any(|trash| trash == dir))
}

/// Looks through the Trash of the volume `original` was on for the item
/// `id`, passing over what `taken` says another item already is: after a
/// crash, the only record of where it went. Hard links share an `id`.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn find_in_trash(
    id: FileId,
    original: &Path,
    taken: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(found) = test_trashes(original)
        .filter_map(|trash| std::fs::read_dir(trash).ok())
        .flatten()
        .filter_map(Result::ok)
        .map(|item| item.path())
        .find(|path| self::id(path) == Some(id) && !taken(path))
    {
        return Some(found);
    }
    platform::find_in_trash(id, original, taken)
}

/// Why `name` can't name an item, if it can't. APFS and HFS+ both take 255
/// UTF-16 units. On Windows `\` and `C:` make paths too, and `a:b` names a
/// hidden stream of `a`.
pub fn check_name(name: &str) -> Result<(), String> {
    const NOT_IN_NAMES: &[char] = if cfg!(windows) {
        &['/', '\0', '\\', ':']
    } else {
        &['/', '\0']
    };
    if name.is_empty() || name == "." || name == ".." || name.contains(NOT_IN_NAMES) {
        return Err(format!("{name:?} can't be a name."));
    }
    if name.encode_utf16().count() > 255 {
        return Err("Names can be at most 255 characters.".into());
    }
    Ok(())
}

/// Renames `from` to `to`, failing if `to` already exists, even as another
/// link to the same file.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (c_from, c_to) = (c_path(from)?, c_path(to)?);
    let Err(error) = platform::rename_excl(&c_from, &c_to) else {
        return Ok(());
    };
    // A volume that won't respell a name in place sees `to` as taken, by
    // the item itself, so there's nothing to replace.
    if error.kind() == io::ErrorKind::AlreadyExists && respelled(from, to) && id(to) == id(from) {
        return std::fs::rename(from, to);
    }
    Err(error)
}

/// Renames `from` to `to` without replacing, updating `stamp` without walking
/// a folder's contents again.
pub fn shift_rename(from: &Path, to: &Path, stamp: Stamp) -> io::Result<Stamp> {
    let before = stamp
        .holds_items()
        .then(|| std::fs::symlink_metadata(from).ok())
        .flatten();
    rename_new(from, to)?;
    let now = before.and_then(|before| Some((before, std::fs::symlink_metadata(to).ok()?)));
    Ok(match now {
        Some((before, now)) => stamp.moved(&before, &now),
        None => self::stamp(to).map_or(stamp, |(_, now)| now),
    })
}

/// Moves the item at `from`, stamped `stamp`, to the new path `to`, or to its
/// volume's Trash without one. Returns where it went and its stamp there.
/// `from_trash` says it leaves the Trash, which stops listing it.
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub fn shift(
    from: &Path,
    to: Option<&Path>,
    stamp: Stamp,
    from_trash: bool,
) -> Result<(PathBuf, Stamp), String> {
    // A folder's own share of its stamp is swapped after the move rather
    // than walking what it holds again; anything else takes one lstat
    // either way.
    let before = stamp
        .holds_items()
        .then(|| std::fs::symlink_metadata(from).ok())
        .flatten();
    let to = match to {
        Some(to) => {
            rename_new(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
            #[cfg(not(target_os = "macos"))]
            if from_trash {
                forget_trashed(from);
            }
            #[cfg(target_os = "macos")]
            let _ = from_trash;
            to.to_path_buf()
        }
        None => trash(from)?,
    };
    let now = before.and_then(|before| Some((before, std::fs::symlink_metadata(&to).ok()?)));
    let stamp = match now {
        Some((before, now)) => stamp.moved(&before, &now),
        None => self::stamp(&to).map_or(stamp, |(_, now)| now),
    };
    Ok((to, stamp))
}

/// Whether `to` names what `from` does, in the same folder, spelled with
/// another case or normalization.
pub fn respelled(from: &Path, to: &Path) -> bool {
    let name = |path: &Path| {
        path.file_name()
            .and_then(OsStr::to_str)
            .map(|name| name_key(name, true))
    };
    from.parent() == to.parent() && from != to && name(from).is_some() && name(from) == name(to)
}

/// How far a copy has got, and whether to stop it.
pub struct Meter<'a> {
    pub copied: &'a AtomicU64,
    pub cancel: &'a AtomicBool,
}

/// How many items are inside `path`, and the bytes in its files: what a
/// complete copy has the same of. A cloud placeholder folder counts as
/// empty, as in `stamp`.
pub fn tally(path: &Path) -> io::Result<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path)?;
    let mut tally = (0, if meta.is_file() { meta.len() } else { 0 });
    let mut folders = Vec::new();
    if listable(&meta) {
        folders.push(path.to_path_buf());
    }
    while let Some(folder) = folders.pop() {
        each_item(&folder, |item| {
            let item = item?;
            tally.0 += 1;
            if item.kind == Kind::File {
                tally.1 += item.size;
            } else if item.kind == Kind::Dir && Availability::from_flags(item.flags).is_local() {
                folders.push(folder.join(OsStr::from_bytes(item.name)));
            }
            Ok(())
        })?;
    }
    Ok(tally)
}

/// Whether `file` and the item at `path` are on one volume, where a
/// `barrier` on one orders it ahead of a change to the other. Windows
/// names a volume only through an open handle.
pub fn same_volume(file: &File, path: &Path) -> bool {
    #[cfg(unix)]
    let volumes = (
        file.metadata().map(|meta| meta.dev()),
        std::fs::metadata(path).map(|meta| meta.dev()),
    );
    #[cfg(windows)]
    let volumes = (
        platform::open_file_id(file).map(|id| id.dev),
        platform::file_id(path).map(|id| id.dev),
    );
    matches!(volumes, (Ok(a), Ok(b)) if a == b)
}

/// Replaces the file at `path` with `bytes` whole. They're written under a
/// name of this writer's own and reach the disk before the rename, so
/// neither a crash nor a power cut leaves half a file or an empty one.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{n}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let mut file = File::create(&tmp)?;
    file.write_all(bytes).and_then(|()| file.sync_all())?;
    std::fs::rename(&tmp, path)
}

/// Which write of a file this is: each is a new file, so no two are alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    id: FileId,
    size: u64,
    modified: (i64, i64),
}

/// A file several processes change with `replace_shared`, as one write left it.
pub fn read_shared(path: &Path) -> Option<(Vec<u8>, Written)> {
    read_shared_strict(path).ok().flatten()
}

/// Like `read_shared`, but distinguishes missing (`Ok(None)`) from unreadable
/// (`Err`), so lists that must never be overwritten on a read error refuse.
pub fn read_shared_strict(path: &Path) -> Result<Option<(Vec<u8>, Written)>, String> {
    use std::io::Read as _;
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let written = Written {
        id: FileId::of(&meta),
        size: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
    };
    Ok(Some((bytes, written)))
}

/// Holds the lock that covers changing the file at `path`, which every
/// process takes, until it's dropped. Makes the file's folder.
pub fn lock_shared(path: &Path) -> Result<File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let lock = path.with_extension("lock");
    File::create(&lock)
        .and_then(|file| file.lock().map(|()| file))
        .map_err(|e| format!("{}: {e}", lock.display()))
}

/// Writes `bytes` over the write `was` under the file's lock. False, with
/// nothing written, when another process has written since.
pub fn replace_shared(path: &Path, was: Option<Written>, bytes: &[u8]) -> Result<bool, String> {
    let _held = lock_shared(path)?;
    if read_shared(path).map(|(_, written)| written) != was {
        return Ok(false);
    }
    replace_file(path, bytes)
        .map(|()| true)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Replaces `path` with `bytes` under the file's lock, even if it didn't read.
pub fn overwrite_shared(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let _held = lock_shared(path)?;
    replace_file(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether someone holds the file at `path` locked, as Cargo does its
/// `.cargo-lock` while it builds. Tries for a shared lock without waiting,
/// and lets it go at once.
pub fn is_locked(path: &Path) -> bool {
    File::open(path).is_ok_and(|file| {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd as _;
            // SAFETY: the descriptor is open for this call, and closing the
            // file releases what it took.
            let taken = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
            taken != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)
        }
        #[cfg(windows)]
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    })
}

/// The folders directly in `dir`, without following links, by name.
pub fn folders_in(dir: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders
}

/// The volume `path` is on.
#[cfg(unix)]
pub fn volume(path: &Path) -> io::Result<u64> {
    std::fs::symlink_metadata(path).map(|meta| meta.dev())
}

/// The volume `path` is on, as a link to it is: through folders mounted
/// from other volumes and junctions to them, a share for a server's files.
#[cfg(windows)]
pub fn volume(path: &Path) -> io::Result<u64> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let meta = std::fs::symlink_metadata(path)?;
    platform::volume(
        &std::path::absolute(path)?,
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0,
    )
}

/// `name` as a volume compares names: whatever its Unicode normalization,
/// and where it `ignores_case`, with Unicode's full case folding, which
/// matches σ with ς and ß with ss where lowercasing doesn't. It may match
/// more than the volume does, which only refuses more.
pub fn name_key(name: &str, ignores_case: bool) -> String {
    if ignores_case {
        name.nfd().default_case_fold().nfd().collect()
    } else {
        name.nfd().collect()
    }
}

/// Puts a pipe descriptor into non-blocking mode so polling bounds waits.
#[cfg(unix)]
pub fn set_nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    // SAFETY: `fd` is an open descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is open and `flags | O_NONBLOCK` is a valid flag mask.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Waits up to `timeout_ms` ms for `fd` to become readable or writable.
/// Returns `Ok(true)` if ready or closed/errored, `Ok(false)` on timeout.
#[cfg(unix)]
pub fn poll_fd(fd: std::os::fd::RawFd, writable: bool, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd,
        events: if writable {
            libc::POLLOUT
        } else {
            libc::POLLIN
        },
        revents: 0,
    };
    // SAFETY: `pfd` points to one valid `pollfd` for the duration of the call.
    let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(err);
    }
    Ok(ready > 0)
}

/// Where a test's own Trash goes in `dir`, as a volume's `.Trashes/<uid>`.
#[cfg(any(test, feature = "test-support"))]
pub fn test_trash_in(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    #[cfg(windows)]
    let uid = 0;
    dir.join(".Trashes").join(uid.to_string())
}

/// The test Trashes above `path`, nearest first, then the shared one when
/// `path` is in the temp folder.
#[cfg(any(test, feature = "test-support"))]
fn test_trashes(path: &Path) -> impl Iterator<Item = PathBuf> {
    path.ancestors()
        .skip(1)
        .filter(|dir| dir.parent().is_some())
        .map(test_trash_in)
        .filter(|trash| trash.is_dir())
        .chain(shared_test_trash(path))
        .collect::<Vec<_>>()
        .into_iter()
}

/// The Trash in the temp folder for what a test trashes there without a
/// Trash of its own, so tests never fill the user's Trash or Recycle Bin.
/// Made on first use, on the temp folder's volume.
#[cfg(any(test, feature = "test-support"))]
fn shared_test_trash(path: &Path) -> Option<PathBuf> {
    let temp = crate::paths::canonical(std::env::temp_dir()).ok()?;
    let folder = crate::paths::canonical(path.parent()?).ok()?;
    if !folder.starts_with(&temp) {
        return None;
    }
    let trash = temp.join(".Trash-monodrive-tests");
    std::fs::create_dir_all(&trash).ok()?;
    Some(trash)
}

/// In tests, a temp folder holding `.Trashes/<uid>` is a volume with a
/// Trash of its own: what's in it goes there instead of the user's Trash,
/// numbered when its name is taken; anything else in the temp folder goes
/// to the shared test Trash. On Windows the temp folder shares its drive's
/// Recycle Bin with the user's files, so a test trashing elsewhere fails.
/// The app's tests get this through the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
fn test_trash(path: &Path) -> Option<Result<PathBuf, String>> {
    let Some(trash) = test_trashes(path).next() else {
        return cfg!(windows).then(|| {
            Err(format!(
                "{}: a test trashes only into a Trash of its own.",
                path.display()
            ))
        });
    };
    let name = path.file_name()?;
    // Tests running at once share a Trash, so a free name can be taken
    // before the move.
    let mut tries = 0;
    loop {
        let landed = free_name(&trash.join(name));
        match rename_new(path, &landed) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 64 => tries += 1,
            moved => {
                return Some(
                    moved
                        .map(|()| landed)
                        .map_err(|e| format!("{}: {e}", path.display())),
                );
            }
        }
    }
}

/// A folder whose items are on this Mac, so listing it downloads nothing.
fn listable(meta: &std::fs::Metadata) -> bool {
    meta.is_dir() && crate::cloud::Availability::of(meta).is_local()
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

/// A flock held on a file, let go when dropped.
pub struct Lock(File);

/// Waits for the lock on the file at `path`, making the file if it's missing.
pub(crate) fn lock(path: &Path) -> io::Result<Lock> {
    platform::lock(path, true)
}

/// The lock on the file at `path`, or `WouldBlock` while someone holds it.
pub fn try_lock(path: &Path) -> io::Result<Lock> {
    platform::lock(path, false)
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file isn't enough: a process being spawned holds a
        // copy of every open file until it starts, and the lock stays
        // with that copy.
        #[cfg(unix)]
        // SAFETY: the file is open for the call.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN)
        };
        #[cfg(windows)]
        let _ = self.0.unlock();
    }
}

/// `path` if nothing's there, else Finder's next free name for it:
/// "untitled folder 2", "untitled folder 3" and on.
pub fn free_name(path: &Path) -> PathBuf {
    match id(path) {
        None => path.to_path_buf(),
        Some(_) => numbered(path).unwrap_or_else(|| path.to_path_buf()),
    }
}

/// `path` as "name 2.ext", "name 3.ext" and on: the first that's free.
pub fn numbered(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    (2..).find_map(|n: u32| {
        let free = path.with_file_name(numbered_name(name, n));
        id(&free).is_none().then_some(free)
    })
}

/// `name` as "name 2.ext".
pub fn numbered_name(name: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    format!("{stem} {n}{ext}")
}

#[cfg(unix)]
pub const O_NONBLOCK: i32 = libc::O_NONBLOCK;

/// Waits for the child `pid` to exit without reaping it, so its pid can't
/// be reused before `stop` or `wait` reaps it.
#[cfg(unix)]
pub fn exited(pid: u32) {
    loop {
        // SAFETY: `info` is a valid siginfo_t for waitid to fill.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits on our own child; WNOWAIT leaves it to be reaped.
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if r == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Sends SIGTERM or SIGKILL to an unreaped child (or its process group).
#[cfg(unix)]
pub fn signal_process(pid: u32, group: bool, force: bool) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: caller ensures `pid` is an unreaped child of this process.
    unsafe {
        if group {
            libc::killpg(pid, sig);
        } else {
            libc::kill(pid, sig);
        }
    }
}

/// Polls up to 4 descriptors for readability/hangup with `timeout_ms` (`< 0` waits indefinitely).
/// Returns a bitmask of ready indices.
#[cfg(unix)]
pub fn poll_fds(fds: &[std::os::fd::RawFd], timeout_ms: i32) -> io::Result<u8> {
    let count = fds.len().min(4);
    let mut entries = [libc::pollfd {
        fd: -1,
        events: libc::POLLIN,
        revents: 0,
    }; 4];
    for (slot, &fd) in entries.iter_mut().zip(fds.iter().take(count)) {
        slot.fd = fd;
    }
    let deadline = (timeout_ms >= 0)
        .then(|| std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64));
    loop {
        let wait = match deadline {
            None => -1,
            Some(until) => until
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .min(i32::MAX as u128) as i32,
        };
        // SAFETY: `entries[..count]` are valid pollfd structs for open descriptors.
        let r = unsafe { libc::poll(entries.as_mut_ptr(), count as libc::nfds_t, wait) };
        if r < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let mut mask = 0u8;
        for (i, entry) in entries.iter().take(count).enumerate() {
            if entry.revents != 0 {
                mask |= 1u8 << i;
            }
        }
        return Ok(mask);
    }
}

/// Reads from an open descriptor, retrying on EINTR.
#[cfg(unix)]
pub fn read_fd(fd: std::os::fd::RawFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: `fd` is open and `buf` is writable for `buf.len()` bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(n as usize);
    }
}

/// Writes to an open descriptor, retrying on EINTR.
#[cfg(unix)]
pub fn write_fd(fd: std::os::fd::RawFd, buf: &[u8]) -> io::Result<usize> {
    loop {
        // SAFETY: `fd` is open and `buf` is readable for `buf.len()` bytes.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(n as usize);
    }
}

/// Waits for the child `pid` to exit; the `Child` holding its handle keeps
/// the pid from being reused meanwhile.
#[cfg(windows)]
pub(crate) fn exited(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: plain calls on a handle opened and closed here.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !process.is_null() {
            WaitForSingleObject(process, INFINITE);
            CloseHandle(process);
        }
    }
}

/// Windows runs what its extension says it can.
#[cfg(windows)]
pub fn executable(path: &Path) -> bool {
    let runs = path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        ["exe", "com", "bat", "cmd"]
            .iter()
            .any(|runnable| ext.eq_ignore_ascii_case(runnable))
    });
    runs && std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

#[cfg(unix)]
pub fn executable(path: &Path) -> bool {
    use crate::os_ext::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_lock_is_free_once_dropped_though_a_copy_of_its_file_is_still_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("owner.lock");
        let held = try_lock(&path).unwrap();
        // What a process being spawned meanwhile holds until it starts.
        let copy = held.0.try_clone().unwrap();
        drop(held);
        assert!(try_lock(&path).is_ok());
        drop(copy);
    }

    /// `stamp` and `tally` as they were before the bulk walk: `read_dir` and
    /// an `lstat` per item. Stamps the journal kept were made this way.
    fn by_lstat(path: &Path) -> (Stamp, (u64, u64)) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        let mut stamp = Stamp {
            entries: 0,
            size: meta.size(),
            digest: mix(&meta),
        };
        let mut tally = (0, 0);
        let mut folders = vec![path.to_path_buf()];
        while let Some(folder) = folders.pop() {
            let Ok(items) = std::fs::read_dir(&folder) else {
                continue;
            };
            for item in items.filter_map(Result::ok) {
                let meta = item.metadata().unwrap();
                stamp.entries += 1;
                stamp.size += meta.size();
                stamp.digest = stamp.digest.wrapping_add(mix(&meta));
                tally.0 += 1;
                if meta.is_file() {
                    tally.1 += meta.len();
                }
                if listable(&meta) {
                    folders.push(item.path());
                }
            }
        }
        (stamp, tally)
    }

    #[test]
    fn the_bulk_walk_stamps_and_tallies_as_lstat_did() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::canonical(dir.path()).unwrap().join("tree");
        for folder in ["a/b/c", "a/empty", "d"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for (i, file) in [
            "a/one.txt",
            "a/b/two.bin",
            "a/b/c/three",
            "d/four.md",
            "five",
        ]
        .iter()
        .enumerate()
        {
            std::fs::write(root.join(file), vec![7u8; 1_000 * i + 3]).unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("one.txt", root.join("a/link")).unwrap();
            std::os::unix::fs::symlink("a long way to nowhere", root.join("dangling")).unwrap();
            let fifo = c_path(&root.join("d/pipe")).unwrap();
            // SAFETY: a NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        }
        // Enough items in one folder for more than one bulk call's buffer.
        for i in 0..3_000 {
            std::fs::write(
                root.join(format!("d/item with a fairly long name {i}")),
                "x",
            )
            .unwrap();
        }
        let (stamp_before, tally_before) = by_lstat(&root);
        let (_, now) = stamp(&root).unwrap();
        // Journals kept stamps made by `lstat` only on Unix.
        #[cfg(unix)]
        assert_eq!(now, stamp_before);
        assert_eq!(now.entries, stamp_before.entries);
        assert_eq!(tally(&root).unwrap(), tally_before);
        assert_eq!(inspect(&root).unwrap().tally, Some(tally_before));
        assert_eq!(inspect(&root.join("five")).unwrap().tally, Some((0, 4003)));
        assert_eq!(now.entries, if cfg!(unix) { 3_013 } else { 3_010 });
    }

    /// One change made inside a stamped folder.
    #[derive(Clone, Debug)]
    enum Change {
        Nothing,
        /// The same length of other bytes, modified this long after.
        Rewrite(proptest::sample::Index, (u64, u32)),
        Add(proptest::sample::Index, bool),
        /// Renamed out of the folder.
        Remove(proptest::sample::Index),
        /// Renamed into this folder, or within its own.
        Rename(proptest::sample::Index, proptest::sample::Index),
    }

    fn change() -> impl proptest::strategy::Strategy<Value = Change> {
        use proptest::prelude::*;
        let later = prop_oneof![
            (Just(0u64), 1..1_000_000_000u32),
            (1..1_000_000u64, 0..1_000_000_000u32),
        ];
        prop_oneof![
            1 => Just(Change::Nothing),
            2 => (any::<prop::sample::Index>(), later).prop_map(|(i, t)| Change::Rewrite(i, t)),
            1 => (any::<prop::sample::Index>(), any::<bool>()).prop_map(|(i, d)| Change::Add(i, d)),
            1 => any::<prop::sample::Index>().prop_map(Change::Remove),
            2 => (any::<prop::sample::Index>(), any::<prop::sample::Index>())
                .prop_map(|(i, to)| Change::Rename(i, to)),
        ]
    }

    /// Sets the modification time of the file or folder at `path`.
    pub(crate) fn set_modified(path: &Path, (seconds, nanoseconds): (u64, u32)) {
        let at = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanoseconds);
        #[cfg(unix)]
        let file = File::open(path).unwrap();
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
            };
            File::options()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .unwrap()
        };
        file.set_modified(at).unwrap();
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// A folder's stamp changes with any one change inside it and only
        /// then, and a stamp carried through a move of the folder itself
        /// is the one it would be stamped with afresh.
        #[test]
        #[cfg_attr(windows, ignore = "NTFS moves a folder's time on only some while after a change inside")]
        fn a_folder_stamp_sees_any_change_inside_and_survives_a_move(
            tree in proptest::collection::vec(
                (
                    proptest::prelude::any::<proptest::sample::Index>(),
                    proptest::prelude::any::<bool>(),
                    0..64usize,
                ),
                0..8,
            ),
            change in change(),
            moved_later in (1..1_000u64, 0..1_000_000_000u32),
        ) {
            const MADE: (u64, u32) = (1_600_000_000, 0);
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("root");
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("first"), "x").unwrap();
            let mut folders = vec![root.clone()];
            let mut files = vec![root.join("first")];
            for (n, (parent, folder, size)) in tree.into_iter().enumerate() {
                let path = parent.get(&folders).join(n.to_string());
                if folder {
                    std::fs::create_dir(&path).unwrap();
                    folders.push(path);
                } else {
                    std::fs::write(&path, vec![b'x'; size]).unwrap();
                    files.push(path);
                }
            }
            for path in folders.iter().chain(&files) {
                set_modified(path, MADE);
            }
            let (_, before) = stamp(&root).unwrap();
            let entries: Vec<&PathBuf> = folders[1..].iter().chain(&files).collect();
            match &change {
                Change::Nothing => {}
                Change::Rewrite(file, (seconds, nanoseconds)) => {
                    let file = file.get(&files);
                    let size = std::fs::read(file).unwrap().len();
                    std::fs::write(file, vec![b'y'; size]).unwrap();
                    set_modified(file, (MADE.0 + seconds, *nanoseconds));
                }
                Change::Add(folder, true) => {
                    std::fs::create_dir(folder.get(&folders).join("new")).unwrap();
                }
                Change::Add(folder, false) => {
                    std::fs::write(folder.get(&folders).join("new"), "").unwrap();
                }
                Change::Remove(entry) => {
                    std::fs::rename(entry.get(&entries), dir.path().join("gone")).unwrap();
                }
                Change::Rename(entry, to) => {
                    let entry = entry.get(&entries);
                    let into: Vec<&PathBuf> =
                        folders.iter().filter(|folder| !folder.starts_with(entry)).collect();
                    std::fs::rename(entry, to.get(&into).join("renamed")).unwrap();
                }
            }
            let (_, after) = stamp(&root).unwrap();
            if matches!(change, Change::Nothing) {
                proptest::prop_assert_eq!(after, before);
            } else {
                proptest::prop_assert_ne!(after, before);
            }

            let was = std::fs::symlink_metadata(&root).unwrap();
            let moved = dir.path().join("moved");
            std::fs::rename(&root, &moved).unwrap();
            set_modified(&moved, (MADE.0 + moved_later.0, moved_later.1));
            let now = std::fs::symlink_metadata(&moved).unwrap();
            proptest::prop_assert_eq!(after.moved(&was, &now), stamp(&moved).unwrap().1);
        }
    }
}
