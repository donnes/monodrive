//! Writing an archive's entries, whichever format they come from, once what
//! goes where is worked out: by `listing` for GPUI's app, and by
//! `app/owner_archives.blood` for Blood's.

use super::platform::{Dir, blocked, finish_file};
use super::{CHUNK, Format, stream};
use flate2::bufread::DeflateDecoder;
use serde::Deserialize;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Threads that write an extraction's files, the most file work takes (see
/// docs/performance.md).
const WRITERS: usize = 4;
pub(super) const LOCAL: &[u8] = b"PK\x03\x04";

/// Files and links in one folder that one thread writes in turn.
#[derive(Deserialize)]
pub struct Run {
    /// The folder's names below the item's.
    pub dirs: Vec<String>,
    pub puts: Vec<Put>,
}

/// A file or link to write as `name` in its run's folder.
#[derive(Deserialize)]
pub struct Put {
    /// The entry's name, as messages show it.
    pub said: String,
    pub name: String,
    pub link: bool,
    /// What the archive says it holds, a link's being its target.
    pub size: u64,
    pub modified: Option<i64>,
    pub mode: Option<u32>,
    pub held: Held,
}

/// Where an entry's data is, which depends on the format.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub enum Held {
    /// A ZIP entry, which can be read on its own.
    Zip {
        deflated: bool,
        crc: u32,
        /// Of its local header.
        offset: u64,
        compressed: u64,
    },
    /// A 7z or tar entry, by its place in the archive's order.
    InOrder { index: usize },
}

/// A folder an extraction makes, and what's said if it can't.
#[derive(Deserialize)]
pub struct Folder {
    pub dirs: Vec<String>,
    pub said: String,
    pub modified: Option<i64>,
    pub mode: Option<u32>,
}

/// The open folder an extraction writes below, never through a link.
pub struct Below(Dir);

impl Below {
    /// The folder `to` goes in, for a file or link written there itself.
    pub fn beside(to: &Path) -> Result<Self, String> {
        let folder = to
            .parent()
            .ok_or_else(|| format!("{} can't be extracted to.", to.display()))?;
        Dir::open(folder)
            .map(Self)
            .map_err(|e| format!("{}: {e}", folder.display()))
    }

    /// Makes the new folder `to`, for the item `said` names.
    pub fn new(to: &Path, said: &str) -> Result<Self, String> {
        let name = to
            .file_name()
            .ok_or_else(|| format!("{} can't be extracted to.", to.display()))?;
        Self::beside(to)?
            .0
            .make(name, true)
            .map(Self)
            .map_err(|e| format!("{said}: {e}"))
    }

    /// Makes each folder and those it's in, unless they're there.
    pub fn make(&self, folders: &[Folder], cancel: &AtomicBool) -> Result<(), String> {
        for folder in folders {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            self.descend(&folder.dirs, &folder.said)?;
        }
        Ok(())
    }

    /// Gives each folder its permissions and time, in the order given.
    pub fn finish(&self, folders: &[Folder]) -> Result<(), String> {
        for folder in folders {
            self.descend(&folder.dirs, &folder.said)?
                .finish(folder.mode, folder.modified)
                .map_err(|e| format!("{}: {e}", folder.said))?;
        }
        Ok(())
    }

    /// Writes the files and links of `runs`, whose folders exist by now, from
    /// the archive at `path`: a ZIP's on several threads, since each entry
    /// reads on its own, and a 7z's or tar's in one pass through it. Each
    /// writes no more than the archive says it holds and must match its
    /// checksum. `len` is the archive's as it was listed, `done` counts the
    /// bytes written, and `cancel` stops partway.
    pub fn write(
        &self,
        path: &Path,
        format: Format,
        len: u64,
        runs: &[Run],
        cancel: &AtomicBool,
        done: &AtomicU64,
    ) -> Result<(), String> {
        crate::cloud::refuse_placeholder(path)?;
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled.".into());
        }
        match format {
            Format::Zip => self.write_zip(path, len, runs, cancel, done),
            _ => {
                let mut writer = Writer::new(cancel, done);
                stream::write_in_order(path, format, len, runs, self, &mut writer)
            }
        }
    }

    /// Writes a ZIP's `runs` on up to `WRITERS` threads. The earliest run
    /// that failed says why, as it would have written in order.
    fn write_zip(
        &self,
        path: &Path,
        len: u64,
        runs: &[Run],
        cancel: &AtomicBool,
        done: &AtomicU64,
    ) -> Result<(), String> {
        let next = AtomicUsize::new(0);
        // Runs after the earliest that failed stop; runs before it finish,
        // so its error is the one writing in order would have met first.
        let earliest = AtomicUsize::new(usize::MAX);
        let failed: Mutex<Option<(usize, String)>> = Mutex::new(None);
        let work = || -> Result<(), (usize, String)> {
            let file = File::open(path).map_err(|e| (0, format!("{}: {e}", path.display())))?;
            let mut writer = Writer::new(cancel, done);
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(run) = runs.get(index) else {
                    return Ok(());
                };
                let said = run.puts.first().map_or("", |put| &put.said);
                let dir = self.descend(&run.dirs, said).map_err(|why| (index, why))?;
                for put in &run.puts {
                    if index > earliest.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    zip_data(&file, len, put)
                        .and_then(|(mut data, crc)| writer.write(put, &mut data, Some(crc), &dir))
                        .map_err(|why| (index, why))?;
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 0..WRITERS.min(runs.len()) {
                scope.spawn(|| {
                    if let Err((index, why)) = work() {
                        earliest.fetch_min(index, Ordering::Relaxed);
                        let mut failed = failed.lock().unwrap_or_else(|e| e.into_inner());
                        if failed
                            .as_ref()
                            .is_none_or(|(earliest, _)| index < *earliest)
                        {
                            *failed = Some((index, why));
                        }
                    }
                });
            }
        });
        match failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some((_, why)) => Err(why),
            None => Ok(()),
        }
    }

    /// Opens the folder `dirs` below this one, making what's missing, never
    /// through a link.
    pub(super) fn descend(&self, dirs: &[String], said: &str) -> Result<Dir, String> {
        let mut here = self.0.try_clone().map_err(|e| e.to_string())?;
        for dir in dirs {
            here = here
                .make(OsStr::new(dir), false)
                .map_err(|e| format!("{said} {}", blocked(&e)))?;
        }
        Ok(here)
    }
}

/// Writes files and links from whatever reads each one's data.
pub(super) struct Writer<'a> {
    buffer: Vec<u8>,
    cancel: &'a AtomicBool,
    done: &'a AtomicU64,
}

impl<'a> Writer<'a> {
    fn new(cancel: &'a AtomicBool, done: &'a AtomicU64) -> Self {
        Self {
            buffer: vec![0; CHUNK],
            cancel,
            done,
        }
    }

    /// Writes `put`, which `data` reads, in `dir`, never replacing or
    /// following anything there. `crc` is what the data must match, when the
    /// format keeps one and its reader doesn't check it.
    pub(super) fn write(
        &mut self,
        put: &Put,
        data: &mut dyn Read,
        crc: Option<u32>,
        dir: &Dir,
    ) -> Result<(), String> {
        let (said, name) = (&put.said, OsStr::new(&put.name));
        if put.link {
            let mut target = Vec::new();
            self.pour(put, data, crc, &mut target)?;
            if !stays(&target) {
                return Err(leads_out(said));
            }
            return dir
                .link(name, target, put.modified)
                .map_err(|e| format!("{said} {}", blocked(&e)));
        }
        let out = dir
            .create(name)
            .map_err(|e| format!("{said} {}", blocked(&e)))?;
        let mut out = BufWriter::with_capacity(CHUNK, out);
        self.pour(put, data, crc, &mut out)?;
        let out = out
            .into_inner()
            .map_err(|e| format!("{said}: {}", e.error()))?;
        finish_file(&out, put.mode, put.modified).map_err(|e| format!("{said}: {e}"))
    }

    /// Copies `data` into `out`, refusing more bytes than `put` claims, or
    /// fewer, or a checksum that doesn't match `crc`.
    fn pour(
        &mut self,
        put: &Put,
        data: &mut dyn Read,
        crc: Option<u32>,
        out: &mut impl Write,
    ) -> Result<(), String> {
        let said = &put.said;
        let mut sum = crc32fast::Hasher::new();
        let mut written = 0u64;
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            let n = data
                .read(&mut self.buffer)
                .map_err(|e| format!("{said} is damaged: {e}"))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > put.size {
                return Err(format!(
                    "{said} holds more than the archive says, as zip bombs do, so extraction stopped."
                ));
            }
            if crc.is_some() {
                sum.update(&self.buffer[..n]);
            }
            out.write_all(&self.buffer[..n])
                .map_err(|e| format!("{said}: {e}"))?;
            self.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        if written != put.size || crc.is_some_and(|crc| sum.finalize() != crc) {
            return Err(format!(
                "{said} is damaged: it doesn't match the archive's size or checksum."
            ));
        }
        Ok(())
    }
}

/// What reads a ZIP entry's data from `file`, and its checksum.
fn zip_data<'f>(file: &'f File, len: u64, put: &Put) -> Result<(Box<dyn Read + 'f>, u32), String> {
    let said = &put.said;
    let Held::Zip {
        deflated,
        crc,
        offset,
        compressed,
    } = put.held
    else {
        return Err(format!("{said} isn't in a ZIP archive."));
    };
    let damaged = |e: io::Error| format!("{said} is damaged: {e}");
    let mut reader = file;
    let mut header = [0; 30];
    reader
        .seek(SeekFrom::Start(offset))
        .and_then(|_| reader.read_exact(&mut header))
        .map_err(damaged)?;
    if &header[..4] != LOCAL {
        return Err(format!("{said} is damaged: its header is missing."));
    }
    let length = |at| u64::from(u16::from_le_bytes([header[at], header[at + 1]]));
    let start = offset + 30 + length(26) + length(28);
    if start.checked_add(compressed).is_none_or(|stop| stop > len) {
        return Err(format!(
            "{said} is damaged: it runs past the archive's end."
        ));
    }
    reader.seek(SeekFrom::Start(start)).map_err(damaged)?;
    let raw = BufReader::with_capacity(CHUNK, reader.take(compressed));
    let data: Box<dyn Read + 'f> = if deflated {
        Box::new(DeflateDecoder::new(raw))
    } else {
        Box::new(raw)
    };
    Ok((data, crc))
}

/// Whether a link inside an item, to `target`, can only lead down into its own
/// folder: relative, with no `..` at all. Then no chain of links can climb,
/// whatever their names, so none leads out without Monodrive having to compare
/// names as the volume does.
fn stays(target: &[u8]) -> bool {
    !target.starts_with(b"/")
        && !target.contains(&0)
        && !target.split(|b| *b == b'/').any(|part| part == b"..")
}

pub(super) fn leads_out(said: &str) -> String {
    format!(
        "{said} is a link that leads out of its folder or climbs with .., so it wasn't extracted."
    )
}
