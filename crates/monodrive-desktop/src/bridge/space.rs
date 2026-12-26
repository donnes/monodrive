//! What a walk of a folder reads, and hashing files to tell copies. Adding up
//! and deciding are in `app/core_scan.blood` and `app/core_duplicates.blood`.

use super::{Answer, Run, json};
use monodrive_core::{
    cloud::{self, Availability},
    disk::{self, FileId, Stamp},
    ops::Request,
    paths, sizes,
    storage::{self, Named, Stop},
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    io::ErrorKind,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Where a walk of `folder` starts, its links resolved, and the folders that
    /// opening would show a privacy prompt for.
    WalkFrom { folder: String },
    /// The items directly in `folder`, as `rows` lays them out, with what
    /// deleting each file frees when `unshared` asks for it.
    Inside { folder: String, unshared: bool },
    /// Hashes each file, `whole` or at its start, middle and end, for `left`
    /// milliseconds at most.
    Hash {
        files: Vec<Carried>,
        whole: bool,
        left: Option<u64>,
    },
    /// Holds a change under this request's id for a `Confirm`.
    Hold { request: Request },
}

#[derive(Deserialize)]
pub(super) struct Carried {
    path: String,
    id: FileId,
    size: u64,
    modified: (i64, i64),
}

#[derive(Serialize)]
struct Root {
    path: String,
    dev: u64,
    gated: Vec<String>,
}

#[derive(Serialize)]
struct Hashed {
    hash: String,
    found: Option<(FileId, Stamp)>,
    failed: Option<String>,
}

#[derive(Serialize)]
struct HashedFiles {
    files: Vec<Option<Hashed>>,
    stopped: Option<Stop>,
}

/// Where a byte that isn't UTF-8 goes in a name Blood holds: U+10FF00 and the
/// byte. Plane 16 is private use, so no name has these of its own.
const MARK: u32 = 0x10_FF00;

/// `name` as text Blood can hold and `raw` turns back.
fn carried(name: &OsStr) -> String {
    let mut out = String::with_capacity(name.len());
    for chunk in name.as_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        let odd = chunk.invalid().iter();
        out.extend(odd.filter_map(|&byte| char::from_u32(MARK + u32::from(byte))));
    }
    out
}

fn raw(path: &str) -> PathBuf {
    if !path.contains(|c| u32::from(c) >= MARK) {
        return path.into();
    }
    let mut out = Vec::with_capacity(path.len());
    for c in path.chars() {
        match u8::try_from(u32::from(c).wrapping_sub(MARK)) {
            Ok(byte) => out.push(byte),
            Err(_) => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    OsString::from_vec(out).into()
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::WalkFrom { folder } => json(&root(&raw(&folder))?),
            Self::Inside { folder, unshared } => {
                Ok(rows(&raw(&folder), unshared, run.scan().is_cancelled()))
            }
            Self::Hash { files, whole, left } => {
                let end = left.and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms)));
                let named: Vec<Named> = files.into_iter().map(named).collect();
                let (files, stopped) = storage::hash(&named, whole, &run.scan(), end);
                let files = files.into_iter().map(|read| read.map(hashed)).collect();
                json(&HashedFiles { files, stopped })
            }
            Self::Hold { request } => {
                run.hold(request);
                json(&())
            }
        }
    }
}

fn named(file: Carried) -> Named {
    Named {
        path: raw(&file.path),
        id: file.id,
        size: file.size,
        modified: file.modified,
    }
}

fn hashed(read: Result<storage::Hashed, String>) -> Hashed {
    match read {
        Ok(read) => Hashed {
            hash: read.hash.to_hex().to_string(),
            found: read.found,
            failed: None,
        },
        Err(why) => Hashed {
            hash: String::new(),
            found: None,
            failed: Some(why),
        },
    }
}

fn root(folder: &Path) -> Result<Root, String> {
    let path = paths::canonical(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let meta = std::fs::symlink_metadata(&path).ok();
    if meta
        .as_ref()
        .is_some_and(|meta| !Availability::of(meta).is_local())
    {
        return Err(cloud::not_downloaded(folder));
    }
    Ok(Root {
        path: carried(path.as_os_str()),
        dev: meta.map_or(0, |meta| meta.dev()),
        gated: sizes::gated()
            .iter()
            .map(|path| carried(path.as_os_str()))
            .collect(),
    })
}

const FILE: u8 = 0;
const FOLDER: u8 = 1;
const OTHER: u8 = 2;
const UNREAD: u8 = 3;
/// Marks a cloud placeholder.
const AWAY: u8 = 4;

/// 1 when `folder` can't be listed, else 0; 1 once the scan was stopped, else 0;
/// then why it can't, or its items. Each is its kind, its name after its length,
/// and eight numbers: length, bytes on disk, bytes no clone shares, device,
/// inode, links, and when it was modified in seconds and nanoseconds. One that
/// couldn't be read has why after its length instead, and no name when even that
/// isn't known. What's gone since has nothing to say.
fn rows(folder: &Path, unshared: bool, stopped: bool) -> Vec<u8> {
    let listing = match std::fs::read_dir(folder) {
        Ok(listing) => listing,
        Err(e) => return [&[1, u8::from(stopped)], e.to_string().as_bytes()].concat(),
    };
    let mut out = vec![0, u8::from(stopped)];
    for item in listing {
        let (name, meta) = match item {
            Ok(item) => (carried(&item.file_name()), item.metadata()),
            Err(e) => (String::new(), Err(e)),
        };
        match meta {
            Ok(meta) => {
                let away = u8::from(!Availability::of(&meta).is_local()) * AWAY;
                let kind = if meta.is_dir() {
                    FOLDER
                } else if meta.is_file() {
                    FILE
                } else {
                    OTHER
                };
                out.push(kind | away);
                put(&mut out, &name);
                let on_disk = meta.blocks() * 512;
                let own = (unshared && kind == FILE)
                    .then(|| disk::unshared(&folder.join(raw(&name))))
                    .flatten()
                    .map_or(on_disk, |own| own.min(on_disk));
                for n in [
                    meta.len(),
                    on_disk,
                    own,
                    meta.dev(),
                    meta.ino(),
                    meta.nlink(),
                    meta.mtime().cast_unsigned(),
                    meta.mtime_nsec().cast_unsigned(),
                ] {
                    out.extend(n.to_le_bytes());
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                out.push(UNREAD);
                put(&mut out, &name);
                put(&mut out, &e.to_string());
            }
        }
    }
    out
}

fn put(out: &mut Vec<u8>, text: &str) {
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text.as_bytes());
}
