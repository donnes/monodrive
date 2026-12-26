use super::{Answer, Run, json, lock};
use crate::platform;
use monodrive_core::{
    archives,
    cloud::{self, Availability, CloudFolder},
    disk,
    entries::{self, Entry, Kind, Sort, groups::GroupBy},
    index::{Caps, LineMatch, Wanted},
    ops,
    places::Store,
    remote::{
        self, Connection, Connections, Preview, Previews, RemoteEntry, RemoteError, RemotePath,
    },
    servers, sizes,
    volumes::Volume,
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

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
    Server {
        store: Store,
        ask: ServerAsk,
    },
}

/// What waits for a server.
#[derive(Deserialize)]
pub(super) enum ServerAsk {
    Connect {
        host: String,
        start: Option<String>,
    },
    Connected {
        source: String,
    },
    Disconnect {
        source: String,
    },
    Folder {
        source: String,
        path: String,
        hidden: bool,
        sort: Sort,
        limit: usize,
    },
    /// What's there, links followed.
    Kind {
        at: RemotePath,
    },
    /// Downloads a file, which stays until the desktop closes.
    Fetch {
        at: RemotePath,
    },
    MakeFolder {
        folder: RemotePath,
        name: String,
    },
    Rename {
        at: RemotePath,
        name: String,
    },
}

/// The desktop's connections to servers, and the files it opened from them.
#[derive(Default)]
pub(super) struct Servers {
    connections: OnceLock<Connections>,
    cache: Mutex<Option<Previews>>,
    fetched: Mutex<Vec<Preview>>,
}

impl Servers {
    fn connections(&self, store: Store) -> &Connections {
        self.connections
            .get_or_init(|| Connections::new(store, remote::ssh::connector()))
    }

    fn fetch(&self, run: &Run, open: &Connection, at: &RemotePath) -> Result<PathBuf, String> {
        let mut cache = lock(&self.cache);
        let cache = match *cache {
            Some(ref cache) => cache,
            None => cache.insert(Previews::user()?),
        };
        let meter = remote::Meter {
            copied: &Default::default(),
            cancel: run.progress.flag(),
        };
        let preview = cache.fetch(open, at, &meter)?;
        let path = preview.path.clone();
        if !run.progress.is_cancelled() {
            lock(&self.fetched).push(preview);
        }
        Ok(path)
    }
}

/// Why a server couldn't connect, in the few words its row has room for.
fn short_reason(error: &RemoteError) -> &'static str {
    match error {
        RemoteError::HostKeyChanged(_) => "Host key changed",
        RemoteError::HostKeyUnknown(_) => "Host key not known",
        RemoteError::InteractiveAuth(_) => "Needs a key in ssh-agent",
        RemoteError::AuthFailed(..) => "Authentication failed",
        RemoteError::Unreachable(..) | RemoteError::Timeout(_) => "Didn't answer",
        RemoteError::NoSftp(_) => "No SFTP",
        RemoteError::UnknownSource(_) => "Not saved",
        _ => "Couldn't connect",
    }
}

fn server_folder(
    server: &Connection,
    path: &str,
    limit: usize,
) -> Result<(RemotePath, remote::Page), RemoteError> {
    let at = if path.is_empty() {
        server.start()
    } else {
        server.realpath(path)
    }?;
    let page = server.list(&at, 0, limit)?;
    Ok((at, page))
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
    path: String,
    refused: Option<(&'static str, String)>,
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

fn server_row(entry: &RemoteEntry) -> Row<'_> {
    Row {
        kind: entry.kind,
        flags: 0,
        size: entry.size,
        modified: entry.modified,
        name: &entry.name,
        path: Some(entry.path.path()),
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
            Self::Server { store, ask } => ask.answer(store, run),
        }
    }
}

impl ServerAsk {
    fn answer(self, store: Store, run: &Run) -> Answer {
        let servers = &run.desk.servers;
        let connections = servers.connections(store);
        let open = |at: &RemotePath| connections.connect(at.source());
        match self {
            Self::Connect { host, start } => {
                json(&connections.add(&host, start.as_deref(), || run.progress.is_cancelled())?)
            }
            Self::Connected { source } => json(&connections.is_connected(&source)),
            Self::Disconnect { source } => json(&connections.disconnect(&source)),
            Self::Folder {
                source,
                path,
                hidden,
                sort,
                limit,
            } => {
                let found = connections
                    .connect(&source)
                    .and_then(|server| server_folder(&server, &path, limit));
                let (at, mut page) = match found {
                    Ok(found) => found,
                    Err(error) => {
                        let head = Head {
                            refused: Some((short_reason(&error), error.into())),
                            ..Head::default()
                        };
                        return pack(&head, std::iter::empty());
                    }
                };
                if !hidden {
                    page.entries.retain(|entry| !entry.name.starts_with('.'));
                }
                entries::sort(&mut page.entries, sort);
                let head = Head {
                    complete: Some(!page.more && page.left_out == 0),
                    path: at.path().to_owned(),
                    ..Head::default()
                };
                pack(&head, page.entries.iter().map(server_row))
            }
            Self::Kind { at } => json(&open(&at)?.follow(&at)?.kind),
            Self::Fetch { at } => json(&servers.fetch(run, open(&at)?.as_ref(), &at)?),
            Self::MakeFolder { folder, name } => {
                let made = folder.join(&name)?;
                open(&made)?.mkdir(&made)?;
                json(&made.path())
            }
            Self::Rename { at, name } => {
                let root = "Can't rename the root folder.";
                let to = at.parent().ok_or(root)?.join(&name)?;
                if to != at {
                    open(&at)?.rename(&at, &to)?;
                }
                json(&to.path())
            }
        }
    }
}
