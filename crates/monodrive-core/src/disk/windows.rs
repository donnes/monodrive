//! Windows' side of `disk`: the Recycle Bin, renames that never replace
//! through `MoveFileExW`, copies through `CopyFileExW` on a few threads,
//! file ids from open handles, and `LockFileEx` through std's file locks.
//! Extended attributes and clones aren't available on Windows.

use super::{Lock, Meter};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, MoveFileExW,
};

fn unavailable(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} isn't available on Windows yet"),
    )
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// `path` for a Win32 call that std doesn't make for us, absolute and
/// verbatim (`\\?\`), as std passes its own, so one past 260 characters
/// works.
fn wide_long(path: &Path) -> io::Result<Vec<u16>> {
    let absolute = std::path::absolute(path)?;
    let text = absolute.as_os_str().encode_wide();
    let verbatim: Vec<u16> = match absolute.as_os_str().as_encoded_bytes() {
        [b'\\', b'\\', b'?' | b'.', b'\\', ..] => text.collect(),
        [b'\\', b'\\', ..] => r"\\?\UNC".encode_utf16().chain(text.skip(1)).collect(),
        _ => r"\\?\".encode_utf16().chain(text).collect(),
    };
    Ok(verbatim.into_iter().chain([0]).collect())
}

fn path_of(c: &CString) -> &Path {
    Path::new(<OsStr as crate::os_ext::OsStrExt>::from_bytes(c.as_bytes()))
}

/// The item at `path`'s id: its volume's serial number and its file index,
/// read through a handle that opens links themselves and reads nothing.
pub(crate) fn file_id(path: &Path) -> io::Result<super::FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    open_file_id(&file)
}

pub(crate) fn open_file_id(file: &File) -> io::Result<super::FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: an all-zero struct is valid, and the call only fills it.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(super::FileId {
        dev: u64::from(info.dwVolumeSerialNumber),
        ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

/// The current user's security identifier, as `S-1-5-21-…`: the name of
/// their folder in each drive's Recycle Bin.
fn user_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(|| {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        use windows_sys::Win32::Security::{
            GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        // SAFETY: a token handle and buffers this function owns, each
        // released before it returns.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut buffer = vec![0u64; 64];
            let mut len = 0u32;
            let read = GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
                &mut len,
            );
            CloseHandle(token);
            if read == 0 {
                return None;
            }
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return None;
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Some(sid)
        }
    })
    .as_deref()
}

/// This user's folder in the Recycle Bin of the volume `path` is on, which
/// may be mounted in a folder rather than at a drive letter.
fn bin_for(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    // The item may be gone already: ask about the nearest folder still there.
    let existing = absolute.ancestors().find(|a| a.exists())?;
    let mut root = [0u16; 1024];
    let found = unsafe {
        GetVolumePathNameW(
            wide(existing).as_ptr(),
            root.as_mut_ptr(),
            root.len() as u32,
        )
    };
    if found == 0 {
        return None;
    }
    let len = root.iter().position(|&c| c == 0)?;
    let root = PathBuf::from(std::ffi::OsString::from_wide(&root[..len]));
    Some(root.join("$Recycle.Bin").join(user_sid()?))
}

/// The Recycle Bin for the item at `item`, which is its folder's. A
/// selection trashed together shares a folder, and asking Windows which
/// volume a path is on costs more than the move, so the last answer is kept
/// for a moment.
fn bin_beside(item: &Path) -> Option<PathBuf> {
    const KEPT: std::time::Duration = std::time::Duration::from_secs(2);
    static LAST: Mutex<Option<(PathBuf, PathBuf, std::time::Instant)>> = Mutex::new(None);
    let folder = item.parent()?;
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((asked, bin, at)) = last.as_ref()
        && asked == folder
        && at.elapsed() < KEPT
    {
        return Some(bin.clone());
    }
    let bin = bin_for(folder)?;
    *last = Some((folder.to_path_buf(), bin.clone(), std::time::Instant::now()));
    Some(bin)
}

/// Whether `dir` is a user's folder in a Recycle Bin.
pub fn in_recycle_bin(dir: &Path) -> bool {
    dir.parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("$Recycle.Bin"))
}

/// Whether `path` is an item in a Recycle Bin, as `$R…` names one.
fn in_bin(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"$R"))
        && path.parent().is_some_and(in_recycle_bin)
}

/// The `$I…` record beside the Recycle Bin item at `landed`.
fn record_of(landed: &Path) -> Option<PathBuf> {
    in_bin(landed).then(|| {
        let name = landed.file_name().unwrap_or_default().to_string_lossy();
        landed.with_file_name(format!("$I{}", &name[2..]))
    })
}

/// The name the Recycle Bin item at `path` had before it was deleted, as
/// its `$I…` record says; `None` for anything else.
pub(crate) fn trashed_name(path: &Path) -> Option<String> {
    let record = std::fs::read(record_of(path)?).ok()?;
    let wide: Vec<u16> = record
        .get(28..)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&c| c != 0)
        .collect();
    let original = PathBuf::from(String::from_utf16_lossy(&wide));
    Some(original.file_name()?.to_string_lossy().into_owned())
}

/// Moves `path` into its drive's Recycle Bin as Explorer does: as `$R` and
/// six random characters, with the `$I` record Explorer's Restore reads
/// written first, and like Explorer without waiting for the disk to keep
/// it. Fails rather than deleting when the drive has none.
pub(super) fn trash(path: &Path) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let fail = |e: io::Error| format!("{}: {e}", path.display());
    let meta = std::fs::symlink_metadata(path).map_err(fail)?;
    let original = std::path::absolute(path).map_err(fail)?;
    let bin = bin_beside(&original)
        .ok_or_else(|| format!("{}: its drive has no Recycle Bin.", path.display()))?;
    make_bin(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let ext = match original.extension() {
        Some(ext) if !meta.is_dir() => format!(".{}", ext.to_string_lossy()),
        _ => String::new(),
    };
    let wide: Vec<u16> = original.as_os_str().encode_wide().chain([0]).collect();
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let deleted = (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    let mut record = Vec::new();
    for field in [2u64, if meta.is_dir() { 0 } else { meta.len() }, deleted] {
        record.extend_from_slice(&field.to_le_bytes());
    }
    record.extend_from_slice(&(wide.len() as u32).to_le_bytes());
    record.extend(wide.iter().flat_map(|c| c.to_le_bytes()));
    for _ in 0..64 {
        let tag = random_tag();
        let (landed, info) = (
            bin.join(format!("$R{tag}{ext}")),
            bin.join(format!("$I{tag}{ext}")),
        );
        let written = File::create_new(&info).and_then(|mut f| f.write_all(&record));
        match written {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", info.display())),
            Ok(()) => {}
        }
        match move_new(&original, &landed) {
            Ok(()) => return Ok(landed),
            Err(e) => {
                remove_record(&info);
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(fail(e));
                }
            }
        }
    }
    Err(format!(
        "{}: no free name in the Recycle Bin.",
        path.display()
    ))
}

/// Six characters of `A`–`Z` and `0`–`9`, as Explorer names items.
fn random_tag() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    hasher.write_u128(now.as_nanos());
    let mut n = hasher.finish();
    (0..6)
        .map(|_| {
            let c = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"[(n % 36) as usize];
            n /= 36;
            char::from(c)
        })
        .collect()
}

/// Renames on one volume, failing if `to` exists.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both are NUL-terminated and outlive the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "a Recycle Bin $I record, never the user's file"
)]
fn remove_record(info: &Path) {
    if info
        .file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"$I"))
    {
        let _ = std::fs::remove_file(info);
    }
}

/// Removes the record of an item that left the Recycle Bin at `landed`:
/// erased, put back or undone.
pub(crate) fn forget_trashed(landed: &Path) {
    if let Some(record) = record_of(landed) {
        remove_record(&record);
    }
}

/// This user's folder in the Recycle Bin at the top of the volume mounted
/// at `top`, if it has one yet.
pub(super) fn volume_trashes(top: &Path) -> Vec<PathBuf> {
    let bin = user_sid().map(|sid| top.join("$Recycle.Bin").join(sid));
    bin.filter(|bin| bin.is_dir()).into_iter().collect()
}

/// The Recycle Bin of the drive the user's home is on, which the window
/// lists as the Trash; made when it's missing, as Explorer does on first use.
pub fn home_trash() -> Option<PathBuf> {
    let bin = bin_for(Path::new(&std::env::var_os("USERPROFILE")?))?;
    let _ = make_bin(&bin);
    Some(bin)
}

/// Makes this user's folder in a Recycle Bin, and the bin, as Explorer
/// does: hidden, and the user's folder open only to them, the system and
/// administrators. Explorer won't use one others can open, and deletes for
/// good instead.
fn make_bin(bin: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    if bin.is_dir() {
        return Ok(());
    }
    let (Some(top), Some(sid)) = (bin.parent(), user_sid()) else {
        return Err(io::ErrorKind::NotFound.into());
    };
    match std::fs::create_dir(top) {
        Ok(()) => hide(top)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let sddl = wide(format!(
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})"
    ));
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the string is NUL-terminated; the call allocates `descriptor`,
    // which is freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: the path is NUL-terminated, and `attributes` and the
    // descriptor it points to outlive the call.
    let made = unsafe { CreateDirectoryW(wide(bin).as_ptr(), &attributes) } != 0;
    let error = io::Error::last_os_error();
    // SAFETY: allocated by the conversion above, and used no more.
    unsafe { LocalFree(descriptor) };
    if made {
        hide(bin)
    } else if error.kind() == io::ErrorKind::AlreadyExists {
        Ok(())
    } else {
        Err(error)
    }
}

fn hide(dir: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
    };
    // SAFETY: the path is NUL-terminated and outlives the call.
    if unsafe {
        SetFileAttributesW(
            wide(dir).as_ptr(),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn find_in_trash(
    id: super::FileId,
    original: &Path,
    taken: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    std::fs::read_dir(bin_for(original)?)
        .ok()?
        .filter_map(Result::ok)
        .map(|item| item.path())
        .find(|path| in_bin(path) && super::id(path) == Some(id) && !taken(path))
}

/// Without `MOVEFILE_REPLACE_EXISTING`, the move fails when `to` exists.
pub(super) fn rename_excl(from: &CString, to: &CString) -> io::Result<()> {
    move_new(path_of(from), path_of(to))
}

/// The volume `path` is on, through folder mounts and junctions: a hash of
/// its volume's name, or of its share's root. A `link` other than a mounted
/// volume, such as a junction, is on its folder's.
pub(super) fn volume(path: &Path, link: bool) -> io::Result<u64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, GetFinalPathNameByHandleW, VOLUME_NAME_DOS, VOLUME_NAME_GUID,
    };
    let hash = |id: &str| {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        id.to_lowercase().hash(&mut hash);
        hash.finish()
    };
    let opened = if link {
        if let Some(name) = volume_name(path.as_os_str()) {
            return Ok(hash(&name));
        }
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let file = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(opened)?;
    let mut name = vec![0u16; 1024];
    let mut read = |kind| {
        // SAFETY: the handle is open, and the call writes within `name`.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                name.as_mut_ptr(),
                name.len() as u32,
                kind,
            )
        } as usize;
        (len > 0 && len < name.len()).then(|| String::from_utf16_lossy(&name[..len]))
    };
    // `\\?\Volume{…}\…` on a local volume, `\\?\UNC\server\share\…` on a share.
    let id = match read(VOLUME_NAME_GUID) {
        Some(path) => path.split_inclusive('}').next().map(str::to_owned),
        None => read(VOLUME_NAME_DOS).map(|path| {
            let parts = if path.starts_with(r"\\?\UNC\") { 6 } else { 4 };
            path.split('\\').take(parts).collect::<Vec<_>>().join("\\")
        }),
    };
    id.map(|id| hash(&id)).ok_or_else(io::Error::last_os_error)
}

/// The name of the volume mounted at `mount`, as `\\?\Volume{…}`; `None`
/// where none is, as at a share or an ordinary folder.
fn volume_name(mount: &OsStr) -> Option<String> {
    let mut mount = mount.to_owned();
    if !mount.as_encoded_bytes().ends_with(b"\\") {
        mount.push("\\");
    }
    let mut name = [0u16; 64];
    // SAFETY: the path is NUL-terminated, and the call writes within `name`.
    let named = unsafe {
        GetVolumeNameForVolumeMountPointW(
            wide(&mount).as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    } != 0;
    let len = name.iter().position(|&c| c == 0).unwrap_or(0);
    named.then(|| {
        String::from_utf16_lossy(&name[..len])
            .trim_end_matches('\\')
            .to_owned()
    })
}

/// Copies `from` to the new path `to`, folders whole, never replacing `to`.
/// A link is copied as a link to the same target, as on macOS and Linux; a
/// junction becomes a folder symlink. A folder's files go a few at a time,
/// since most of a small file's cost on Windows is opening and closing it.
/// A `meter` can stop it partway, a file partway too, and sees the bytes
/// copied so far.
pub fn copy(from: &Path, to: &Path, meter: Option<&Meter>) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if cancelled(meter) {
        return Err(interrupted());
    }
    if meta.is_symlink() {
        return copy_link(from, to, &meta);
    }
    if meta.is_file() {
        return copy_file(from, to, meta.len(), meter);
    }
    let (files, queue) = std::sync::mpsc::sync_channel::<(PathBuf, PathBuf, u64)>(256);
    let queue = Mutex::new(queue);
    let (stop, failed, large) = (AtomicBool::new(false), Mutex::new(None), Mutex::new(()));
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(COPIERS);
    let walked = std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok((from, to, len)) = next else { break };
                    if stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    let _turn = (len >= LARGE)
                        .then(|| large.lock().unwrap_or_else(PoisonError::into_inner));
                    if let Err(e) = copy_file(&from, &to, len, meter) {
                        stop.store(true, Ordering::Relaxed);
                        failed
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get_or_insert(e);
                    }
                }
            });
        }
        let walked = copy_folder(from, to, &meta, meter, &stop, &files);
        drop(files);
        walked
    });
    match failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        Some(e) => Err(e),
        None => walked,
    }
}

/// The most threads copying a folder's files. Two take two thirds of one's
/// time and eight a little over half; past that nothing more comes
/// (`docs/performance.md`).
const COPIERS: usize = 8;
/// A file this long is copied alone: several at once gain nothing, and on a
/// spinning disk they make it seek between them.
const LARGE: u64 = 4 << 20;

fn cancelled(meter: Option<&Meter>) -> bool {
    meter.is_some_and(|m| m.cancel.load(Ordering::Relaxed))
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// Makes the folder `to` and what `from` holds: folders and links here, in
/// order, and files through `files`, which the copying threads take.
fn copy_folder(
    from: &Path,
    to: &Path,
    meta: &std::fs::Metadata,
    meter: Option<&Meter>,
    stop: &AtomicBool,
    files: &std::sync::mpsc::SyncSender<(PathBuf, PathBuf, u64)>,
) -> io::Result<()> {
    std::fs::create_dir(to)?;
    for item in std::fs::read_dir(from)? {
        if cancelled(meter) || stop.load(Ordering::Relaxed) {
            return Err(interrupted());
        }
        let item = item?;
        // Read with the listing, so no item is opened to ask what it is.
        let meta = item.metadata()?;
        let (from, to) = (item.path(), to.join(item.file_name()));
        if meta.is_symlink() {
            copy_link(&from, &to, &meta)?;
        } else if meta.is_dir() {
            copy_folder(&from, &to, &meta, meter, stop, files)?;
        } else if meta.is_file() {
            files
                .send((from, to, meta.len()))
                .map_err(|_| interrupted())?;
        } else {
            return Err(unavailable("Copying this kind of item"));
        }
    }
    std::fs::set_permissions(to, meta.permissions())
}

fn copy_link(from: &Path, to: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    let target = std::fs::read_link(from)?;
    if meta.file_type().is_symlink_dir() {
        symlink_dir(target, to)
    } else if meta.file_type().is_symlink_file() {
        symlink_file(target, to)
    } else {
        Err(unavailable("Copying this kind of item"))
    }
}

/// Copies the file `from`, `len` bytes long, to the new file `to`, with its
/// times, attributes and other streams, as `CopyFileExW` does.
fn copy_file(from: &Path, to: &Path, len: u64, meter: Option<&Meter>) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_REQUEST_ABORTED, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, PROGRESS_CANCEL, PROGRESS_CONTINUE,
    };
    struct Progress<'a> {
        meter: &'a Meter<'a>,
        seen: std::cell::Cell<u64>,
    }
    impl Progress<'_> {
        fn reached(&self, total: u64) {
            let more = total.saturating_sub(self.seen.replace(total));
            self.meter.copied.fetch_add(more, Ordering::Relaxed);
        }
    }
    unsafe extern "system" fn step(
        _file_size: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: u32,
        _source: HANDLE,
        _target: HANDLE,
        data: *const std::ffi::c_void,
    ) -> u32 {
        // SAFETY: `data` is the `Progress` below, which outlives the copy.
        let progress = unsafe { &*data.cast::<Progress>() };
        progress.reached(transferred.max(0) as u64);
        if progress.meter.cancel.load(Ordering::Relaxed) {
            PROGRESS_CANCEL
        } else {
            PROGRESS_CONTINUE
        }
    }
    let (from, to) = (wide_long(from)?, wide_long(to)?);
    let progress = meter.map(|meter| Progress {
        meter,
        seen: std::cell::Cell::new(0),
    });
    // SAFETY: both paths are NUL-terminated, and `progress` outlives the
    // call, which is the only time `step` runs.
    let copied = unsafe {
        CopyFileExW(
            from.as_ptr(),
            to.as_ptr(),
            progress.as_ref().map(|_| step as _),
            progress
                .as_ref()
                .map_or(std::ptr::null(), |p| std::ptr::from_ref(p).cast()),
            std::ptr::null_mut(),
            COPY_FILE_FAIL_IF_EXISTS,
        )
    };
    if copied == 0 {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(code) if code == ERROR_REQUEST_ABORTED as i32 => interrupted(),
            _ => error,
        });
    }
    if let Some(progress) = &progress {
        progress.reached(len);
    }
    Ok(())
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
pub(super) fn lock(path: &Path, wait: bool) -> io::Result<Lock> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if wait {
        file.lock()?;
    } else {
        file.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
            std::fs::TryLockError::Error(e) => e,
        })?;
    }
    Ok(Lock(file))
}

/// Calls `changed` on its own thread each time a file in `folder` is made,
/// written, renamed or removed, as Windows signals the folder: no polling,
/// and nothing read. Dropping it stops the thread.
pub struct Watch {
    stop: std::sync::Arc<Event>,
}

/// A manual-reset event, closed when dropped.
struct Event(windows_sys::Win32::Foundation::HANDLE);

// Kernel handles may be used from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

impl Watch {
    /// Watches `folder`, which must exist, so `name` in it is heard written
    /// as well as made or replaced.
    pub(crate) fn start(
        folder: &Path,
        _name: &OsStr,
        changed: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
            FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
        };
        use windows_sys::Win32::System::Threading::{
            CreateEventW, INFINITE, WaitForMultipleObjects,
        };
        let filter =
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        // SAFETY: a NUL-terminated path; the handle is closed by the thread.
        let notify = unsafe { FindFirstChangeNotificationW(wide(folder).as_ptr(), 0, filter) };
        if notify == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: plain call; the handle is owned by `Event`.
        let stop = std::sync::Arc::new(Event(unsafe {
            CreateEventW(std::ptr::null(), 1, 0, std::ptr::null())
        }));
        let stopped = stop.clone();
        let notify = Event(notify);
        std::thread::Builder::new()
            .name("monodrive-watch".into())
            .spawn(move || {
                loop {
                    let waits = [notify.0, stopped.0];
                    // SAFETY: both handles are open while this runs.
                    if unsafe { WaitForMultipleObjects(2, waits.as_ptr(), 0, INFINITE) }
                        != WAIT_OBJECT_0
                    {
                        break;
                    }
                    changed();
                    // SAFETY: the change handle is open.
                    if unsafe { FindNextChangeNotification(notify.0) } == 0 {
                        break;
                    }
                }
                // SAFETY: a change handle, which CloseHandle doesn't close.
                unsafe { FindCloseChangeNotification(notify.0) };
                std::mem::forget(notify);
            })?;
        Ok(Self { stop })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the event is open until the last `Arc` goes.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(self.stop.0) };
    }
}

/// Makes what was written to `file` reach the disk before anything written
/// after this does, without waiting for the disk to say it kept it: NTFS
/// writes the file's data and metadata out and skips the flush of the
/// disk's own cache, which is most of a full sync's cost. A file system
/// that can't takes the full sync.
pub(crate) fn barrier(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Wdk::Storage::FileSystem::NtFlushBuffersFileEx;
    const FLUSH_FLAGS_NO_SYNC: u32 = 2;
    // SAFETY: an all-zero status block is valid, and the call only fills it.
    let mut status = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for the call, which takes no parameters.
    let flushed = unsafe {
        NtFlushBuffersFileEx(
            file.as_raw_handle(),
            FLUSH_FLAGS_NO_SYNC,
            std::ptr::null(),
            0,
            &mut status,
        )
    };
    if flushed >= 0 {
        Ok(())
    } else {
        file.sync_data()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// What a test moved to the real Recycle Bin, put back when dropped,
    /// panic or not, so nothing of the test's stays there.
    struct Trashed {
        landed: PathBuf,
        original: PathBuf,
    }

    impl Drop for Trashed {
        fn drop(&mut self) {
            if std::fs::rename(&self.landed, &self.original).is_ok() {
                forget_trashed(&self.landed);
            }
        }
    }

    /// The access `descriptor` grants, in SDDL, as Windows writes it.
    fn sddl(descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR) -> String {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: the descriptor is valid; the call allocates `text`, freed
        // below.
        unsafe {
            assert_ne!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    std::ptr::null_mut(),
                ),
                0
            );
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            sddl
        }
    }

    #[test]
    fn a_recycle_bin_monodrive_makes_admits_only_its_user_the_system_and_administrators() {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        let dir = tempfile::tempdir().unwrap();
        let sid = user_sid().unwrap();
        let bin = dir.path().join("$Recycle.Bin").join(sid);
        make_bin(&bin).unwrap();
        let (mut made, mut expected) = (std::ptr::null_mut(), std::ptr::null_mut());
        let wanted = wide(format!(
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})"
        ));
        // SAFETY: the strings are NUL-terminated; both calls allocate the
        // descriptors they return, freed below.
        unsafe {
            let read = GetNamedSecurityInfoW(
                wide(&bin).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut made,
            );
            assert_eq!(read, 0);
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wanted.as_ptr(),
                    SDDL_REVISION_1,
                    &mut expected,
                    std::ptr::null_mut(),
                ),
                0
            );
        }
        // Windows writes some accounts by alias, as `LA` for the built-in
        // Administrator, so both sides are written by Windows.
        assert_eq!(sddl(made), sddl(expected));
        // SAFETY: allocated above, and used no more.
        unsafe {
            LocalFree(made);
            LocalFree(expected);
        }
    }

    /// A folder holding links, as a node_modules does, copies whole, its
    /// links still links to the same targets.
    #[test]
    fn a_copied_folder_keeps_its_links() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("project");
        std::fs::create_dir_all(from.join("lib")).unwrap();
        std::fs::write(from.join("lib/index.js"), "x").unwrap();
        std::os::windows::fs::symlink_file(r"lib\index.js", from.join("main.js")).unwrap();
        std::os::windows::fs::symlink_dir("lib", from.join("dist")).unwrap();
        let to = dir.path().join("copy");
        copy(&from, &to, None).unwrap();
        for (link, target) in [("main.js", r"lib\index.js"), ("dist", "lib")] {
            assert!(
                std::fs::symlink_metadata(to.join(link))
                    .unwrap()
                    .is_symlink()
            );
            assert_eq!(
                std::fs::read_link(to.join(link)).unwrap(),
                Path::new(target)
            );
        }
        assert_eq!(
            std::fs::read_to_string(to.join("dist/index.js")).unwrap(),
            "x"
        );
    }

    /// Every file lands whole, though they're copied a few at a time, the
    /// meter sees each byte once, and a path past 260 characters copies.
    #[test]
    fn a_copied_folder_holds_every_file_and_counts_its_bytes() {
        use std::sync::atomic::AtomicU64;
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        let deep = from.join("d".repeat(120)).join("e".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let mut bytes = 0;
        for i in 0..200usize {
            let text = "x".repeat(i * 37);
            bytes += text.len() as u64;
            let folder = if i % 2 == 0 { &from } else { &deep };
            std::fs::write(folder.join(format!("file {i}.txt")), text).unwrap();
        }
        let to = dir.path().join("to");
        let (copied, cancel) = (AtomicU64::new(0), AtomicBool::new(false));
        let meter = Meter {
            copied: &copied,
            cancel: &cancel,
        };
        copy(&from, &to, Some(&meter)).unwrap();
        assert_eq!(copied.load(Ordering::Relaxed), bytes);
        for i in 0..200usize {
            let rest = deep.strip_prefix(&from).unwrap();
            let folder = if i % 2 == 0 {
                to.clone()
            } else {
                to.join(rest)
            };
            let text = std::fs::read_to_string(folder.join(format!("file {i}.txt"))).unwrap();
            assert_eq!(text.len(), i * 37, "file {i}");
        }

        // Stopped, it copies nothing more and says so.
        cancel.store(true, Ordering::Relaxed);
        let stopped = copy(&from, &dir.path().join("again"), Some(&meter));
        assert_eq!(stopped.unwrap_err().kind(), io::ErrorKind::Interrupted);
        // A file already there is never replaced.
        cancel.store(false, Ordering::Relaxed);
        let (file, there) = (from.join("file 2.txt"), dir.path().join("there.txt"));
        std::fs::write(&there, "mine").unwrap();
        assert_eq!(
            copy(&file, &there, None).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(&there).unwrap(), "mine");
    }

    #[test]
    fn a_trashed_item_is_listed_and_found_by_its_record_until_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("notes for the bin.txt");
        std::fs::write(&original, "hello").unwrap();
        let id = super::super::id(&original).unwrap();
        let landed = trash(&original).unwrap();
        let trashed = Trashed {
            landed: landed.clone(),
            original: original.clone(),
        };
        assert!(in_bin(&landed) && !original.exists(), "{landed:?}");
        assert_eq!(landed.extension(), original.extension());
        assert_eq!(
            trashed_name(&landed).as_deref(),
            Some("notes for the bin.txt")
        );
        let bin = landed.parent().unwrap();
        let listed = crate::entries::list_dir(bin, true, crate::entries::Sort::default()).unwrap();
        let entry = listed.iter().find(|entry| entry.path == landed).unwrap();
        assert_eq!(entry.name, "notes for the bin.txt");
        assert!(!listed.iter().any(|entry| entry.name.starts_with("$I")));

        assert_eq!(
            find_in_trash(id, &original, |_| false),
            Some(landed.clone())
        );
        assert_eq!(find_in_trash(id, &original, |path| path == landed), None);

        let record = record_of(&landed).unwrap();
        assert!(record.is_file());
        drop(trashed);
        assert!(original.is_file() && !landed.exists() && !record.exists());
    }
}
