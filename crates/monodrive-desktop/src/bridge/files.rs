//! What finding and reading files asks for: Blood's MCP tools over their
//! session, and Get Info.

use super::{
    Answer, Run, json,
    mcp::{self, Tried, tried},
};
#[cfg(not(target_os = "linux"))]
use monodrive_core::thumbnails;
use monodrive_core::{
    entries::{Kind, Sort},
    index::{Caps, GrepMode, Wanted},
    info,
    mcp::{Page, archive_at},
};
use serde::{Deserialize, Serialize};
#[cfg(not(target_os = "linux"))]
use std::path::Path;
use std::path::PathBuf;

#[derive(Deserialize)]
pub(super) enum Ask {
    /// What the system says about each path itself, never a link's target.
    Info {
        path: PathBuf,
    },
    Status,
    /// Starts the session's index.
    Find {
        wanted: Wanted,
        limit: usize,
    },
    /// Starts the session's index.
    Grep {
        pattern: String,
        mode: GrepMode,
        wanted: Wanted,
        caps: Caps,
    },
    List {
        path: String,
        hidden: bool,
        sort: Sort,
        offset: usize,
        limit: usize,
    },
    /// The archive a path names or goes inside, and the folder in it.
    ArchiveAt {
        path: String,
    },
    Stat {
        paths: Vec<String>,
    },
    /// The answer's head, then the bytes read.
    Read {
        path: String,
        offset: u64,
        limit: u32,
    },
    /// A JPEG.
    Thumbnail {
        path: PathBuf,
        side: u32,
    },
}

#[derive(Serialize)]
struct Named {
    path: String,
    kind: Kind,
}

/// The length of `head`'s JSON, the JSON, then `data` as it is.
fn framed(head: &impl Serialize, data: &[u8]) -> Answer {
    let mut out = vec![0; 8];
    serde_json::to_writer(&mut out, head).map_err(|e| e.to_string())?;
    let len = (out.len() - 8) as u64;
    out[..8].copy_from_slice(&len.to_le_bytes());
    out.extend_from_slice(data);
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn picture(path: &Path, side: u32) -> Answer {
    thumbnails::generate(path, side, &|| false).and_then(|bitmap| thumbnails::jpeg(&bitmap))
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Info { path } => json(&info::read(&path)?),
            Self::Status => mcp::with(run, |session| tried(session.status())),
            Self::Find { wanted, limit } => mcp::with(run, |session| {
                let found = session.find_files(&wanted, limit).map(|found| {
                    let named = found.into_iter().map(|entry| Named {
                        path: entry.path.to_string_lossy().into_owned(),
                        kind: entry.kind,
                    });
                    named.collect::<Vec<_>>()
                });
                tried(found)
            }),
            Self::Grep {
                pattern,
                mode,
                wanted,
                caps,
            } => mcp::with(run, |session| {
                tried(session.grep(&pattern, mode, &wanted, caps))
            }),
            Self::List {
                path,
                hidden,
                sort,
                offset,
                limit,
            } => mcp::with(run, |session| {
                tried(session.list(&path, hidden, sort, &Page { offset, limit }))
            }),
            Self::ArchiveAt { path } => json(&archive_at(&path)),
            Self::Stat { paths } => mcp::with(run, |session| {
                json(
                    &paths
                        .iter()
                        .map(|path| session.see(path))
                        .collect::<Vec<_>>(),
                )
            }),
            Self::Read {
                path,
                offset,
                limit,
            } => mcp::with(run, |session| {
                let read = Tried::from(session.read(&path, offset, limit));
                let data = match &read {
                    Tried::Done { value: Some(part) } => part.data.as_slice(),
                    _ => &[],
                };
                framed(&read, data)
            }),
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
