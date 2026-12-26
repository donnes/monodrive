pub mod groups;

use crate::cloud::{self, Availability};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Dir,
    Link,
    Other,
}

impl Kind {
    pub fn of(file_type: std::fs::FileType) -> Self {
        if file_type.is_dir() {
            Kind::Dir
        } else if file_type.is_symlink() {
            Kind::Link
        } else if file_type.is_file() {
            Kind::File
        } else {
            Kind::Other
        }
    }
}

#[cfg(feature = "rules")]
/// The type bits of a Unix mode, which ZIP archives and SFTP carry with the
/// same values whatever the host.
pub(crate) mod mode {
    pub const TYPE: u32 = 0o170_000;
    pub const DIR: u32 = 0o040_000;
    #[cfg(feature = "rules")]
    pub const FILE: u32 = 0o100_000;
    pub const LINK: u32 = 0o120_000;
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Seconds since the Unix epoch; 0 when unknown.
    pub modified: u64,
    /// From the listing's own `lstat`, so never `Downloading`.
    pub availability: Availability,
}

impl Entry {
    /// What the entry is, as people say it: "Folder", "PDF file".
    pub fn kind_label(&self) -> String {
        kind_label(self.kind, &self.path)
    }

    /// Its size as listed: only files have one.
    pub fn listed_size(&self) -> u64 {
        listed_size(self.kind, self.size)
    }
}

/// What an item of `kind` named `name` is, as people say it.
pub fn kind_label(kind: Kind, name: &Path) -> String {
    match kind {
        Kind::Dir => "Folder".into(),
        Kind::Link => "Alias".into(),
        Kind::Other => "--".into(),
        Kind::File => name.extension().map_or_else(
            || "Document".into(),
            |ext| format!("{} file", ext.to_string_lossy().to_uppercase()),
        ),
    }
}

fn listed_size(kind: Kind, size: u64) -> u64 {
    if kind == Kind::File { size } else { 0 }
}

/// What a listing sorts on, so this Mac's entries and a server's sort alike.
pub trait Sorted {
    fn name(&self) -> &str;
    fn kind(&self) -> Kind;
    fn size(&self) -> u64;
    fn modified(&self) -> u64;
    fn kind_label(&self) -> String {
        kind_label(self.kind(), Path::new(self.name()))
    }
}

impl Sorted for Entry {
    fn name(&self) -> &str {
        &self.name
    }
    fn kind(&self) -> Kind {
        self.kind
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn modified(&self) -> u64 {
        self.modified
    }
    fn kind_label(&self) -> String {
        Entry::kind_label(self)
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Name,
    Modified,
    Size,
    Kind,
}

/// How a listing is ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
    /// Folders before files, whatever the order.
    pub folders_first: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self {
            by: SortBy::Name,
            descending: false,
            folders_first: true,
        }
    }
}

/// Orders `entries`. Names compare as people read them: case aside, and
/// numbers by value, so "file2" comes before "file10". Ties fall back to the
/// name, so a sort by size or date is stable and predictable.
///
/// Each entry's key goes into one shared buffer, and its first eight bytes
/// into a number, so most comparisons are one integer compare and a sort by
/// name of ASCII names allocates nothing per entry.
pub fn sort<T: Sorted>(entries: &mut [T], sort: Sort) {
    let mut bytes = Vec::with_capacity(entries.len() * 24);
    let keys: Vec<Key> = entries
        .iter()
        .map(|entry| {
            let start = bytes.len();
            let number = match sort.by {
                SortBy::Name | SortBy::Kind => 0,
                SortBy::Modified => entry.modified(),
                SortBy::Size => listed_size(entry.kind(), entry.size()),
            };
            if sort.by == SortBy::Kind {
                // NUL sorts before any byte a label has, so a shorter label
                // still comes first.
                bytes.extend_from_slice(entry.kind_label().as_bytes());
                bytes.push(0);
            }
            push_natural_key(entry.name(), &mut bytes);
            let mut head = [0; 8];
            let len = (bytes.len() - start).min(8);
            head[..len].copy_from_slice(&bytes[start..start + len]);
            Key {
                after_folders: sort.folders_first && entry.kind() != Kind::Dir,
                number,
                head: u64::from_be_bytes(head),
                start: start as u32,
                end: bytes.len() as u32,
            }
        })
        .collect();
    let mut order: Vec<u32> = (0..entries.len() as u32).collect();
    // Stable, so names that read the same keep the order they came in.
    order.sort_by(|&a, &b| {
        let (a, b) = (&keys[a as usize], &keys[b as usize]);
        a.after_folders.cmp(&b.after_folders).then_with(|| {
            let column = (a.number, a.head)
                .cmp(&(b.number, b.head))
                .then_with(|| a.bytes(&bytes).cmp(b.bytes(&bytes)));
            if sort.descending {
                column.reverse()
            } else {
                column
            }
        })
    });
    // Puts each entry where `order` says, as `sort_by_cached_key` does: the
    // entry for slot `i` may already have been swapped out of its place, so
    // follow where it went.
    for i in 0..order.len() {
        let mut from = order[i] as usize;
        while from < i {
            from = order[from] as usize;
        }
        order[i] = from as u32;
        entries.swap(i, from);
    }
}

/// Where each of `names` sorts among them, by name. Those that read the same
/// share a place.
pub fn ranks<'a>(names: impl Iterator<Item = &'a str>) -> Vec<usize> {
    let keys: Vec<Vec<u8>> = names
        .map(|name| {
            let mut key = Vec::with_capacity(name.len() + 8);
            push_natural_key(name, &mut key);
            key
        })
        .collect();
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&index| &keys[index]);
    let mut ranks = vec![0; keys.len()];
    let mut rank = 0;
    for (place, &index) in order.iter().enumerate() {
        if place > 0 && keys[order[place - 1]] != keys[index] {
            rank += 1;
        }
        ranks[index] = rank;
    }
    ranks
}

/// What a listing sorts on for one entry; its bytes are `start..end` of the
/// shared buffer.
struct Key {
    after_folders: bool,
    number: u64,
    head: u64,
    start: u32,
    end: u32,
}

impl Key {
    fn bytes<'a>(&self, all: &'a [u8]) -> &'a [u8] {
        &all[self.start as usize..self.end as usize]
    }
}

/// A name as bytes that order as Finder does: ignoring case, with runs of
/// digits by value, and an accented letter decomposed so it sorts beside its
/// base letter however the name was normalized. A run becomes its length
/// then its digits, without leading zeros, so a longer number sorts after a
/// shorter one. Each starts with `0`, which sits among other characters
/// where any digit would.
fn push_natural_key(name: &str, key: &mut Vec<u8>) {
    let lower: String;
    let name = if name.is_ascii() {
        name
    } else {
        lower = name.to_lowercase().nfd().collect();
        &lower
    };
    let mut rest = name.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if !byte.is_ascii_digit() {
            key.push(byte.to_ascii_lowercase());
            rest = after;
            continue;
        }
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let (run, after) = rest.split_at(digits);
        let zeros = run.iter().take_while(|&&b| b == b'0').count();
        let value = &run[zeros..];
        key.push(b'0');
        key.extend_from_slice(&value.len().to_be_bytes());
        key.extend_from_slice(value);
        rest = after;
    }
}

/// A folder's entries in `order`. Entries that vanish or can't be read
/// mid-listing are skipped, so one bad item never hides the rest. macOS's own
/// `.DS_Store` and `.localized`, and the `.Trash-<uid>` folders Linux keeps a
/// volume's Trash in, stay out even with `show_hidden`.
pub fn list_dir(dir: &Path, show_hidden: bool, order: Sort) -> std::io::Result<Vec<Entry>> {
    use crate::os_ext::OsStrExt;
    let mut entries = Vec::new();
    #[cfg(windows)]
    let in_bin = crate::disk::in_recycle_bin(dir);
    each_item(dir, |item| {
        let Ok(item) = item else { return Ok(()) };
        let name = item.name;
        if name == b".DS_Store"
            || name == b".localized"
            || is_volume_trash(name)
            || (!show_hidden && (name.first() == Some(&b'.') || hidden_by_flag(item.flags)))
        {
            return Ok(());
        }
        #[cfg(windows)]
        if in_bin && !name.starts_with(b"$R") {
            return Ok(());
        }
        // Sized once: `join` copies `dir` and then grows to fit the name.
        let mut path = PathBuf::with_capacity(dir.as_os_str().len() + 1 + name.len());
        path.push(dir);
        // From the bytes, so a name that isn't UTF-8 still reaches its file.
        path.push(std::ffi::OsStr::from_bytes(name));
        #[cfg(windows)]
        let trashed = if in_bin {
            crate::disk::trashed_name(&path)
        } else {
            None
        };
        entries.push(Entry {
            path,
            #[cfg(unix)]
            name: String::from_utf8_lossy(name).into_owned(),
            #[cfg(windows)]
            name: trashed.unwrap_or_else(|| String::from_utf8_lossy(name).into_owned()),
            kind: item.kind,
            size: item.size,
            modified: u64::try_from(item.modified.0).unwrap_or(0),
            availability: Availability::from_flags(item.flags),
        });
        Ok(())
    })?;
    sort(&mut entries, order);
    Ok(entries)
}

fn is_volume_trash(name: &[u8]) -> bool {
    name.strip_prefix(b".Trash-")
        .is_some_and(|uid| !uid.is_empty() && uid.iter().all(u8::is_ascii_digit))
}

/// One item of a folder. Like `lstat`, it describes a link, not what it
/// leads to.
pub(crate) struct Item<'a> {
    pub name: &'a [u8],
    pub kind: Kind,
    /// The bytes in a file or a link's target; 0 for a folder, whose size
    /// `lstat` alone reports.
    pub size: u64,
    /// Seconds and nanoseconds since the Unix epoch.
    pub modified: (i64, i64),
    /// `st_flags`, which only macOS has.
    pub flags: u32,
    pub inode: u64,
}

/// The flag that hides an item: Finder's `UF_HIDDEN`, which Windows' hidden
/// attribute sets too.
const UF_HIDDEN: u32 = 0x8000;

/// Windows hides what its hidden attribute marks; Finder shows what only
/// `UF_HIDDEN` hides in a listing, so macOS doesn't.
fn hidden_by_flag(flags: u32) -> bool {
    cfg!(windows) && flags & UF_HIDDEN != 0
}

#[cfg_attr(target_os = "macos", path = "entries/macos.rs")]
#[cfg_attr(target_os = "linux", path = "entries/linux.rs")]
#[cfg_attr(windows, path = "entries/windows.rs")]
mod platform;
pub(crate) use platform::each_item;

/// The entry at `path`, as a listing of its folder would show it.
pub fn entry_at(path: &Path) -> std::io::Result<Entry> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok(entry(path.into(), crate::paths::name(path), &meta))
}

fn entry(path: PathBuf, name: String, meta: &std::fs::Metadata) -> Entry {
    Entry {
        path,
        name,
        kind: Kind::of(meta.file_type()),
        size: meta.len(),
        modified: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs()),
        availability: Availability::of(meta),
    }
}

/// The folders in `listed` that hold something not downloaded, for the badge
/// Finder gives them. Placeholder folders aren't asked, since their flag says
/// so already, and only folders whose parent is in the cloud are, so a
/// listing anywhere else costs one quick answer of `None`.
pub fn partly_downloaded(listed: &[Entry]) -> HashSet<PathBuf> {
    let mut parents: HashMap<&Path, bool> = HashMap::new();
    listed
        .iter()
        .filter(|entry| entry.kind == Kind::Dir && entry.availability.is_local())
        .filter(|entry| {
            let Some(parent) = entry.path.parent() else {
                return false;
            };
            *parents
                .entry(parent)
                .or_insert_with(|| cloud::fully_downloaded(parent).is_some())
                && cloud::fully_downloaded(&entry.path) == Some(false)
        })
        .map(|entry| entry.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: Kind, size: u64, modified: u64) -> Entry {
        Entry {
            path: PathBuf::from("/x").join(name),
            name: name.into(),
            kind,
            size,
            modified,
            availability: Availability::Local,
        }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn showing_hidden_files_leaves_out_the_ones_the_system_keeps_for_itself() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".DS_Store", ".localized", ".env", ".Trash-old", "a.txt"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        std::fs::create_dir(dir.path().join(".Trash-1000")).unwrap();
        let listed = |show_hidden| list_dir(dir.path(), show_hidden, Sort::default()).unwrap();
        assert_eq!(names(&listed(true)), [".env", ".Trash-old", "a.txt"]);
        assert_eq!(names(&listed(false)), ["a.txt"]);
    }

    #[test]
    fn a_listing_says_what_lstat_says_about_each_entry() {
        let dir = tempfile::tempdir().unwrap();
        // More than one batch of `getattrlistbulk`'s buffer holds.
        for i in 0..4_000 {
            std::fs::write(dir.path().join(format!("file {i}.txt")), "x".repeat(i % 7)).unwrap();
        }
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        std::fs::write(dir.path().join("Ünïcødé ✓.md"), "hello").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("folder", dir.path().join("to folder")).unwrap();
            std::os::unix::fs::symlink("nowhere", dir.path().join("broken")).unwrap();
            let fifo = std::ffi::CString::new(
                dir.path()
                    .join("pipe")
                    .into_os_string()
                    .into_encoded_bytes(),
            );
            // SAFETY: a NUL-terminated path that outlives the call.
            assert_eq!(unsafe { libc::mkfifo(fifo.unwrap().as_ptr(), 0o644) }, 0);
        }
        let listed = list_dir(dir.path(), true, Sort::default()).unwrap();
        assert_eq!(listed.len(), if cfg!(unix) { 4_005 } else { 4_002 });
        for entry in &listed {
            let by_lstat = entry_at(&entry.path).unwrap();
            assert_eq!(entry.name, by_lstat.name);
            assert_eq!(entry.kind, by_lstat.kind, "{}", entry.name);
            assert_eq!(
                entry.listed_size(),
                by_lstat.listed_size(),
                "{}",
                entry.name
            );
            assert_eq!(entry.modified, by_lstat.modified, "{}", entry.name);
            assert_eq!(entry.availability, by_lstat.availability, "{}", entry.name);
        }
        let kind = |name: &str| listed.iter().find(|e| e.name == name).unwrap().kind;
        assert_eq!(kind("folder"), Kind::Dir);
        #[cfg(unix)]
        {
            assert_eq!(kind("to folder"), Kind::Link);
            assert_eq!(kind("broken"), Kind::Link);
            assert_eq!(kind("pipe"), Kind::Other);
        }
        // Outside the cloud, fileproviderd has nothing to say about a folder.
        assert_eq!(partly_downloaded(&listed), HashSet::new());
    }

    #[test]
    fn names_sort_as_people_read_them() {
        let mut entries = [
            "file10.txt",
            "File2.txt",
            "file1.txt",
            "file02.txt",
            "file0.txt",
            "file 3.txt",
            "file_1.txt",
            "a",
            "B",
            "Écran 2",
            "e\u{301}cran 3",
            "écran 10",
            "photo99",
            "photo100",
        ]
        .map(|name| entry(name, Kind::File, 0, 0));
        sort(&mut entries, Sort::default());
        assert_eq!(
            names(&entries),
            [
                "a",
                "B",
                "Écran 2",
                "e\u{301}cran 3",
                "écran 10",
                "file 3.txt",
                "file0.txt",
                "file1.txt",
                "File2.txt",
                "file02.txt",
                "file10.txt",
                "file_1.txt",
                "photo99",
                "photo100",
            ]
        );

        // Sorting on keys built once (#21) must order exactly as comparing
        // whole keys did before it, ties included.
        // Names that stress the key: shared prefixes past eight bytes, digit
        // runs with leading zeros and of every length, case, accents, other
        // scripts, extensions that change the kind, and exact duplicates.
        const PARTS: [&str; 16] = [
            "report",
            "Report",
            "REPORT-2024",
            "img_",
            "IMG_",
            "0",
            "00",
            "007",
            "10",
            "9",
            "écran",
            "Écran",
            "日本語",
            "a.b",
            ".txt",
            " ",
        ];
        const KINDS: [Kind; 4] = [Kind::File, Kind::Dir, Kind::Link, Kind::Other];
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let generated: Vec<Entry> = (0..5_000)
            .map(|i| {
                let parts = 1 + next() % 5;
                let name: String = (0..parts).map(|_| PARTS[(next() % 16) as usize]).collect();
                let extension = ["", ".pdf", ".PDF", ".rs", ".tar.gz"][(next() % 5) as usize];
                let mut made = entry(
                    &format!("{name}{extension}"),
                    KINDS[(next() % 4) as usize],
                    next() % 8,
                    next() % 8,
                );
                // Equal names stay told apart, to check the order of ties.
                made.path = PathBuf::from(format!("/x/{i}"));
                made
            })
            .collect();
        for by in [SortBy::Name, SortBy::Kind, SortBy::Size, SortBy::Modified] {
            for descending in [false, true] {
                for folders_first in [false, true] {
                    let order = Sort {
                        by,
                        descending,
                        folders_first,
                    };
                    let (mut fast, mut before) = (generated.clone(), generated.clone());
                    sort(&mut fast, order);
                    sort_before_keys(&mut before, order);
                    let paths = |entries: &[Entry]| -> Vec<PathBuf> {
                        entries.iter().map(|e| e.path.clone()).collect()
                    };
                    assert_eq!(paths(&fast), paths(&before), "{order:?}");
                }
            }
        }
    }

    /// The sort before keys were built once (f1fe6ab^), kept as the reference
    /// the fast path must match exactly.
    fn sort_before_keys(entries: &mut [Entry], sort: Sort) {
        use std::cmp::Reverse;
        fn natural_key(name: &str) -> Vec<u8> {
            let name: String = name.to_lowercase().nfd().collect();
            let mut key = Vec::with_capacity(name.len());
            let mut rest = name.as_bytes();
            while let Some((&byte, after)) = rest.split_first() {
                if !byte.is_ascii_digit() {
                    key.push(byte);
                    rest = after;
                    continue;
                }
                let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
                let (run, after) = rest.split_at(digits);
                let zeros = run.iter().take_while(|&&b| b == b'0').count();
                let value = &run[zeros..];
                key.push(b'0');
                key.extend_from_slice(&value.len().to_be_bytes());
                key.extend_from_slice(value);
                rest = after;
            }
            key
        }
        let column = |entry: &Entry| {
            let (number, label) = match sort.by {
                SortBy::Name => (0, String::new()),
                SortBy::Modified => (entry.modified, String::new()),
                SortBy::Size => (entry.listed_size(), String::new()),
                SortBy::Kind => (0, entry.kind_label()),
            };
            (number, label, natural_key(&entry.name))
        };
        let after_folders = |entry: &Entry| sort.folders_first && entry.kind != Kind::Dir;
        if sort.descending {
            entries.sort_by_cached_key(|entry| (after_folders(entry), Reverse(column(entry))));
        } else {
            entries.sort_by_cached_key(|entry| (after_folders(entry), column(entry)));
        }
    }

    /// A name of plain and accented letters, accents composed or not, and
    /// digits.
    fn accented() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let piece = prop::sample::select(vec![
            "a", "e", "E", "o", "n", "z", "1", "10", "é", "É", "ö", "ñ", "Å", "\u{301}", "\u{308}",
            "\u{303}",
        ]);
        prop::collection::vec(piece, 1..6).prop_map(|pieces| pieces.concat())
    }

    proptest::proptest! {
        /// A name sorts the same composed or decomposed, so its two forms
        /// sort side by side among any other names.
        #[test]
        fn a_name_sorts_the_same_however_it_is_normalized(
            name in accented(),
            others in proptest::collection::vec(accented(), 0..6),
        ) {
            let composed: String = name.nfc().collect();
            let decomposed: String = name.nfd().collect();
            let key = |name: &str| {
                let mut key = Vec::new();
                push_natural_key(name, &mut key);
                key
            };
            proptest::prop_assert_eq!(key(&composed), key(&decomposed));
            // Told apart by their times, which a sort by name passes over.
            let mut entries: Vec<Entry> = std::iter::once(entry(&composed, Kind::File, 0, 1))
                .chain(
                    others
                        .iter()
                        .filter(|other| key(other) != key(&name))
                        .map(|other| entry(other, Kind::File, 0, 0)),
                )
                .chain([entry(&decomposed, Kind::File, 0, 2)])
                .collect();
            let by_name = Sort {
                folders_first: false,
                ..Sort::default()
            };
            sort(&mut entries, by_name);
            let at = |tag| entries.iter().position(|e| e.modified == tag).unwrap();
            let apart = at(1).abs_diff(at(2));
            proptest::prop_assert_eq!(apart, 1, "{:?}", names(&entries));
        }
    }

    #[test]
    fn folders_lead_in_either_direction_unless_mixed() {
        let mut entries = [
            entry("big.bin", Kind::File, 900, 1),
            entry("docs", Kind::Dir, 0, 3),
            entry("small.txt", Kind::File, 10, 2),
        ];
        let by = |by, descending, folders_first| Sort {
            by,
            descending,
            folders_first,
        };
        sort(&mut entries, by(SortBy::Size, true, true));
        assert_eq!(names(&entries), ["docs", "big.bin", "small.txt"]);
        sort(&mut entries, by(SortBy::Modified, false, false));
        assert_eq!(names(&entries), ["big.bin", "small.txt", "docs"]);
        sort(&mut entries, by(SortBy::Kind, false, true));
        assert_eq!(names(&entries), ["docs", "big.bin", "small.txt"]);
        // Mixed in, a folder sorts by its kind's name and counts as no size.
        sort(&mut entries, by(SortBy::Kind, false, false));
        assert_eq!(names(&entries), ["big.bin", "docs", "small.txt"]);
        sort(&mut entries, by(SortBy::Size, false, false));
        assert_eq!(names(&entries), ["docs", "small.txt", "big.bin"]);
    }
}
