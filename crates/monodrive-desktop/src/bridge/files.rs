//! What finding and reading files asks for: an agent's index and folders, and
//! Get Info.

use super::{Answer, Run, json, lock};
#[cfg(not(target_os = "linux"))]
use monodrive_core::thumbnails;
use monodrive_core::{
    cloud::Availability,
    disk::FileId,
    entries::{self, Entry, Kind, Sort, SortBy},
    index::{self, Caps, GrepMode, Index, Status, Wanted},
    info::{self, Info},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// What the system says about each path itself, never a link's target.
    Infos {
        paths: Vec<PathBuf>,
    },
    /// Where the agent's index is, without starting it.
    Status,
    /// Starts the agent's index, unless a call before did.
    Start,
    /// What the agent's index finds by name, in fsearch's own language, or
    /// `None` when nothing started it.
    Named {
        query: String,
        limit: usize,
    },
    Find {
        wanted: Wanted,
        limit: usize,
    },
    Grep {
        pattern: String,
        mode: GrepMode,
        wanted: Wanted,
        caps: Caps,
    },
    List {
        path: PathBuf,
        hidden: bool,
        sort: Sort,
        offset: usize,
        limit: usize,
    },
    /// The file's length, then up to `most` of its bytes from `at`.
    Part {
        path: PathBuf,
        at: u64,
        most: u64,
    },
    /// A JPEG.
    Thumbnail {
        path: PathBuf,
        side: u32,
    },
}

/// What an agent's session keeps between calls, on a desk that serves MCP
/// instead of windows.
#[derive(Default)]
pub(super) struct Session {
    /// Started by the first tool that needs it, so connecting an agent never
    /// starts a crawl by itself.
    index: Option<Result<Index, String>>,
    /// The folder last read whole, for the pages after its first.
    listed: Option<Listed>,
}

/// A folder and how it was read, when it was the item `id` and its own
/// modification time was `modified`.
struct Listed {
    folder: PathBuf,
    id: FileId,
    hidden: bool,
    sort: Sort,
    modified: SystemTime,
    entries: Vec<Entry>,
}

impl Session {
    pub(super) fn index(&self) -> Option<&Index> {
        self.index.as_ref()?.as_ref().ok()
    }

    fn started(&self) -> Result<&Index, String> {
        self.index()
            .ok_or_else(|| "The index isn't started.".into())
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "each agent session's server starts the index on its first search"
    )]
    fn start(&mut self) -> Result<(), String> {
        let index = self.index.get_or_insert_with(Index::start);
        index.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    fn status(&self) -> Result<Status, String> {
        match &self.index {
            None => Ok(Status::not_started(index::saved())),
            Some(index) => index.as_ref().map(Index::status).map_err(Clone::clone),
        }
    }

    /// Reads the folder, unless this page of a listing by name or kind follows
    /// one still held and the folder's time says nothing was added, removed or
    /// renamed since. Each row of a held one is read again: an edit in place
    /// leaves the folder's time alone. Sizes and dates change without it too,
    /// so those orders always read the folder.
    fn page(
        &mut self,
        folder: PathBuf,
        hidden: bool,
        sort: Sort,
        offset: usize,
        limit: usize,
    ) -> io::Result<Page> {
        let meta = std::fs::metadata(&folder)?;
        let (id, modified) = (FileId::of(&meta), meta.modified()?);
        let held = self.listed.take().filter(|listed| {
            offset > 0
                && matches!(sort.by, SortBy::Name | SortBy::Kind)
                && (&listed.folder, listed.id, listed.modified) == (&folder, id, modified)
                && (listed.hidden, listed.sort) == (hidden, sort)
        });
        let again = held.is_some();
        let listed = match held {
            Some(listed) => {
                // Taking read permission away changes neither the folder's
                // identity nor its time; a fresh listing would be refused.
                File::open(&folder)?;
                listed
            }
            None => Listed {
                entries: entries::list_dir(&folder, hidden, sort)?,
                folder,
                id,
                hidden,
                sort,
                modified,
            },
        };
        let entries = &self.listed.insert(listed).entries;
        let end = offset.saturating_add(limit).min(entries.len());
        let mut rows = entries[offset.min(end)..end].to_vec();
        if again {
            for row in &mut rows {
                if let Ok(now) = entries::entry_at(&row.path) {
                    *row = now;
                }
            }
        }
        let partly = entries::partly_downloaded(&rows);
        let more = end < entries.len();
        let items = rows.into_iter().map(|row| Item {
            partly: partly.contains(&row.path),
            name: row.name,
            kind: row.kind,
            size: row.size,
            availability: row.availability,
        });
        Ok(Page {
            items: items.collect(),
            more,
        })
    }
}

#[derive(Serialize)]
struct Page {
    items: Vec<Item>,
    more: bool,
}

#[derive(Serialize)]
struct Item {
    name: String,
    kind: Kind,
    size: u64,
    availability: Availability,
    /// A folder that's here and holds something that isn't.
    partly: bool,
}

#[derive(Serialize)]
enum Looked {
    Found { info: Box<Info> },
    Failed { why: String },
}

#[derive(Serialize)]
struct Hit {
    name: String,
    path: String,
    kind: Kind,
}

impl Hit {
    fn all(entries: Vec<Entry>) -> Vec<Self> {
        let hits = entries.into_iter().map(|entry| Self {
            path: entry.path.to_string_lossy().into_owned(),
            name: entry.name,
            kind: entry.kind,
        });
        hits.collect()
    }
}

fn part(path: &Path, at: u64, most: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut out = file.metadata()?.len().to_le_bytes().to_vec();
    file.seek(SeekFrom::Start(at))?;
    file.take(most).read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn picture(path: &Path, side: u32) -> Answer {
    thumbnails::generate(path, side, &|| false).and_then(|bitmap| thumbnails::jpeg(&bitmap))
}

/// Runs `ask` over the session `mcp::Ask::Open` started.
fn with(run: &Run, ask: impl FnOnce(&mut Session) -> Answer) -> Answer {
    ask(lock(&run.desk.session)
        .as_mut()
        .ok_or("No MCP session is open.")?)
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Infos { paths } => {
                let look = |path: &PathBuf| match info::read(path) {
                    Ok(info) => Looked::Found {
                        info: Box::new(info),
                    },
                    Err(why) => Looked::Failed { why },
                };
                json(&paths.iter().map(look).collect::<Vec<_>>())
            }
            Self::Status => with(run, |session| json(&session.status()?)),
            Self::Start => with(run, |session| json(&session.start()?)),
            Self::Named { query, limit } => with(run, |session| {
                let found = session.index().map(|index| index.named(&query, limit));
                json(&found.transpose()?.map(Hit::all))
            }),
            Self::Find { wanted, limit } => with(run, |session| {
                json(&Hit::all(session.started()?.names(&wanted, limit)?))
            }),
            Self::Grep {
                pattern,
                mode,
                wanted,
                caps,
            } => with(run, |session| {
                json(&session.started()?.lines(&pattern, mode, &wanted, caps)?)
            }),
            Self::List {
                path,
                hidden,
                sort,
                offset,
                limit,
            } => with(run, |session| {
                let page = session.page(path, hidden, sort, offset, limit);
                json(&page.map_err(|e| e.to_string())?)
            }),
            Self::Part { path, at, most } => part(&path, at, most).map_err(|e| e.to_string()),
            Self::Thumbnail { path, side } => {
                #[cfg(not(target_os = "linux"))]
                {
                    picture(&path, side)
                }
                #[cfg(target_os = "linux")]
                {
                    let _ = (path, side);
                    Err("Linux thumbnails run in Blood.".into())
                }
            }
        }
    }
}
