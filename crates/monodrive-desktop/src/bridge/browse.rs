use super::{Answer, Run, json};
use crate::platform;
use monodrive_core::{
    archives,
    cloud::{self, Availability, CloudFolder},
    disk,
    entries::{self, Entry, Kind, Sort, groups::GroupBy},
    index::{Caps, LineMatch, Wanted},
    ops, servers, sizes,
    volumes::Volume,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Deserialize)]
pub(super) enum Ask {
    NeedsConsent {
        path: PathBuf,
    },
    Free {
        path: PathBuf,
    },
    Folder {
        path: PathBuf,
        hidden: bool,
        sort: Sort,
        group: Option<GroupBy>,
        /// What a file's name must match, or it's dimmed.
        takes: Option<Vec<String>>,
    },
    Trash {
        trash: PathBuf,
        volumes: Vec<Volume>,
        sort: Sort,
        group: Option<GroupBy>,
    },
    Recents {
        paths: Vec<PathBuf>,
        group: Option<GroupBy>,
    },
    /// Where the index is, starting it if it may start.
    Indexing,
    /// Names, or the files that have `text` with the lines that do.
    Search {
        text: Option<String>,
        wanted: Wanted,
        limit: usize,
        caps: Caps,
    },
    /// Never starts the index.
    Find {
        wanted: Wanted,
        limit: usize,
    },
    /// Entries matching `query` from an already-running index, plus `suggested`'s `.git`.
    IndexGitFiles {
        query: String,
        limit: usize,
        suggested: Vec<PathBuf>,
    },
    #[cfg(target_os = "linux")]
    UserDirs {
        home: PathBuf,
    },
    Ejects {
        volume: Volume,
    },
    ReportsSpace {
        folder: CloudFolder,
    },
    CloudSpace {
        folder: CloudFolder,
    },
    Open {
        path: PathBuf,
    },
    MountShare {
        address: String,
        prompt: bool,
    },
}

/// The entries at `paths` that are there and take no consent to read.
fn existing(paths: impl Iterator<Item = PathBuf>) -> Vec<Entry> {
    paths
        .filter(|path| !sizes::needs_consent(path))
        .filter_map(|path| entries::entry_at(&path).ok())
        .collect()
}

/// What comes before a packed listing's rows; Blood has defaults for the rest.
#[derive(Default, Serialize)]
struct Head {
    heads: Vec<(usize, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    complete: Option<bool>,
    lines: Vec<Vec<LineMatch>>,
}

struct Row<'a> {
    kind: Kind,
    flags: u8,
    size: u64,
    modified: u64,
    name: &'a str,
    /// Unless the listed folder and its name say it.
    path: Option<&'a str>,
}

const PLACEHOLDER: u8 = 1 << 2;
/// Its path isn't text, so nothing can act on it.
const LOST: u8 = 1 << 3;
const ARCHIVE: u8 = 1 << 4;
const BUNDLE: u8 = 1 << 5;
const DIMMED: u8 = 1 << 6;
const HAS_PATH: u8 = 1 << 7;

fn row(entry: &Entry, in_folder: bool) -> Row<'_> {
    let path = entry.path.to_str();
    let on = |flag: u8, is: bool| if is { flag } else { 0 };
    #[cfg(target_os = "macos")]
    let bundle = entry.kind == Kind::Dir && monodrive_core::info::package_by_extension(&entry.path);
    #[cfg(not(target_os = "macos"))]
    let bundle = false;
    Row {
        kind: entry.kind,
        flags: on(PLACEHOLDER, entry.availability == Availability::Placeholder)
            | on(LOST, path.is_none())
            | on(
                ARCHIVE,
                entry.kind == Kind::File && archives::named_archive(&entry.path),
            )
            | on(BUNDLE, bundle),
        size: entry.size,
        modified: entry.modified,
        name: &entry.name,
        path: path.filter(|_| !in_folder),
    }
}

/// A listing as Blood reads it, only the rows it draws: how long the head is
/// and how many rows follow, the head, where each row starts, then the rows.
fn pack<'a>(head: &Head, rows: impl ExactSizeIterator<Item = Row<'a>>) -> Answer {
    let count = rows.len();
    let mut out = Vec::with_capacity(256 + count * 72);
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&(count as u64).to_le_bytes());
    serde_json::to_writer(&mut out, head).map_err(|e| e.to_string())?;
    let base = out.len();
    out[..8].copy_from_slice(&(base as u64).to_le_bytes());
    out.resize(base + 8 * count, 0);
    for (i, row) in rows.enumerate() {
        let start = out.len() as u64;
        out[base + 8 * i..][..8].copy_from_slice(&start.to_le_bytes());
        let kind = match row.kind {
            Kind::File => 0,
            Kind::Dir => 1,
            Kind::Link => 2,
            Kind::Other => 3,
        };
        let has_path = if row.path.is_some() { HAS_PATH } else { 0 };
        out.push(kind | row.flags | has_path);
        out.extend_from_slice(&row.size.to_le_bytes());
        out.extend_from_slice(&row.modified.to_le_bytes());
        for text in [Some(row.name), row.path].into_iter().flatten() {
            let len = u32::try_from(text.len()).map_err(|e| e.to_string())?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
    }
    Ok(out)
}

fn listed(entries: Vec<Entry>, group: Option<GroupBy>) -> (Head, Vec<Entry>) {
    let Some(by) = group else {
        return (Head::default(), entries);
    };
    let grouped = by.arrange(entries, chrono::Local::now().date_naive());
    let head = Head {
        heads: grouped.heads,
        ..Head::default()
    };
    (head, grouped.order)
}

#[cfg(target_os = "linux")]
fn dimmed(entry: &Entry, takes: Option<&[String]>) -> bool {
    use monodrive_core::apps::name_matches;
    entry.kind != Kind::Dir
        && takes.is_some_and(|globs| !globs.iter().any(|glob| name_matches(glob, &entry.name)))
}

#[cfg(not(target_os = "linux"))]
fn dimmed(_: &Entry, _: Option<&[String]>) -> bool {
    false
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        let desk = run.desk;
        match self {
            Self::NeedsConsent { path } => json(&sizes::needs_consent(&path)),
            Self::Free { path } => json(&disk::free(&path).ok()),
            Self::Folder {
                path,
                hidden,
                sort,
                group,
                takes,
            } => {
                let found = entries::list_dir(&path, hidden, sort)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let (head, found) = listed(found, group);
                pack(
                    &head,
                    found.iter().map(|entry| {
                        let mut row = row(entry, true);
                        if dimmed(entry, takes.as_deref()) {
                            row.flags |= DIMMED;
                        }
                        row
                    }),
                )
            }
            Self::Trash {
                trash,
                volumes,
                sort,
                group,
            } => {
                let items = ops::trash_items(&ops::trashes(&trash, &volumes))?;
                let mut found = existing(items.into_iter().map(|item| item.path));
                entries::sort(&mut found, sort);
                let (head, found) = listed(found, group);
                pack(&head, found.iter().map(|entry| row(entry, false)))
            }
            Self::Recents { paths, group } => {
                let (head, found) = listed(existing(paths.into_iter()), group);
                pack(&head, found.iter().map(|entry| row(entry, false)))
            }
            Self::Indexing => json(&desk.gate.for_search()?.status()),
            Self::Search {
                text,
                wanted,
                limit,
                caps,
            } => {
                let found = desk
                    .gate
                    .for_search()?
                    .rows(text.as_deref(), &wanted, limit, caps)?;
                let (entries, lines): (Vec<_>, Vec<_>) = found
                    .hits
                    .into_iter()
                    .map(|hit| (hit.entry, hit.lines))
                    .unzip();
                let head = Head {
                    complete: Some(found.complete),
                    lines,
                    ..Head::default()
                };
                pack(&head, entries.iter().map(|entry| row(entry, false)))
            }
            Self::Find { wanted, limit } => {
                let found = desk
                    .gate
                    .running()
                    .and_then(|index| index.names(&wanted, limit).ok())
                    .unwrap_or_default();
                pack(
                    &Head::default(),
                    found.iter().map(|entry| row(entry, false)),
                )
            }
            Self::IndexGitFiles {
                query,
                limit,
                suggested,
            } => {
                #[derive(Serialize)]
                struct IndexHit {
                    name: String,
                    path: String,
                }
                #[derive(Serialize)]
                struct IndexResult {
                    entries: Vec<IndexHit>,
                    error: Option<String>,
                }
                let mut hits = Vec::new();
                let mut error = None;
                match desk.find(&query, limit) {
                    Some(Ok(found)) => {
                        hits.extend(found.into_iter().map(|entry| IndexHit {
                            name: entry.name,
                            path: entry.path.to_string_lossy().into_owned(),
                        }));
                    }
                    Some(Err(why)) => error = Some(why),
                    None => {}
                }
                for path in &suggested {
                    if let Ok(entry) = entries::entry_at(&path.join(".git")) {
                        hits.push(IndexHit {
                            name: entry.name,
                            path: entry.path.to_string_lossy().into_owned(),
                        });
                    }
                }
                json(&IndexResult {
                    entries: hits,
                    error,
                })
            }
            #[cfg(target_os = "linux")]
            Self::UserDirs { home } => json(
                &disk::user_dirs(&home)
                    .into_iter()
                    .filter_map(|(key, path)| {
                        Some((key, path.into_os_string().into_string().ok()?))
                    })
                    .collect::<Vec<_>>(),
            ),
            Self::Ejects { volume } => json(&volume.ejects()),
            Self::ReportsSpace { folder } => json(&folder.reports_free_space()),
            Self::CloudSpace { folder } => json(&cloud::free_space(&folder)),
            Self::Open { path } => json(&platform::open(&path)?),
            Self::MountShare { address, prompt } => {
                let how = if prompt {
                    servers::Prompt::Allow
                } else {
                    servers::Prompt::Never
                };
                json(&servers::mount(&address, how, &run.mount)?)
            }
        }
    }
}
