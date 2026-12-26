//! What takes up space under a folder, for GPUI's app. Blood's app adds up its
//! own (`app/core_scan.blood`).

use super::{Hashed, Named, Progress, Stop, hash};
use crate::disk::FileId;
use crate::os_ext::MetadataExt;
use crate::sizes::{self, Met};
use crate::wire;
use serde::Serialize;
use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// A scan stops after meeting this many files and folders, which bounds
/// what it holds: about 100 bytes each.
pub const MAX_ITEMS: usize = 500_000;

/// What files take up. Each hard-linked file counts once, in the first
/// folder it was met in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Their lengths, as Finder's Size.
    pub bytes: u64,
    /// The blocks they take up.
    pub on_disk: u64,
    /// The part of `on_disk` no APFS clone or snapshot shares: what
    /// trashing each file alone frees once the Trash is emptied. Where a
    /// volume doesn't say, all of `on_disk`.
    pub unshared: u64,
    /// Files, links and special files.
    pub files: u64,
    /// Files and folders that are cloud placeholders, counted without
    /// downloading: a file at its size on no blocks, a folder without its
    /// items.
    pub placeholders: u64,
}

impl Usage {
    fn add(&mut self, other: &Usage) {
        self.bytes += other.bytes;
        self.on_disk += other.on_disk;
        self.unshared += other.unshared;
        self.files += other.files;
        self.placeholders += other.placeholders;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    /// `None` for the folder scanned.
    pub parent: Option<usize>,
    /// Everything under it.
    pub usage: Usage,
    /// Folders directly inside it, most on disk first, then by path.
    pub children: Vec<usize>,
    /// It, or some of its items, couldn't be read, so its usage is short.
    pub unreadable: bool,
}

/// One of the largest files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Large {
    pub path: PathBuf,
    pub usage: Usage,
}

/// A regular file the scan met, kept small: its folder holds the path.
pub(super) struct Record {
    folder: u32,
    pub(super) name: OsString,
    pub(super) usage: Usage,
    pub(super) id: FileId,
    modified: (i64, i64),
    /// Reading it would download it, so looking for duplicates doesn't.
    pub(super) placeholder: bool,
}

pub struct Report {
    /// The folder scanned first, its links resolved; its usage is the total.
    pub folders: Vec<Folder>,
    /// Each folder or item that couldn't be read, with macOS's reason.
    pub unreadable: Vec<String>,
    /// `None` when it met everything.
    pub stopped: Option<Stop>,
    pub(super) files: Vec<Record>,
}

/// The most folders a `Summary` names.
const SUMMARY_FOLDERS: usize = 12;

/// What's kept of a drive's scan: its total and its largest folders, largest
/// first.
#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub total: Taken,
    pub folders: Vec<Taken>,
}

/// What a folder takes up.
#[derive(Clone, Debug, Serialize)]
pub struct Taken {
    #[serde(serialize_with = "wire::path")]
    pub path: PathBuf,
    pub on_disk: u64,
    pub unshared: u64,
    /// False when some of it couldn't be read, or wasn't reached.
    pub complete: bool,
}

/// Scans `folder`: every file under it, without following links, added up
/// per folder. Stops early when cancelled, at `deadline` or after
/// `MAX_ITEMS`, keeping what it had met. Fails only when `folder` can't be
/// found or listed.
pub fn scan(
    folder: &Path,
    progress: &Progress,
    deadline: Option<Instant>,
) -> Result<Report, String> {
    let root = crate::paths::canonical(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut report = Report {
        folders: vec![Folder {
            path: root.clone(),
            parent: None,
            usage: Usage::default(),
            children: Vec::new(),
            unreadable: false,
        }],
        unreadable: Vec::new(),
        stopped: None,
        files: Vec::new(),
    };
    let met = std::cell::Cell::new(0usize);
    let mut stopped = None;
    let mut check = || {
        stopped = stopped
            .or_else(|| progress.stop(deadline))
            .or_else(|| (met.get() >= MAX_ITEMS).then_some(Stop::Budget));
        stopped.is_some()
    };
    let complete = sizes::walk(&root, &sizes::gated(), false, &mut check, &mut |event| {
        met.set(met.get() + 1);
        progress.met();
        match event {
            Met::Folder {
                parent,
                path,
                placeholder,
                ..
            } => report.folders.push(Folder {
                path: path.to_path_buf(),
                parent: Some(parent),
                usage: Usage {
                    placeholders: u64::from(placeholder),
                    ..Usage::default()
                },
                children: Vec::new(),
                unreadable: false,
            }),
            Met::Item {
                at,
                dir,
                name,
                meta,
                placeholder,
            } => {
                let usage = usage_of(&dir.join(&name), meta, placeholder);
                if meta.is_file() {
                    report.files.push(Record {
                        folder: at as u32,
                        name,
                        usage,
                        id: FileId::of(meta),
                        modified: (meta.mtime(), meta.mtime_nsec()),
                        placeholder,
                    });
                }
                report.folders[at].usage.add(&usage);
            }
            Met::Unreadable { at, path, why } => {
                report.folders[at].unreadable = true;
                report.unreadable.push(format!("{}: {why}", path.display()));
            }
        }
    })?;
    report.stopped = if complete { None } else { stopped };
    // A folder is numbered after the one holding it, so adding each to its
    // parent from the last makes every total whole.
    for at in (1..report.folders.len()).rev() {
        let Some(parent) = report.folders[at].parent else {
            continue;
        };
        let (usage, unreadable) = (report.folders[at].usage, report.folders[at].unreadable);
        report.folders[parent].usage.add(&usage);
        report.folders[parent].unreadable |= unreadable;
        report.folders[parent].children.push(at);
    }
    for at in 0..report.folders.len() {
        let mut children = std::mem::take(&mut report.folders[at].children);
        let folders = &report.folders;
        children.sort_by(|&x, &y| {
            let (x, y) = (&folders[x], &folders[y]);
            y.usage
                .on_disk
                .cmp(&x.usage.on_disk)
                .then(x.path.cmp(&y.path))
        });
        report.folders[at].children = children;
    }
    Ok(report)
}

/// What a folder holds, without anything per file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Total {
    pub usage: Usage,
    /// Some of it couldn't be read, so `usage` is short.
    pub unreadable: bool,
    /// `None` when it met everything.
    pub stopped: Option<Stop>,
}

/// Adds up `folder` as `scan` does, but keeps nothing per file, so it has no
/// item budget, and leaves out other volumes mounted inside it. Stops when
/// cancelled or at `deadline`. Fails only when `folder` can't be found or
/// listed.
pub fn total(
    folder: &Path,
    progress: &Progress,
    deadline: Option<Instant>,
) -> Result<Total, String> {
    let mut total = Total::default();
    let mut stopped = None;
    let mut check = || {
        stopped = stopped.or_else(|| progress.stop(deadline));
        stopped.is_some()
    };
    let complete = sizes::walk(folder, &sizes::gated(), true, &mut check, &mut |event| {
        progress.met();
        match event {
            Met::Folder { placeholder, .. } => total.usage.placeholders += u64::from(placeholder),
            Met::Item {
                dir,
                name,
                meta,
                placeholder,
                ..
            } => total
                .usage
                .add(&usage_of(&dir.join(&name), meta, placeholder)),
            Met::Unreadable { .. } => total.unreadable = true,
        }
    })?;
    total.stopped = if complete { None } else { stopped };
    Ok(total)
}

/// What the item at `path` takes up.
fn usage_of(path: &Path, meta: &Metadata, placeholder: bool) -> Usage {
    let on_disk = meta.blocks() * 512;
    let unshared = meta
        .is_file()
        .then(|| crate::disk::unshared(path))
        .flatten()
        .map_or(on_disk, |unshared| unshared.min(on_disk));
    Usage {
        bytes: meta.len(),
        on_disk,
        unshared,
        files: 1,
        placeholders: u64::from(placeholder),
    }
}

/// Each file read, by its place in `Report::files`, with its hash or why it has
/// none.
type Hashes = Vec<(usize, Result<Hashed, String>)>;

impl Report {
    /// The folder scanned.
    pub fn root(&self) -> &Folder {
        &self.folders[0]
    }

    pub fn summary(&self) -> Summary {
        let taken = |folder: &Folder, complete: bool| Taken {
            path: folder.path.clone(),
            on_disk: folder.usage.on_disk,
            unshared: folder.usage.unshared,
            complete: complete && !folder.unreadable,
        };
        let root = self.root();
        let largest = root.children.iter().take(SUMMARY_FOLDERS);
        Summary {
            total: taken(root, self.stopped.is_none()),
            folders: largest.map(|&at| taken(&self.folders[at], true)).collect(),
        }
    }

    /// The `n` files that take up the most on disk, largest first, then by
    /// length, then in the order the scan met them.
    pub fn largest(&self, n: usize) -> Vec<Large> {
        let mut order: Vec<usize> = (0..self.files.len()).collect();
        let key = |&i: &usize| {
            let usage = &self.files[i].usage;
            (std::cmp::Reverse((usage.on_disk, usage.bytes)), i)
        };
        if n < order.len() {
            order.select_nth_unstable_by_key(n, key);
            order.truncate(n);
        }
        order.sort_unstable_by_key(key);
        order
            .into_iter()
            .map(|i| Large {
                path: self.path(&self.files[i]),
                usage: self.files[i].usage,
            })
            .collect()
    }

    pub(super) fn path(&self, file: &Record) -> PathBuf {
        self.folders[file.folder as usize].path.join(&file.name)
    }

    /// Hashes each of `picked`, whole or its three samples, and says why it
    /// stopped if it did. What it hadn't read by then has no result.
    pub(super) fn read(
        &self,
        picked: &[usize],
        whole: bool,
        progress: &Progress,
        deadline: Option<Instant>,
    ) -> (Hashes, Option<Stop>) {
        let named: Vec<Named> = picked
            .iter()
            .map(|&i| Named {
                path: self.path(&self.files[i]),
                id: self.files[i].id,
                size: self.files[i].usage.bytes,
                modified: self.files[i].modified,
            })
            .collect();
        let (hashes, stop) = hash(&named, whole, progress, deadline);
        let read = picked.iter().zip(hashes);
        (
            read.filter_map(|(&i, result)| Some((i, result?))).collect(),
            stop,
        )
    }
}
