//! Linux's side of `disk`: the freedesktop.org Trash, `renameat2`, copies
//! through `FICLONE` and `copy_file_range`, `flock` and inotify.

#[cfg(feature = "rules")]
use super::numbered_name;
use super::{Lock, Meter, c_path, id};
#[cfg(feature = "rules")]
use std::collections::HashMap;
#[cfg(feature = "rules")]
use std::ffi::OsString;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// `~/.config/user-dirs.dirs`, as `xdg-user-dirs` writes it.
#[cfg(feature = "rules")]
pub fn user_dirs(home: &Path) -> HashMap<String, PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let Ok(text) = std::fs::read_to_string(config.join("user-dirs.dirs")) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim().strip_prefix("XDG_")?.strip_suffix("_DIR")?;
            let value = value.trim().trim_matches('"');
            let path = if let Some(relative) = value.strip_prefix("$HOME/") {
                home.join(relative.trim_start_matches('/'))
            } else if value == "$HOME" {
                home.to_path_buf()
            } else {
                PathBuf::from(value)
            };
            path.is_absolute().then(|| (key.to_owned(), path))
        })
        .collect()
}

/// Moves `path` into the Trash the freedesktop.org Trash specification gives
/// its filesystem, writing the `.trashinfo` file managers read for Put Back
/// first, as the specification asks.
#[cfg(feature = "rules")]
pub(super) fn trash(path: &Path) -> Result<PathBuf, String> {
    let fail = |e: io::Error| format!("{}: {e}", path.display());
    let path = std::path::absolute(path).map_err(fail)?;
    let dev = std::fs::symlink_metadata(&path).map_err(fail)?.dev();
    let trash = trash_for(&path, dev).ok_or_else(|| {
        format!(
            "{}: its filesystem has no Trash, so it wasn't moved.",
            path.display()
        )
    })?;
    let files = trash.root.join("files");
    let info = trash.root.join("info");
    // The root is checked before anything is made inside it.
    for (dir, recursive) in [(&trash.root, true), (&files, false), (&info, false)] {
        let made = std::fs::DirBuilder::new()
            .recursive(recursive)
            .mode(0o700)
            .create(dir);
        match made {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                return Err(format!("{}: {e}", dir.display()));
            }
            _ => owned_folder(dir)?,
        }
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("{}: can't be moved to the Trash.", path.display()))?
        .to_os_string();
    let original = match &trash.top {
        Some(top) => path.strip_prefix(top).unwrap_or(&path),
        None => &path,
    };
    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode(original.as_os_str().as_bytes()),
        deletion_date()
    );
    for n in 1u32.. {
        let landed_name = match n {
            1 => name.clone(),
            n => OsString::from(numbered_name(&name.to_string_lossy(), n)),
        };
        let mut info_name = landed_name.clone();
        info_name.push(".trashinfo");
        let info_path = info.join(&info_name);
        let mut file = match File::options()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", info_path.display())),
        };
        let landed = files.join(&landed_name);
        let moved = file
            .write_all(record.as_bytes())
            .and_then(|()| super::rename_new(&path, &landed));
        match moved {
            Ok(()) => return Ok(landed),
            Err(e) => {
                remove_record(&info_path);
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(fail(e));
                }
            }
        }
    }
    unreachable!("names run out before numbers do")
}

/// Refuses a Trash folder that's a link or someone else's, which would
/// hand what's trashed to whoever made it.
#[cfg(feature = "rules")]
fn owned_folder(dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    if meta.is_dir() && meta.uid() == uid {
        Ok(())
    } else {
        Err(format!(
            "{}: isn't a Trash folder of yours, so nothing was moved.",
            dir.display()
        ))
    }
}

#[cfg(feature = "rules")]
struct TrashDir {
    root: PathBuf,
    /// The top of the filesystem a Trash there records paths under, or
    /// `None` for the home Trash, which records absolute paths.
    top: Option<PathBuf>,
}

/// The home Trash, `$XDG_DATA_HOME/Trash`.
fn home_trash_root() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))?;
    Some(data.join("Trash"))
}

/// Where Empty Trash erases from and the window lists the Trash: the home
/// Trash's `files`.
pub fn home_trash() -> Option<PathBuf> {
    home_trash_root().map(|root| root.join("files"))
}

/// The Trashes at the top of a filesystem mounted at `top` that hold the
/// user's items: the shared `.Trash/<uid>` and `.Trash-<uid>`, each its
/// `files`.
#[cfg(feature = "rules")]
pub(super) fn volume_trashes(top: &Path) -> Vec<PathBuf> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() }.to_string();
    [
        top.join(".Trash").join(&uid),
        top.join(format!(".Trash-{uid}")),
    ]
    .into_iter()
    .map(|root| root.join("files"))
    .filter(|files| owned_folder(files).is_ok())
    .collect()
}

/// The `.trashinfo` the specification keeps beside an item in a Trash's
/// `files`, for an item at `landed`.
#[cfg(feature = "rules")]
fn trash_info(landed: &Path) -> Option<PathBuf> {
    let files = landed.parent()?;
    let mut name = landed.file_name()?.to_os_string();
    name.push(".trashinfo");
    (files.file_name()? == "files")
        .then(|| files.parent().map(|root| root.join("info").join(name)))?
}

/// Removes the `.trashinfo` of an item that left the Trash at `landed`:
/// erased, put back or undone.
#[cfg(feature = "rules")]
pub fn forget_trashed(landed: &Path) {
    if let Some(info) = trash_info(landed) {
        remove_record(&info);
    }
}

#[cfg(feature = "rules")]
#[expect(
    clippy::disallowed_methods,
    reason = "a .trashinfo record, never the user's file"
)]
fn remove_record(info: &Path) {
    if info.extension().is_some_and(|ext| ext == "trashinfo") {
        let _ = std::fs::remove_file(info);
    }
}

/// The Trash for an item on the filesystem `dev`: the home Trash when it's
/// on the same one, else one at the top of the item's filesystem.
#[cfg(feature = "rules")]
fn trash_for(path: &Path, dev: u64) -> Option<TrashDir> {
    let home = home_trash_root()?;
    let home_dev = home
        .ancestors()
        .find_map(|dir| std::fs::metadata(dir).ok())
        .map(|meta| meta.dev());
    if home_dev == Some(dev) {
        return Some(TrashDir {
            root: home,
            top: None,
        });
    }
    let top = mount_top(path, dev)?;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let shared = top.join(".Trash");
    let usable = std::fs::symlink_metadata(&shared)
        .is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & libc::S_ISVTX != 0);
    let root = if usable {
        shared.join(uid.to_string())
    } else {
        top.join(format!(".Trash-{uid}"))
    };
    Some(TrashDir {
        root,
        top: Some(top),
    })
}

/// The highest folder above `path` still on the filesystem `dev`.
#[cfg(feature = "rules")]
fn mount_top(path: &Path, dev: u64) -> Option<PathBuf> {
    path.ancestors()
        .skip(1)
        .take_while(|dir| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.dev() == dev))
        .last()
        .map(Path::to_path_buf)
}

/// Percent-encodes a path as the Trash specification's `Path` key and
/// `file:` URIs ask, keeping the slashes.
#[cfg(feature = "rules")]
pub(crate) fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Now in local time, as the specification's `DeletionDate` asks.
#[cfg(feature = "rules")]
fn deletion_date() -> String {
    // SAFETY: time and localtime_r write only into what they're given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        libc::localtime_r(&now, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(feature = "rules")]
pub(super) fn find_in_trash(
    id: super::FileId,
    original: &Path,
    taken: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let files = trash_for(original, id.dev)?.root.join("files");
    std::fs::read_dir(files)
        .ok()?
        .filter_map(Result::ok)
        .map(|item| item.path())
        .find(|path| super::id(path) == Some(id) && !taken(path))
}

pub(super) fn rename_excl(from: &CString, to: &CString) -> io::Result<()> {
    // SAFETY: both are NUL-terminated paths that outlive the call.
    let renamed = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if renamed == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // Some filesystems (FAT, many network ones) don't take the flag. Checking
    // first leaves a moment for another process to make `to`.
    if error.raw_os_error() == Some(libc::EINVAL) {
        let to = Path::new(OsStr::from_bytes(to.as_bytes()));
        if id(to).is_some() {
            return Err(io::Error::from_raw_os_error(libc::EEXIST));
        }
        return std::fs::rename(OsStr::from_bytes(from.as_bytes()), to);
    }
    Err(error)
}

/// Copies `from` to the new path `to`, folders whole, keeping permissions
/// and times, and copying links rather than what they point to. Each file
/// clones where the filesystem can (Btrfs, XFS, bcachefs) and otherwise
/// goes through `copy_file_range`, which shares blocks or copies in the
/// kernel where it can. It never replaces `to`. A `meter` can stop it
/// partway, leaving what's at `to` incomplete, and sees the bytes copied
/// so far. A pipe, socket or device inside fails it, as on macOS.
pub fn copy(from: &Path, to: &Path, meter: Option<&Meter>) -> io::Result<()> {
    let mut copied = 0;
    copy_item(from, to, meter, &mut copied)
}

fn copy_item(from: &Path, to: &Path, meter: Option<&Meter>, copied: &mut u64) -> io::Result<()> {
    if meter.is_some_and(|meter| meter.cancel.load(Ordering::Relaxed)) {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    let meta = std::fs::symlink_metadata(from)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
    } else if kind.is_dir() {
        std::fs::DirBuilder::new().mode(0o700).create(to)?;
        for item in std::fs::read_dir(from)? {
            let name = item?.file_name();
            copy_item(&from.join(&name), &to.join(&name), meter, copied)?;
        }
    } else if kind.is_file() {
        copy_file(from, to, meter, copied)?;
    } else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{}: can't copy a pipe, socket or device", from.display()),
        ));
    }
    keep_metadata(from, to, &meta)
}

fn copy_file(from: &Path, to: &Path, meter: Option<&Meter>, copied: &mut u64) -> io::Result<()> {
    let source = File::open(from)?;
    let target = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    // SAFETY: two open descriptors.
    if unsafe { libc::ioctl(target.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) } == 0 {
        *copied += source.metadata()?.len();
        report(meter, *copied);
        return Ok(());
    }
    const CHUNK: usize = 8 << 20;
    loop {
        if meter.is_some_and(|meter| meter.cancel.load(Ordering::Relaxed)) {
            return Err(io::Error::from_raw_os_error(libc::ECANCELED));
        }
        // SAFETY: two open descriptors; null offsets use and move theirs.
        let n = unsafe {
            libc::copy_file_range(
                source.as_raw_fd(),
                std::ptr::null_mut(),
                target.as_raw_fd(),
                std::ptr::null_mut(),
                CHUNK,
                0,
            )
        };
        match n {
            0 => return Ok(()),
            n if n > 0 => {
                *copied += n as u64;
                report(meter, *copied);
            }
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                // Filesystems that can't, such as some FUSE ones, take a
                // plain copy instead, from where the kernel stopped.
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EXDEV | libc::EINVAL | libc::EOPNOTSUPP | libc::ENOSYS)
                ) {
                    return copy_rest(&source, &target, meter, copied);
                }
                return Err(error);
            }
        }
    }
}

fn copy_rest(
    mut source: &File,
    mut target: &File,
    meter: Option<&Meter>,
    copied: &mut u64,
) -> io::Result<()> {
    use std::io::Read as _;
    let mut buf = vec![0; 1 << 20];
    loop {
        if meter.is_some_and(|meter| meter.cancel.load(Ordering::Relaxed)) {
            return Err(io::Error::from_raw_os_error(libc::ECANCELED));
        }
        let n = match source.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        target.write_all(&buf[..n])?;
        *copied += n as u64;
        report(meter, *copied);
    }
}

fn report(meter: Option<&Meter>, copied: u64) {
    if let Some(meter) = meter {
        meter.copied.store(copied, Ordering::Relaxed);
    }
}

/// Gives the copy at `to` the permissions and times `meta` has. A link
/// keeps its own permissions, which Linux ignores.
fn keep_metadata(from: &Path, to: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    // While the copy is still writable: a read-only one takes no attributes.
    copy_xattrs(from, to)?;
    if !meta.file_type().is_symlink() {
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    }
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    let path = c_path(to)?;
    // SAFETY: a NUL-terminated path and two timespecs.
    let set = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if set == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Gives `to` the user attributes and POSIX ACLs `from` has. A filesystem
/// that keeps neither, such as FAT, takes the copy without them.
fn copy_xattrs(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: a NUL-terminated path; a null buffer asks only for the size.
    let size = unsafe { libc::llistxattr(from.as_ptr(), std::ptr::null_mut(), 0) };
    let unsupported = |e: &io::Error| e.raw_os_error() == Some(libc::EOPNOTSUPP);
    if size < 0 {
        let error = io::Error::last_os_error();
        return if unsupported(&error) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let mut names = vec![0u8; size as usize];
    // SAFETY: the buffer holds the length given.
    let listed = unsafe { libc::llistxattr(from.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    names.truncate(usize::try_from(listed).map_err(|_| io::Error::last_os_error())?);
    let names: Vec<&[u8]> = names.split(|&b| b == 0).collect();
    // User attributes first: an access ACL can make the copy read-only.
    let user = names.iter().filter(|name| name.starts_with(b"user."));
    let acls = names
        .iter()
        .filter(|name| name.starts_with(b"system.posix_acl_"));
    for name in user.chain(acls) {
        let name = CString::new(*name).map_err(io::Error::other)?;
        let Some(value) = super::xattr(&from, &name, 64 << 10) else {
            continue;
        };
        if let Err(error) = super::set_xattr(&to, &name, &value) {
            // Linux keeps no user attributes on links.
            let on_link = error.raw_os_error() == Some(libc::EPERM);
            if !unsupported(&error) && !on_link {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// The bytes this user may still write on the filesystem `path` is on.
pub fn free(path: &Path) -> io::Result<u64> {
    let path = c_path(path)?;
    // SAFETY: an all-zero statvfs is valid, and the call writes only into it.
    let mut fs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut fs) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fs.f_bavail.saturating_mul(fs.f_frsize))
}

/// Whether names in `folder` match whatever their case: on FAT and exFAT,
/// which removable drives use. Linux's own filesystems tell case apart.
pub fn ignores_case(folder: &Path) -> bool {
    const MSDOS_SUPER_MAGIC: i64 = 0x4D44;
    const EXFAT_SUPER_MAGIC: i64 = 0x2011_BAB0;
    let Ok(folder) = c_path(folder) else {
        return false;
    };
    // SAFETY: an all-zero statfs is valid, and the call writes only into it.
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(folder.as_ptr(), &mut fs) } != 0 {
        return false;
    }
    #[allow(clippy::unnecessary_cast)]
    let kind = fs.f_type as i64;
    kind == MSDOS_SUPER_MAGIC || kind == EXFAT_SUPER_MAGIC
}

/// Opens `path` and flocks it as `operation` says, until the `Lock` is
/// dropped. Linux can't lock as it opens, so a file a sweep removed while
/// this waited is opened again.
pub(super) fn lock(path: &Path, wait: bool) -> io::Result<Lock> {
    let operation = if wait {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    loop {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)?;
        // SAFETY: the file is open for the call.
        if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        let held = file.metadata()?;
        if std::fs::metadata(path)
            .is_ok_and(|now| (now.dev(), now.ino()) == (held.dev(), held.ino()))
        {
            return Ok(Lock(file));
        }
    }
}

/// Calls `changed` on its own thread each time a file is written, made or
/// replaced, or anything else changes in its folder. For the owner's journal
/// that means someone asked for a change, maybe an agent for a new job: the
/// window checks its jobs then, instead of asking the owner all the time. It
/// reads nothing and holds no connection, so it never keeps an owner running.
/// Dropping it stops the thread.
pub struct Watch {
    stop: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    /// Watches the file `name` in `folder`, which must exist. Watching the
    /// folder hears the file written as well as made or replaced.
    pub(crate) fn start(
        folder: &Path,
        _name: &OsStr,
        changed: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let owned = |fd: libc::c_int| match fd {
            -1 => Err(io::Error::last_os_error()),
            // SAFETY: a descriptor just made, owned from here.
            fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        };
        // SAFETY: plain system calls; the descriptors are owned below.
        let inotify = owned(unsafe { libc::inotify_init1(libc::IN_CLOEXEC) })?;
        let stop = owned(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) })?;
        let folder = c_path(folder)?;
        let mask = libc::IN_MODIFY
            | libc::IN_CLOSE_WRITE
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_ATTRIB;
        // SAFETY: an open inotify descriptor and a NUL-terminated path.
        if unsafe { libc::inotify_add_watch(inotify.as_raw_fd(), folder.as_ptr(), mask) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let stop_fd = stop.as_raw_fd();
        let thread = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let mut fds = [
                    libc::pollfd {
                        fd: inotify.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: stop_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: two pollfds, both descriptors open while this runs.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if n < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if fds[1].revents != 0 {
                    return;
                }
                // SAFETY: reads at most `buf.len()` bytes into it.
                let read =
                    unsafe { libc::read(inotify.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if read <= 0 {
                    return;
                }
                changed();
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the eventfd is open until this returns.
        unsafe { libc::eventfd_write(self.stop.as_raw_fd(), 1) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Makes what was written to `file` reach the disk before anything written
/// after this does. Linux has no barrier alone, so this waits for the data.
pub fn barrier(file: &File) -> io::Result<()> {
    file.sync_data()
}

/// The user on the other end of a Unix socket.
pub(crate) fn peer_uid(socket: &std::os::unix::net::UnixStream) -> Option<libc::uid_t> {
    // SAFETY: an all-zero ucred is valid.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the socket is open, and the call writes at most `len` bytes.
    let got = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    (got == 0).then_some(cred.uid)
}

/// The extended attribute `name` of the item at `path` itself, up to
/// `max` bytes.
pub(crate) fn xattr(path: &CString, name: &std::ffi::CStr, max: usize) -> Option<Vec<u8>> {
    let mut value = vec![0u8; max];
    // SAFETY: both strings end in NUL, and `value` holds the length given.
    let read = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    let read = usize::try_from(read).ok()?;
    value.truncate(read);
    Some(value)
}

/// Sets the extended attribute `name` of the item at `path` itself.
pub(crate) fn set_xattr(path: &CString, name: &std::ffi::CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: both strings are NUL-terminated and outlive the call, and the
    // value is `value.len()` bytes long.
    let set = unsafe {
        libc::lsetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if set == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether a copy of `from` into the folder `into` clones through `FICLONE`,
/// every file of it when it's a folder. Btrfs refuses to clone between a
/// no-copy-on-write file and one that isn't, and a new file takes its
/// folder's flag.
pub(crate) fn clones(from: &Path, into: &Path) -> bool {
    clones_on(from) && files_flagged(from, no_cow(into))
}

/// Whether every file at or under `path` has the no-copy-on-write flag
/// `flag`. Links copy as links, so they hold no data to clone.
fn files_flagged(path: &Path, flag: Option<bool>) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.is_dir() {
        std::fs::read_dir(path).is_ok_and(|mut items| {
            items.all(|item| item.is_ok_and(|item| files_flagged(&item.path(), flag)))
        })
    } else {
        !meta.is_file() || no_cow(path) == flag
    }
}

/// Whether `path` has the no-copy-on-write flag, `chattr +C`.
fn no_cow(path: &Path) -> Option<bool> {
    const FS_NOCOW_FL: libc::c_int = 0x0080_0000;
    let file = std::fs::File::open(path).ok()?;
    let mut flags: libc::c_int = 0;
    // SAFETY: FS_IOC_GETFLAGS writes one int through the pointer.
    let read = unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) };
    (read == 0).then_some(flags & FS_NOCOW_FL != 0)
}

/// Whether the filesystem `path` is on always clones files through
/// `FICLONE`: Btrfs and bcachefs. XFS clones only when made with reflinks,
/// which its type doesn't say, so it isn't counted.
fn clones_on(path: &Path) -> bool {
    const BTRFS: i64 = 0x9123_683E;
    const BCACHEFS: i64 = 0xCA45_1A4E;
    let Ok(path) = c_path(path) else {
        return false;
    };
    // SAFETY: an all-zero statfs is valid, and the call only fills it.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut stats) } != 0 {
        return false;
    }
    #[allow(clippy::unnecessary_cast)]
    let kind = stats.f_type as i64;
    [BTRFS, BCACHEFS].contains(&kind)
}

/// What deleting the file at `path` would free, which Linux's filesystems
/// don't say.
pub fn unshared(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Btrfs can't clone between a `chattr +C` folder and a file without
    /// the flag. A folder under `target`, which is on the repository's
    /// filesystem, rather than the temp folder, which is often tmpfs.
    #[test]
    fn a_no_copy_on_write_folder_takes_copies_not_clones() {
        const FS_NOCOW_FL: libc::c_int = 0x0080_0000;
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let dir = tempfile::tempdir_in(target).unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "x").unwrap();
        let plain = dir.path().join("plain");
        let no_cow = dir.path().join("no-cow");
        std::fs::create_dir(&plain).unwrap();
        std::fs::create_dir(&no_cow).unwrap();
        let folder = File::open(&no_cow).unwrap();
        let flags = FS_NOCOW_FL;
        // SAFETY: FS_IOC_SETFLAGS reads one int through the pointer.
        let set = unsafe { libc::ioctl(folder.as_raw_fd(), libc::FS_IOC_SETFLAGS, &flags) } == 0;
        assert_eq!(clones(&file, &plain), clones_on(&file));
        if set {
            assert!(!clones(&file, &no_cow));
        }
    }

    /// A plain folder holding one `chattr +C` file, such as a VM's disk,
    /// copies that file in full into a plain folder.
    #[test]
    fn a_folder_with_a_no_copy_on_write_file_takes_a_copy() {
        const FS_NOCOW_FL: libc::c_int = 0x0080_0000;
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let dir = tempfile::tempdir_in(target).unwrap();
        let folder = dir.path().join("folder");
        let into = dir.path().join("into");
        std::fs::create_dir_all(folder.join("inner")).unwrap();
        std::fs::create_dir(&into).unwrap();
        std::fs::write(folder.join("plain"), "x").unwrap();
        let disk = File::create(folder.join("inner/disk.img")).unwrap();
        let flags = FS_NOCOW_FL;
        // SAFETY: FS_IOC_SETFLAGS reads one int through the pointer.
        let set = unsafe { libc::ioctl(disk.as_raw_fd(), libc::FS_IOC_SETFLAGS, &flags) } == 0;
        if clones_on(&folder) && set {
            assert!(!clones(&folder, &into));
            assert!(clones(&folder.join("plain"), &into));
        }
    }

    #[test]
    fn a_path_is_encoded_as_the_trash_spec_asks() {
        assert_eq!(
            percent_encode(b"/home/me/a b%c.txt"),
            "/home/me/a%20b%25c.txt"
        );
        assert_eq!(percent_encode("ç".as_bytes()), "%C3%A7");
    }

    #[test]
    fn a_trashed_item_lands_in_files_with_its_info_beside() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let item = dir.path().join("a b");
        std::fs::write(&item, "x").unwrap();
        let landed = with_data_home(&data, || trash(&item)).unwrap();
        assert_eq!(landed, data.join("Trash/files/a b"));
        assert!(!item.exists());
        let info = std::fs::read_to_string(trash_info(&landed).unwrap()).unwrap();
        assert!(info.starts_with(&format!(
            "[Trash Info]\nPath={}\n",
            percent_encode(item.as_os_str().as_bytes())
        )));

        std::fs::write(&item, "y").unwrap();
        let again = with_data_home(&data, || trash(&item)).unwrap();
        assert_eq!(again, data.join("Trash/files/a b 2"));
        assert!(trash_info(&again).unwrap().is_file());
    }

    fn with_data_home<T>(data: &Path, f: impl FnOnce() -> T) -> T {
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _held = ENV
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = std::env::var_os("XDG_DATA_HOME");
        // SAFETY: tests that read this variable hold ENV.
        unsafe { std::env::set_var("XDG_DATA_HOME", data) };
        let result = f();
        // SAFETY: as above.
        unsafe {
            match was {
                Some(was) => std::env::set_var("XDG_DATA_HOME", was),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
        }
        result
    }

    #[test]
    fn a_copy_keeps_links_modes_and_times_and_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::create_dir_all(from.join("inner")).unwrap();
        std::fs::write(from.join("inner/file"), vec![1u8; 100_000]).unwrap();
        std::os::unix::fs::symlink("inner/file", from.join("link")).unwrap();
        let note = |path: &Path| c_path(path).unwrap();
        super::super::set_xattr(&note(&from.join("inner/file")), c"user.note", b"kept").unwrap();
        // Read-only through an access ACL that also lets this user read it,
        // which a copy can't take attributes once it has.
        let uid = unsafe { libc::getuid() };
        let entry = |tag: u16, perm: u16, id: u32| {
            [
                tag.to_le_bytes().as_slice(),
                &perm.to_le_bytes(),
                &id.to_le_bytes(),
            ]
            .concat()
        };
        let acl = [
            2u32.to_le_bytes().to_vec(),
            entry(0x01, 4, u32::MAX),
            entry(0x02, 4, uid),
            entry(0x04, 4, u32::MAX),
            entry(0x10, 4, u32::MAX),
            entry(0x20, 4, u32::MAX),
        ]
        .concat();
        super::super::set_xattr(
            &note(&from.join("inner/file")),
            c"system.posix_acl_access",
            &acl,
        )
        .unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        File::open(from.join("inner/file"))
            .unwrap()
            .set_modified(old)
            .unwrap();

        let to = dir.path().join("to");
        let copied = std::sync::atomic::AtomicU64::new(0);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        copy(
            &from,
            &to,
            Some(&Meter {
                copied: &copied,
                cancel: &cancel,
            }),
        )
        .unwrap();
        assert_eq!(copied.load(Ordering::Relaxed), 100_000);
        let file = std::fs::metadata(to.join("inner/file")).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o444);
        assert_eq!(file.modified().unwrap(), old);
        assert_eq!(
            super::super::xattr(&note(&to.join("inner/file")), c"user.note", 64).as_deref(),
            Some(&b"kept"[..])
        );
        assert_eq!(
            super::super::xattr(
                &note(&to.join("inner/file")),
                c"system.posix_acl_access",
                64
            ),
            Some(acl)
        );
        assert_eq!(
            std::fs::read_link(to.join("link")).unwrap(),
            Path::new("inner/file")
        );
        assert_eq!(
            copy(&from.join("inner/file"), &to.join("inner/file"), None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}
