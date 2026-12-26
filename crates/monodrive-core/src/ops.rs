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
mod job;
pub mod organize;
mod owner;
pub mod rename;
mod trash;

#[cfg(all(test, feature = "rules"))]
pub(crate) use engine::TRASH_JOB_AT;
#[cfg(feature = "rules")]
pub use engine::{AgentChange, Owner, agent_changes, run_owner};
pub use job::{Conflict, Done, Job, Kind as JobKind, State, Task, Transfer};
pub use owner::{Claim, Client, Heard, Post};
pub use trash::TrashItem;
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub use trash::{trash_items, trashes};

use crate::Origin;
use crate::disk::{self, FileId, Stamp};
#[cfg(feature = "rules")]
use crate::places;
use crate::remote::RemotePath;
use crate::worktrees;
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

/// What to do. Paths are absolute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Trash {
        paths: Vec<PathBuf>,
    },
    /// Restores items Monodrive moved to the Trash, named by their paths
    /// there.
    PutBack {
        paths: Vec<PathBuf>,
    },
    /// Renames an item within its folder.
    Rename {
        path: PathBuf,
        name: String,
    },
    NewFolder {
        path: PathBuf,
    },
    NewFile {
        path: PathBuf,
    },
    /// Makes the folder `path` and moves `items` into it, all on one
    /// volume, as one operation: one undo puts them back and removes it.
    NewFolderWith {
        path: PathBuf,
        items: Vec<PathBuf>,
    },
    /// Sorts a folder's items into folders directly inside it, making those it
    /// lacks, as one operation. Refused whole if any item changed since
    /// `organize::propose` read it.
    Organize {
        groups: Vec<organize::Group>,
    },
    /// Puts an edit's prepared file in place, refusing if the file it was made
    /// from has changed. It never overwrites, and one Undo reverses it.
    SaveEdit {
        source: Opened,
        /// Under `edits::PREPARED_PREFIX`, beside where it's going.
        prepared: PathBuf,
        save: SaveTo,
    },
    /// Copies each item beside itself, named as Finder does.
    Duplicate {
        paths: Vec<PathBuf>,
    },
    /// Copies the items into a folder, as a job.
    Copy {
        paths: Vec<PathBuf>,
        into: PathBuf,
        #[serde(default)]
        conflict: Conflict,
    },
    /// Moves the items into a folder, as a job.
    Move {
        paths: Vec<PathBuf>,
        into: PathBuf,
        #[serde(default)]
        conflict: Conflict,
    },
    /// Compresses the items, all in one folder, into a new archive beside
    /// them, as a job: "name.zip" for one item, "Archive.zip" for more,
    /// numbered as Finder does when the name is taken. ZIP unless `make`
    /// says 7z or tar.zst.
    Compress {
        paths: Vec<PathBuf>,
        #[serde(default)]
        make: crate::archives::Make,
    },
    /// Extracts the ZIP archive's `entries`, each entry or folder by its
    /// name in the archive, or all of it when empty, into a folder, as a
    /// job. `conflict` applies to each item it makes there.
    Extract {
        archive: PathBuf,
        #[serde(default)]
        entries: Vec<String>,
        into: PathBuf,
        #[serde(default)]
        conflict: Conflict,
    },
    /// Copies the items on remote sources into a local folder, as a job.
    /// There's no remote move: moving would have to remove the source, with
    /// nothing to bring it back.
    Download {
        paths: Vec<RemotePath>,
        into: PathBuf,
        #[serde(default)]
        conflict: Conflict,
    },
    /// Copies local items into a folder on a remote source, as a job. No undo:
    /// SFTP has no Trash. `Conflict::Replace` overwrites a file for good.
    Upload {
        paths: Vec<PathBuf>,
        into: RemotePath,
        #[serde(default)]
        conflict: Conflict,
    },
    /// Continues a job that stopped, as the same job: it keeps what it
    /// finished and runs the rest, with `conflict` instead of the job's own
    /// when given.
    Retry {
        job: u64,
        conflict: Option<Conflict>,
    },
    /// Stops a job after the item it's on, keeping what it finished.
    Cancel {
        job: u64,
    },
    Undo,
    /// Undoes operation `op`, refusing if anything was done since: a
    /// message offering to undo one change mustn't undo another.
    UndoOf {
        op: u64,
    },
    Redo,
    /// Erases these items in the Trash for good, with no undo. Only the
    /// window asks, once a person has confirmed it.
    EmptyTrash {
        items: Vec<TrashItem>,
    },
    /// Moves duplicate files to the Trash as one operation, as a storage
    /// scan's cleanup says. A copy that isn't as `found` says is refused,
    /// and so is every copy of a group none of whose kept copies is.
    TrashDuplicates {
        groups: Vec<Copies>,
    },
    /// Renames each item where it is by `rule`, as one operation; numbers
    /// count in the order of `paths`. Refused whole if the plan differs from
    /// `preview`, or has problems that aren't skipped.
    RenameMany {
        paths: Vec<PathBuf>,
        rule: rename::Rule,
        #[serde(default)]
        preview: Option<rename::Fingerprint>,
        #[serde(default)]
        skip_problems: bool,
    },
    /// Moves a linked worktree's folder to the Trash, then the folder Git
    /// keeps for it, as a job of one item, so one undo brings the worktree
    /// back. The branch stays. The item fails unless `worktrees::removal`
    /// still allows it and finds exactly the risk the person confirmed, and
    /// the folder going too or not, as they were told.
    RemoveWorktree {
        repo: PathBuf,
        path: PathBuf,
        confirmed: worktrees::Risk,
        /// The checkout goes, not only Git's registration of it.
        with_folder: bool,
    },
}

/// A file as a scan verified it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub path: PathBuf,
    pub found: (FileId, Stamp),
}

/// Files with the same contents: those to keep and those to trash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copies {
    pub keep: Vec<Seen>,
    pub trash: Vec<Seen>,
}

impl Request {
    pub fn title(&self) -> &'static str {
        match self {
            Request::Trash { .. } => "Move to Trash",
            Request::PutBack { .. } => "Put Back",
            Request::Rename { .. } => "Rename",
            Request::NewFolder { .. } => "New Folder",
            Request::NewFile { .. } => "New File",
            Request::NewFolderWith { .. } => "New Folder with Selection",
            Request::Organize { .. } => "Organize",
            Request::SaveEdit { .. } => "Save Edit",
            Request::Duplicate { .. } => "Duplicate",
            Request::Copy { .. } => "Copy",
            Request::Move { .. } => "Move",
            Request::Compress { .. } => "Compress",
            Request::Extract { .. } => "Extract",
            Request::Download { .. } => "Download",
            Request::Upload { .. } => "Upload",
            Request::Retry { .. } => "Retry",
            Request::Cancel { .. } => "Cancel",
            Request::Undo | Request::UndoOf { .. } => "Undo",
            Request::Redo => "Redo",
            Request::EmptyTrash { .. } => "Empty Trash",
            Request::RenameMany { .. } => "Batch Rename",
            Request::TrashDuplicates { .. } => "Trash Duplicates",
            Request::RemoveWorktree { .. } => "Remove Worktree",
        }
    }
}

/// A file as it was when an edit began, so a save can tell it's still that file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    pub path: PathBuf,
    id: FileId,
    stamp: Stamp,
}

impl Opened {
    pub fn read(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err(format!("{}: paths must be absolute.", path.display()));
        }
        let (id, stamp) = disk::stamp(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            id,
            stamp,
        })
    }
}

/// Where a saved edit goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SaveTo {
    /// Beside the original as `name edited.ext`, numbered if that's taken.
    Copy,
    /// The original goes to the Trash and this takes its name.
    Replace,
    /// A name that must be free.
    As { path: PathBuf },
}

/// One request as sent to the owner. Sending the same `id` again returns
/// the first outcome instead of running the request twice.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Submission {
    pub id: String,
    pub origin: Origin,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub op: u64,
    /// "Rename", or "Undo Rename".
    pub title: String,
    pub items: Vec<Item>,
    /// The owner stopped partway; the results come from checking the disk.
    pub interrupted: bool,
    /// The request was queued as job `op`, whose items report as it goes.
    #[serde(default)]
    pub job: bool,
}

impl Outcome {
    pub fn failures(&self) -> impl Iterator<Item = &str> {
        self.items
            .iter()
            .filter_map(|item| item.result.as_ref().err())
            .map(String::as_str)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// The path asked about, or where undo or redo found the item.
    pub path: PathBuf,
    /// Where the item is now, or why it didn't change, path included.
    pub result: Result<PathBuf, String>,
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
