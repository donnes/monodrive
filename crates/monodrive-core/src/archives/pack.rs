//! Compressing into 7z and tar.zst. Both are written in order, so one
//! thread reads the files into the encoder, which spreads its own work
//! across every core: LZMA2 in chunks, Zstandard in jobs.

use serde::Deserialize;
use std::fs::File;
use std::io::{self, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

/// LZMA2's preset: 7-Zip's "fast", about twice as quick as its default for
/// an archive a few percent bigger.
const LZMA2_LEVEL: u32 = 3;
/// What each LZMA2 thread compresses on its own: small enough that a block
/// keeps every core busy.
const LZMA2_CHUNK: u64 = 4 << 20;
/// A 7z's files go in solid blocks of about this much, so taking one out
/// later decodes at most a block, not the archive.
const BLOCK: u64 = 128 << 20;
/// Zstandard's default level.
const ZSTD_LEVEL: i32 = 3;
/// Windows' attribute bits for a folder, and for a Unix mode in the top
/// half, as p7zip and 7-Zip on Unix write them.
const FOLDER: u32 = 0x10;
const UNIX_MODE: u32 = 0x8000;

/// One entry, in the order the archive lists it.
#[derive(Deserialize)]
pub struct Item {
    /// Folders' end in `/`.
    pub name: String,
    pub path: PathBuf,
    /// Type and permission bits, as `st_mode` holds them.
    pub mode: u32,
    pub mtime: i64,
    pub body: Body,
}

#[derive(Deserialize)]
pub enum Body {
    Dir,
    Link {
        target: String,
    },
    File {
        len: u64,
        /// Deflate, unless its format is compressed already.
        deflate: bool,
    },
}

fn threads() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

/// A file's data, read only once the encoder reaches it, so a folder of
/// thousands holds one open at a time; or a link's target. Counts what it
/// reads, and stops when cancelled.
struct Data<'a> {
    from: From<'a>,
    cancel: &'a AtomicBool,
    done: &'a AtomicU64,
}

enum From<'a> {
    File(&'a Path, Option<File>),
    Bytes(&'a [u8]),
}

impl Read for Data<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other(CANCELLED));
        }
        let n = match &mut self.from {
            From::Bytes(bytes) => bytes.read(buf)?,
            From::File(path, file) => {
                let file = match file {
                    Some(file) => file,
                    None => file.insert(File::open(&path).map_err(|e| {
                        io::Error::new(e.kind(), format!("{}: {e}", path.display()))
                    })?),
                };
                file.read(buf)?
            }
        };
        if let From::File(_, file) = &mut self.from
            && n == 0
        {
            *file = None;
        }
        self.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

const CANCELLED: &str = "Cancelled.";

/// What a writer's error says, or that it was cancelled.
fn why(e: impl std::fmt::Display, to: &Path, cancel: &AtomicBool) -> String {
    if cancel.load(Ordering::Relaxed) {
        CANCELLED.into()
    } else {
        format!("{}: {e}", to.display())
    }
}

fn create_new(to: &Path) -> Result<BufWriter<File>, String> {
    File::options()
        .write(true)
        .create_new(true)
        .open(to)
        .map(|file| BufWriter::with_capacity(1 << 20, file))
        .map_err(|e| format!("{}: {e}", to.display()))
}

/// Writes `items` into a new 7z archive at `to`: folders and empty files as
/// entries alone, then the files and links in solid blocks.
pub fn seven(
    items: &[Item],
    to: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<(), String> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime, SourceReader};
    let fail = |e: sevenz_rust2::Error| why(e, to, cancel);
    let mut writer = ArchiveWriter::new(create_new(to)?).map_err(fail)?;
    let entry = |item: &Item| {
        let name = item.name.trim_end_matches('/');
        let mut entry = match item.body {
            Body::Dir => ArchiveEntry::new_directory(name),
            _ => ArchiveEntry::new_file(name),
        };
        entry.has_windows_attributes = true;
        entry.windows_attributes = item.mode << 16
            | UNIX_MODE
            | if matches!(item.body, Body::Dir) {
                FOLDER
            } else {
                0
            };
        let modified = u64::try_from(item.mtime)
            .ok()
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds))
            .and_then(|time| NtTime::try_from(time).ok());
        if let Some(modified) = modified {
            entry.has_last_modified_date = true;
            entry.last_modified_date = modified;
        }
        entry
    };
    // Files in formats compressed already go into blocks of their own,
    // stored, as they're stored in a ZIP.
    let mut blocks = [Block::default(), Block::default()];
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let (from, len, stored) = match &item.body {
            Body::Dir | Body::File { len: 0, .. } => {
                let mut alone = entry(item);
                alone.has_stream = false;
                writer
                    .push_archive_entry::<&[u8]>(alone, None)
                    .map_err(fail)?;
                continue;
            }
            Body::Link { target } => (From::Bytes(target.as_bytes()), target.len() as u64, false),
            Body::File { len, deflate } => (From::File(&item.path, None), *len, !deflate),
        };
        let block = &mut blocks[usize::from(stored)];
        block.entries.push(entry(item));
        block
            .readers
            .push(SourceReader::new(Data { from, cancel, done }));
        block.bytes += len;
        if block.bytes >= BLOCK {
            block.push(&mut writer, stored).map_err(fail)?;
        }
    }
    let [packed, stored] = &mut blocks;
    packed.push(&mut writer, false).map_err(fail)?;
    stored.push(&mut writer, true).map_err(fail)?;
    writer
        .finish()
        .map_err(|e| why(e, to, cancel))?
        .into_inner()
        .map_err(|e| why(e.error(), to, cancel))?;
    Ok(())
}

/// Files that go into one solid 7z block together.
#[derive(Default)]
struct Block<'a> {
    entries: Vec<sevenz_rust2::ArchiveEntry>,
    readers: Vec<sevenz_rust2::SourceReader<Data<'a>>>,
    bytes: u64,
}

impl Block<'_> {
    /// Compresses the block into `writer`, with LZMA2 or, for files in
    /// formats compressed already, stored, and empties it.
    fn push(
        &mut self,
        writer: &mut sevenz_rust2::ArchiveWriter<BufWriter<File>>,
        stored: bool,
    ) -> Result<(), sevenz_rust2::Error> {
        use sevenz_rust2::encoder_options::Lzma2Options;
        use sevenz_rust2::{EncoderConfiguration, EncoderMethod};
        let Block {
            entries, readers, ..
        } = std::mem::take(self);
        if entries.is_empty() {
            return Ok(());
        }
        writer.set_content_methods(vec![if stored {
            EncoderConfiguration::new(EncoderMethod::COPY)
        } else {
            Lzma2Options::from_level_mt(LZMA2_LEVEL, threads(), LZMA2_CHUNK).into()
        }]);
        writer.push_archive_entries(entries, readers).map(drop)
    }
}

/// Writes `items` into a new tar compressed with Zstandard at `to`.
pub fn tar_zst(
    items: &[Item],
    to: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<(), String> {
    let fail = |e: io::Error| why(e, to, cancel);
    let mut encoder =
        zstd::stream::write::Encoder::new(create_new(to)?, ZSTD_LEVEL).map_err(fail)?;
    encoder.multithread(threads()).map_err(fail)?;
    let mut tar = tar::Builder::new(encoder);
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let mut header = tar::Header::new_gnu();
        header.set_mode(item.mode & 0o7777);
        header.set_mtime(u64::try_from(item.mtime).unwrap_or(0));
        match &item.body {
            Body::Dir => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                tar.append_data(&mut header, &item.name, io::empty())
            }
            Body::Link { target } => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                tar.append_link(&mut header, &item.name, Path::new(target))
            }
            Body::File { len, .. } => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(*len);
                let data = Data {
                    from: From::File(&item.path, None),
                    cancel,
                    done,
                };
                tar.append_data(&mut header, &item.name, data.take(*len))
            }
        }
        .map_err(fail)?;
    }
    tar.into_inner()
        .and_then(zstd::stream::write::Encoder::finish)
        .and_then(|out| out.into_inner().map_err(io::IntoInnerError::into_error))
        .map_err(fail)?;
    Ok(())
}
