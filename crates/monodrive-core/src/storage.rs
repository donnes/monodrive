//! Storage inspection: what takes up space under a folder the user picks,
//! and which files there are copies of each other. A scan reads metadata
//! the way `sizes` does, through its walk; finding duplicates reads file
//! contents, two files at a time. Both block and stop when asked, so
//! callers run them off the UI thread. Nothing here changes the disk: a
//! cleanup is a plan the operation owner checks again before it trashes
//! anything. docs/storage.md records why the numbers mean what they do.

#[cfg(feature = "rules")]
mod duplicates;
#[cfg(feature = "rules")]
mod scan;

#[cfg(feature = "rules")]
pub use duplicates::{Cleanup, Duplicates, Group, Match, Member};
#[cfg(feature = "rules")]
pub use scan::*;

use crate::disk::{self, FileId, Stamp};
use crate::os_ext::{FileExt, MetadataExt};
use serde::{Deserialize, Serialize};
use std::fs::{File, Metadata};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// Files read at once while looking for duplicates.
const READERS: usize = 2;
/// How much of a file's start, middle and end the first look reads.
const SAMPLE: u64 = 64 * 1024;
const CHUNK: usize = 256 * 1024;
/// How often, in items met or bytes read, `Progress` calls its notify.
#[cfg(feature = "rules")]
const NOTIFY_ITEMS: u64 = 4096;
const NOTIFY_BYTES: u64 = 64 * 1024 * 1024;

/// Shared with whoever runs a scan on another thread: `cancel` stops it,
/// and the counts are worth reading when `notify` says they've grown.
#[derive(Default)]
pub struct Progress {
    cancel: AtomicBool,
    items: AtomicU64,
    read: AtomicU64,
    notify: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Progress {
    /// Calls `notify` on the scanning thread every few thousand items or
    /// tens of megabytes, so a view can redraw without polling.
    pub fn notifying(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            notify: Some(Box::new(notify)),
            ..Self::default()
        }
    }

    /// Stops the scan at its next look.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Set once it's cancelled, for work that takes only a flag.
    pub fn flag(&self) -> &AtomicBool {
        &self.cancel
    }

    /// Files and folders the scan has met.
    pub fn items(&self) -> u64 {
        self.items.load(Ordering::Relaxed)
    }

    /// Bytes looking for duplicates has read.
    pub fn read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    #[cfg(feature = "rules")]
    fn met(&self) {
        self.add(&self.items, 1, NOTIFY_ITEMS);
    }

    fn reading(&self, bytes: u64) {
        self.add(&self.read, bytes, NOTIFY_BYTES);
    }

    fn add(&self, counter: &AtomicU64, n: u64, every: u64) {
        let before = counter.fetch_add(n, Ordering::Relaxed);
        if let Some(notify) = &self.notify
            && (before + n) / every != before / every
        {
            notify();
        }
    }

    pub(crate) fn stop(&self, deadline: Option<Instant>) -> Option<Stop> {
        if self.is_cancelled() {
            Some(Stop::Cancelled)
        } else if deadline.is_some_and(|end| Instant::now() >= end) {
            Some(Stop::Deadline)
        } else {
            None
        }
    }
}

/// Why a scan or a search for duplicates stopped before the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Stop {
    Cancelled,
    Deadline,
    /// It met as many files and folders as a scan may.
    Budget,
}

/// A file as it was met, to hash only while it's still that.
#[derive(Clone, Deserialize)]
pub struct Named {
    pub path: PathBuf,
    pub id: FileId,
    pub size: u64,
    /// Seconds since 1970, and nanoseconds.
    pub modified: (i64, i64),
}

impl Named {
    /// Whether `meta` is still the file that was met.
    fn same(&self, meta: &Metadata) -> bool {
        FileId::of(meta) == self.id
            && meta.len() == self.size
            && (meta.mtime(), meta.mtime_nsec()) == self.modified
    }
}

/// A file's hash, and what it was before it was read whole.
pub struct Hashed {
    pub hash: blake3::Hash,
    pub found: Option<(FileId, Stamp)>,
}

type Hashes = Vec<Option<Result<Hashed, String>>>;

/// Hashes each of `files`, `READERS` at a time, whole or its three samples, or
/// says why it couldn't. `None` for what it hadn't read by the time it stopped.
pub fn hash(
    files: &[Named],
    whole: bool,
    progress: &Progress,
    deadline: Option<Instant>,
) -> (Hashes, Option<Stop>) {
    let next = &AtomicUsize::new(0);
    let results: Vec<(Vec<_>, Option<Stop>)> = std::thread::scope(|scope| {
        let readers: Vec<_> = (0..READERS)
            .map(|_| {
                scope.spawn(move || {
                    // A file evicted since it was met fails to read rather
                    // than downloading.
                    fsearch::no_materialize();
                    let mut done = Vec::new();
                    let mut buffer = vec![0; CHUNK];
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(file) = files.get(index) else {
                            return (done, None);
                        };
                        match digest(file, whole, &mut buffer, progress, deadline) {
                            Ok(result) => done.push((index, result)),
                            Err(stop) => return (done, Some(stop)),
                        }
                    }
                })
            })
            .collect();
        readers
            .into_iter()
            .map(|reader| reader.join().unwrap_or_default())
            .collect()
    });
    let mut hashes: Vec<_> = files.iter().map(|_| None).collect();
    let stop = results.iter().find_map(|(_, stop)| *stop);
    for (index, result) in results.into_iter().flat_map(|(done, _)| done) {
        hashes[index] = Some(result);
    }
    (hashes, stop)
}

/// Reads `file`, whole or its three samples, into one hash.
/// `Err` once stopped; `Ok(Err)` when it can't be read or isn't the file
/// that was met, with why.
fn digest(
    file: &Named,
    whole: bool,
    buffer: &mut [u8],
    progress: &Progress,
    deadline: Option<Instant>,
) -> Result<Result<Hashed, String>, Stop> {
    let path: &Path = &file.path;
    let fail = |e: std::io::Error| crate::cloud::read_error(path, &e);
    let changed = || format!("{} changed since the scan; scan again.", path.display());
    let size = file.size;
    let whole = whole || size <= 3 * SAMPLE;
    if let Some(stop) = progress.stop(deadline) {
        return Err(stop);
    }
    // Taken first, so an edit while it's read shows as a change.
    let stamp = match whole.then(|| disk::stamp(path)).transpose() {
        Ok(stamp) => stamp,
        Err(e) => return Ok(Err(fail(e))),
    };
    let (mut f, meta) = match File::open(path).and_then(|f| Ok((f.metadata()?, f))) {
        Ok((meta, f)) => (f, meta),
        Err(e) => return Ok(Err(fail(e))),
    };
    if !file.same(&meta) || stamp.is_some_and(|(id, _)| file.id.known() && id != file.id) {
        return Ok(Err(changed()));
    }
    let mut hasher = blake3::Hasher::new();
    if whole {
        loop {
            if let Some(stop) = progress.stop(deadline) {
                return Err(stop);
            }
            let n = match f.read(buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Ok(Err(fail(e))),
            };
            hasher.update(&buffer[..n]);
            progress.reading(n as u64);
        }
    } else {
        let sample = &mut buffer[..SAMPLE as usize];
        for at in [0, size / 2 - SAMPLE / 2, size - SAMPLE] {
            if let Err(e) = f.read_exact_at(sample, at) {
                return Ok(Err(fail(e)));
            }
            hasher.update(sample);
            progress.reading(SAMPLE);
        }
    }
    match f.metadata() {
        Ok(now) if file.same(&now) => Ok(Ok(Hashed {
            hash: hasher.finalize(),
            found: stamp,
        })),
        Ok(_) => Ok(Err(changed())),
        Err(e) => Ok(Err(fail(e))),
    }
}

#[cfg(all(test, feature = "rules"))]
mod tests;
