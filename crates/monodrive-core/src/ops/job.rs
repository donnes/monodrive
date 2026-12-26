//! A job as clients see it.

use crate::Origin;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// When a name is taken where an item goes: keep_both numbers the new one,
/// replace trashes the one there first, skip, or stop and wait for
/// continue_job. Monodrive never asks; the request says.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// Names the new one "name 2", "name 3" and on.
    KeepBoth,
    /// Moves the one there to the Trash first.
    Replace,
    Skip,
    /// Stops the job there, waiting to be continued with another choice.
    #[default]
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    /// Stopped at a conflict; continuing it with another choice goes on.
    Waiting,
    Completed,
    Failed,
    Cancelled,
    /// The owner stopped while it ran, and its items were settled from the
    /// disk, or it lost the connection to a remote source. Continuing it
    /// checks again what it's copying and where.
    Interrupted,
}

impl State {
    pub fn active(self) -> bool {
        matches!(self, State::Queued | State::Running)
    }

    pub fn label(self) -> &'static str {
        match self {
            State::Queued => "queued",
            State::Running => "running",
            State::Waiting => "waiting",
            State::Completed => "completed",
            State::Failed => "failed",
            State::Cancelled => "cancelled",
            State::Interrupted => "interrupted",
        }
    }
}

/// Which way a remote copy goes. A job with one has `source:/path` labels in
/// place of paths on the server's side: `into` for an upload and each task's
/// `source` and `Done::To` for what's remote. They print; they aren't absolute,
/// so local services refuse them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Download,
    Upload,
}

/// A copy, move, compression, extraction or emptying of the Trash, as
/// clients see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    /// What it does. Owners before this field sent none, and their jobs
    /// read as copies.
    #[serde(default)]
    pub kind: Kind,
    /// "Copy", "Move", "Compress", "Extract", "Download", "Upload", "Move
    /// to Trash" or "Empty Trash".
    pub title: String,
    pub origin: Origin,
    /// Where its items go: the archive's folder for Compress, the home
    /// folder's Trash for Move to Trash, and the Trash its items leave for
    /// Empty Trash.
    pub into: PathBuf,
    pub state: State,
    pub tasks: Vec<Task>,
    /// Copied so far, of the bytes in the items' files.
    pub bytes: u64,
    pub total_bytes: u64,
    /// When its latest run was queued, in seconds since 1970.
    #[serde(default)]
    pub started: u64,
    /// Its latest run's id, unique among runs and operations: the job's id,
    /// then each continuation's. Undo knows the run by it.
    #[serde(default)]
    pub run: u64,
    /// The latest run has ended and changed something undo can reverse.
    #[serde(default)]
    pub undoable: bool,
}

impl Job {
    pub fn transfer(&self) -> Option<Transfer> {
        match self.kind {
            Kind::Download => Some(Transfer::Download),
            Kind::Upload => Some(Transfer::Upload),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// What it copies or moves. A compression has one task, the item or
    /// the folder of items it compresses; an extraction one for each entry
    /// or folder it extracts, as a path inside the archive.
    pub source: PathBuf,
    /// `None` until the item is done, or for good if the job stopped first.
    pub done: Option<Done>,
    /// The name it takes in `into`, when that isn't the source's: the
    /// folder extracting all of an archive makes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// How one item ended. Messages name the paths involved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Done {
    /// Where it is now.
    To(PathBuf),
    /// Erased for good, by Empty Trash.
    Erased,
    Skipped(String),
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Copy,
    Move,
    Compress,
    Extract,
    Download,
    Upload,
    /// Move to Trash: each source goes to its volume's Trash.
    Trash,
    /// Empty Trash: each source is erased for good, and nothing is made.
    Erase,
    /// Remove Worktree: its one source is a linked worktree, whose folder
    /// and Git's registration of it go to the Trash.
    Worktree,
}
