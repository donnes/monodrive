//! What find_files, grep, list_dir, stat, read_file and thumbnail read, as
//! facts for whoever words them: the Rust tools in `tools/files.rs`, or
//! Blood's in `app/mcp_files.blood`.

use super::contract::{Code, Page, ToolError, shown};
use super::session::Session;
use crate::archives;
use crate::cloud::Availability;
use crate::entries::{self, Entry, Kind, Sort};
use crate::expand_home;
use crate::index::{Caps, GrepMode, GrepResults, Wanted};
use crate::info::{self, Info};
#[cfg(feature = "rules")]
use crate::remote::RemoteEntry;
use serde::Serialize;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How much one read returns at most (1 MiB).
const MOST_READ: u32 = 1 << 20;

/// Where a path argument points.
pub(super) enum Where {
    Local(PathBuf),
    /// `id:/path` on a saved SSH server, or `id:` for where it starts.
    Remote(String),
    /// A path inside an archive: the archive, then the folder in it.
    Archive {
        archive: PathBuf,
        inside: String,
    },
}

/// Local paths start with `/` or `~`, or a drive on Windows (`C:\`);
/// anything else with a colon names a server. A local path that runs
/// through an archive, such as a `.zip`, is inside it.
pub(super) fn locate(path: &str) -> Where {
    let local = path.starts_with('/') || path.starts_with('~') || Path::new(path).is_absolute();
    if !local && path.contains(':') {
        return Where::Remote(path.to_owned());
    }
    let full = expand_home(path);
    if !local || full.symlink_metadata().is_ok() {
        return Where::Local(full);
    }
    for archive in full.ancestors().skip(1) {
        let Ok(meta) = archive.symlink_metadata() else {
            continue;
        };
        if meta.is_file() && crate::archives::named_archive(archive) {
            // An archive's own paths take `/`, whatever the system's take.
            let inside = full
                .strip_prefix(archive)
                .map(|rest| {
                    let names: Vec<_> = rest.iter().map(|name| name.to_string_lossy()).collect();
                    names.join("/")
                })
                .unwrap_or_default();
            return Where::Archive {
                archive: archive.to_path_buf(),
                inside,
            };
        }
        break;
    }
    Where::Local(full)
}

/// The archive an agent's `path` names or goes inside, and the folder in it.
pub fn archive_at(path: &str) -> Option<(PathBuf, String)> {
    match locate(path) {
        Where::Archive { archive, inside } => Some((archive, inside)),
        Where::Local(path) if archives::named_archive(&path) && path.is_file() => {
            Some((path, String::new()))
        }
        _ => None,
    }
}

/// Every path is local, or this tool can't do it here.
pub fn local(paths: &[String], tool: &str) -> Result<Vec<PathBuf>, ToolError> {
    paths
        .iter()
        .map(|path| match locate(path) {
            Where::Local(path) => Ok(path),
            Where::Remote(_) => Err(ToolError::new(
                Code::UnsupportedOnSource,
                format!(
                    concat!(
                        "{} works on ",
                        crate::this_computer!(),
                        "'s files, not a server's: {}"
                    ),
                    tool, path
                ),
            )
            .at(path.clone())),
            Where::Archive { .. } => Err(ToolError::new(
                Code::UnsupportedOnSource,
                format!(
                    "{tool} can't reach inside an archive: {path}. archive_extract takes items out."
                ),
            )
            .at(path.clone())),
        })
        .collect()
}

/// `path`, when it's on this computer, or why `tool` can't take it.
pub fn local_one(path: &str, tool: &str) -> Result<PathBuf, ToolError> {
    local(&[path.to_owned()], tool).map(|mut paths| paths.remove(0))
}

/// A page of a folder's items.
#[derive(Serialize)]
pub struct Listed {
    /// The folder, as its source names it.
    pub path: String,
    pub items: Vec<Item>,
    pub more: bool,
    pub short: Short,
}

#[derive(Serialize)]
pub struct Item {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub availability: Availability,
    /// A folder that's here and holds something that isn't.
    pub partly: bool,
    /// Why an archive's entry can't be extracted.
    pub problem: Option<String>,
}

/// What a listing couldn't hold, besides what its next page does.
#[derive(Clone, Copy, Serialize)]
pub enum Short {
    Nothing,
    /// Names on a server that aren't UTF-8, or aren't plain names.
    #[cfg(feature = "rules")]
    Names {
        left_out: u64,
    },
    /// An archive with more entries than Monodrive reads.
    Archive {
        total: u64,
        read: usize,
    },
}

impl Item {
    fn new(name: String, kind: Kind, size: u64) -> Self {
        Self {
            name,
            kind,
            size,
            availability: Availability::Local,
            partly: false,
            problem: None,
        }
    }
}

/// One path as `stat` sees it.
#[derive(Serialize)]
pub enum Seen {
    Local {
        info: Box<Info>,
    },
    #[cfg(feature = "rules")]
    Remote {
        entry: RemoteEntry,
    },
    InArchive,
    Failed {
        error: ToolError,
    },
}

/// Part of a file.
#[derive(Serialize)]
pub struct Part {
    pub path: String,
    /// The file's whole length.
    pub size: u64,
    #[serde(skip)]
    pub data: Vec<u8>,
}

impl Session {
    pub fn find_files(&mut self, wanted: &Wanted, limit: usize) -> Result<Vec<Entry>, ToolError> {
        Ok(self.index()?.names(wanted, limit)?)
    }

    pub fn grep(
        &mut self,
        pattern: &str,
        mode: GrepMode,
        wanted: &Wanted,
        caps: Caps,
    ) -> Result<GrepResults, ToolError> {
        Ok(self.index()?.lines(pattern, mode, wanted, caps)?)
    }

    /// `page` of the folder at `path`: on this computer, on a server or
    /// inside an archive.
    pub fn list(
        &mut self,
        path: &str,
        hidden: bool,
        order: Sort,
        page: &Page,
    ) -> Result<Listed, ToolError> {
        #[cfg(feature = "rules")]
        if let Some((archive, inside)) = archive_at(path) {
            return list_archive(&archive, &inside, page);
        }
        let folder = match locate(path) {
            #[cfg(feature = "rules")]
            Where::Remote(path) => return self.list_remote(&path, page),
            #[cfg(not(feature = "rules"))]
            Where::Remote(_) => {
                return Err(ToolError::new(
                    Code::UnsupportedOnSource,
                    format!("{path}: remote listings are handled by Blood."),
                ));
            }
            Where::Local(folder) => folder,
            Where::Archive { archive, .. } => archive,
        };
        let (list, next) = self
            .listed_page(&folder, hidden, order, page)
            .map_err(|e| ToolError::from(e).at(path))?;
        let partly = entries::partly_downloaded(&list);
        let items = list.into_iter().map(|e| Item {
            availability: e.availability,
            partly: partly.contains(&e.path),
            ..Item::new(e.name, e.kind, e.size)
        });
        Ok(Listed {
            path: shown(&folder),
            items: items.collect(),
            more: next.is_some(),
            short: Short::Nothing,
        })
    }

    #[cfg(feature = "rules")]
    fn list_remote(&self, path: &str, page: &Page) -> Result<Listed, ToolError> {
        let (open, at) = self.remote_at(path)?;
        let listed = open.list(&at, page.offset, page.limit)?;
        let items = listed.entries.into_iter();
        Ok(Listed {
            path: at.to_string(),
            items: items.map(|e| Item::new(e.name, e.kind, e.size)).collect(),
            more: listed.more,
            short: match listed.left_out {
                0 => Short::Nothing,
                left_out => Short::Names { left_out },
            },
        })
    }

    pub fn see(&self, path: &str) -> Seen {
        match locate(path) {
            Where::Local(at) => match info::read(&at) {
                Ok(info) => Seen::Local {
                    info: Box::new(info),
                },
                Err(e) => Seen::Failed { error: e.into() },
            },
            #[cfg(feature = "rules")]
            Where::Remote(qualified) => match self
                .remote_at(&qualified)
                .and_then(|(open, at)| open.metadata(&at))
            {
                Ok(entry) => Seen::Remote { entry },
                Err(e) => Seen::Failed { error: e.into() },
            },
            #[cfg(not(feature = "rules"))]
            Where::Remote(qualified) => Seen::Failed {
                error: ToolError::new(
                    Code::UnsupportedOnSource,
                    format!("{qualified}: remote stat is handled by Blood."),
                ),
            },
            Where::Archive { .. } => Seen::InArchive,
        }
    }

    /// Up to `limit` bytes of a file from `offset`, or `None` when it's
    /// inside an archive.
    pub fn read(&self, path: &str, offset: u64, limit: u32) -> Result<Option<Part>, ToolError> {
        let limit = limit.min(MOST_READ);
        Ok(match locate(path) {
            #[cfg(feature = "rules")]
            Where::Remote(qualified) => {
                let (open, at) = self.remote_at(&qualified)?;
                let (data, size) = open.read(&at, offset, limit)?;
                let path = at.to_string();
                Some(Part { path, size, data })
            }
            #[cfg(not(feature = "rules"))]
            Where::Remote(qualified) => {
                return Err(ToolError::new(
                    Code::UnsupportedOnSource,
                    format!("{qualified}: remote reads are handled by Blood."),
                ));
            }
            Where::Local(at) => {
                let (data, size) =
                    read_local(&at, offset, limit).map_err(|e| ToolError::from(e).at(path))?;
                let path = shown(&at);
                Some(Part { path, size, data })
            }
            Where::Archive { .. } => None,
        })
    }
}

fn read_local(path: &Path, offset: u64, limit: u32) -> std::io::Result<(Vec<u8>, u64)> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::new();
    file.take(u64::from(limit)).read_to_end(&mut data)?;
    Ok((data, size))
}

/// One folder of an archive, read without extracting anything.
#[cfg(feature = "rules")]
fn list_archive(archive: &Path, inside: &str, page: &Page) -> Result<Listed, ToolError> {
    let opened =
        archives::Archive::open(archive).map_err(|e| ToolError::from(e).at(shown(archive)))?;
    let folder = inside.trim_matches('/');
    let depth = folder.split('/').filter(|part| !part.is_empty()).count();
    // Its own items, not theirs: a folder's show when it's listed. An
    // archive may name a folder only through the paths inside it.
    let mut items: Vec<Item> = Vec::new();
    let mut known = std::collections::HashSet::new();
    for entry in opened.under(folder) {
        let name = archives::printable(&entry.name);
        let parts: Vec<&str> = name.split('/').filter(|part| !part.is_empty()).collect();
        let Some(&own) = parts.get(depth) else {
            continue;
        };
        if !known.insert(own.to_owned()) {
            continue;
        }
        items.push(if parts.len() > depth + 1 {
            Item::new(own.to_owned(), Kind::Dir, 0)
        } else {
            Item {
                problem: entry.problem(),
                ..Item::new(own.to_owned(), entry.kind, entry.size)
            }
        });
    }
    let (items, next) = page.take(items);
    let read = opened.listed();
    Ok(Listed {
        path: match folder {
            "" => shown(archive),
            folder => format!("{}/{folder}", archive.display()),
        },
        items,
        more: next.is_some(),
        short: if opened.total > read as u64 {
            Short::Archive {
                total: opened.total,
                read,
            }
        } else {
            Short::Nothing
        },
    })
}
