//! ZIP archives: what one holds, read from its central directory without
//! extracting anything; extracting its entries; and compressing items into
//! a new one. The file operations owner runs extraction and compression as
//! jobs; listing changes nothing and runs anywhere.
//!
//! Entry names come from whoever made the archive. They're shown as stored
//! and checked before anything is written: no absolute paths, no `..`, no
//! two entries at one path, no link that could climb out of its folder, and
//! no writing through a link, whether the archive made it or it was already
//! there.

use crate::disk;
use crate::entries::Kind;
use flate2::bufread::DeflateDecoder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod create;
mod pack;
mod stream;

/// The formats Compress makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Make {
    /// What every system opens, so it's the default.
    #[default]
    #[serde(rename = "zip")]
    Zip,
    /// Smaller, LZMA2 in solid blocks, and slower to make.
    #[serde(rename = "7z")]
    SevenZip,
    /// Zstandard over tar, the fastest, though macOS's own tools don't open it.
    #[serde(rename = "tar.zst")]
    TarZst,
}

impl Make {
    pub fn extension(self) -> &'static str {
        match self {
            Make::Zip => "zip",
            Make::SevenZip => "7z",
            Make::TarZst => "tar.zst",
        }
    }
}

/// Compresses `items`, all in one folder, into a new archive at `to`, each
/// under its own name. Folders go in whole and links as links, never
/// followed; sockets, pipes and devices hold no data and are left out. Each
/// entry keeps its permissions and modification time. `done` counts the
/// bytes read; `cancel` stops partway, leaving what's at `to` unfinished.
pub(crate) fn create(
    make: Make,
    items: &[PathBuf],
    to: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<(), String> {
    let items = create::walk(items, cancel)?;
    match make {
        Make::Zip => create::zip(&items, to, cancel, done),
        Make::SevenZip => pack::seven(&items, to, cancel, done),
        // A tar lists only by decompressing all of it, which would double
        // the time, and the tar crate fails rather than leave one short.
        Make::TarZst => return pack::tar_zst(&items, to, cancel, done),
    }?;
    let made = Archive::open(to)?;
    if made.total != items.len() as u64 {
        return Err(format!(
            "{}: lists {} entries instead of {}",
            to.display(),
            made.total,
            items.len()
        ));
    }
    Ok(())
}

/// Reading an archive stops after this many entries, so a huge one can't
/// take the memory of whoever lists it.
pub const MAX_ENTRIES: usize = 200_000;
/// Deflate shrinks data by at most about 1032 to 1. An archive that says it
/// expands by more reuses its own bytes, as zip bombs do.
const MAX_RATIO: u64 = 1_100;
/// macOS's PATH_MAX: no link target is longer.
const MAX_LINK: u64 = 1024;
const CHUNK: usize = 64 * 1024;
/// Threads that write an extraction's files, the most file work takes (see
/// docs/performance.md).
const WRITERS: usize = 4;
/// A run ends at whichever comes first, so a big folder spreads across
/// threads and one big file doesn't hold others back.
const RUN_ENTRIES: usize = 64;
const RUN_BYTES: u64 = 8 << 20;

const END: &[u8] = b"PK\x05\x06";
const END64: &[u8] = b"PK\x06\x06";
const LOCATOR: &[u8] = b"PK\x06\x07";
const CENTRAL: &[u8] = b"PK\x01\x02";
const LOCAL: &[u8] = b"PK\x03\x04";
const ZIP64: u16 = 0x0001;
const TIMESTAMP: u16 = 0x5455;

/// An archive's entries: a ZIP's from its central directory, a 7z's from
/// its header, and a tar's from reading it through.
#[derive(Clone, Debug)]
pub struct Archive {
    pub path: PathBuf,
    pub format: Format,
    /// In the order the archive lists them, at most `MAX_ENTRIES`.
    entries: Vec<Entry>,
    /// How many entries the archive says it has: more than `entries` holds
    /// when it has more than Monodrive reads.
    pub total: u64,
    len: u64,
}

/// What an archive is, from its first bytes rather than its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZip,
    Tar(Packing),
}

/// What a tar archive is compressed with as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packing {
    None,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
}

impl Format {
    /// How people call it.
    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "ZIP",
            Format::SevenZip => "7z",
            Format::Tar(Packing::None) => "tar",
            Format::Tar(Packing::Gzip) => "tar.gz",
            Format::Tar(Packing::Xz) => "tar.xz",
            Format::Tar(Packing::Zstd) => "tar.zst",
            Format::Tar(Packing::Bzip2) => "tar.bz2",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// As the archive stores it, which may not be a safe path. Folders end
    /// in `/`.
    pub name: String,
    /// File, folder or link; never `Other`.
    pub kind: Kind,
    /// Uncompressed, as the archive says. A link's is its target's length.
    pub size: u64,
    pub modified: Option<SystemTime>,
    mode: Option<u32>,
    held: Held,
}

/// Where an entry's data is, which depends on the format.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Held {
    /// A ZIP entry, which can be read on its own.
    Zip {
        method: u16,
        crc: u32,
        /// Of its local header.
        offset: u64,
        compressed: u64,
        encrypted: bool,
    },
    /// A 7z or tar entry, read in the archive's order: this is its place
    /// in that order, and why Monodrive won't extract it, if it won't.
    InOrder {
        index: usize,
        problem: Option<String>,
    },
}

impl Entry {
    /// Why Monodrive won't extract this entry, if it won't.
    pub fn problem(&self) -> Option<String> {
        if let Err(why) = parts(&self.name) {
            return Some(why);
        }
        let method = match &self.held {
            Held::InOrder { problem, .. } => return problem.clone(),
            Held::Zip {
                encrypted: true, ..
            } => return Some(ENCRYPTED.into()),
            Held::Zip { method: 0 | 8, .. } => return None,
            Held::Zip { .. } if self.kind == Kind::Dir => return None,
            Held::Zip { method, .. } => match method {
                9 => "Deflate64".into(),
                12 => "bzip2".into(),
                14 => "LZMA".into(),
                93 => "Zstandard".into(),
                95 => "XZ".into(),
                98 => "PPMd".into(),
                n => format!("method {n}"),
            },
        };
        Some(unsupported(&method))
    }
}

const ENCRYPTED: &str = "encrypted, and Monodrive doesn't extract encrypted entries";

fn unsupported(method: &str) -> String {
    format!("compressed with {method}, which Monodrive doesn't extract")
}

/// Whether extracting `items` takes `entry`. A name that isn't a path
/// inside counts when all of it was asked for, so it refuses the
/// extraction rather than being skipped.
fn takes(items: &[Vec<&str>], all: bool, entry: &Entry) -> bool {
    match parts(&entry.name) {
        Ok(parts) => items.iter().any(|item| parts.starts_with(item)),
        Err(_) => all,
    }
}

/// Why extracting all of an archive would be refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It has more than `MAX_ENTRIES` entries.
    TooMany,
    /// This many of its entries can't be extracted.
    Unextractable(usize),
    /// It claims to expand by more than deflate can, as zip bombs do.
    TooLarge,
}

/// One folder of an archive, from `Archive::level`.
#[derive(Debug, Default)]
pub struct Level {
    pub entries: Vec<crate::entries::Entry>,
    /// Why Monodrive won't extract an entry, by its path in `entries`.
    pub problems: HashMap<PathBuf, String>,
}

/// The endings of the names Monodrive opens as archives, longest first.
const EXTENSIONS: &[&str] = &[
    ".tar.bz2", ".tar.zst", ".tar.gz", ".tar.xz", ".tbz2", ".tzst", ".tar", ".tbz", ".tgz", ".txz",
    ".zip", ".7z",
];

/// The ending of `path`'s name that makes it an archive, if one does.
fn ending(path: &Path) -> Option<usize> {
    let name = path.file_name()?.as_bytes();
    EXTENSIONS
        .iter()
        .find(|extension| {
            name.len() > extension.len()
                && name[name.len() - extension.len()..].eq_ignore_ascii_case(extension.as_bytes())
        })
        .map(|extension| extension.len())
}

/// Whether `path` is named as an archive Monodrive opens, which is how
/// Finder decides; what it holds is read from its first bytes.
pub fn named_archive(path: &Path) -> bool {
    ending(path).is_some()
}

/// The folder extracting all of an archive makes when it holds several
/// items: its name without the extension, as Archive Utility names it, so
/// "site.tar.gz" makes "site".
pub fn folder_name(archive: &Path) -> std::ffi::OsString {
    let name = archive.file_name().unwrap_or_default();
    match ending(archive) {
        Some(len) => {
            std::ffi::OsStr::from_bytes(&name.as_bytes()[..name.len() - len]).to_os_string()
        }
        None => archive.file_stem().unwrap_or(name).to_os_string(),
    }
}

/// `name` with control characters escaped, so it prints on one line.
pub fn printable(name: &str) -> Cow<'_, str> {
    if name.chars().any(char::is_control) {
        Cow::Owned(name.escape_debug().to_string())
    } else {
        Cow::Borrowed(name)
    }
}

/// A name's parts, without empty ones or `.`.
fn split(name: &str) -> Vec<&str> {
    name.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}

/// A name's parts, or why it isn't a path inside the destination.
fn parts(name: &str) -> Result<Vec<&str>, String> {
    if name.starts_with('/') {
        return Err("an absolute path, which Monodrive doesn't extract".into());
    }
    if name.contains('\0') {
        return Err("a name with a NUL character, which no file name can hold".into());
    }
    let parts = split(name);
    if parts.contains(&"..") {
        return Err("a path that climbs out with .., which Monodrive doesn't extract".into());
    }
    if parts.is_empty() {
        return Err("an entry without a name".into());
    }
    Ok(parts)
}

impl Archive {
    /// Reads what the archive at `path` holds, at most `MAX_ENTRIES` of it.
    /// Nothing is extracted, and nothing is allocated by the sizes the
    /// archive claims. A tar is read through to its end, which a ZIP or a
    /// 7z needn't be.
    pub fn open(path: &Path) -> Result<Self, String> {
        crate::cloud::refuse_placeholder(path)?;
        crate::cloud::without_downloads(|| Self::read(path))
    }

    /// Reads the archive's entries, by the format its first bytes say.
    fn read(path: &Path) -> Result<Self, String> {
        let at = |why: String| format!("{}: {why}", path.display());
        let mut file = File::open(path).map_err(|e| crate::cloud::read_error(path, &e))?;
        let len = file.metadata().map_err(|e| at(e.to_string()))?.len();
        let mut head = Vec::with_capacity(stream::SNIFFED);
        (&mut file)
            .take(stream::SNIFFED as u64)
            .read_to_end(&mut head)
            .and_then(|_| file.rewind())
            .map_err(|e| at(e.to_string()))?;
        match stream::sniff(&head) {
            Some(Format::SevenZip) => stream::seven(path, file, len),
            Some(Format::Tar(packing)) => stream::tar(path, file, len, packing),
            _ => Self::read_central(path, file, len),
        }
    }

    fn read_central(path: &Path, mut file: File, len: u64) -> Result<Self, String> {
        let at = |why: String| format!("{}: {why}", path.display());
        let end = find_end(&mut file, len).map_err(at)?;
        let mut reader = BufReader::with_capacity(CHUNK, file);
        let damaged = |e: io::Error| at(format!("isn't a whole ZIP archive: {e}"));
        reader.seek(SeekFrom::Start(end.offset)).map_err(damaged)?;
        let count = end.entries.min(MAX_ENTRIES as u64);
        // Each entry takes at least 46 bytes, whatever the count says.
        let mut entries = Vec::with_capacity(count.min(end.size / 46) as usize);
        for _ in 0..count {
            entries.push(read_entry(&mut reader).map_err(damaged)?);
        }
        Ok(Self {
            path: path.to_path_buf(),
            format: Format::Zip,
            entries,
            total: end.entries,
            len,
        })
    }

    /// How many entries Monodrive read: fewer than `total` when the archive
    /// has more than `MAX_ENTRIES`.
    pub fn listed(&self) -> usize {
        self.entries.len()
    }

    /// The entries' names as the archive stores them, in its order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.name.as_str())
    }

    /// The entries inside `folder`, a folder in the archive; all of them
    /// when it's empty.
    pub fn under<'a>(&'a self, folder: &'a str) -> impl Iterator<Item = &'a Entry> {
        let want = split(folder);
        self.entries.iter().filter(move |entry| {
            want.is_empty() || {
                let parts = split(&entry.name);
                parts.len() > want.len() && parts.starts_with(&want)
            }
        })
    }

    /// The items extracting `selected` makes in the destination, as entry
    /// names: one per selected entry or folder. With none selected, the one
    /// top-level name, or `""` for all of it in a folder named
    /// `folder_name` when there are several. Refuses the whole extraction
    /// when the archive has more entries than Monodrive reads, when an entry it takes can't be
    /// extracted, when it needs more than the `free` bytes, or when the
    /// archive claims to expand by more than deflate can.
    pub(crate) fn plan(
        &self,
        selected: &[String],
        free: Option<u64>,
    ) -> Result<Vec<String>, String> {
        let at = self.path.display();
        if self.total > self.entries.len() as u64 {
            return Err(format!(
                "{at}: has {} entries, and Monodrive extracts archives of up to {MAX_ENTRIES}.",
                self.total
            ));
        }
        let mut items: Vec<Vec<&str>> = Vec::new();
        if selected.is_empty() {
            items = self.everything();
        } else {
            for name in selected {
                let want = split(name);
                let found = !want.is_empty()
                    && self.entries.iter().any(|entry| {
                        parts(&entry.name).is_ok_and(|parts| parts.starts_with(&want))
                    });
                if !found {
                    return Err(format!("{at}: has no entry {}.", printable(name)));
                }
                items.push(want);
            }
            // One inside another comes out with it.
            let inside = |a: &[&str], b: &[&str]| a.len() > b.len() && a.starts_with(b);
            let kept: Vec<Vec<&str>> = items
                .iter()
                .filter(|item| !items.iter().any(|other| inside(item, other)))
                .cloned()
                .collect();
            items = Vec::new();
            for item in kept {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
        }
        let mut bytes = 0u64;
        let mut problems = Vec::new();
        for entry in self
            .entries
            .iter()
            .filter(|entry| takes(&items, selected.is_empty(), entry))
        {
            bytes = bytes.saturating_add(entry.size);
            if let Some(why) = entry.problem() {
                problems.push(format!("{} is {why}.", printable(&entry.name)));
            }
        }
        if !problems.is_empty() {
            let more = problems.len().saturating_sub(5);
            problems.truncate(5);
            if more > 0 {
                problems.push(format!("And {more} more."));
            }
            return Err(format!(
                "Nothing was extracted from {at}:\n{}",
                problems.join("\n")
            ));
        }
        if let Some(free) = free
            && bytes > free
        {
            return Err(format!(
                "{at}: needs {bytes} bytes once extracted, more than the {free} free there."
            ));
        }
        if self.too_large() {
            return Err(format!(
                "{at}: claims to expand from {} to {} bytes, more than {MAX_RATIO} times its \
                 size, as zip bombs do. Nothing was extracted.",
                self.len,
                self.claimed()
            ));
        }
        Ok(items.into_iter().map(|item| item.join("/")).collect())
    }

    /// The items extracting all of it makes: its one top-level name, or
    /// `""` for all of it in a folder named `folder_name` when there are
    /// several, as Archive Utility does, rather than spilling into the
    /// destination. Finder's own archives add `__MACOSX` beside the one
    /// item, for what ZIP can't hold; that doesn't count, and with one item
    /// it stays behind.
    fn everything(&self) -> Vec<Vec<&str>> {
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for entry in &self.entries {
            if let Ok(parts) = parts(&entry.name)
                && seen.insert(parts[0])
            {
                items.push(vec![parts[0]]);
            }
        }
        let real: Vec<Vec<&str>> = items
            .iter()
            .filter(|item| item[0] != "__MACOSX")
            .cloned()
            .collect();
        match real.len() {
            0 => items,
            1 => real,
            _ => vec![Vec::new()],
        }
    }

    /// The bytes all its entries hold once extracted, as the archive says.
    pub fn claimed(&self) -> u64 {
        self.entries
            .iter()
            .fold(0u64, |sum, entry| sum.saturating_add(entry.size))
    }

    /// It claims to expand by more than deflate can. LZMA and zstd can, but
    /// only on data no real archive holds, such as a file of zeros.
    fn too_large(&self) -> bool {
        self.claimed() > self.len.saturating_mul(MAX_RATIO)
    }

    /// Why extracting all of it would be refused, whatever the destination,
    /// as `plan` would refuse it.
    pub fn refusal(&self) -> Option<Refusal> {
        if self.total > self.entries.len() as u64 {
            return Some(Refusal::TooMany);
        }
        let everything = self.everything();
        let unextractable = self
            .entries
            .iter()
            .filter(|entry| takes(&everything, true, entry) && entry.problem().is_some())
            .count();
        if unextractable > 0 {
            return Some(Refusal::Unextractable(unextractable));
        }
        self.too_large().then_some(Refusal::TooLarge)
    }

    /// The entries and folders directly in `folder`, a folder in the
    /// archive, as a folder on the disk lists: a folder the archive only
    /// implies by its entries' names is there too. Each path is the
    /// archive's joined with the names inside it, so no two are the same,
    /// though nothing is on the disk there. A name that isn't a path inside
    /// shows whole at the top, and can't be opened.
    pub fn level(&self, folder: &str) -> Level {
        let want = split(folder);
        let mut level = Level::default();
        let mut at: HashMap<PathBuf, usize> = HashMap::new();
        for entry in &self.entries {
            let modified = entry.modified.map_or(0, |time| {
                time.duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs())
            });
            let (name, path, kind, own) = match parts(&entry.name) {
                Ok(parts) if parts.len() > want.len() && parts.starts_with(&want) => {
                    let own = parts.len() == want.len() + 1;
                    let name = parts[want.len()];
                    let path = self.path.join(parts[..=want.len()].join("/"));
                    let kind = if own { entry.kind } else { Kind::Dir };
                    (printable(name).into_owned(), path, kind, own)
                }
                Err(_) if want.is_empty() => {
                    let name = printable(&entry.name).replace('/', ":");
                    (name.clone(), self.path.join(name), Kind::Other, true)
                }
                _ => continue,
            };
            if own && let Some(why) = entry.problem() {
                level.problems.insert(path.clone(), why);
            }
            let row = crate::entries::Entry {
                path: path.clone(),
                name,
                kind,
                size: if kind == Kind::Dir { 0 } else { entry.size },
                modified,
                availability: crate::cloud::Availability::Local,
            };
            match at.get(&path) {
                // A folder's own entry has its time; one it implies has none.
                Some(&ix) if own => level.entries[ix] = row,
                Some(_) => {}
                None => {
                    at.insert(path, level.entries.len());
                    level.entries.push(row);
                }
            }
        }
        level
    }

    /// The bytes extracting `item` writes, as the archive says.
    pub(crate) fn bytes(&self, item: &str) -> u64 {
        self.taking(item)
            .fold(0, |sum, (entry, _)| sum.saturating_add(entry.size))
    }

    /// The entries under `item`, with their parts below it.
    fn taking<'a>(&'a self, item: &str) -> impl Iterator<Item = (&'a Entry, Vec<&'a str>)> {
        let want: Vec<String> = split(item).into_iter().map(str::to_owned).collect();
        self.entries.iter().filter_map(move |entry| {
            let parts = parts(&entry.name).ok()?;
            (parts.len() >= want.len() && parts.iter().zip(&want).all(|(a, b)| a == b))
                .then(|| (entry, parts[want.len()..].to_vec()))
        })
    }

    /// Extracts `item`, an entry or a folder of them, to the new path
    /// `to`, never through a link, on a volume that `ignores_case` or not.
    /// The destination's free space and the entries' problems were checked
    /// when the extraction was planned; the rest is checked here. Two
    /// entries at one path refuse it before anything is written. Each entry
    /// writes no more than the archive says it holds, and must match its
    /// checksum. `done` counts the bytes written; `cancel` stops partway,
    /// leaving what's at `to` unfinished.
    pub(crate) fn extract(
        &self,
        item: &str,
        to: &Path,
        ignores_case: bool,
        cancel: &AtomicBool,
        done: &AtomicU64,
    ) -> Result<(), String> {
        let taken: Vec<(&Entry, Vec<&str>)> = self.taking(item).collect();
        let keys: Vec<Vec<String>> = taken
            .iter()
            .map(|(_, rest)| key(rest, ignores_case))
            .collect();
        let mut first: HashMap<&[String], &str> = HashMap::new();
        let twice: Vec<String> = taken
            .iter()
            .zip(&keys)
            .filter_map(|((entry, _), key)| {
                let earlier = first.insert(key, &entry.name)?;
                Some(format!(
                    "{} and {}",
                    printable(earlier),
                    printable(&entry.name)
                ))
            })
            .take(5)
            .collect();
        if !twice.is_empty() {
            return Err(format!(
                "{} are the same path once extracted, so nothing of {} was.",
                twice.join(", "),
                printable(item)
            ));
        }
        // Folders are made before any file or link, so a file or link that
        // entries sit inside has to be refused here.
        let folders: HashSet<&[String]> = keys
            .iter()
            .flat_map(|key| (1..key.len()).map(|n| &key[..n]))
            .collect();
        let holding: Vec<String> = taken
            .iter()
            .zip(&keys)
            .filter(|((entry, _), key)| entry.kind != Kind::Dir && folders.contains(key.as_slice()))
            .map(|((entry, _), _)| printable(&entry.name).into_owned())
            .take(5)
            .collect();
        if !holding.is_empty() {
            return Err(format!(
                "{} {} entries inside but {} a folder, so nothing of {} was extracted.",
                holding.join(", "),
                if holding.len() == 1 { "has" } else { "have" },
                if holding.len() == 1 {
                    "isn't"
                } else {
                    "aren't"
                },
                printable(item)
            ));
        }
        let own = taken
            .iter()
            .find(|(_, rest)| rest.is_empty())
            .map(|(entry, _)| *entry);
        let inside: Vec<&(&Entry, Vec<&str>)> =
            taken.iter().filter(|(_, rest)| !rest.is_empty()).collect();
        let (Some(folder), Some(base)) = (to.parent(), to.file_name()) else {
            return Err(format!("{} can't be extracted to.", to.display()));
        };
        let folder = open_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let base = CString::new(base.as_bytes()).map_err(|e| e.to_string())?;
        let base = base.as_c_str();
        crate::cloud::refuse_placeholder(&self.path)?;
        let shown = printable(item);
        if inside.is_empty() {
            let entry = own.ok_or_else(|| format!("{shown} isn't in the archive."))?;
            if entry.kind == Kind::Dir {
                let dir =
                    make_dir(folder.as_fd(), base, true).map_err(|e| format!("{shown}: {e}"))?;
                return finish(dir.as_fd(), entry).map_err(|e| format!("{shown}: {e}"));
            }
            let run = Run {
                dirs: &[],
                entries: vec![Put {
                    entry,
                    name: base.to_bytes(),
                    at: &[],
                }],
                bytes: entry.size,
            };
            return self.write(&[run], &folder, cancel, done);
        }
        if own.is_some_and(|entry| entry.kind != Kind::Dir) {
            return Err(format!(
                "{shown} is both a file and a folder in the archive."
            ));
        }
        let root = make_dir(folder.as_fd(), base, true).map_err(|e| format!("{shown}: {e}"))?;
        // Every folder first, on this thread, so files can go into them on
        // several. Entries come grouped by folder, so the last folder opened
        // is usually the next one's too.
        let mut here: (Vec<&str>, OwnedFd) = (Vec::new(), dup(&root)?);
        let mut folders = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        for (entry, rest) in inside {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            let (dirs, name) = rest.split_at(rest.len() - 1);
            if here.0 != dirs {
                here = (dirs.to_vec(), descend(&root, dirs, &entry.name)?);
            }
            if entry.kind == Kind::Dir {
                let name = CString::new(name[0]).map_err(|e| e.to_string())?;
                make_dir(here.1.as_fd(), &name, false)
                    .map_err(|e| format!("{} {}", printable(&entry.name), blocked(&e)))?;
                folders.push((rest, *entry));
                continue;
            }
            match runs.last_mut() {
                Some(run)
                    if run.dirs == dirs
                        && run.entries.len() < RUN_ENTRIES
                        && run.bytes < RUN_BYTES =>
                {
                    run.entries.push(Put {
                        entry,
                        name: name[0].as_bytes(),
                        at: rest,
                    });
                    run.bytes += entry.size;
                }
                _ => runs.push(Run {
                    dirs,
                    entries: vec![Put {
                        entry,
                        name: name[0].as_bytes(),
                        at: rest,
                    }],
                    bytes: entry.size,
                }),
            }
        }
        self.write(&runs, &root, cancel, done)?;
        // Folders last, deepest first: writing inside one changes its time,
        // and one that's read-only can't be written into.
        folders.sort_by_key(|(rest, _)| std::cmp::Reverse(rest.len()));
        for (rest, entry) in folders {
            let dir = descend(&root, rest, &entry.name)?;
            finish(dir.as_fd(), entry).map_err(|e| format!("{}: {e}", printable(&entry.name)))?;
        }
        match own {
            Some(entry) => finish(root.as_fd(), entry).map_err(|e| format!("{shown}: {e}")),
            None => Ok(()),
        }
    }

    /// Writes the files and links of `runs` into their folders below `root`,
    /// which exist by now: a ZIP's on several threads, since each entry
    /// reads on its own, and a 7z's or tar's in one pass through it.
    fn write(
        &self,
        runs: &[Run],
        root: &OwnedFd,
        cancel: &AtomicBool,
        done: &AtomicU64,
    ) -> Result<(), String> {
        match self.format {
            Format::Zip => self.write_runs(runs, root, cancel, done),
            _ => stream::write_in_order(self, runs, root, &mut Writer::new(cancel, done)),
        }
    }

    /// Writes a ZIP's `runs` on up to `WRITERS` threads. The earliest run
    /// that failed says why, as it would have written in order.
    fn write_runs(
        &self,
        runs: &[Run],
        root: &OwnedFd,
        cancel: &AtomicBool,
        done: &AtomicU64,
    ) -> Result<(), String> {
        let next = AtomicUsize::new(0);
        // Runs after the earliest that failed stop; runs before it finish,
        // so its error is the one writing in order would have met first.
        let earliest = AtomicUsize::new(usize::MAX);
        let failed: Mutex<Option<(usize, String)>> = Mutex::new(None);
        let work = || -> Result<(), (usize, String)> {
            let file =
                File::open(&self.path).map_err(|e| (0, format!("{}: {e}", self.path.display())))?;
            let mut writer = Writer::new(cancel, done);
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(run) = runs.get(index) else {
                    return Ok(());
                };
                let dir = descend(root, run.dirs, &run.entries[0].entry.name)
                    .map_err(|why| (index, why))?;
                for put in &run.entries {
                    if index > earliest.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let name = CString::new(put.name).map_err(|e| (index, e.to_string()))?;
                    let (mut data, crc) = self
                        .zip_data(&file, put.entry)
                        .map_err(|why| (index, why))?;
                    writer
                        .write(put.entry, &mut data, Some(crc), dir.as_fd(), &name, put.at)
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
}

/// Files and links in one folder that one thread writes in turn.
struct Run<'a> {
    dirs: &'a [&'a str],
    entries: Vec<Put<'a>>,
    bytes: u64,
}

/// A file or link to write: as `name` in its run's folder, at the parts
/// `at` inside its item.
struct Put<'a> {
    entry: &'a Entry,
    name: &'a [u8],
    at: &'a [&'a str],
}

/// Where the central directory is, and how many entries it lists.
struct End {
    entries: u64,
    size: u64,
    offset: u64,
}

/// Finds the end of central directory record, and the ZIP64 one after it
/// when the archive needs one.
fn find_end(file: &mut File, len: u64) -> Result<End, String> {
    let tail = len.min(22 + 0xFFFF);
    let mut bytes = vec![0; tail as usize];
    file.seek(SeekFrom::Start(len - tail))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    let not_zip = || "isn't a ZIP archive.".to_string();
    let at = (0..=bytes.len().checked_sub(22).ok_or_else(not_zip)?)
        .rev()
        .find(|&i| {
            &bytes[i..i + 4] == END && i + 22 + le(&bytes, i + 20, 2) as usize <= bytes.len()
        })
        .ok_or_else(not_zip)?;
    let record = &bytes[at..];
    let mut disks = (le(record, 4, 2), le(record, 6, 2));
    let mut end = End {
        entries: le(record, 10, 2),
        size: le(record, 12, 4),
        offset: le(record, 16, 4),
    };
    if end.entries == 0xFFFF || end.size == 0xFFFF_FFFF || end.offset == 0xFFFF_FFFF {
        let found = (len - tail + at as u64)
            .checked_sub(20)
            .ok_or_else(not_zip)?;
        let mut locator = [0; 20];
        file.seek(SeekFrom::Start(found))
            .and_then(|_| file.read_exact(&mut locator))
            .map_err(|e| e.to_string())?;
        if &locator[..4] == LOCATOR {
            let mut record = [0; 56];
            file.seek(SeekFrom::Start(le(&locator, 8, 8)))
                .and_then(|_| file.read_exact(&mut record))
                .map_err(|e| format!("its ZIP64 record is missing: {e}"))?;
            if &record[..4] != END64 {
                return Err("its ZIP64 record is missing.".into());
            }
            disks = (le(&record, 16, 4), le(&record, 20, 4));
            end = End {
                entries: le(&record, 32, 8),
                size: le(&record, 40, 8),
                offset: le(&record, 48, 8),
            };
        }
    }
    if disks != (0, 0) {
        return Err("is split across several files, which Monodrive doesn't read.".into());
    }
    if end
        .offset
        .checked_add(end.size)
        .is_none_or(|stop| stop > len)
    {
        return Err("isn't a whole ZIP archive: its directory is past its end.".into());
    }
    Ok(end)
}

/// The little-endian number `width` bytes long at `at`.
fn le(bytes: &[u8], at: usize, width: usize) -> u64 {
    bytes[at..at + width]
        .iter()
        .rev()
        .fold(0, |n, b| n << 8 | u64::from(*b))
}

/// One central directory entry.
fn read_entry(reader: &mut impl Read) -> io::Result<Entry> {
    let mut fixed = [0; 46];
    reader.read_exact(&mut fixed)?;
    if &fixed[..4] != CENTRAL {
        return Err(io::Error::other("an entry is damaged"));
    }
    let field = |at, width| le(&fixed, at, width);
    let mut name = vec![0; field(28, 2) as usize];
    let mut extra = vec![0; field(30, 2) as usize];
    let mut comment = vec![0; field(32, 2) as usize];
    reader.read_exact(&mut name)?;
    reader.read_exact(&mut extra)?;
    reader.read_exact(&mut comment)?;
    let (mut size, mut compressed, mut offset) = (field(24, 4), field(20, 4), field(42, 4));
    let mut stamp = None;
    let mut rest = extra.as_slice();
    while rest.len() >= 4 {
        let (id, len) = (le(rest, 0, 2) as u16, le(rest, 2, 2) as usize);
        let Some(data) = rest.get(4..4 + len) else {
            break;
        };
        match id {
            ZIP64 => {
                // Only the fields the header left at their maximum, in order.
                let mut at = 0;
                for value in [&mut size, &mut compressed, &mut offset] {
                    if *value == 0xFFFF_FFFF && at + 8 <= data.len() {
                        *value = le(data, at, 8);
                        at += 8;
                    }
                }
            }
            TIMESTAMP if data.len() >= 5 && data[0] & 1 != 0 => {
                stamp = Some(le(data, 1, 4) as u32 as i32);
            }
            _ => {}
        }
        rest = &rest[4 + len..];
    }
    let name = match String::from_utf8(name) {
        Ok(name) => name,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    let external = field(38, 4) as u32;
    // Made on Unix or macOS: the mode is in the top half.
    let mode = matches!(field(4, 2) >> 8, 3 | 19)
        .then_some(external >> 16)
        .filter(|mode| *mode != 0);
    let format = mode.map(|mode| mode & crate::entries::mode::TYPE);
    let kind = if name.ends_with('/') || format == Some(crate::entries::mode::DIR) {
        Kind::Dir
    } else if format == Some(crate::entries::mode::LINK) {
        Kind::Link
    } else if mode.is_none() && external & 0x10 != 0 {
        Kind::Dir
    } else {
        Kind::File
    };
    let modified = match stamp {
        Some(seconds) => Some(at(i64::from(seconds))),
        None => from_dos(field(14, 2) as u16, field(12, 2) as u16),
    };
    Ok(Entry {
        name,
        kind,
        size,
        modified,
        mode,
        held: Held::Zip {
            method: field(10, 2) as u16,
            crc: field(16, 4) as u32,
            offset,
            compressed,
            encrypted: field(8, 2) & 1 != 0,
        },
    })
}

fn at(seconds: i64) -> SystemTime {
    match u64::try_from(seconds) {
        Ok(after) => UNIX_EPOCH + Duration::from_secs(after),
        Err(_) => UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs()),
    }
}

/// A DOS date and time, which ZIP stores in local time.
fn from_dos(date: u16, time: u16) -> Option<SystemTime> {
    if date == 0 {
        return None;
    }
    // SAFETY: an all-zero tm is valid, and mktime only reads and fixes it.
    let seconds = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = 80 + i32::from(date >> 9);
        tm.tm_mon = i32::from((date >> 5) & 0xF) - 1;
        tm.tm_mday = i32::from(date & 0x1F);
        tm.tm_hour = i32::from(time >> 11);
        tm.tm_min = i32::from((time >> 5) & 0x3F);
        tm.tm_sec = i32::from(time & 0x1F) * 2;
        tm.tm_isdst = -1;
        libc::mktime(&mut tm)
    };
    (seconds != -1).then(|| at(seconds))
}

/// A path's parts as a volume compares names (see `disk::name_key`). What
/// it misses still fails when `O_EXCL` finds the name taken.
fn key(parts: &[&str], ignores_case: bool) -> Vec<String> {
    parts
        .iter()
        .map(|part| disk::name_key(part, ignores_case))
        .collect()
}

/// Writes an archive's files and links where `extract` puts them, from
/// whatever reads each one's data.
struct Writer<'a> {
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

    /// Writes the file or link `entry`, which `data` reads, as `name` in
    /// `dir`, at the parts `at` inside the item, never replacing or
    /// following anything there. `crc` is what the data must match, when
    /// the format keeps one and its reader doesn't check it.
    fn write(
        &mut self,
        entry: &Entry,
        data: &mut dyn Read,
        crc: Option<u32>,
        dir: BorrowedFd,
        name: &CStr,
        at: &[&str],
    ) -> Result<(), String> {
        let shown = printable(&entry.name);
        if let Some(why) = entry.problem() {
            return Err(format!("{shown} is {why}."));
        }
        if entry.kind == Kind::Link {
            if entry.size > MAX_LINK {
                return Err(format!(
                    "{shown} is a link with a target too long to be real."
                ));
            }
            let mut target = Vec::new();
            self.pour(entry, data, crc, &mut target)?;
            if !stays(&target, at) {
                return Err(format!(
                    "{shown} is a link that leads out of its folder or climbs with .., \
                     so it wasn't extracted."
                ));
            }
            let target = CString::new(target).map_err(|e| e.to_string())?;
            // SAFETY: both are NUL-terminated and outlive the call, and
            // `dir` is open.
            if unsafe { libc::symlinkat(target.as_ptr(), dir.as_raw_fd(), name.as_ptr()) } != 0 {
                return Err(format!("{shown} {}", blocked(&io::Error::last_os_error())));
            }
            if let Some(modified) = entry.modified {
                let times = [omit(), timespec(modified)];
                // SAFETY: as above; `times` holds two timespecs.
                unsafe {
                    libc::utimensat(
                        dir.as_raw_fd(),
                        name.as_ptr(),
                        times.as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
            }
            return Ok(());
        }
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `name` is NUL-terminated and `dir` is open; the descriptor
        // is owned here.
        let fd =
            unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o600 as libc::c_uint) };
        if fd < 0 {
            return Err(format!("{shown} {}", blocked(&io::Error::last_os_error())));
        }
        let out = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut out = BufWriter::with_capacity(CHUNK, out);
        self.pour(entry, data, crc, &mut out)?;
        let out = out
            .into_inner()
            .map_err(|e| format!("{shown}: {}", e.error()))?;
        finish(out.as_fd(), entry).map_err(|e| format!("{shown}: {e}"))
    }

    /// Copies `data` into `out`, refusing more bytes than `entry` claims, or
    /// fewer, or a checksum that doesn't match `crc`.
    fn pour(
        &mut self,
        entry: &Entry,
        data: &mut dyn Read,
        crc: Option<u32>,
        out: &mut impl Write,
    ) -> Result<(), String> {
        let shown = printable(&entry.name);
        let damaged = |e: io::Error| format!("{shown} is damaged: {e}");
        let mut sum = crc32fast::Hasher::new();
        let mut written = 0u64;
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            let n = data.read(&mut self.buffer).map_err(damaged)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > entry.size {
                return Err(format!(
                    "{shown} holds more than the archive says, as zip bombs do, so extraction stopped."
                ));
            }
            if crc.is_some() {
                sum.update(&self.buffer[..n]);
            }
            out.write_all(&self.buffer[..n])
                .map_err(|e| format!("{shown}: {e}"))?;
            self.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        if written != entry.size || crc.is_some_and(|crc| sum.finalize() != crc) {
            return Err(format!(
                "{shown} is damaged: it doesn't match the archive's size or checksum."
            ));
        }
        Ok(())
    }
}

impl Archive {
    /// What reads a ZIP entry's data from `file`, and its checksum.
    fn zip_data<'f>(
        &self,
        file: &'f File,
        entry: &Entry,
    ) -> Result<(Box<dyn Read + 'f>, u32), String> {
        let shown = printable(&entry.name);
        let Held::Zip {
            method,
            crc,
            offset,
            compressed,
            ..
        } = entry.held
        else {
            return Err(format!("{shown} isn't in a ZIP archive."));
        };
        let damaged = |e: io::Error| format!("{shown} is damaged: {e}");
        let mut reader = file;
        let mut header = [0; 30];
        reader
            .seek(SeekFrom::Start(offset))
            .and_then(|_| reader.read_exact(&mut header))
            .map_err(damaged)?;
        if &header[..4] != LOCAL {
            return Err(format!("{shown} is damaged: its header is missing."));
        }
        let start = offset + 30 + le(&header, 26, 2) + le(&header, 28, 2);
        if start
            .checked_add(compressed)
            .is_none_or(|stop| stop > self.len)
        {
            return Err(format!(
                "{shown} is damaged: it runs past the archive's end."
            ));
        }
        reader.seek(SeekFrom::Start(start)).map_err(damaged)?;
        let raw = BufReader::with_capacity(CHUNK, reader.take(compressed));
        let data: Box<dyn Read + 'f> = match method {
            8 => Box::new(DeflateDecoder::new(raw)),
            _ => Box::new(raw),
        };
        Ok((data, crc))
    }
}

/// Whether a link at `at` inside the item, to `target`, can only lead down
/// into its own folder: relative, with no `..` at all. Then no chain of
/// links can climb, whatever their names, so none leads out without Monodrive
/// having to compare names as the volume does. A link at the top of the item
/// would lead among the destination's own items, which the archive doesn't
/// decide.
fn stays(target: &[u8], at: &[&str]) -> bool {
    !at.is_empty()
        && !target.starts_with(b"/")
        && !target.contains(&0)
        && !target.split(|b| *b == b'/').any(|part| part == b"..")
}

/// What stopped an entry being written: a link or file in the way.
fn blocked(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ELOOP | libc::ENOTDIR) => {
            "goes through a link or a file, so it wasn't extracted.".into()
        }
        Some(libc::EEXIST) => "appears twice in the archive.".into(),
        _ => format!("couldn't be written: {e}"),
    }
}

/// Opens the folder `dirs` below `root`, making what's missing, never
/// through a link.
fn descend(root: &OwnedFd, dirs: &[&str], entry: &str) -> Result<OwnedFd, String> {
    let mut here = dup(root)?;
    for dir in dirs {
        let name = CString::new(*dir).map_err(|e| e.to_string())?;
        here = make_dir(here.as_fd(), &name, false)
            .map_err(|e| format!("{} {}", printable(entry), blocked(&e)))?;
    }
    Ok(here)
}

/// Makes the folder `name` in `dir`, unless it's there and needn't be
/// `fresh`, and opens it, refusing a link or a file there.
fn make_dir(dir: BorrowedFd, name: &CStr, fresh: bool) -> io::Result<OwnedFd> {
    // SAFETY: `name` is NUL-terminated and `dir` is open.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
        let e = io::Error::last_os_error();
        if fresh || e.raw_os_error() != Some(libc::EEXIST) {
            return Err(e);
        }
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: as above; the descriptor is owned here.
    match unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) } {
        -1 => Err(io::Error::last_os_error()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    }
}

/// The destination folder itself, which may be a link the person chose.
fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: a NUL-terminated path; the descriptor is owned here.
    match unsafe { libc::open(path.as_ptr(), flags) } {
        -1 => Err(io::Error::last_os_error()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    }
}

fn dup(fd: &OwnedFd) -> Result<OwnedFd, String> {
    fd.try_clone().map_err(|e| e.to_string())
}

/// Gives what `fd` has open the entry's permissions and modification time.
fn finish(fd: BorrowedFd, entry: &Entry) -> io::Result<()> {
    if let Some(mode) = entry.mode {
        // SAFETY: `fd` is open.
        if unsafe { libc::fchmod(fd.as_raw_fd(), (mode & 0o777) as libc::mode_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if let Some(modified) = entry.modified {
        let times = [omit(), timespec(modified)];
        // SAFETY: `fd` is open and `times` holds two timespecs.
        if unsafe { libc::futimens(fd.as_raw_fd(), times.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn omit() -> libc::timespec {
    libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_OMIT,
    }
}

fn timespec(time: SystemTime) -> libc::timespec {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        Err(before) => 0i64
            .checked_sub_unsigned(before.duration().as_secs())
            .unwrap_or(i64::MIN),
    };
    libc::timespec {
        tv_sec: seconds,
        tv_nsec: 0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use zip::write::FullFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    /// What a test archive holds at one name.
    pub enum Item<'a> {
        File(&'a [u8]),
        Dir,
        Link(&'a str),
    }

    /// Writes an archive of `items` to `path`, names as given, unchecked.
    pub fn zip(path: &Path, items: &[(&str, Item)]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        let options = FullFileOptions::default().unix_permissions(0o644);
        for (name, item) in items {
            match item {
                Item::File(data) => {
                    zip.start_file(*name, options.clone()).unwrap();
                    zip.write_all(data).unwrap();
                }
                Item::Dir => zip
                    .add_directory(*name, FullFileOptions::default())
                    .unwrap(),
                Item::Link(target) => zip.add_symlink(*name, *target, options.clone()).unwrap(),
            }
        }
        zip.finish().unwrap();
    }

    /// Changes the central directory entry for `name` in the archive at
    /// `path`: `fixed` is its 46-byte header, `extra` its extra fields.
    pub fn patch(path: &Path, name: &str, change: impl FnOnce(&mut [u8], &mut [u8])) {
        let mut bytes = std::fs::read(path).unwrap();
        let mut at = 0;
        loop {
            let found = bytes[at..]
                .windows(4)
                .position(|w| w == CENTRAL)
                .expect("the entry is in the archive");
            at += found;
            let (n, m) = (
                le(&bytes, at + 28, 2) as usize,
                le(&bytes, at + 30, 2) as usize,
            );
            if &bytes[at + 46..at + 46 + n] == name.as_bytes() {
                let (fixed, rest) = bytes[at..].split_at_mut(46);
                change(fixed, &mut rest[n..n + m]);
                break;
            }
            at += 4;
        }
        std::fs::write(path, bytes).unwrap();
    }

    pub fn set(bytes: &mut [u8], at: usize, value: u64, width: usize) {
        bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
    }

    #[test]
    fn listing_shows_names_as_stored_and_what_cant_be_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("odd.zip");
        zip(
            &path,
            &[
                ("ok/", Item::Dir),
                ("ok/a.txt", Item::File(b"hello")),
                ("../up.txt", Item::File(b"up")),
                ("/abs.txt", Item::File(b"abs")),
                ("ok/new\nline", Item::File(b"")),
                ("ok/link", Item::Link("a.txt")),
                ("secret.txt", Item::File(b"secret")),
                ("packed.txt", Item::File(b"packed")),
            ],
        );
        patch(&path, "secret.txt", |fixed, _| fixed[8] |= 1);
        patch(&path, "packed.txt", |fixed, _| set(fixed, 10, 14, 2));
        let archive = Archive::open(&path).unwrap();
        let listed: Vec<(&str, Kind, Option<String>)> = archive
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.kind, e.problem()))
            .collect();
        assert_eq!(
            listed,
            [
                ("ok/", Kind::Dir, None),
                ("ok/a.txt", Kind::File, None),
                (
                    "../up.txt",
                    Kind::File,
                    Some("a path that climbs out with .., which Monodrive doesn't extract".into())
                ),
                (
                    "/abs.txt",
                    Kind::File,
                    Some("an absolute path, which Monodrive doesn't extract".into())
                ),
                ("ok/new\nline", Kind::File, None),
                ("ok/link", Kind::Link, None),
                (
                    "secret.txt",
                    Kind::File,
                    Some("encrypted, and Monodrive doesn't extract encrypted entries".into())
                ),
                (
                    "packed.txt",
                    Kind::File,
                    Some("compressed with LZMA, which Monodrive doesn't extract".into())
                ),
            ]
        );
        let encrypted =
            |entry: &Entry| matches!(entry.held, Held::Zip { encrypted, .. } if encrypted);
        assert!(encrypted(&archive.entries[6]) && !encrypted(&archive.entries[1]));
        assert_eq!((archive.entries[1].size, archive.total), (5, 8));
        assert_eq!(printable("ok/new\nline"), "ok/new\\nline");
        let inside: Vec<&str> = archive.under("ok").map(|e| e.name.as_str()).collect();
        assert_eq!(inside, ["ok/a.txt", "ok/new\nline", "ok/link"]);
        let not_zip = dir.path().join("not.zip");
        std::fs::write(&not_zip, "hello").unwrap();
        assert!(
            Archive::open(&not_zip)
                .unwrap_err()
                .ends_with("isn't a ZIP archive.")
        );
    }

    #[test]
    fn a_level_lists_one_folder_with_the_folders_its_names_imply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.zip");
        zip(
            &path,
            &[
                ("site/", Item::Dir),
                ("site/index.html", Item::File(b"<p>")),
                ("site/img/logo.png", Item::File(b"png")),
                ("site/secret.env", Item::File(b"shh")),
                ("../up.txt", Item::File(b"up")),
                ("readme.md", Item::File(b"hi")),
            ],
        );
        patch(&path, "site/secret.env", |fixed, _| fixed[8] |= 1);
        let archive = Archive::open(&path).unwrap();
        let rows = |level: &Level| -> Vec<(String, Kind, u64)> {
            level
                .entries
                .iter()
                .map(|e| {
                    let inside = e.path.strip_prefix(&path).unwrap();
                    (inside.display().to_string(), e.kind, e.size)
                })
                .collect()
        };
        let top = archive.level("");
        assert_eq!(
            rows(&top),
            [
                ("site".into(), Kind::Dir, 0),
                ("..:up.txt".into(), Kind::Other, 2),
                ("readme.md".into(), Kind::File, 2),
            ]
        );
        assert!(top.problems[&path.join("..:up.txt")].contains("climbs out"));
        // The folder's own entry gives its time.
        assert!(top.entries[0].modified > 0);
        let site = archive.level("site/");
        assert_eq!(
            rows(&site),
            [
                ("site/index.html".into(), Kind::File, 3),
                ("site/img".into(), Kind::Dir, 0),
                ("site/secret.env".into(), Kind::File, 3),
            ]
        );
        assert_eq!(site.problems.len(), 1);
        assert!(site.problems[&path.join("site/secret.env")].starts_with("encrypted"));
        assert_eq!(rows(&archive.level("site/img"))[0].0, "site/img/logo.png");
        assert_eq!(archive.refusal(), Some(Refusal::Unextractable(2)));
        // Finder's `__MACOSX` beside one item doesn't make it several.
        let mac = dir.path().join("mac.zip");
        let mut items = vec![
            ("site/a.txt", Item::File(b"a")),
            ("__MACOSX/site/._a.txt", Item::File(b"fork")),
        ];
        zip(&mac, &items);
        patch(&mac, "__MACOSX/site/._a.txt", |fixed, _| fixed[8] |= 1);
        let left = Archive::open(&mac).unwrap();
        assert_eq!(left.plan(&[], None).unwrap(), ["site"]);
        // What stays behind can't refuse it.
        assert_eq!(left.refusal(), None);
        items.push(("b.txt", Item::File(b"b")));
        zip(&mac, &items);
        let plan = Archive::open(&mac).unwrap().plan(&[], None).unwrap();
        assert_eq!(plan, [""]);
        let fine = dir.path().join("fine.zip");
        zip(&fine, &[("a.txt", Item::File(b"a"))]);
        assert_eq!(Archive::open(&fine).unwrap().refusal(), None);
    }

    #[test]
    fn listing_reads_zip64_and_stops_at_the_most_entries_it_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.zip");
        let mut zip = ZipWriter::new(BufWriter::new(File::create(&path).unwrap()));
        let options = FullFileOptions::default().compression_method(CompressionMethod::Stored);
        for n in 0..=MAX_ENTRIES {
            zip.start_file(n.to_string(), options.clone()).unwrap();
        }
        zip.finish().unwrap();
        let archive = Archive::open(&path).unwrap();
        assert_eq!(archive.entries.len(), MAX_ENTRIES);
        assert_eq!(archive.total, MAX_ENTRIES as u64 + 1);
        let refused = archive.plan(&[], None).unwrap_err();
        assert!(refused.contains("has 200001 entries"), "{refused}");
    }

    /// A name an archive might hold: mostly plain, sometimes climbing,
    /// repeating a part, or starting at the root, in spellings that differ
    /// only in case or normalization.
    fn archived_name() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let part = prop_oneof![
            8 => prop::sample::select(vec!["a", "A", "b", "é", "e\u{301}", "É"]),
            1 => prop::sample::select(vec!["..", ".", ""]),
        ];
        (
            prop::bool::weighted(0.1),
            prop::collection::vec(part, 1..4),
            any::<bool>(),
        )
            .prop_map(|(rooted, parts, folder)| {
                let mut name = String::from(if rooted { "/" } else { "" });
                name.push_str(&parts.join("/"));
                if folder {
                    name.push('/');
                }
                name
            })
    }

    /// Where a link in an archive might lead, mostly somewhere it shouldn't.
    fn link_target() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::strategy::Strategy as _;
        proptest::sample::select(vec![
            "a",
            "b/a",
            "..",
            "../x",
            "../../outside",
            "a/../..",
            "x",
            "/tmp",
            "./..",
        ])
        .prop_map(str::to_owned)
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(96))]

        /// Whatever names and links an archive holds, extracting what its
        /// plan accepts writes nothing outside the destination, follows no
        /// link out of it, and makes no link that climbs or starts at the
        /// root.
        #[test]
        fn extraction_stays_inside_its_destination(
            items in proptest::collection::vec(
                (archived_name(), 0..3u8, link_target()),
                1..6,
            ),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (outside, out) = (root.join("outside"), root.join("box/out"));
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::create_dir_all(&out).unwrap();
            // Where an entry named through it would land outside.
            std::os::unix::fs::symlink(&outside, out.join("x")).unwrap();
            // The writer takes each exact name once, a folder's with its
            // slash; spellings that differ only in case or normalization
            // still reach the archive.
            let mut seen = HashSet::new();
            let entries: Vec<(&str, Item)> = items
                .iter()
                .filter(|(name, _, _)| seen.insert(name.trim_end_matches('/')))
                .map(|(name, kind, target)| {
                    let item = match kind {
                        0 => Item::File(b"x"),
                        1 => Item::Dir,
                        _ => Item::Link(target),
                    };
                    (name.as_str(), item)
                })
                .collect();
            let path = root.join("a.zip");
            zip(&path, &entries);
            let (cancel, done) = (AtomicBool::new(false), AtomicU64::new(0));
            if let Ok(archive) = Archive::open(&path)
                && let Ok(planned) = archive.plan(&[], None)
            {
                for (n, item) in planned.iter().enumerate() {
                    let to = out.join(n.to_string());
                    let _ = archive.extract(item, &to, true, &cancel, &done);
                }
            }
            let names = |dir: &Path| -> Vec<String> {
                let mut names: Vec<String> = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
            };
            proptest::prop_assert_eq!(names(&root), ["a.zip", "box", "outside"]);
            proptest::prop_assert_eq!(names(&root.join("box")), ["out"]);
            proptest::prop_assert!(names(&outside).is_empty());
            let mut folders = vec![out.clone()];
            while let Some(folder) = folders.pop() {
                // An entry may make a folder no one can list.
                let listable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(&folder, listable).unwrap();
                for item in std::fs::read_dir(&folder).unwrap() {
                    let path = item.unwrap().path();
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    if meta.is_dir() {
                        folders.push(path);
                    } else if meta.file_type().is_symlink() && path != out.join("x") {
                        let target = std::fs::read_link(&path).unwrap();
                        proptest::prop_assert!(
                            target.is_relative()
                                && !target.components().any(|c| c == std::path::Component::ParentDir),
                            "{} leads to {}", path.display(), target.display()
                        );
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_name_the_duplicate_check_misses_still_fails_when_o_excl_finds_it_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        zip(
            &path,
            &[
                ("d/B.txt", Item::File(b"one")),
                ("d/b.txt", Item::File(b"two")),
            ],
        );
        let archive = Archive::open(&path).unwrap();
        let to = dir.path().join("out");
        // Told the volume minds case, when this one doesn't.
        let (cancel, done) = (AtomicBool::new(false), AtomicU64::new(0));
        let failed = archive
            .extract("d", &to, false, &cancel, &done)
            .unwrap_err();
        assert_eq!(failed, "d/b.txt appears twice in the archive.");
        // Left for the job to send to the Trash as its own.
        assert_eq!(std::fs::read_to_string(to.join("B.txt")).unwrap(), "one");
    }

    #[test]
    fn other_tools_read_a_big_file_deflated_in_pieces_and_compressed_formats_stored() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("item");
        std::fs::create_dir(&item).unwrap();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect()
        };
        // Repeats that cross the pieces' boundaries, so a piece primed with
        // the wrong window decodes to other bytes.
        let line = noise(300);
        let text: Vec<u8> = line.iter().copied().cycle().take(5 << 19).collect();
        let files = [
            ("big.txt", text),
            ("photo.jpg", noise(3 << 19)),
            ("noise.bin", noise(10_000)),
            ("small.txt", b"hello hello hello hello".to_vec()),
            ("empty.txt", Vec::new()),
        ];
        for (name, data) in &files {
            std::fs::write(item.join(name), data).unwrap();
        }
        let to = dir.path().join("item.zip");
        let (cancel, done) = (AtomicBool::new(false), AtomicU64::new(0));
        create(Make::Zip, &[item], &to, &cancel, &done).unwrap();
        let total: usize = files.iter().map(|(_, data)| data.len()).sum();
        assert_eq!(done.load(Ordering::Relaxed), total as u64);

        let mut other = zip::ZipArchive::new(File::open(&to).unwrap()).unwrap();
        for (name, data) in &files {
            let mut entry = other.by_name(&format!("item/{name}")).unwrap();
            let method = entry.compression();
            let mut read = Vec::new();
            entry.read_to_end(&mut read).unwrap();
            assert!(read == *data, "{name} reads back as it was");
            let stored = matches!(*name, "photo.jpg" | "noise.bin" | "empty.txt");
            let want = if stored {
                CompressionMethod::Stored
            } else {
                CompressionMethod::Deflated
            };
            assert_eq!(method, want, "{name}");
        }
        let big = other.by_name("item/big.txt").unwrap().compressed_size();
        assert!(big < 64 << 10, "big.txt took {big} bytes");
    }

    #[test]
    fn cancelling_stops_extraction_and_compression_partway() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        zip(&path, &[("a/", Item::Dir), ("a/x", Item::File(b"x"))]);
        let archive = Archive::open(&path).unwrap();
        let (cancel, done) = (AtomicBool::new(true), AtomicU64::new(0));
        let to = dir.path().join("out");
        assert_eq!(
            archive.extract("a", &to, true, &cancel, &done),
            Err("Cancelled.".into())
        );
        assert!(to.is_dir() && !to.join("x").exists());
        let made = dir.path().join("made.zip");
        assert_eq!(
            create(Make::Zip, &[dir.path().join("out")], &made, &cancel, &done),
            Err("Cancelled.".into())
        );
        assert_eq!(done.load(Ordering::Relaxed), 0);
    }
}
