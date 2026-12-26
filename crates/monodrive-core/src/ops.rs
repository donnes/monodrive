//! File operations: move to Trash, put back, rename, batch rename, new
//! folder and file, duplicate, copy, move, compress, extract and Remove
//! Worktree jobs, undo and redo. One owner
//! process runs them for the window and every `monodrive mcp` server, so
//! they share one journal, one list of jobs and one undo history.
//! docs/operations.md records why.

#[cfg(feature = "rules")]
mod eject;
#[cfg(feature = "rules")]
mod engine;
#[cfg(feature = "rules")]
mod job;
#[cfg(feature = "rules")]
pub mod organize;
mod owner;
#[cfg(feature = "rules")]
pub mod rename;
#[cfg(feature = "rules")]
mod request;
mod trash;

#[cfg(all(test, feature = "rules"))]
pub(crate) use engine::TRASH_JOB_AT;
#[cfg(feature = "rules")]
pub use engine::{AgentChange, Owner, agent_changes, run_owner};
#[cfg(feature = "rules")]
pub use job::{Conflict, Done, Job, Kind as JobKind, State, Task, Transfer};
pub use owner::{Claim, Client, Heard, Post};
#[cfg(feature = "rules")]
pub use request::{Copies, Item, Opened, Outcome, Request, SaveTo, Submission};
pub use trash::TrashItem;
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub use trash::{trash_items, trashes};

use crate::disk::{self, FileId, Stamp};
#[cfg(feature = "rules")]
use crate::places;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};

/// Where the owner keeps its state, and the settings it obeys.
#[derive(Clone, Debug)]
pub struct Paths {
    /// The journal, lock and socket, in a folder only this user can open.
    pub state: PathBuf,
    /// The app's settings.json, read for the Agents setting.
    pub settings: PathBuf,
    /// The Trash that Empty Trash erases.
    pub trash: PathBuf,
}

impl Paths {
    /// Monodrive's own, in its support folder.
    pub fn user() -> Option<Self> {
        let support = crate::support_dir()?;
        Some(Self {
            state: support.join("ops"),
            settings: support.join("settings.json"),
            trash: disk::home_trash()?,
        })
    }

    #[cfg(feature = "rules")]
    /// The lists saved beside settings.json, as `places::Store::user` puts
    /// them.
    fn places(&self) -> places::Store {
        places::Store {
            places: self.settings.with_file_name("places.json"),
            recents: self.settings.with_file_name("recents.json"),
        }
    }
}

/// A file as a scan verified it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub path: PathBuf,
    pub found: (FileId, Stamp),
}

const JOURNAL: &str = "journal.jsonl";
/// Whether `seen` opens for reading and, through what's open, is still the
/// file and stamp it was. Read permission isn't in a stamp. A pipe put
/// there can't block the owner, and a link isn't the copy.
pub fn readable(seen: &Seen) -> bool {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NONBLOCK | libc::O_NOFOLLOW,
    );
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut options,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    options
        .open(&seen.path)
        .and_then(|file| disk::stamp_open(&file))
        .is_ok_and(|found| found == seen.found)
}

#[expect(
    clippy::disallowed_methods,
    reason = "Empty Trash is the one permanent erase, confirmed in the window"
)]
pub fn erase(path: &Path) -> Result<(), String> {
    let folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    let erased = if folder {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    erased.map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether a copy of `from` into the folder `into` clones: both on one
/// volume whose filesystem shares blocks instead of writing them.
pub fn clones(from: &Path, into: &Path) -> bool {
    let device = |path: &Path| disk::volume(&crate::paths::canonical(path).ok()?).ok();
    device(from).is_some() && device(from) == device(into) && disk::clones(from, into)
}

#[cfg(feature = "rules")]
/// The Agents setting, read from the app's settings for each request so a
/// change applies at once. A missing or unreadable file means the default,
/// on, as the app reads it.
fn agents_change_files(paths: &Paths) -> bool {
    /// `Preferences::agents_change_files` in the app.
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default = "on")]
        agents_change_files: bool,
    }
    fn on() -> bool {
        true
    }
    std::fs::read(&paths.settings)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
        .is_none_or(|settings| settings.agents_change_files)
}
