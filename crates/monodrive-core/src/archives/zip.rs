//! Writing a new ZIP archive's data on every core. Each file is cut into
//! pieces that workers read and deflate at once, as pigz does: a piece starts
//! from the 32 KiB before it, so the archive barely grows, and ends on a byte
//! boundary, so the pieces join into one deflate stream. One thread writes
//! them in order, leaving room for each header, which `write_at` fills in once
//! its checksum and sizes are known. The headers are whoever's who asks: see
//! `create` for GPUI's app, and `app/core_zip.blood` for Blood's.

use crate::os_ext::FileExt;
use flate2::{Compress, Compression, FlushCompress, Status};
use serde::{Deserialize, Serialize};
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

/// What an archive holds next: `gap` bytes to fill in later, then a file.
#[derive(Deserialize)]
pub struct Part {
    pub gap: u64,
    pub file: Option<Source>,
}

#[derive(Deserialize)]
pub struct Source {
    pub path: PathBuf,
    pub len: u64,
    /// Deflate, unless its format is compressed already.
    pub deflate: bool,
}

/// A file's data as it was written.
#[derive(Clone, Copy, Serialize)]
pub struct Packed {
    pub crc: u32,
    pub size: u64,
    pub deflated: bool,
}

/// A part of a file that one worker reads and deflates.
struct Piece<'a> {
    source: &'a Source,
    at: u64,
    len: u64,
    /// The file's last piece, which ends its deflate stream.
    last: bool,
}

/// A piece, read and maybe deflated.
struct Done {
    data: Vec<u8>,
    crc: crc32fast::Hasher,
    deflated: bool,
}

/// Writes `parts` into a new file at `to`, and says how each file's data went
/// in. `done` counts the bytes read; `cancel` stops partway.
pub fn pack(
    parts: &[Part],
    to: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<Vec<Packed>, String> {
    let pieces = cut(parts);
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
            scope.spawn(|| queue.work(&pieces, workers * AHEAD, cancel, done));
        }
        let written = write(parts, &queue, file, cancel);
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

/// Writes `bytes` at each offset in the file at `to`, as many of them as it
/// says.
pub fn write_at(to: &Path, places: &[(u64, usize)], mut bytes: &[u8]) -> Result<(), String> {
    let mut write = || -> io::Result<()> {
        let file = File::options().write(true).open(to)?;
        for (offset, len) in places {
            let (now, rest) = bytes
                .split_at_checked(*len)
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            write_all_at(&file, now, *offset)?;
            bytes = rest;
        }
        Ok(())
    };
    write().map_err(|e| format!("{}: {e}", to.display()))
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

/// Every file's pieces, in the order they're written.
fn cut(parts: &[Part]) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    for source in parts.iter().filter_map(|part| part.file.as_ref()) {
        let mut at = 0;
        while at < source.len {
            let len = PIECE.min(source.len - at);
            pieces.push(Piece {
                source,
                at,
                len,
                last: at + len == source.len,
            });
            at += len;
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
    packed: HashMap<usize, Result<Done, Failed>>,
    /// Pieces the writer has taken.
    taken: usize,
}

impl Queue {
    fn work(&self, pieces: &[Piece], ahead: usize, cancel: &AtomicBool, done: &AtomicU64) {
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
                deflated(piece).inspect(|_| {
                    done.fetch_add(piece.len, Ordering::Relaxed);
                })
            };
            self.lock().packed.insert(index, packed);
            self.changed.notify_all();
        }
    }

    /// The piece at `index`, once a worker has packed it.
    fn take(&self, index: usize) -> Result<Done, Failed> {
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

/// Reads `piece` and deflates it, unless its file is stored.
fn deflated(piece: &Piece) -> Result<Done, Failed> {
    let path = &piece.source.path;
    let fail = |e: io::Error| Failed::Source(path.clone(), e.to_string());
    let source = File::open(path).map_err(fail)?;
    let mut raw = vec![0; piece.len as usize];
    source.read_exact_at(&mut raw, piece.at).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            Failed::Source(path.clone(), "changed while it was compressed.".into())
        } else {
            fail(e)
        }
    })?;
    let mut crc = crc32fast::Hasher::new();
    crc.update(&raw);
    if !piece.source.deflate {
        return Ok(Done {
            data: raw,
            crc,
            deflated: false,
        });
    }
    let mut deflater = Compress::new(Compression::default(), false);
    if piece.at > 0 {
        let start = piece.at.saturating_sub(WINDOW);
        let mut window = vec![0; (piece.at - start) as usize];
        source.read_exact_at(&mut window, start).map_err(fail)?;
        deflater
            .set_dictionary(&window)
            .map_err(|e| Failed::Source(path.clone(), e.to_string()))?;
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
            .map_err(|e| Failed::Source(path.clone(), e.to_string()))?;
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
        return Ok(Done {
            data: raw,
            crc,
            deflated: false,
        });
    }
    Ok(Done {
        data,
        crc,
        deflated: true,
    })
}

/// Writes every part, taking each file's pieces from the workers in order.
fn write(
    parts: &[Part],
    queue: &Queue,
    file: File,
    cancel: &AtomicBool,
) -> Result<Vec<Packed>, Failed> {
    let mut out = BufWriter::with_capacity(PIECE as usize, file);
    let mut written = Vec::new();
    let mut next = 0;
    for part in parts {
        if cancel.load(Ordering::Relaxed) {
            return Err(Failed::Cancelled);
        }
        io::copy(&mut io::Read::take(io::repeat(0), part.gap), &mut out)?;
        let Some(source) = &part.file else {
            continue;
        };
        let mut crc = crc32fast::Hasher::new();
        let mut packed = Packed {
            crc: 0,
            size: 0,
            deflated: false,
        };
        for _ in 0..source.len.div_ceil(PIECE) {
            let piece = queue.take(next)?;
            next += 1;
            crc.combine(&piece.crc);
            packed.size += piece.data.len() as u64;
            packed.deflated = piece.deflated;
            out.write_all(&piece.data)?;
        }
        packed.crc = crc.finalize();
        written.push(packed);
    }
    out.into_inner().map_err(|e| e.into_error())?;
    Ok(written)
}

fn write_all_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_all_at(file, bytes, offset);
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < bytes.len() {
            match file.seek_write(&bytes[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}
