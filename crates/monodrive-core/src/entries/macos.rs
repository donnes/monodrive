//! Listing a folder on macOS, through `getattrlistbulk`.

use super::{Item, Kind};
use std::path::Path;

/// `ATTR_CMN_ERROR` and the `vtype`s from <sys/attr.h> and <sys/vnode.h>,
/// which libc doesn't export.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;
const VLNK: u32 = 5;

/// Calls `each` with every item in `dir`, or with why one couldn't be read,
/// so one bad item never hides the rest; `each` can stop the walk with an
/// error. Each `getattrlistbulk` call hands back hundreds of items' names,
/// types, sizes, dates, flags and inodes, where `read_dir` takes an `lstat`
/// per item, which is most of the time a listing takes. A volume that
/// can't answer it is read with `read_dir` and `lstat` instead.
pub(crate) fn each_item(
    dir: &Path,
    mut each: impl FnMut(std::io::Result<Item>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let folder = std::fs::File::open(dir)?;
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_ERROR
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_MODTIME
            | libc::ATTR_CMN_FLAGS
            | libc::ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    let mut buffer = vec![0u8; 256 * 1024];
    let mut first = true;
    loop {
        // SAFETY: `wanted` and `buffer` outlive the call, and the kernel
        // writes no more than `buffer.len()` bytes.
        let count = unsafe {
            libc::getattrlistbulk(
                folder.as_raw_fd(),
                (&raw mut wanted).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        match count {
            0 => return Ok(()),
            ..0 => {
                let error = std::io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EINTR) => {}
                    Some(libc::ENOTSUP) if first => return each_by_lstat(dir, each),
                    _ => return Err(error),
                }
            }
            _ => {
                first = false;
                let mut rest = buffer.as_slice();
                for _ in 0..count {
                    let Some(length) = u32_at(rest, 0).map(|n| n as usize) else {
                        break;
                    };
                    let Some((record, after)) = rest.split_at_checked(length) else {
                        break;
                    };
                    rest = after;
                    if let Some(item) = parse_record(record) {
                        each(item)?;
                    }
                }
            }
        }
    }
}

/// `each_item` the slow way, for a volume `getattrlistbulk` can't read.
fn each_by_lstat(
    dir: &Path,
    mut each: impl FnMut(std::io::Result<Item>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    for item in std::fs::read_dir(dir)? {
        let item = item.and_then(|item| Ok((item.file_name(), item.metadata()?)));
        match item {
            Err(error) => each(Err(error))?,
            Ok((name, meta)) => each(Ok(Item {
                name: name.as_bytes(),
                kind: Kind::of(meta.file_type()),
                size: if meta.is_dir() { 0 } else { meta.size() },
                modified: (meta.mtime(), meta.mtime_nsec()),
                flags: std::os::darwin::fs::MetadataExt::st_flags(&meta),
                inode: meta.ino(),
            }))?,
        }
    }
    Ok(())
}

/// One item from `getattrlistbulk`'s buffer: its length, the attributes
/// returned, then each one asked for that came back, in the order of their
/// bits, 4-byte aligned. `None` for a record too short to hold a name.
fn parse_record(record: &[u8]) -> Option<std::io::Result<Item<'_>>> {
    let returned = u32_at(record, 4)?;
    let file_returned = u32_at(record, 16)?;
    // After the length and the five words of `attribute_set_t`.
    let mut at = 24;
    let has = |bit: u32| returned & bit != 0;
    if has(ATTR_CMN_ERROR) {
        let error = u32_at(record, at)?;
        if error != 0 {
            return Some(Err(std::io::Error::from_raw_os_error(error as i32)));
        }
        at += 4;
    }
    if !has(libc::ATTR_CMN_NAME) {
        return None;
    }
    // An `attrreference_t`: where the name starts, from here, and its
    // length with the closing NUL.
    let start = at.checked_add_signed(i32::from_ne_bytes(word(record, at)?) as isize)?;
    let length = u32_at(record, at + 4)? as usize;
    let name = record.get(start..start + length.checked_sub(1)?)?;
    at += 8;
    let mut kind = Kind::Other;
    if has(libc::ATTR_CMN_OBJTYPE) {
        kind = match u32_at(record, at)? {
            VREG => Kind::File,
            VDIR => Kind::Dir,
            VLNK => Kind::Link,
            _ => Kind::Other,
        };
        at += 4;
    }
    let mut modified = (0, 0);
    if has(libc::ATTR_CMN_MODTIME) {
        // A `timespec`: whole seconds, then nanoseconds.
        modified = (i64_at(record, at)?, i64_at(record, at + 8)?);
        at += 16;
    }
    let mut flags = 0;
    if has(libc::ATTR_CMN_FLAGS) {
        flags = u32_at(record, at)?;
        at += 4;
    }
    let mut inode = 0;
    if has(libc::ATTR_CMN_FILEID) {
        inode = u64::from_ne_bytes(record.get(at..at + 8)?.try_into().ok()?);
        at += 8;
    }
    let size = if file_returned & libc::ATTR_FILE_DATALENGTH != 0 {
        u64::try_from(i64_at(record, at)?).unwrap_or(0)
    } else {
        0
    };
    Some(Ok(Item {
        name,
        kind,
        size,
        modified,
        flags,
        inode,
    }))
}

fn word(bytes: &[u8], at: usize) -> Option<[u8; 4]> {
    bytes.get(at..at + 4)?.try_into().ok()
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    word(bytes, at).map(u32::from_ne_bytes)
}

fn i64_at(bytes: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_ne_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}
