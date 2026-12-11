//! Compressing items into a new ZIP archive on every core. Each file is cut
//! into pieces that workers read and deflate at once, as pigz does: a piece
//! starts from the 32 KiB before it, so the archive barely grows, and ends
//! on a byte boundary, so the pieces join into one deflate stream. One
//! thread writes them in order. Files whose formats are already compressed
//! are stored, as is any small file deflate wouldn't shrink.

use super::{CENTRAL, END, END64, LOCAL, LOCATOR, TIMESTAMP, ZIP64};
use crate::os_ext::MetadataExt;
use flate2::{Compress, Compression, FlushCompress, Status};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// How much of a file one worker deflates at a time.
const PIECE: u64 = 1 << 20;
/// How far back deflate looks, which a piece takes from the one before.
const WINDOW: u64 = 32 << 10;
/// Pieces each worker may run ahead of the writer, which bounds memory.
const AHEAD: usize = 2;
/// From this size a file's local header holds ZIP64 sizes. Deflate can grow
/// incompressible data by a few bytes per 16 KiB, so this leaves room for
/// that under 4 GiB.
const LARGE: u64 = 0xFF00_0000;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;

/// Formats that are compressed already, so deflating them spends time for
/// nothing.
const COMPRESSED: &[&str] = &[
    "7z", "aac", "apk", "avi", "avif", "br", "bz2", "dmg", "docx", "epub", "flac", "gif", "gz",
    "heic", "heif", "ipa", "jar", "jpeg", "jpg", "key", "m4a", "m4v", "mkv", "mov", "mp3", "mp4",
    "numbers", "odp", "ods", "odt", "ogg", "opus", "pages", "png", "pptx", "rar", "tgz", "webm",
    "webp", "woff", "woff2", "xlsx", "xz", "zip", "zst",
];

fn compressed_already(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            COMPRESSED
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// One entry, in the order the archive lists it.
pub(super) struct Item {
    /// Folders' end in `/`.
    pub(super) name: String,
    pub(super) path: PathBuf,
    /// Type and permission bits, as `st_mode` holds them.
    pub(super) mode: u32,
    pub(super) mtime: i64,
    pub(super) body: Body,
}

pub(super) enum Body {
    Dir,
    Link(Vec<u8>),
    File {
        len: u64,
        /// Deflate, unless its format is compressed already.
        deflate: bool,
    },
}

/// A part of a file that one worker reads and deflates.
struct Piece {
    item: usize,
    at: u64,
    len: u64,
    deflate: bool,
    /// The file's last piece, which ends its deflate stream.
    last: bool,
}

/// A piece, read and maybe deflated.
struct Packed {
    data: Vec<u8>,
    crc: crc32fast::Hasher,
    /// A whole small file that deflate didn't shrink, kept as it was.
    stored: bool,
}

/// What a central directory entry needs once its data is written.
struct Written {
    name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
    mode: u32,
    mtime: i64,
    large: bool,
}

/// Writes `items` into a new ZIP archive at `to`.
pub(super) fn zip(
    items: &[Item],
    to: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<(), String> {
    let pieces = cut(items);
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| format!("{}: {e}", to.display()))?;
    let queue = Queue {
        next: AtomicUsize::new(0),
        slots: Mutex::new(Slots::default()),
        changed: Condvar::new(),
        stop: AtomicBool::new(false),
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(pieces.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| queue.work(items, &pieces, workers * AHEAD, cancel, done));
        }
        let written = write(items, &queue, file, cancel);
        queue.stop.store(true, Ordering::Relaxed);
        queue.changed.notify_all();
        written
    })
    .map_err(|why| match why {
        Failed::Cancelled => "Cancelled.".to_string(),
        Failed::Source(path, why) => format!("{}: {why}", path.display()),
        Failed::Archive(e) => format!("{}: {e}", to.display()),
    })
}

enum Failed {
    Cancelled,
    /// Reading one of the items.
    Source(PathBuf, String),
    /// Writing the archive.
    Archive(io::Error),
}

impl From<io::Error> for Failed {
    fn from(e: io::Error) -> Self {
        Failed::Archive(e)
    }
}

/// Every entry under `items`, each folder before what it holds, in name
/// order.
pub(super) fn walk(items: &[PathBuf], cancel: &AtomicBool) -> Result<Vec<Item>, String> {
    let mut walked = Vec::new();
    for item in items {
        let name = item
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("{}: can't be named in an archive.", item.display()))?;
        let mut pending = vec![(item.clone(), name.to_string())];
        while let Some((path, name)) = pending.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
            let meta = std::fs::symlink_metadata(&path).map_err(|e| fail(&e))?;
            let kind = meta.file_type();
            let body = if kind.is_dir() {
                let mut inside = std::fs::read_dir(&path)
                    .and_then(|items| {
                        items
                            .map(|item| item.map(|item| item.file_name()))
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .map_err(|e| fail(&e))?;
                // Popped in name order, each folder before what it holds.
                inside.sort_unstable_by(|a, b| b.cmp(a));
                for child in inside {
                    let label = child
                        .to_str()
                        .ok_or_else(|| fail(&"a name inside can't be stored"))?;
                    pending.push((path.join(&child), format!("{name}/{label}")));
                }
                Body::Dir
            } else if kind.is_symlink() {
                let target = std::fs::read_link(&path).map_err(|e| fail(&e))?;
                let target = target
                    .to_str()
                    .ok_or_else(|| fail(&"its target can't be stored"))?;
                Body::Link(target.as_bytes().to_vec())
            } else if kind.is_file() {
                Body::File {
                    len: meta.len(),
                    deflate: !compressed_already(&path),
                }
            } else {
                continue;
            };
            let name = match body {
                Body::Dir => format!("{name}/"),
                _ => name,
            };
            if name.len() > usize::from(u16::MAX) {
                return Err(fail(&"its name is too long for a ZIP archive"));
            }
            walked.push(Item {
                name,
                path,
                mode: meta.mode() & 0o170_777,
                mtime: meta.mtime(),
                body,
            });
        }
    }
    Ok(walked)
}

/// Every file's pieces, in the order they're written.
fn cut(items: &[Item]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if let Body::File { len, deflate } = item.body {
            let mut at = 0;
            while at < len {
                let n = PIECE.min(len - at);
                pieces.push(Piece {
                    item: index,
                    at,
                    len: n,
                    deflate,
                    last: at + n == len,
                });
                at += n;
            }
        }
    }
    pieces
}

/// Pieces handed to workers in order, and their results back to the writer.
struct Queue {
    next: AtomicUsize,
    slots: Mutex<Slots>,
    changed: Condvar,
    /// The writer is done, whether it finished or failed.
    stop: AtomicBool,
}

#[derive(Default)]
struct Slots {
    packed: HashMap<usize, Result<Packed, Failed>>,
    /// Pieces the writer has taken.
    taken: usize,
}

impl Queue {
    fn work(
        &self,
        items: &[Item],
        pieces: &[Piece],
        ahead: usize,
        cancel: &AtomicBool,
        done: &AtomicU64,
    ) {
        loop {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(piece) = pieces.get(index) else {
                return;
            };
            let mut slots = self.lock();
            while index >= slots.taken + ahead && !self.stop.load(Ordering::Relaxed) {
                slots = self.changed.wait(slots).unwrap_or_else(|e| e.into_inner());
            }
            drop(slots);
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            let packed = if cancel.load(Ordering::Relaxed) {
                Err(Failed::Cancelled)
            } else {
                pack(&items[piece.item].path, piece).inspect(|_| {
                    done.fetch_add(piece.len, Ordering::Relaxed);
                })
            };
            self.lock().packed.insert(index, packed);
            self.changed.notify_all();
        }
    }

    /// The piece at `index`, once a worker has packed it.
    fn take(&self, index: usize) -> Result<Packed, Failed> {
        let mut slots = self.lock();
        loop {
            if let Some(packed) = slots.packed.remove(&index) {
                slots.taken = index + 1;
                drop(slots);
                self.changed.notify_all();
                return packed;
            }
            slots = self.changed.wait(slots).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Reads `piece` of the file at `path` and deflates it, unless the file is
/// stored.
fn pack(path: &Path, piece: &Piece) -> Result<Packed, Failed> {
    let fail = |e: io::Error| Failed::Source(path.to_path_buf(), e.to_string());
    let source = File::open(path).map_err(fail)?;
    let mut raw = vec![0; piece.len as usize];
    read_exact_at(&source, &mut raw, piece.at).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            Failed::Source(
                path.to_path_buf(),
                "changed while it was compressed.".into(),
            )
        } else {
            fail(e)
        }
    })?;
    let mut crc = crc32fast::Hasher::new();
    crc.update(&raw);
    if !piece.deflate {
        return Ok(Packed {
            data: raw,
            crc,
            stored: false,
        });
    }
    let mut deflater = Compress::new(Compression::default(), false);
    if piece.at > 0 {
        let start = piece.at.saturating_sub(WINDOW);
        let mut window = vec![0; (piece.at - start) as usize];
        read_exact_at(&source, &mut window, start).map_err(fail)?;
        deflater
            .set_dictionary(&window)
            .map_err(|e| Failed::Source(path.to_path_buf(), e.to_string()))?;
    }
    let last = piece.last;
    let flush = if last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };
    let mut data = Vec::with_capacity(raw.len() + raw.len() / 64 + 64);
    loop {
        let read = deflater.total_in() as usize;
        let status = deflater
            .compress_vec(&raw[read..], &mut data, flush)
            .map_err(|e| Failed::Source(path.to_path_buf(), e.to_string()))?;
        let finished = if last {
            status == Status::StreamEnd
        } else {
            deflater.total_in() as usize == raw.len() && data.len() < data.capacity()
        };
        if finished {
            break;
        }
        data.reserve(data.capacity().max(4096));
    }
    // A small file deflate didn't shrink is worth storing as it was.
    if piece.at == 0 && last && data.len() >= raw.len() {
        return Ok(Packed {
            data: raw,
            crc,
            stored: true,
        });
    }
    Ok(Packed {
        data,
        crc,
        stored: false,
    })
}

/// Writes every entry and the central directory, taking each file's
/// pieces from the workers in order.
fn write(items: &[Item], queue: &Queue, file: File, cancel: &AtomicBool) -> Result<(), Failed> {
    let mut out = Out {
        file: BufWriter::with_capacity(PIECE as usize, file),
        at: 0,
    };
    let mut written = Vec::with_capacity(items.len());
    let mut next = 0;
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            return Err(Failed::Cancelled);
        }
        let offset = out.at;
        let mut entry = Written {
            name: item.name.clone(),
            method: STORED,
            crc: 0,
            compressed: 0,
            size: 0,
            offset,
            mode: item.mode,
            mtime: item.mtime,
            large: false,
        };
        match &item.body {
            Body::Dir => out.local(&entry)?,
            Body::Link(target) => {
                entry.crc = crc32fast::hash(target);
                entry.size = target.len() as u64;
                entry.compressed = entry.size;
                out.local(&entry)?;
                out.put(target)?;
            }
            Body::File { len, deflate } => {
                entry.size = *len;
                entry.large = *len >= LARGE;
                let count = len.div_ceil(PIECE) as usize;
                if count == 0 {
                    out.local(&entry)?;
                } else if count == 1 {
                    // All of it is in hand, so the header can say what it holds.
                    let packed = queue.take(next)?;
                    next += 1;
                    entry.method = if *deflate && !packed.stored {
                        DEFLATED
                    } else {
                        STORED
                    };
                    entry.crc = packed.crc.finalize();
                    entry.compressed = packed.data.len() as u64;
                    out.local(&entry)?;
                    out.put(&packed.data)?;
                } else {
                    entry.method = if *deflate { DEFLATED } else { STORED };
                    out.local(&entry)?;
                    let mut crc = crc32fast::Hasher::new();
                    for _ in 0..count {
                        let packed = queue.take(next)?;
                        next += 1;
                        crc.combine(&packed.crc);
                        entry.compressed += packed.data.len() as u64;
                        out.put(&packed.data)?;
                    }
                    entry.crc = crc.finalize();
                    if !entry.large && entry.compressed > u64::from(u32::MAX) {
                        return Err(Failed::Source(
                            item.path.clone(),
                            "grew past 4 GiB while it was compressed.".into(),
                        ));
                    }
                    out.patch(&entry)?;
                }
            }
        }
        written.push(entry);
    }
    out.central(&written)?;
    out.file.into_inner().map_err(|e| e.into_error())?;
    Ok(())
}

/// The archive being written, and how far.
struct Out {
    file: BufWriter<File>,
    at: u64,
}

impl Out {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.at += bytes.len() as u64;
        Ok(())
    }

    fn local(&mut self, entry: &Written) -> io::Result<()> {
        let (time, date) = to_dos(entry.mtime);
        let mut extra = timestamp(entry.mtime);
        let (compressed, size) = if entry.large {
            extra.extend(field(ZIP64, &[entry.size, entry.compressed]));
            (u32::MAX, u32::MAX)
        } else {
            (entry.compressed as u32, entry.size as u32)
        };
        let mut header = Vec::with_capacity(30 + entry.name.len() + extra.len());
        header.extend_from_slice(LOCAL);
        header.extend(u16::to_le_bytes(needs(entry.large)));
        header.extend(u16::to_le_bytes(flags(&entry.name)));
        header.extend(u16::to_le_bytes(entry.method));
        header.extend(u16::to_le_bytes(time));
        header.extend(u16::to_le_bytes(date));
        header.extend(u32::to_le_bytes(entry.crc));
        header.extend(u32::to_le_bytes(compressed));
        header.extend(u32::to_le_bytes(size));
        header.extend(u16::to_le_bytes(entry.name.len() as u16));
        header.extend(u16::to_le_bytes(extra.len() as u16));
        header.extend_from_slice(entry.name.as_bytes());
        header.extend(extra);
        self.put(&header)
    }

    /// Fills in the checksum and sizes of a local header written before
    /// its data was.
    fn patch(&mut self, entry: &Written) -> io::Result<()> {
        self.file.flush()?;
        let file = self.file.get_ref();
        write_all_at(file, &entry.crc.to_le_bytes(), entry.offset + 14)?;
        if entry.large {
            // The ZIP64 field follows the name and the timestamp's field.
            let at =
                entry.offset + 30 + entry.name.len() as u64 + timestamp(entry.mtime).len() as u64;
            let mut sizes = entry.size.to_le_bytes().to_vec();
            sizes.extend(entry.compressed.to_le_bytes());
            write_all_at(file, &sizes, at + 4)
        } else {
            let mut sizes = (entry.compressed as u32).to_le_bytes().to_vec();
            sizes.extend((entry.size as u32).to_le_bytes());
            write_all_at(file, &sizes, entry.offset + 18)
        }
    }

    fn central(&mut self, entries: &[Written]) -> io::Result<()> {
        let start = self.at;
        for entry in entries {
            let (time, date) = to_dos(entry.mtime);
            let mut extra = timestamp(entry.mtime);
            let mut wide = Vec::new();
            let mut narrow = |value: u64, wide_too: bool| {
                if wide_too || value >= u64::from(u32::MAX) {
                    wide.push(value);
                    u32::MAX
                } else {
                    value as u32
                }
            };
            let size = narrow(entry.size, entry.large);
            let compressed = narrow(entry.compressed, entry.large);
            let offset = narrow(entry.offset, false);
            if !wide.is_empty() {
                extra.extend(field(ZIP64, &wide));
            }
            let external = entry.mode << 16 | u32::from(entry.name.ends_with('/')) << 4;
            let mut header = Vec::with_capacity(46 + entry.name.len() + extra.len());
            header.extend_from_slice(CENTRAL);
            // Made on Unix, so readers take the mode from the top half.
            header.extend(u16::to_le_bytes(3 << 8 | needs(true)));
            header.extend(u16::to_le_bytes(needs(!wide.is_empty())));
            header.extend(u16::to_le_bytes(flags(&entry.name)));
            header.extend(u16::to_le_bytes(entry.method));
            header.extend(u16::to_le_bytes(time));
            header.extend(u16::to_le_bytes(date));
            header.extend(u32::to_le_bytes(entry.crc));
            header.extend(u32::to_le_bytes(compressed));
            header.extend(u32::to_le_bytes(size));
            header.extend(u16::to_le_bytes(entry.name.len() as u16));
            header.extend(u16::to_le_bytes(extra.len() as u16));
            // Comment length, disk, internal attributes.
            header.extend([0; 6]);
            header.extend(u32::to_le_bytes(external));
            header.extend(u32::to_le_bytes(offset));
            header.extend_from_slice(entry.name.as_bytes());
            header.extend(extra);
            self.put(&header)?;
        }
        let (count, size) = (entries.len() as u64, self.at - start);
        let wide = count >= 0xFFFF || size >= u64::from(u32::MAX) || start >= u64::from(u32::MAX);
        if wide {
            let record = self.at;
            let mut end = END64.to_vec();
            end.extend(44u64.to_le_bytes());
            end.extend(u16::to_le_bytes(3 << 8 | needs(true)));
            end.extend(u16::to_le_bytes(needs(true)));
            end.extend([0; 8]);
            for value in [count, count, size, start] {
                end.extend(value.to_le_bytes());
            }
            end.extend_from_slice(LOCATOR);
            end.extend(0u32.to_le_bytes());
            end.extend(record.to_le_bytes());
            end.extend(1u32.to_le_bytes());
            self.put(&end)?;
        }
        let clamp = |value: u64, max: u64| if wide { max } else { value };
        let mut end = END.to_vec();
        end.extend([0; 4]);
        let entries = clamp(count, 0xFFFF) as u16;
        end.extend(entries.to_le_bytes());
        end.extend(entries.to_le_bytes());
        end.extend((clamp(size, u64::from(u32::MAX)) as u32).to_le_bytes());
        end.extend((clamp(start, u64::from(u32::MAX)) as u32).to_le_bytes());
        end.extend([0; 2]);
        self.put(&end)
    }
}

/// The ZIP version a reader needs: 4.5 for ZIP64, 2.0 for deflate and
/// folders.
fn needs(zip64: bool) -> u16 {
    if zip64 { 45 } else { 20 }
}

/// Marks a name that isn't ASCII as UTF-8, which every name here is.
fn flags(name: &str) -> u16 {
    if name.is_ascii() { 0 } else { 1 << 11 }
}

/// An extra field with `values` as 8-byte numbers.
fn field(id: u16, values: &[u64]) -> Vec<u8> {
    let mut bytes = id.to_le_bytes().to_vec();
    bytes.extend(((values.len() * 8) as u16).to_le_bytes());
    for value in values {
        bytes.extend(value.to_le_bytes());
    }
    bytes
}

/// The modification time to the second, where it fits.
fn timestamp(mtime: i64) -> Vec<u8> {
    match i32::try_from(mtime) {
        Ok(seconds) => {
            let mut bytes = TIMESTAMP.to_le_bytes().to_vec();
            bytes.extend(5u16.to_le_bytes());
            bytes.push(1);
            bytes.extend(seconds.to_le_bytes());
            bytes
        }
        Err(_) => Vec::new(),
    }
}

/// Fills `buf` from `offset` in `file`, which threads read at once.
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_exact_at(file, buf, offset);
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            match file.seek_read(&mut buf[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

/// Writes `bytes` at `offset` in `file`, leaving where it writes next where
/// it was: Windows' positioned write moves it, so it's put back there.
fn write_all_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_all_at(file, bytes, offset);
    #[cfg(windows)]
    {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::FileExt;
        let mut position = file;
        let back = position.stream_position()?;
        let mut done = 0;
        while done < bytes.len() {
            match file.seek_write(&bytes[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                n => done += n,
            }
        }
        position.seek(SeekFrom::Start(back)).map(drop)
    }
}

/// `seconds` as a DOS time and date in local time, which ZIP keeps; 1980
/// for what it can't hold.
#[cfg(windows)]
fn to_dos(seconds: i64) -> (u16, u16) {
    use chrono::{Datelike, Local, Timelike};
    let Some(t) = chrono::DateTime::from_timestamp(seconds, 0)
        .map(|t| t.with_timezone(&Local))
        .filter(|t| (1980..=2107).contains(&t.year()))
    else {
        return (0, 1 << 5 | 1);
    };
    let time = (t.hour() << 11) | (t.minute() << 5) | (t.second().min(59) / 2);
    let date = ((t.year() as u32 - 1980) << 9) | (t.month() << 5) | t.day();
    (time as u16, date as u16)
}

/// `seconds` as a DOS time and date in local time, which ZIP keeps; 1980
/// for what it can't hold.
#[cfg(unix)]
fn to_dos(seconds: i64) -> (u16, u16) {
    // SAFETY: an all-zero tm is valid, and localtime_r writes only into it.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&seconds, &mut tm).is_null()).then_some(tm)
    };
    let Some(tm) = tm.filter(|tm| (80..=207).contains(&tm.tm_year)) else {
        return (0, 1 << 5 | 1);
    };
    let time = (tm.tm_hour << 11) | (tm.tm_min << 5) | (tm.tm_sec.min(59) / 2);
    let date = ((tm.tm_year - 80) << 9) | ((tm.tm_mon + 1) << 5) | tm.tm_mday;
    (time as u16, date as u16)
}
