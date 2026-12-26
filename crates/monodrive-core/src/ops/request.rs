//! What GPUI's app asks the operation owner, and what the owner says. Blood
//! has its own (`app/owner_wire.blood`), and both read each other's.

use super::{Client, Conflict, Job, Seen, TrashItem, organize, rename};
use crate::Origin;
use crate::disk::{self, FileId, Stamp};
use crate::remote::RemotePath;
use crate::user_commands::Run;
use crate::worktrees;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    pub(super) id: FileId,
    pub(super) stamp: Stamp,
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

/// What a client asks the owner, one per line.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Message {
    /// Answered with a `Result<Outcome, String>`.
    Submit(Submission),
    /// Answered with a `Result<Vec<Job>, String>`.
    Jobs,
    /// Runs the saved command `name` on `paths`. Answered with a
    /// `Result<u64, String>`: the run's id. Sending the same `id` again
    /// returns that run instead of starting another.
    RunCommand {
        id: String,
        origin: Origin,
        name: String,
        paths: Vec<PathBuf>,
    },
    /// Answered with a `Result<Vec<Run>, String>`.
    Runs,
    /// Answered with a `Result<(), String>`.
    CancelRun { run: u64 },
    /// Answered with a `Result<Vec<Option<PathBuf>>, String>`: where each
    /// of these items in the Trash came from, if Monodrive knows.
    Origins { paths: Vec<PathBuf> },
}

impl Client {
    /// Runs `request` through the owner, starting one if needed. An error
    /// means nothing changed, or that the owner couldn't be reached.
    pub fn submit(&mut self, origin: Origin, request: Request) -> Result<Outcome, String> {
        self.submit_as(None, origin, request)
    }

    /// As `submit`, under the caller's own request id when it gives one: an
    /// agent that lost a reply sends the same id again, from any session,
    /// and gets the first outcome instead of a second change.
    pub fn submit_as(
        &mut self,
        id: Option<&str>,
        origin: Origin,
        request: Request,
    ) -> Result<Outcome, String> {
        let id = match id {
            Some(id) => format!("agent-{id}"),
            None => self.next_id(),
        };
        let submission = Submission {
            id,
            origin,
            request,
        };
        // A lost connection may have lost the reply after the work was
        // done. The retry carries the same id, so the owner answers it from
        // its journal instead of running it again.
        self.ask(&Message::Submit(submission))
    }

    /// Where each of these items in the Trash came from, if this history
    /// says: what Put Back would put them back to.
    pub fn origins(&mut self, paths: &[PathBuf]) -> Result<Vec<Option<PathBuf>>, String> {
        self.ask(&Message::Origins {
            paths: paths.to_vec(),
        })
    }

    /// Every job still going and the latest finished, newest first.
    pub fn jobs(&mut self) -> Result<Vec<Job>, String> {
        self.ask(&Message::Jobs)
    }

    /// Runs the saved command `name` on `paths` and returns the run's id at
    /// once. Nothing it changes can be undone.
    pub fn run_command(
        &mut self,
        origin: Origin,
        name: &str,
        paths: Vec<PathBuf>,
    ) -> Result<u64, String> {
        let id = self.next_id();
        self.ask(&Message::RunCommand {
            id,
            origin,
            name: name.into(),
            paths,
        })
    }

    /// Every command run going and the latest ended, newest first.
    pub fn runs(&mut self) -> Result<Vec<Run>, String> {
        self.ask(&Message::Runs)
    }

    pub fn cancel_run(&mut self, run: u64) -> Result<(), String> {
        self.ask(&Message::CancelRun { run })
    }

    /// What agents changed since `since`. Read here, not by the owner, so it
    /// needs no connection.
    pub fn agent_changes(&self, since: u64, limit: usize) -> Vec<super::AgentChange> {
        super::agent_changes(&self.paths, since, limit)
    }

    /// Where Empty Trash looks.
    pub fn trash(&self) -> &Path {
        &self.paths.trash
    }

    /// The Agents setting, for changes outside the owner, such as Eject.
    pub fn agents_change_files(&self) -> bool {
        super::agents_change_files(&self.paths)
    }

    /// Sends `message`, again on a new connection if the first is lost.
    fn ask<T: for<'de> Deserialize<'de>>(&mut self, message: &Message) -> Result<T, String> {
        let reply = self.relay(serde_json::to_string(message).map_err(|e| e.to_string())?)?;
        serde_json::from_str::<Result<T, String>>(&reply)
            .map_err(|e| format!("Monodrive's file operations replied oddly: {e}"))?
    }
}
