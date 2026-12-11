//! macOS's side of `disk`: Finder's Trash, `renamex_np`, `clonefile` and
//! `copyfile`, `O_EXLOCK` and kqueue.

use super::{FileId, Lock, Meter, c_path, id};
use objc2_foundation::{NSFileManager, NSString, NSURL};
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn trash(path: &Path) -> Result<PathBuf, String> {
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let mut landed = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut landed))
            .map_err(|e| format!("{}: {}", path.display(), e.localizedDescription()))?;
        landed
            .and_then(|url| url.path())
            .map(|path| PathBuf::from(path.to_string()))
            .ok_or_else(|| format!("{}: macOS didn't say where it went", path.display()))
    })
}

pub(super) fn rename_excl(from: &CString, to: &CString) -> io::Result<()> {
    // SAFETY: both are NUL-terminated paths that outlive the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `clonefile`'s flags, which libc doesn't define: clone a link rather than
/// what it points to, and copy the top item's ACL.
const CLONE_NOFOLLOW: u32 = 0x0001;
const CLONE_ACL: u32 = 0x0004;

/// Copies `from` to the new path `to`, folders whole, keeping metadata.
///
/// On APFS it clones: a file in one `clonefile` call, and a folder in one
/// call per item directly inside it (see `clone_whole`), where `copyfile`
/// clones file by file and took about ten times as long on a big folder.
/// Where cloning isn't possible, on another volume or one without clones,
/// and on any other failure but a cancel, it copies with `copyfile` instead,
/// cloning each file where it can, so an unreadable file still gets that
/// copy's error. A `meter` can stop either partway, leaving what's at `to`
/// incomplete, and sees the bytes `copyfile` has copied so far.
pub fn copy(from: &Path, to: &Path, meter: Option<&Meter>) -> io::Result<()> {
    match clone_whole(from, to, meter.map(|meter| meter.cancel)) {
        Ok(()) => return Ok(()),
        // `to` may be someone else's, and copyfile would refuse it too. A
        // cancel keeps what's partway for the caller to deal with, as
        // copyfile's does.
        Err(error) if matches!(error.raw_os_error(), Some(libc::EEXIST | libc::ECANCELED)) => {
            return Err(error);
        }
        // What a clone left goes to the Trash first, as a failed copy's
        // does; `clone_whole` leaves nothing where cloning isn't possible.
        Err(_) => {
            if id(to).is_some() {
                super::trash(to).map_err(io::Error::other)?;
            }
        }
    }
    copy_each(&c_path(from)?, &c_path(to)?, meter)
}

fn clone_one(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: two NUL-terminated paths that outlive the call.
    if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), CLONE_NOFOLLOW | CLONE_ACL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Clones `from` to `to`. A file is one `clonefile` call. A folder is made
/// here and each item directly inside it is one call, with `cancel` checked
/// between them: one call for a 100,000-entry `node_modules` took about two
/// seconds and couldn't be stopped. Then the folder gets its own metadata
/// and `restore` puts back what the clones left out. Where nothing could be
/// cloned, as on another volume or one without clones, it leaves nothing.
/// A pipe or socket directly inside fails it, as copyfile fails on them.
pub(crate) fn clone_whole(from: &Path, to: &Path, cancel: Option<&AtomicBool>) -> io::Result<()> {
    let cancelled = || cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed));
    if cancelled() {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    let meta = std::fs::symlink_metadata(from)?;
    if !meta.is_dir() {
        return clone_one(from, to);
    }
    let into = to
        .parent()
        .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    if std::fs::symlink_metadata(into)?.dev() != meta.dev() {
        return Err(io::Error::from_raw_os_error(libc::EXDEV));
    }
    std::fs::create_dir(to)?;
    let mut cloned = 0;
    let made = std::fs::read_dir(from)
        .and_then(|items| {
            for item in items {
                if cancelled() {
                    return Err(io::Error::from_raw_os_error(libc::ECANCELED));
                }
                let name = item?.file_name();
                clone_one(&from.join(&name), &to.join(&name))?;
                cloned += 1;
            }
            Ok(())
        })
        .and_then(|()| {
            let (from, to) = (c_path(from)?, c_path(to)?);
            // SAFETY: two NUL-terminated paths; no state.
            let copied = unsafe {
                libc::copyfile(
                    from.as_ptr(),
                    to.as_ptr(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_METADATA,
                )
            };
            if copied == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        })
        .and_then(|()| restore(from, to));
    if made.is_err() && cloned == 0 {
        // The folder this just made, still empty, so a volume without
        // clones doesn't send one to the Trash for each copy.
        // SAFETY: a NUL-terminated path.
        let _ = c_path(to).map(|to| unsafe { libc::rmdir(to.as_ptr()) });
    }
    made
}

/// Puts back what `clonefile` leaves out when it clones a folder, which
/// `copyfile` keeps: each folder's times, which filling it changed, and the
/// ACLs of the items inside, since `CLONE_ACL` copies only the top item's.
fn restore(from: &Path, to: &Path) -> io::Result<()> {
    if !std::fs::symlink_metadata(from)?.is_dir() {
        return Ok(());
    }
    let mut folders = vec![std::path::PathBuf::new()];
    let mut times = Vec::new();
    while let Some(folder) = folders.pop() {
        let meta = std::fs::symlink_metadata(from.join(&folder))?;
        times.push((folder.clone(), meta));
        for item in std::fs::read_dir(from.join(&folder))? {
            let item = item?;
            let inside = folder.join(item.file_name());
            copy_acl(&from.join(&inside), &to.join(&inside))?;
            if item.file_type()?.is_dir() {
                folders.push(inside);
            }
        }
    }
    for (folder, meta) in times {
        let stamps = [
            libc::timespec {
                tv_sec: meta.atime(),
                tv_nsec: meta.atime_nsec(),
            },
            libc::timespec {
                tv_sec: meta.mtime(),
                tv_nsec: meta.mtime_nsec(),
            },
        ];
        let path = c_path(&to.join(&folder))?;
        // SAFETY: a NUL-terminated path and two timespecs.
        let set = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                path.as_ptr(),
                stamps.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if set != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;

unsafe extern "C" {
    fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
    fn acl_set_link_np(
        path: *const libc::c_char,
        kind: libc::c_int,
        acl: *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
}

/// Gives `to` the ACL `from` has, if it has one.
fn copy_acl(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: NUL-terminated paths; the ACL is freed below.
    unsafe {
        let acl = acl_get_link_np(from.as_ptr(), ACL_TYPE_EXTENDED);
        if acl.is_null() {
            let error = io::Error::last_os_error();
            // No ACL at all.
            return match error.raw_os_error() {
                Some(libc::ENOENT) => Ok(()),
                _ => Err(error),
            };
        }
        let set = acl_set_link_np(to.as_ptr(), ACL_TYPE_EXTENDED, acl);
        let error = io::Error::last_os_error();
        acl_free(acl);
        if set == 0 { Ok(()) } else { Err(error) }
    }
}

/// `copyfile`, cloning each file where the volume can.
pub(crate) fn copy_each(from: &CString, to: &CString, meter: Option<&Meter>) -> io::Result<()> {
    struct Progress<'a> {
        meter: &'a Meter<'a>,
        /// Bytes in the files already finished.
        done: u64,
        current: u64,
    }
    extern "C" fn status(
        what: libc::c_int,
        stage: libc::c_int,
        state: libc::copyfile_state_t,
        _: *const libc::c_char,
        _: *const libc::c_char,
        context: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: `context` is the `Progress` below, alive for the copy.
        let progress = unsafe { &mut *context.cast::<Progress>() };
        if progress.meter.cancel.load(Ordering::Relaxed) {
            return libc::COPYFILE_QUIT;
        }
        if what == libc::COPYFILE_COPY_DATA && stage == libc::COPYFILE_PROGRESS {
            let mut copied: libc::off_t = 0;
            // SAFETY: COPYFILE_STATE_COPIED writes one off_t.
            unsafe {
                libc::copyfile_state_get(
                    state,
                    libc::COPYFILE_STATE_COPIED as u32,
                    (&raw mut copied).cast(),
                )
            };
            progress.current = copied.max(0) as u64;
        } else if what == libc::COPYFILE_RECURSE_FILE && stage == libc::COPYFILE_FINISH {
            progress.done += progress.current;
            progress.current = 0;
        }
        progress
            .meter
            .copied
            .store(progress.done + progress.current, Ordering::Relaxed);
        libc::COPYFILE_CONTINUE
    }
    // COPYFILE_CLONE copies data, stat and extended attributes, never
    // replaces `to`, and copies links rather than what they point to. ACLs
    // need their own flag.
    let flags = libc::COPYFILE_CLONE | libc::COPYFILE_ACL | libc::COPYFILE_RECURSIVE;
    let mut progress = meter.map(|meter| Progress {
        meter,
        done: 0,
        current: 0,
    });
    // SAFETY: the state is freed below; the callback's context outlives
    // the copy, and both paths are NUL-terminated and outlive the call.
    unsafe {
        let state = libc::copyfile_state_alloc();
        if let Some(progress) = &mut progress {
            let callback = status
                as extern "C" fn(
                    libc::c_int,
                    libc::c_int,
                    libc::copyfile_state_t,
                    *const libc::c_char,
                    *const libc::c_char,
                    *mut libc::c_void,
                ) -> libc::c_int;
            libc::copyfile_state_set(
                state,
                libc::COPYFILE_STATE_STATUS_CB as u32,
                callback as *const libc::c_void,
            );
            libc::copyfile_state_set(
                state,
                libc::COPYFILE_STATE_STATUS_CTX as u32,
                std::ptr::from_mut(progress).cast(),
            );
        }
        let copied = libc::copyfile(from.as_ptr(), to.as_ptr(), state, flags);
        let error = io::Error::last_os_error();
        libc::copyfile_state_free(state);
        if copied == 0 { Ok(()) } else { Err(error) }
    }
}

/// The bytes this user may still write on the volume `path` is on.
pub fn free(path: &Path) -> io::Result<u64> {
    let path = c_path(path)?;
    // SAFETY: an all-zero statfs is valid, and the call writes only into it.
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut fs) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fs.f_bavail.saturating_mul(u64::from(fs.f_bsize)))
}

/// Whether names in `folder` match whatever their case, as on APFS by
/// default. A volume that won't say is taken to.
pub fn ignores_case(folder: &Path) -> bool {
    let Ok(folder) = c_path(folder) else {
        return true;
    };
    // SAFETY: a NUL-terminated path that outlives the call.
    unsafe { libc::pathconf(folder.as_ptr(), libc::_PC_CASE_SENSITIVE) != 1 }
}

pub(super) fn find_in_trash(
    id: FileId,
    original: &Path,
    taken: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(|home| Path::new(&home).join(".Trash"));
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let volumes = original
        .ancestors()
        .map(|dir| dir.join(".Trashes").join(uid.to_string()));
    home.into_iter()
        .chain(volumes)
        .filter(|trash| self::id(trash).is_some_and(|t| t.dev == id.dev))
        .find_map(|trash| {
            std::fs::read_dir(trash)
                .ok()?
                .filter_map(Result::ok)
                .map(|item| item.path())
                .find(|path| self::id(path) == Some(id) && !taken(path))
        })
}

/// Opens `path` and flocks it as `operation` says, until the `Lock` is
/// dropped. It's taken as the file opens, so a file just made is never
/// there unlocked for a sweep to take and remove.
pub(crate) fn lock(path: &Path, operation: libc::c_int) -> io::Result<Lock> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut flags = match operation & libc::LOCK_SH {
        0 => libc::O_EXLOCK,
        _ => libc::O_SHLOCK,
    };
    if operation & libc::LOCK_NB != 0 {
        flags |= libc::O_NONBLOCK;
    }
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(flags)
        .open(path)
        .map(Lock)
}

/// Calls `changed` on its own thread each time a file is written, made or
/// replaced, or anything else changes in its folder. For the owner's journal
/// that means someone asked for a change, maybe an agent for a new job: the
/// window checks its jobs then, instead of asking the owner all the time. It
/// reads nothing and holds no connection, so it never keeps an owner running.
/// Dropping it stops the thread.
pub struct Watch {
    queue: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The `ident` of the event that stops the thread.
const STOP: usize = 0;

impl Watch {
    /// Watches the file `name` in `folder`, which must exist.
    pub(crate) fn start(
        folder: &Path,
        name: &std::ffi::OsStr,
        changed: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        // SAFETY: kqueue has no preconditions; the descriptor is owned here.
        let queue = match unsafe { libc::kqueue() } {
            -1 => return Err(io::Error::last_os_error()),
            fd => unsafe { OwnedFd::from_raw_fd(fd) },
        };
        let raw = queue.as_raw_fd();
        listen(raw, STOP, libc::EVFILT_USER, 0)?;
        // The folder tells when the file is made or replaced (a trim of the
        // journal renames a new one into place); the file when it's written.
        let at = folder.join(name);
        let folder = open_events(folder)?;
        listen(
            raw,
            folder.as_raw_fd() as usize,
            libc::EVFILT_VNODE,
            libc::NOTE_WRITE,
        )?;
        let mut journal = follow(raw, &at);
        let thread = std::thread::spawn(move || {
            let _folder = folder;
            loop {
                // SAFETY: an all-zero kevent is valid, and the call writes
                // at most the one it's given.
                let mut event: libc::kevent = unsafe { std::mem::zeroed() };
                let n = unsafe {
                    libc::kevent(raw, std::ptr::null(), 0, &mut event, 1, std::ptr::null())
                };
                if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if n <= 0 || event.filter == libc::EVFILT_USER {
                    return;
                }
                let gone = libc::NOTE_DELETE | libc::NOTE_RENAME;
                let on_journal = journal
                    .as_ref()
                    .is_some_and(|fd| event.ident == fd.as_raw_fd() as usize);
                if !on_journal || event.fflags & gone != 0 {
                    journal = follow(raw, &at);
                }
                changed();
            }
        });
        Ok(Self {
            queue,
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut stop = event(STOP, libc::EVFILT_USER, libc::NOTE_TRIGGER, 0);
        // SAFETY: the queue is open until this returns, and the change list
        // holds one event.
        unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &raw mut stop,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn event(ident: usize, filter: i16, fflags: u32, flags: u16) -> libc::kevent {
    libc::kevent {
        ident,
        filter,
        flags,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    }
}

/// Adds `ident` to the queue, reporting each change once.
fn listen(queue: RawFd, ident: usize, filter: i16, fflags: u32) -> io::Result<()> {
    let mut change = event(ident, filter, fflags, libc::EV_ADD | libc::EV_CLEAR);
    // SAFETY: the change list holds one event and nothing is read back.
    let added = unsafe {
        libc::kevent(
            queue,
            &raw mut change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if added < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Opens `path` only to hear about it, which never keeps a volume busy.
fn open_events(path: &Path) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path is a valid C string; the descriptor is owned here.
    match unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) } {
        -1 => Err(io::Error::last_os_error()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    }
}

/// Listens to the journal at `at`, if it's there yet. Closing the last one
/// took it off the queue.
fn follow(queue: RawFd, at: &Path) -> Option<OwnedFd> {
    let journal = open_events(at).ok()?;
    let fflags = libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_DELETE | libc::NOTE_RENAME;
    listen(
        queue,
        journal.as_raw_fd() as usize,
        libc::EVFILT_VNODE,
        fflags,
    )
    .ok()?;
    Some(journal)
}

/// Where Empty Trash erases from and the window lists the Trash.
pub fn home_trash() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".Trash"))
}

/// The user's Trash at the top of the volume mounted at `top`,
/// `.Trashes/<uid>`, if it has one.
pub(super) fn volume_trashes(top: &Path) -> Vec<PathBuf> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let trash = top.join(".Trashes").join(uid.to_string());
    let real = std::fs::symlink_metadata(&trash)
        .is_ok_and(|meta| meta.is_dir() && std::os::unix::fs::MetadataExt::uid(&meta) == uid);
    real.then_some(trash).into_iter().collect()
}

/// Swaps two paths at once.
pub(crate) fn swap(a: &CString, b: &CString) -> io::Result<()> {
    // SAFETY: both are NUL-terminated strings that outlive the call.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Makes what was written to `file` reach the disk before anything written
/// after this does, on the same volume, without waiting for it.
pub(crate) fn barrier(file: &File) -> io::Result<()> {
    // SAFETY: the file is open for the call.
    match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The user on the other end of a Unix socket.
pub(crate) fn peer_uid(socket: &std::os::unix::net::UnixStream) -> Option<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the socket is open for the call and both pointers are valid.
    let known = unsafe { libc::getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) } == 0;
    known.then_some(uid)
}

/// The extended attribute `name` of the item at `path` itself, up to
/// `max` bytes.
pub(crate) fn xattr(path: &CString, name: &std::ffi::CStr, max: usize) -> Option<Vec<u8>> {
    let mut value = vec![0u8; max];
    // SAFETY: both strings end in NUL, and `value` holds the length given.
    let read = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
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
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if set == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// What APFS says deleting the file at `path` would free: the bytes no
/// clone or snapshot shares. `None` where the volume doesn't say.
pub(crate) fn unshared(path: &Path) -> Option<u64> {
    #[repr(C, packed(4))]
    struct Reply {
        length: u32,
        returned: libc::attribute_set_t,
        private: libc::off_t,
    }
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut asked = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
    };
    // SAFETY: all-zero is a valid `Reply`, and getattrlist writes at most
    // its size into it; the path is NUL-terminated and outlives the call.
    let mut reply: Reply = unsafe { std::mem::zeroed() };
    let got = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut asked).cast(),
            (&raw mut reply).cast(),
            size_of::<Reply>(),
            libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_PACK_INVAL_ATTRS,
        )
    };
    let returned = reply.returned;
    if got != 0 || returned.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE == 0 {
        return None;
    }
    u64::try_from(reply.private).ok()
}

/// Whether a copy of `from` into the folder `into` clones: APFS clones
/// every file.
pub(crate) fn clones(from: &Path, _into: &Path) -> bool {
    clones_on(from)
}

/// Whether the filesystem `path` is on clones files: APFS.
fn clones_on(path: &Path) -> bool {
    let Ok(path) = c_path(path) else {
        return false;
    };
    // SAFETY: an all-zero statfs is valid, and the call only fills it.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut stats) } != 0 {
        return false;
    }
    // SAFETY: statfs fills f_fstypename with a NUL-terminated name.
    unsafe { std::ffi::CStr::from_ptr(stats.f_fstypename.as_ptr()) }.to_bytes() == b"apfs"
}
