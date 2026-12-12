//! Copy, move, compress, extract, remote copy, Move to Trash, Empty Trash
//! and Remove Worktree jobs. The owner queues them and runs at most `RUNNING` at once, each on its
//! own thread, one item at a time, so its socket keeps answering while they
//! work. Every change an item makes is a `Step`, written to the journal before
//! and after it happens, so undo reverses a job and a crash leaves it settled
//! from the disk rather than repeated. A Move to Trash's steps are named by
//! its `Job` record instead, and an erased item has no step: nothing brings it
//! back.

mod transfers;
#[cfg(test)]
mod worktree_tests;

use super::{
    Engine, Outcome, Record, Request, Spot, Step, Submission, TrashItem, existing, inspect,
    trash_step, trashable,
};
use crate::Origin;
use crate::archives::{self, Archive, Make};
use crate::cloud;
use crate::disk::{self, FileId, Stamp};
use crate::os_ext::FileTypeExt;
use crate::remote::{Connection, Connections, Connector, RemoteError, RemotePath};
use crate::worktrees;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
#[cfg(windows)]
use uds_windows::UnixStream;

/// At most this many jobs copy at once; the rest wait their turn.
const RUNNING: usize = 2;
/// Why a second Empty Trash, new or continued, is refused.
const ALREADY_EMPTYING: &str = "The Trash is already being emptied.";
/// How many finished jobs clients are shown.
const SHOWN: usize = 50;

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

impl Kind {
    /// What an item is made as, before it's put in place.
    fn made(self) -> &'static str {
        match self {
            Kind::Copy
            | Kind::Move
            | Kind::Download
            | Kind::Upload
            | Kind::Trash
            | Kind::Erase
            | Kind::Worktree => "copy",
            Kind::Compress => "archive",
            Kind::Extract => "extraction",
        }
    }
}

/// A job as accepted: what goes where.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Spec {
    pub(super) kind: Kind,
    pub(super) into: PathBuf,
    pub(super) conflict: Conflict,
    /// For an extraction, the entries it takes, as paths inside `archive`.
    sources: Vec<PathBuf>,
    /// Which item each source was when the job was accepted, so a source
    /// replaced while the job waits is refused rather than moved. For an
    /// extraction, each is the archive's. `None` for a Move to Trash's
    /// source that wasn't there.
    #[serde(default)]
    ids: Vec<Option<FileId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<PathBuf>,
    /// The server's side of a remote copy: for a download each source, and
    /// for an upload the one folder they go into. `sources` and `into` hold
    /// their labels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) remote: Vec<RemotePath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<Confirmed>,
    /// What a compression makes.
    #[serde(default)]
    make: Make,
}

/// A worktree's removal as the person or agent confirmed it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Confirmed {
    /// Any folder of its repository.
    repo: PathBuf,
    risk: worktrees::Risk,
    with_folder: bool,
}

impl Spec {
    /// What a copy, move, compression or extraction asks for, checked now.
    fn new(request: &Request) -> Result<Self, String> {
        fn absolute<'a>(mut paths: impl Iterator<Item = &'a PathBuf>) -> Result<(), String> {
            match paths.find(|path| !path.is_absolute()) {
                Some(path) => Err(format!("{}: paths must be absolute.", path.display())),
                None => Ok(()),
            }
        }
        // Only the item, not a stamp: walking a big folder here would hold
        // the engine while the owner waits.
        let ids = |paths: &[PathBuf]| -> Result<Vec<Option<FileId>>, String> {
            if paths.is_empty() {
                return Err("Name at least one item.".into());
            }
            paths
                .iter()
                .map(|path| {
                    disk::lookup(path)
                        .map(Some)
                        .map_err(|e| format!("{}: {e}", path.display()))
                })
                .collect()
        };
        match request {
            Request::Copy {
                paths,
                into,
                conflict,
            }
            | Request::Move {
                paths,
                into,
                conflict,
            } => {
                absolute(paths.iter().chain([into]))?;
                Ok(Self {
                    kind: if matches!(request, Request::Copy { .. }) {
                        Kind::Copy
                    } else {
                        Kind::Move
                    },
                    into: into.clone(),
                    conflict: *conflict,
                    sources: paths.clone(),
                    ids: ids(paths)?,
                    archive: None,
                    remote: Vec::new(),
                    worktree: None,
                    make: Make::default(),
                })
            }
            Request::Compress { paths, make } => {
                absolute(paths.iter())?;
                let ids = ids(paths)?;
                let into = paths[0].parent().unwrap_or(&paths[0]);
                if paths.iter().any(|path| path.parent() != Some(into)) {
                    return Err(
                        "Compress items from one folder; the archive goes beside them.".into(),
                    );
                }
                Ok(Self {
                    kind: Kind::Compress,
                    into: into.to_path_buf(),
                    conflict: Conflict::KeepBoth,
                    sources: paths.clone(),
                    ids,
                    archive: None,
                    remote: Vec::new(),
                    worktree: None,
                    make: *make,
                })
            }
            Request::Extract {
                archive,
                entries,
                into,
                conflict,
            } => {
                absolute([archive, into].into_iter())?;
                let id = ids(std::slice::from_ref(archive))?[0];
                let items = Archive::open(archive)?.plan(entries, disk::free(into).ok())?;
                Ok(Self {
                    kind: Kind::Extract,
                    into: into.clone(),
                    conflict: *conflict,
                    ids: vec![id; items.len()],
                    // All of it, in a folder of its own, is the archive itself.
                    sources: items
                        .iter()
                        .map(|item| match item.as_str() {
                            "" => archive.clone(),
                            item => archive.join(item),
                        })
                        .collect(),
                    archive: Some(archive.clone()),
                    remote: Vec::new(),
                    worktree: None,
                    make: Make::default(),
                })
            }
            Request::Download {
                paths,
                into,
                conflict,
            } => {
                absolute([into].into_iter())?;
                if paths.is_empty() {
                    return Err("Name at least one item.".into());
                }
                Ok(Self {
                    kind: Kind::Download,
                    into: into.clone(),
                    conflict: *conflict,
                    sources: paths.iter().map(|path| path.to_string().into()).collect(),
                    ids: Vec::new(),
                    archive: None,
                    remote: paths.clone(),
                    worktree: None,
                    make: Make::default(),
                })
            }
            Request::Upload {
                paths,
                into,
                conflict,
            } => {
                absolute(paths.iter())?;
                Ok(Self {
                    kind: Kind::Upload,
                    into: into.to_string().into(),
                    conflict: *conflict,
                    sources: paths.clone(),
                    ids: ids(paths)?,
                    archive: None,
                    remote: vec![into.clone()],
                    worktree: None,
                    make: Make::default(),
                })
            }
            _ => unreachable!("only jobs have a spec"),
        }
    }

    /// An Empty Trash of `items`, each erased only while it's still the item
    /// counted in `trash`.
    fn erase(items: &[TrashItem], trash: &Path) -> Self {
        Self {
            kind: Kind::Erase,
            into: trash.to_path_buf(),
            conflict: Conflict::Stop,
            sources: items.iter().map(|item| item.path.clone()).collect(),
            ids: items.iter().map(|item| Some(item.id)).collect(),
            archive: None,
            remote: Vec::new(),
            worktree: None,
            make: Make::default(),
        }
    }

    /// A Move to Trash of `paths`, each found now. Refused only when none
    /// can go, so each of the others says why when its turn comes.
    fn trash(paths: &[PathBuf], trash: &Path) -> Result<Self, String> {
        let found: Vec<Result<FileId, String>> = paths
            .iter()
            .map(|path| {
                trashable(path)?;
                disk::lookup(path).map_err(|e| format!("{}: {e}", path.display()))
            })
            .collect();
        if found.iter().all(Result::is_err) {
            let refused: Vec<String> = found.into_iter().filter_map(Result::err).collect();
            return Err(refused.join("\n"));
        }
        Ok(Self {
            kind: Kind::Trash,
            into: trash.to_path_buf(),
            conflict: Conflict::Stop,
            sources: paths.to_vec(),
            ids: found.into_iter().map(Result::ok).collect(),
            archive: None,
            remote: Vec::new(),
            worktree: None,
            make: Make::default(),
        })
    }

    /// A Remove Worktree of the worktree at `path`, which goes to `trash`
    /// with Git's registration of it once Git agrees to `confirmed` again.
    fn worktree(
        repo: &Path,
        path: &Path,
        risk: &worktrees::Risk,
        with_folder: bool,
        trash: &Path,
    ) -> Result<Self, String> {
        if let Some(relative) = [repo, path].into_iter().find(|p| !p.is_absolute()) {
            return Err(format!("{}: paths must be absolute.", relative.display()));
        }
        Ok(Self {
            kind: Kind::Worktree,
            into: trash.to_path_buf(),
            conflict: Conflict::Stop,
            sources: vec![path.to_path_buf()],
            ids: Vec::new(),
            archive: None,
            remote: Vec::new(),
            worktree: Some(Confirmed {
                repo: repo.to_path_buf(),
                risk: risk.clone(),
                with_folder,
            }),
            make: Make::default(),
        })
    }

    /// The entry name an extraction's source stands for.
    fn entry<'a>(&self, source: &'a Path) -> Option<&'a str> {
        source.strip_prefix(self.archive.as_ref()?).ok()?.to_str()
    }
}

/// One item of a job, as the journal keeps it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Work {
    pub(super) source: PathBuf,
    /// The source as accepted; see `Spec::ids`.
    #[serde(default)]
    pub(super) id: Option<FileId>,
    /// Where it goes, once it starts.
    pub(super) to: Option<PathBuf>,
    /// The hidden copy made beside `to` and renamed into place once it's
    /// complete, so a partial copy never sits at `to`.
    pub(super) temp: Option<PathBuf>,
    /// Each change in the order it's made, `applied` once made. Each is
    /// written before it happens.
    pub(super) steps: Vec<Step>,
    /// In the source's files.
    pub(super) bytes: u64,
    pub(super) done: Option<Done>,
    /// A remote copy's source when it first started, as size and modification
    /// time, so continuing it refuses one that changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) seen: Option<(u64, u64)>,
    /// The name an upload's unfinished item takes on the server, written down
    /// before it's made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) left: Option<RemotePath>,
    /// The server confirmed this job made `left`, the only thing on a server a
    /// job ever removes. Until then what's there may not be the job's.
    #[serde(default)]
    pub(super) made: bool,
}

impl Work {
    /// What a stopped upload left on the server, and what becomes of it.
    pub(super) fn left_note(&self) -> Option<String> {
        let left = self.left.as_ref()?;
        Some(if self.made {
            format!(
                "An unfinished copy may be on the server at {left}; continuing the job removes it."
            )
        } else {
            format!(
                "Something may be on the server at {left}, and Monodrive can't tell whether this \
                job made it, so it left it there. Check it, and remove it if it's not wanted."
            )
        })
    }

    /// Not done, and nothing on disk changed for it.
    fn untouched(&self) -> bool {
        !matches!(self.done, Some(Done::To(_) | Done::Erased))
            && self.steps.iter().all(|step| !step.applied)
    }
}

/// A job in the owner's memory.
pub(super) struct Entry {
    pub(super) id: u64,
    origin: Origin,
    /// Shared with each item on its way, so an Empty Trash of thousands of
    /// items doesn't copy its list for every one.
    spec: Arc<Spec>,
    pub(super) work: Vec<Work>,
    cursor: usize,
    pub(super) state: State,
    /// The operation this run's changes join the history as: the job's id,
    /// then each continuation's.
    pub(super) run: u64,
    /// Which items this run works on; the rest finished in an earlier one.
    fresh: Vec<bool>,
    /// When this run was queued, in seconds since 1970.
    started: u64,
    cancel: Arc<AtomicBool>,
    /// The running item's bytes copied so far.
    copied: Arc<AtomicU64>,
    /// An extraction's archive, read once while the job runs.
    pub(super) archive: Option<Arc<Archive>>,
    /// The volume its items go to, once an item has asked.
    into_volume: Option<Option<u64>>,
}

/// An item a job thread takes, and the job's switches it watches.
struct Pending {
    index: usize,
    spec: Arc<Spec>,
    work: Work,
    cancel: Arc<AtomicBool>,
    copied: Arc<AtomicU64>,
}

impl Entry {
    pub(super) fn new(id: u64, origin: Origin, spec: Spec, started: u64) -> Self {
        let work: Vec<Work> = match (spec.kind, spec.sources.as_slice()) {
            // One archive, so one item.
            (Kind::Compress, sources) => vec![Work {
                source: match sources {
                    [one] => one.clone(),
                    _ => spec.into.clone(),
                },
                ..Work::default()
            }],
            (_, sources) => sources
                .iter()
                .enumerate()
                .map(|(i, source)| Work {
                    source: source.clone(),
                    id: spec.ids.get(i).copied().flatten(),
                    ..Work::default()
                })
                .collect(),
        };
        Self {
            id,
            origin,
            spec: Arc::new(spec),
            fresh: vec![true; work.len()],
            work,
            cursor: 0,
            state: State::Queued,
            run: id,
            started,
            cancel: Arc::default(),
            copied: Arc::default(),
            archive: None,
            into_volume: None,
        }
    }

    /// Queues the job again as run `run`, keeping what's finished: an item
    /// done, or one that stopped partway, stays as it is.
    pub(super) fn resume(&mut self, run: u64, conflict: Conflict, started: u64) {
        self.run = run;
        self.started = started;
        Arc::make_mut(&mut self.spec).conflict = conflict;
        self.state = State::Queued;
        self.cursor = 0;
        self.cancel = Arc::default();
        self.archive = None;
        self.into_volume = None;
        for (work, fresh) in self.work.iter_mut().zip(&mut self.fresh) {
            *fresh = work.untouched();
            if *fresh {
                *work = Work {
                    source: work.source.clone(),
                    id: work.id,
                    seen: work.seen,
                    left: work.left.take(),
                    made: work.made,
                    ..Work::default()
                };
            }
        }
    }

    pub(super) fn state(&self) -> State {
        self.state
    }

    /// Takes item `index` as the journal recorded it.
    pub(super) fn record(&mut self, index: usize, work: Work) {
        if let Some(slot) = self.work.get_mut(index) {
            *slot = work;
        }
    }

    /// Ends the run as `state`. When it was still going, returns what joins
    /// the undo history: its operation, title and changes.
    pub(super) fn finish(&mut self, state: State) -> Option<(u64, &'static str, Vec<Step>)> {
        let ran = self.state.active();
        self.state = state;
        self.archive = None;
        self.into_volume = None;
        ran.then(|| (self.run, self.title(), self.run_steps()))
    }

    /// Marks a queued job running and returns its id.
    fn begin(&mut self) -> u64 {
        self.state = State::Running;
        self.id
    }

    /// The items not done yet, by index, and what each is.
    fn unfinished(&self) -> Vec<(usize, PathBuf)> {
        self.work
            .iter()
            .enumerate()
            .filter(|(_, work)| work.done.is_none())
            .map(|(i, work)| (i, work.source.clone()))
            .collect()
    }

    fn weigh(&mut self, sizes: Vec<(usize, u64)>) {
        for (i, bytes) in sizes {
            self.work[i].bytes = bytes;
        }
    }

    /// The next item to work on, or how the job ended when none is left or
    /// it was cancelled.
    fn next(&mut self) -> Result<Pending, State> {
        while self
            .work
            .get(self.cursor)
            .is_some_and(|work| work.done.is_some())
        {
            self.cursor += 1;
        }
        let cancelled = self.cancel.load(Ordering::Relaxed);
        match self.work.get(self.cursor) {
            Some(work) if !cancelled => {
                self.copied.store(0, Ordering::Relaxed);
                Ok(Pending {
                    index: self.cursor,
                    spec: self.spec.clone(),
                    work: work.clone(),
                    cancel: self.cancel.clone(),
                    copied: self.copied.clone(),
                })
            }
            _ => {
                let failed = self
                    .work
                    .iter()
                    .any(|work| matches!(work.done, Some(Done::Failed(_))));
                Err(match (cancelled, failed) {
                    (true, _) => State::Cancelled,
                    (false, true) => State::Failed,
                    (false, false) => State::Completed,
                })
            }
        }
    }

    /// Refuses to continue a job still going, an Empty Trash while another
    /// empties it, and one with nothing left; else the conflict it stopped
    /// with.
    fn continuable(&self, emptying: bool) -> Result<Conflict, String> {
        let job = self.id;
        if self.state.active() {
            return Err(format!("Job {job} is still going."));
        }
        if self.erases() && emptying {
            return Err(ALREADY_EMPTYING.into());
        }
        if !self.work.iter().any(Work::untouched) {
            return Err(format!("Job {job} has nothing left to do."));
        }
        Ok(self.spec.conflict)
    }

    /// Asks the job to stop. True when it's running and stops itself after
    /// its item; otherwise nothing is on the way and it ends now.
    fn stop(&mut self) -> Result<bool, String> {
        if !self.state.active() && self.state != State::Waiting {
            return Err(format!("Job {} has already stopped.", self.id));
        }
        self.cancel.store(true, Ordering::Relaxed);
        Ok(self.state == State::Running)
    }

    /// Where each item of a job the last owner didn't finish got to, from
    /// the disk, and the job's end as interrupted.
    fn settle(&self) -> Vec<Record> {
        let mut records = Vec::new();
        let mut claimed: HashSet<PathBuf> = self
            .work
            .iter()
            .filter_map(|work| match &work.done {
                Some(Done::To(to)) => Some(to.clone()),
                _ => None,
            })
            .collect();
        for (index, work) in self.work.iter().enumerate() {
            if self.spec.kind == Kind::Trash {
                if work.done.is_none()
                    && let Some(work) = settle_trashed(work, &mut claimed)
                {
                    records.push(Record::Work {
                        op: self.id,
                        index,
                        work,
                    });
                }
                continue;
            }
            if work.done.is_some()
                || (work.to.is_none() && work.steps.is_empty() && work.left.is_none())
            {
                continue;
            }
            let mut work = work.clone();
            for step in work.steps.iter_mut().filter(|step| !step.applied) {
                let _ = step.locate();
            }
            work.steps.retain(|step| step.applied);
            // A copy found in place came from the hidden name; undoing it
            // sends it to the Trash, as when its placement was recorded.
            if let Some(temp) = &work.temp {
                for step in &mut work.steps {
                    if step.undone == Spot::Path(temp.clone()) {
                        step.undone = Spot::Trash(None);
                    }
                }
            }
            let to = work.to.clone().unwrap_or_default();
            let placed = work
                .steps
                .iter()
                .any(|step| step.done == Spot::Path(to.clone()));
            let left = work
                .steps
                .iter()
                .any(|step| step.undone == Spot::Path(work.source.clone()));
            let whole = placed && (self.spec.kind != Kind::Move || left);
            let mut why = format!(
                "Monodrive stopped partway through {}; undo reverses what it changed.",
                work.source.display()
            );
            if let Some(temp) = work.temp.as_deref() {
                why = unfinished(why, temp, self.spec.kind);
            }
            if let Some(note) = work.left_note() {
                why = format!("{why} {note}");
            }
            work.done = Some(if whole {
                Done::To(to)
            } else {
                Done::Failed(why)
            });
            records.push(Record::Work {
                op: self.id,
                index,
                work,
            });
        }
        records.push(Record::Finish {
            op: self.id,
            state: State::Interrupted,
        });
        records
    }

    /// An extraction's archive, once read.
    fn archive(&self) -> Option<Arc<Archive>> {
        self.archive.clone()
    }

    /// Keeps `archive` while the job runs, unless one is kept already, and
    /// returns the one kept.
    fn keep_archive(&mut self, archive: Arc<Archive>) -> Arc<Archive> {
        self.archive.get_or_insert(archive).clone()
    }

    /// What this run changed, for the undo history.
    pub(super) fn run_steps(&self) -> Vec<Step> {
        self.work
            .iter()
            .zip(&self.fresh)
            .filter(|(_, fresh)| **fresh)
            .flat_map(|(work, _)| &work.steps)
            .filter(|step| step.applied)
            .cloned()
            .collect()
    }

    pub(super) fn title(&self) -> &'static str {
        match self.spec.kind {
            Kind::Copy => "Copy",
            Kind::Move => "Move",
            Kind::Compress => "Compress",
            Kind::Extract => "Extract",
            Kind::Download => "Download",
            Kind::Upload => "Upload",
            Kind::Trash => "Move to Trash",
            Kind::Erase => "Empty Trash",
            Kind::Worktree => "Remove Worktree",
        }
    }

    /// Whether this is an Empty Trash, which only a person starts or
    /// continues.
    pub(super) fn erases(&self) -> bool {
        self.spec.kind == Kind::Erase
    }

    fn public(&self) -> Job {
        let finished: u64 = self
            .work
            .iter()
            .filter(|work| matches!(work.done, Some(Done::To(_))))
            .map(|work| work.bytes)
            .sum();
        let live = if self.state == State::Running {
            self.copied.load(Ordering::Relaxed)
        } else {
            0
        };
        Job {
            id: self.id,
            kind: self.spec.kind,
            title: self.title().into(),
            origin: self.origin.clone(),
            into: self.spec.into.clone(),
            state: self.state,
            tasks: self
                .work
                .iter()
                .map(|work| Task {
                    source: work.source.clone(),
                    done: work.done.clone(),
                    name: (self.spec.kind == Kind::Extract
                        && self.spec.entry(&work.source) == Some(""))
                    .then(|| {
                        archives::folder_name(&work.source)
                            .to_string_lossy()
                            .into_owned()
                    }),
                })
                .collect(),
            bytes: finished + live,
            total_bytes: self.work.iter().map(|work| work.bytes).sum(),
            started: self.started,
            run: self.run,
            undoable: !self.state.active() && !self.run_steps().is_empty(),
        }
    }
}

/// The engine as the owner's socket and its job threads share it. Disk work
/// happens without the lock; only the journal and job state need it.
pub(super) struct Shared {
    engine: Mutex<Engine>,
    /// Wakes the owner's poll loop when a job ends, so it can exit once
    /// idle.
    wake: Option<UnixStream>,
    /// Remote jobs' connections, kept only while a job uses them.
    remote: Connections,
}

impl Shared {
    #[cfg(test)]
    pub(super) fn new(engine: Engine, wake: Option<UnixStream>) -> Arc<Self> {
        Self::with_connector(engine, wake, crate::remote::ssh::connector())
    }

    pub(super) fn with_connector(
        engine: Engine,
        wake: Option<UnixStream>,
        connector: Connector,
    ) -> Arc<Self> {
        Arc::new(Self {
            remote: Connections::new(engine.places(), connector),
            engine: Mutex::new(engine),
            wake,
        })
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Engine> {
        self.engine.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection to remote source `id`, which a job's item uses.
    pub(super) fn connect(&self, id: &str) -> Result<Arc<Connection>, RemoteError> {
        self.remote.connect(id)
    }

    /// After a job thread ends: lets go of connections no job uses, and
    /// wakes the owner so it can exit once idle.
    pub(super) fn ended(&self) {
        self.remote.release_idle();
        if let Some(mut wake) = self.wake.as_ref() {
            let _ = std::io::Write::write_all(&mut wake, &[0]);
        }
    }

    /// Journals an item as it stands.
    pub(super) fn record(&self, op: u64, index: usize, work: &Work) -> Result<(), String> {
        let record = Record::Work {
            op,
            index,
            work: work.clone(),
        };
        let mut engine = self.lock();
        engine.write(&record)?;
        engine.fold(&record);
        Ok(())
    }

    /// Journals an item before it changes something at `changing`, ordered
    /// ahead of that change on the disk (see `Engine::write_before`).
    fn record_before(
        &self,
        op: u64,
        index: usize,
        work: &Work,
        changing: &Path,
    ) -> Result<(), String> {
        let record = Record::Work {
            op,
            index,
            work: work.clone(),
        };
        let mut engine = self.lock();
        engine.write_before(&record, changing)?;
        engine.fold(&record);
        Ok(())
    }

    /// Journals an item after a change without waiting for the disk, which
    /// would take longer than the change. A crash may lose it: settling
    /// finds a moved item by its identity where it was going, a trashed one
    /// in the Trash, and continuing an Empty Trash finds an erased one gone
    /// and skips it. The next record a barrier or sync takes to the disk
    /// takes it too.
    fn note(&self, op: u64, index: usize, work: &Work) -> Result<(), String> {
        let record = Record::Work {
            op,
            index,
            work: work.clone(),
        };
        // Kept in memory even if the journal can't take it, or the job
        // would come back to an item that's gone.
        let mut engine = self.lock();
        let appended = engine.append(&record);
        engine.fold(&record);
        appended
    }

    fn finish(&self, op: u64, state: State) {
        let record = Record::Finish { op, state };
        let mut engine = self.lock();
        let _ = engine.write(&record);
        engine.fold(&record);
    }
}

/// Starts queued jobs on their own threads while fewer than `RUNNING` run.
pub(super) fn start(shared: &Arc<Shared>) {
    let mut engine = shared.lock();
    while let Some(op) = engine.begin_next() {
        let shared = shared.clone();
        std::thread::spawn(move || {
            run(&shared, op);
            start(&shared);
            shared.ended();
        });
    }
}

/// Works through a job's items until it's done, stopped or cancelled.
pub(super) fn run(shared: &Shared, op: u64) {
    // The totals, for progress; reading the disk, so outside the lock.
    let Some((spec, sources)) = shared
        .lock()
        .job_mut(op)
        .map(|job| (job.spec.clone(), job.unfinished()))
    else {
        return;
    };
    let tally = |path: &Path| disk::tally(path).map_or(0, |(_, bytes)| bytes);
    let into_volume = into_volume(shared, op, &spec.into);
    let archive = match spec.kind {
        Kind::Extract => opened(shared, op, &spec).ok(),
        _ => None,
    };
    let sizes: Vec<(usize, u64)> = sources
        .into_iter()
        .map(|(i, source)| {
            let bytes = match spec.kind {
                // A move on one volume is a rename, with no bytes to count.
                Kind::Move if disk::volume(&source).ok() == into_volume => 0,
                Kind::Copy | Kind::Move | Kind::Upload => tally(&source),
                // Only the server can say, so the item asks when it starts.
                // Weighing what goes to or leaves the Trash would walk every
                // file in it, and moving it is one rename.
                Kind::Download | Kind::Trash | Kind::Erase | Kind::Worktree => 0,
                Kind::Compress => spec.sources.iter().map(|source| tally(source)).sum(),
                Kind::Extract => archive
                    .as_ref()
                    .zip(spec.entry(&source))
                    .map_or(0, |(archive, entry)| archive.bytes(entry)),
            };
            (i, bytes)
        })
        .collect();
    if let Some(job) = shared.lock().job_mut(op) {
        job.weigh(sizes);
    }
    while next(shared, op) {}
}

/// Runs the job's next item. False once the job has ended.
pub(super) fn next(shared: &Shared, op: u64) -> bool {
    let next = shared.lock().job_mut(op).map(|job| job.next());
    let Pending {
        index,
        spec,
        work,
        cancel,
        copied,
    } = match next {
        None => return false,
        Some(Ok(pending)) => pending,
        Some(Err(state)) => {
            shared.finish(op, state);
            return false;
        }
    };
    let mut item = Item {
        shared,
        op,
        index,
        spec: &spec,
        work,
    };
    let done = item.transfer(&cancel, &copied);
    let stop = match &done {
        Next::Done(_) => None,
        Next::Stop(_) => Some(State::Waiting),
        Next::Interrupt(_) => Some(State::Interrupted),
    };
    item.work.done = Some(match done {
        Next::Done(done) => done,
        Next::Stop(why) | Next::Interrupt(why) => Done::Failed(why),
    });
    let _ = match spec.kind {
        Kind::Download | Kind::Upload => shared.record(op, index, &item.work),
        _ => shared.note(op, index, &item.work),
    };
    if let Some(state) = stop {
        shared.finish(op, state);
        return false;
    }
    true
}

pub(super) enum Next {
    Done(Done),
    /// A conflict under `Conflict::Stop`.
    Stop(String),
    /// The connection to a remote source went, or couldn't be made. The items
    /// not done wait for the job to be continued.
    Interrupt(String),
}

/// One item on its way.
pub(super) struct Item<'a> {
    pub(super) shared: &'a Shared,
    pub(super) op: u64,
    pub(super) index: usize,
    pub(super) spec: &'a Spec,
    pub(super) work: Work,
}

/// The volume a job's items go to, which its folder may link to, found once
/// while the job runs.
fn into_volume(shared: &Shared, op: u64, into: &Path) -> Option<u64> {
    if let Some(known) = shared.lock().job_mut(op).and_then(|job| job.into_volume) {
        return known;
    }
    let found = crate::paths::canonical(into)
        .and_then(|into| disk::volume(&into))
        .ok();
    if let Some(job) = shared.lock().job_mut(op) {
        job.into_volume = Some(found);
    }
    found
}

/// An extraction's archive, read once and kept while the job runs.
fn opened(shared: &Shared, op: u64, spec: &Spec) -> Result<Arc<Archive>, String> {
    if let Some(open) = shared.lock().job_mut(op).and_then(|job| job.archive()) {
        return Ok(open);
    }
    let open = Arc::new(Archive::open(
        spec.archive.as_deref().unwrap_or(Path::new("")),
    )?);
    Ok(match shared.lock().job_mut(op) {
        Some(job) => job.keep_archive(open),
        None => open,
    })
}

/// The item at `path` and every folder holding it, by identity, so neither
/// a link to one nor its name in another case hides it. A link counts with
/// what it leads to, the folders holding that included. `None` when they
/// can't be found.
fn holders(path: &Path) -> Option<Vec<FileId>> {
    let folder = crate::paths::canonical(path.parent()?).ok()?;
    let mut held = vec![disk::id(path)?];
    held.extend(folder.ancestors().filter_map(disk::id));
    if let Ok(resolved) = crate::paths::canonical(path) {
        held.extend(resolved.ancestors().filter_map(disk::id));
    }
    Some(held)
}

/// "{path}: a different item...", for a source replaced since the job was
/// queued.
pub(super) fn replaced(path: &Path) -> String {
    format!(
        "{}: a different item is there now than when the job was queued, so it was left alone.",
        path.display()
    )
}

impl Item<'_> {
    fn transfer(&mut self, cancel: &AtomicBool, copied: &AtomicU64) -> Next {
        match self.spec.kind {
            Kind::Copy | Kind::Move => self.copy_or_move(cancel, copied),
            Kind::Compress => self.compress(cancel, copied),
            Kind::Extract => self.extract(cancel, copied),
            Kind::Download => self.download(cancel, copied),
            Kind::Upload => self.upload(cancel, copied),
            Kind::Trash => self.trash(),
            Kind::Erase => self.erase(),
            Kind::Worktree => self.remove_worktree(cancel),
        }
    }

    /// Asks Git again whether the worktree can go and what that risks, then
    /// moves its folder to the Trash and, only once that has gone, Git's
    /// registration of it. Nothing moves when the risk differs from what
    /// was confirmed. Cancel is heard until the folder moves.
    fn remove_worktree(&mut self, cancel: &AtomicBool) -> Next {
        let source = self.work.source.clone();
        let Some(confirmed) = self.spec.worktree.as_ref() else {
            return Next::Done(Done::Failed(format!(
                "{}: no removal was confirmed.",
                source.display()
            )));
        };
        let items = match worktree_items(&source, confirmed) {
            Ok(items) => items,
            Err(why) => return Next::Done(Done::Failed(why)),
        };
        let mut landed = None;
        for WorktreeStep {
            mut step,
            monitored,
        } in items
        {
            let first = landed.is_none();
            let moved = self.journaled(&mut step, |step| {
                let from = worktree_ready(step, monitored.as_ref())?;
                if first && cancel.load(Ordering::Relaxed) {
                    return Err(format!(
                        "{}: left as it was, since the job was cancelled.",
                        source.display()
                    ));
                }
                step.place(&from, true)
            });
            match moved {
                Ok(to) => {
                    landed.get_or_insert(to);
                }
                Err(why) if landed.is_some() => {
                    return Next::Done(Done::Failed(format!(
                        "{why} Its folder went to the Trash; undo puts it back."
                    )));
                }
                Err(why) => return Next::Done(Done::Failed(why)),
            }
        }
        Next::Done(Done::To(landed.unwrap_or(source)))
    }

    /// Moves the item to its volume's Trash, only while it's the item the
    /// job found when it was accepted. The `Job` record already names it, so
    /// nothing is journaled first: after a crash the item is looked for by
    /// identity where it was and in the Trash.
    fn trash(&mut self) -> Next {
        let source = self.work.source.clone();
        let found = trashable(&source).and_then(|()| existing(&source));
        let (id, stamp) = match found {
            Ok(found) => found,
            Err(why) => return Next::Done(Done::Failed(why)),
        };
        if self.work.id != Some(id) {
            return Next::Done(Done::Failed(replaced(&source)));
        }
        let mut step = trashing(&source, id, stamp);
        Next::Done(match step.place(&source, true) {
            Ok(landed) => {
                self.work.steps.push(step);
                Done::To(landed)
            }
            Err(why) => Done::Failed(why),
        })
    }

    /// Erases the item for good, once it's claimed under a hidden name, so
    /// nothing that arrives under its own name meanwhile is erased for it.
    /// One that can't be erased goes back under its name.
    fn erase(&self) -> Next {
        let path = self.work.source.clone();
        let Some(id) = self.work.id else {
            return Next::Done(Done::Failed(replaced(&path)));
        };
        let item = TrashItem { path, id };
        let claimed = self.shared.lock().claim(&item, self.op, self.index);
        Next::Done(match claimed {
            Err(kept) => kept,
            Ok(hidden) => match super::erase(&hidden) {
                Ok(()) => {
                    #[cfg(not(target_os = "macos"))]
                    disk::forget_trashed(&item.path);
                    Done::Erased
                }
                // Back under its name, the reason names it there. If the name
                // was taken meanwhile, it names the hidden one it's still at.
                Err(why) => match disk::rename_new(&hidden, &item.path) {
                    Ok(()) => {
                        let (hidden, named) = (hidden.display(), item.path.display());
                        Done::Failed(why.replace(&hidden.to_string(), &named.to_string()))
                    }
                    Err(_) => Done::Failed(why),
                },
            },
        })
    }

    fn copy_or_move(&mut self, cancel: &AtomicBool, copied: &AtomicU64) -> Next {
        let source = self.work.source.clone();
        let fail = |why: String| Next::Done(Done::Failed(why));
        let disk::Inspection {
            found: (id, stamp),
            tally,
        } = match inspect(&source) {
            Ok(found) => found,
            Err(e) => return fail(e),
        };
        if self.work.id.is_some_and(|accepted| accepted != id) {
            return fail(replaced(&source));
        }
        let into = self.spec.into.as_path();
        if !into.is_dir() {
            return fail(format!("{}: not a folder.", into.display()));
        }
        let Some(name) = source.file_name() else {
            return fail(format!("{}: has no name to copy.", source.display()));
        };
        if source.is_dir()
            && let (Ok(inside), Ok(folder)) = (
                crate::paths::canonical(into),
                crate::paths::canonical(&source),
            )
            && inside.starts_with(&folder)
        {
            return fail(format!(
                "{}: can't go into itself or a folder inside it.",
                source.display()
            ));
        }
        let to = into.join(name);
        if self.spec.kind == Kind::Move && to == source {
            return fail(format!(
                "{}: already in {}.",
                source.display(),
                into.display()
            ));
        }
        let (to, replacing) = match self.claim(to, &source, Some(&source)) {
            Ok(claimed) => claimed,
            Err(next) => return next,
        };
        self.work.to = Some(to.clone());
        // The destination folder may be a link to another volume.
        let same_volume = self.spec.kind == Kind::Move
            && disk::volume(&source).ok() == into_volume(self.shared, self.op, into);
        let result = if same_volume {
            self.move_here(id, stamp, &to, replacing)
        } else {
            if let Some((_, bytes)) = tally {
                self.work.bytes = bytes;
            }
            self.copy_here(id, stamp, &to, replacing, cancel, copied)
        };
        Next::Done(match result {
            Ok(()) => Done::To(to),
            Err(why) => Done::Failed(why),
        })
    }

    /// Where an item meant for `to` goes under the job's conflict choice,
    /// and what it replaces. It comes from `source`, read from the item at
    /// `read`, which is never replaced, nor any folder holding it. A remote
    /// source has none here.
    pub(super) fn claim(
        &self,
        to: PathBuf,
        source: &Path,
        read: Option<&Path>,
    ) -> Result<(PathBuf, Option<Step>), Next> {
        if self.spec.conflict != Conflict::Replace && disk::id(&to).is_none() {
            return Ok((to, None));
        }
        match self.spec.conflict {
            Conflict::Skip => Err(Next::Done(Done::Skipped(format!(
                "{} already exists, so {} was skipped.",
                to.display(),
                source.display()
            )))),
            Conflict::Stop => Err(Next::Stop(format!(
                "{} already exists. Continue the job with keep_both, replace or skip.",
                to.display()
            ))),
            Conflict::KeepBoth => {
                let Some(free) = disk::numbered(&to) else {
                    return Err(Next::Done(Done::Failed(format!(
                        "{}: no free name for it.",
                        to.display()
                    ))));
                };
                Ok((free, None))
            }
            Conflict::Replace => {
                let Ok((there, stamp)) = disk::stamp(&to) else {
                    return Ok((to, None));
                };
                if read.is_some_and(|read| holders(read).is_none_or(|held| held.contains(&there))) {
                    return Err(Next::Done(Done::Failed(format!(
                        "{}: can't be replaced by {}, which it is or holds.",
                        to.display(),
                        source.display()
                    ))));
                }
                let replacing = trashing(&to, there, stamp);
                Ok((to, Some(replacing)))
            }
        }
    }

    /// Compresses the job's items into a new archive beside them, named as
    /// Finder does and never replacing anything.
    fn compress(&mut self, cancel: &AtomicBool, copied: &AtomicU64) -> Next {
        let fail = |why: String| Next::Done(Done::Failed(why));
        let spec = self.spec;
        for (source, accepted) in spec.sources.iter().zip(&spec.ids) {
            match disk::lookup(source) {
                Ok(id) if Some(id) == *accepted => {}
                Ok(_) => return fail(replaced(source)),
                Err(e) => return fail(format!("{}: {e}", source.display())),
            }
        }
        if !spec.into.is_dir() {
            return fail(format!("{}: not a folder.", spec.into.display()));
        }
        if let Err(why) = spec
            .sources
            .iter()
            .try_for_each(|source| cloud::refuse_placeholders(source))
        {
            return fail(why);
        }
        let stem = match spec.sources.as_slice() {
            [one] => one.file_name().unwrap_or_default().to_string_lossy(),
            _ => "Archive".into(),
        };
        let extension = spec.make.extension();
        // Numbered before the whole extension, so "Archive 2.tar.zst" is
        // still named as an archive.
        let Some(to) = std::iter::once(format!("{stem}.{extension}"))
            .chain((2..10_000).map(|n| format!("{stem} {n}.{extension}")))
            .map(|name| spec.into.join(name))
            .find(|to| disk::id(to).is_none())
        else {
            return fail(format!(
                "{}: no free name for the archive.",
                spec.into.display()
            ));
        };
        self.work.to = Some(to.clone());
        self.work.bytes = spec
            .sources
            .iter()
            .map(|source| disk::tally(source).map_or(0, |(_, bytes)| bytes))
            .sum();
        let made = self.make_here(&to, None, cancel, |temp| {
            archives::create(spec.make, &spec.sources, temp, cancel, copied)
        });
        Next::Done(match made {
            Ok(()) => Done::To(to),
            Err(why) => Done::Failed(why),
        })
    }

    /// Extracts one entry, or folder of them, into the job's folder.
    fn extract(&mut self, cancel: &AtomicBool, copied: &AtomicU64) -> Next {
        let fail = |why: String| Next::Done(Done::Failed(why));
        let spec = self.spec;
        let path = spec.archive.as_deref().unwrap_or(Path::new(""));
        let id = match disk::lookup(path) {
            Ok(id) => id,
            Err(e) => return fail(format!("{}: {e}", path.display())),
        };
        if self.work.id.is_some_and(|accepted| accepted != id) {
            return fail(replaced(path));
        }
        if let Err(why) = cloud::refuse_placeholders(path) {
            return fail(why);
        }
        if !spec.into.is_dir() {
            return fail(format!("{}: not a folder.", spec.into.display()));
        }
        let archive = match opened(self.shared, self.op, spec) {
            Ok(archive) => archive,
            Err(e) => return fail(e),
        };
        let source = self.work.source.clone();
        let name = match spec.entry(&source) {
            Some("") => Some(archives::folder_name(path)),
            _ => source.file_name().map(ToOwned::to_owned),
        };
        let (Some(entry), Some(name)) = (spec.entry(&source), name) else {
            return fail(format!(
                "{}: isn't in {}.",
                source.display(),
                path.display()
            ));
        };
        let (to, replacing) = match self.claim(spec.into.join(name), &source, Some(path)) {
            Ok(claimed) => claimed,
            Err(next) => return next,
        };
        self.work.to = Some(to.clone());
        self.work.bytes = archive.bytes(entry);
        let free = disk::free(&spec.into).unwrap_or(u64::MAX);
        if self.work.bytes > free {
            return fail(format!(
                "{}: needs {} bytes once extracted, more than the {free} free in {}.",
                source.display(),
                self.work.bytes,
                spec.into.display()
            ));
        }
        let made = self.make_here(&to, replacing, cancel, |temp| {
            archive
                .extract(entry, temp, disk::ignores_case(&spec.into), cancel, copied)
                .map_err(|why| format!("{}: {why}", path.display()))
        });
        Next::Done(match made {
            Ok(()) => Done::To(to),
            Err(why) => Done::Failed(why),
        })
    }

    /// A rename on one volume, which never replaces.
    fn move_here(
        &mut self,
        id: FileId,
        stamp: Stamp,
        to: &Path,
        replacing: Option<Step>,
    ) -> Result<(), String> {
        let source = self.work.source.clone();
        if let Some(old) = replacing {
            self.apply(old)
                .map_err(|e| format!("{e} So {} wasn't replaced.", to.display()))?;
        }
        self.apply(Step {
            id,
            undone: Spot::Path(source),
            done: Spot::Path(to.to_path_buf()),
            applied: false,
            stamp,
            keep: None,
        })
        .map_err(|e| self.with_replaced(e))
        .map(|_| ())
    }

    /// Copies to a hidden name beside `to`, checks the copy is whole, then
    /// puts it in place. A move then sends the source to the Trash.
    fn copy_here(
        &mut self,
        id: FileId,
        stamp: Stamp,
        to: &Path,
        replacing: Option<Step>,
        cancel: &AtomicBool,
        copied: &AtomicU64,
    ) -> Result<(), String> {
        let source = self.work.source.clone();
        cloud::refuse_placeholders(&source)?;
        let meter = disk::Meter { copied, cancel };
        self.make_here(to, replacing, cancel, |temp| {
            disk::copy(&source, temp, Some(&meter))
                .map_err(|e| format!("{}: {e}", source.display()))?;
            // On NTFS the first listing of a new copy can show stale folder
            // times. Count it here and let make_here stamp it afterwards.
            let whole = disk::tally(temp).is_ok_and(|tally| {
                disk::inspect(&source)
                    .is_ok_and(|now| now.found == (id, stamp) && now.tally == Some(tally))
            });
            if whole {
                Ok(())
            } else {
                Err(format!("{} changed during the copy.", source.display()))
            }
        })?;
        if self.spec.kind == Kind::Move {
            self.apply(Step {
                id,
                undone: Spot::Path(source.clone()),
                done: Spot::Trash(None),
                applied: false,
                stamp,
                keep: None,
            })
            .map_err(|e| {
                format!(
                    "Copied to {}, but {} was left where it was: {e}",
                    to.display(),
                    source.display()
                )
            })?;
        }
        Ok(())
    }

    /// Makes the item at a hidden name beside `to` with `make`, then puts
    /// it in place, sending what it replaces to the Trash first, so nothing
    /// partial ever sits at `to`.
    pub(super) fn make_here(
        &mut self,
        to: &Path,
        replacing: Option<Step>,
        cancel: &AtomicBool,
        make: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), String> {
        let temp = self
            .spec
            .into
            .join(format!(".monodrive-{}-{}", self.op, self.index));
        if disk::id(&temp).is_some() {
            return Err(format!("{}: already exists.", temp.display()));
        }
        self.work.temp = Some(temp.clone());
        self.shared
            .record_before(self.op, self.index, &self.work, &self.spec.into)?;
        let made = match make(&temp) {
            Err(_) if cancel.load(Ordering::Relaxed) => Err(format!(
                "{}: cancelled partway.",
                self.work.source.display()
            )),
            made => made.and_then(|()| disk::stamp(&temp).map_err(|e| e.to_string())),
        };
        let (made, made_stamp) = match made {
            Ok(made) => made,
            Err(why) => return Err(self.without_temp(why)),
        };
        if let Some(old) = replacing
            && let Err(e) = self.apply(old)
        {
            return Err(self.without_temp(format!("{e} So {} wasn't replaced.", to.display())));
        }
        let mut placed = Step {
            id: made,
            undone: Spot::Path(temp),
            done: Spot::Path(to.to_path_buf()),
            applied: false,
            stamp: made_stamp,
            keep: None,
        };
        // Undoing it sends it to the Trash, not back to its hidden name.
        if let Err(e) = self.apply_then(&mut placed, |step| step.undone = Spot::Trash(None)) {
            let e = self.with_replaced(e);
            return Err(self.without_temp(e));
        }
        Ok(())
    }

    /// Journals `step`, makes the change, and journals it made. A step that
    /// fails is dropped, since nothing changed.
    fn apply(&mut self, mut step: Step) -> Result<PathBuf, String> {
        self.apply_then(&mut step, |_| {})
    }

    fn apply_then(
        &mut self,
        step: &mut Step,
        after: impl FnOnce(&mut Step),
    ) -> Result<PathBuf, String> {
        self.journaled(step, |step| {
            let moved = step.shift(true);
            if moved.is_ok() {
                after(step);
            }
            moved
        })
    }

    /// Makes `step`'s change with `shift`, journaled before and after.
    fn journaled(
        &mut self,
        step: &mut Step,
        shift: impl FnOnce(&mut Step) -> Result<PathBuf, String>,
    ) -> Result<PathBuf, String> {
        self.work.steps.push(step.clone());
        let changing = step.here().unwrap_or(&self.spec.into).to_path_buf();
        self.shared
            .record_before(self.op, self.index, &self.work, &changing)?;
        let moved = shift(step);
        match &moved {
            Ok(_) => {
                if let Some(last) = self.work.steps.last_mut() {
                    *last = step.clone();
                }
            }
            Err(_) => {
                self.work.steps.pop();
            }
        }
        self.shared.note(self.op, self.index, &self.work)?;
        moved
    }

    /// `why`, saying where the item a failed replace sent to the Trash is.
    fn with_replaced(&self, why: String) -> String {
        match self.work.steps.first() {
            Some(old) if old.applied => format!(
                "{why} What it was replacing is in the Trash at {}.",
                old.here().unwrap_or(Path::new("?")).display()
            ),
            _ => why,
        }
    }

    /// `why`, after sending this item's unfinished hidden copy to the Trash.
    fn without_temp(&self, why: String) -> String {
        match self.work.temp.as_deref() {
            Some(temp) => unfinished(why, temp, self.spec.kind),
            None => why,
        }
    }
}

struct WorktreeStep {
    step: Step,
    monitored: Option<RegistrationFiles>,
}

type RegistrationFiles = HashMap<OsString, (FileId, Stamp)>;
const FSMONITOR: &str = "fsmonitor--daemon.ipc";

fn registration_files(path: &Path) -> std::io::Result<RegistrationFiles> {
    let mut files = HashMap::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name() != FSMONITOR {
            files.insert(entry.file_name(), disk::stamp(&entry.path())?);
        }
    }
    Ok(files)
}

// Git's fsmonitor can unlink its socket as soon as the checkout moves.
fn worktree_ready(
    step: &mut Step,
    monitored: Option<&RegistrationFiles>,
) -> Result<PathBuf, String> {
    let why = match step.ready(true, &[]) {
        Ok(path) => return Ok(path),
        Err(why) => why,
    };
    if let Some(files) = monitored
        && let Some(path) = step.here()
        && let Ok((id, stamp)) = disk::stamp(path)
        && id == step.id
        && std::fs::symlink_metadata(path.join(FSMONITOR))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && registration_files(path).as_ref().ok() == Some(files)
    {
        step.stamp = stamp;
        return step.ready(true, &[]);
    }
    Err(why)
}

/// A worktree's folder, then Git's registration of it, each to go to the
/// Trash, if Git still allows it and nothing more is at risk than was
/// confirmed. Runs git.
fn worktree_items(path: &Path, confirmed: &Confirmed) -> Result<Vec<WorktreeStep>, String> {
    let removal = worktrees::removal(&worktrees::Git::find()?, &confirmed.repo, path)?;
    if removal.risk != confirmed.risk || removal.folder.is_some() != confirmed.with_folder {
        return Err(format!(
            "{} changed since its removal was confirmed, so nothing moved. Look again before removing it.",
            path.display()
        ));
    }
    let admin = removal.registration;
    let step = trash_step(&admin)?;
    let monitored = std::fs::symlink_metadata(admin.join(FSMONITOR))
        .is_ok_and(|m| m.file_type().is_socket())
        .then(|| registration_files(&admin))
        .transpose()
        .map_err(|e| format!("{}: {e}", admin.display()))?;
    if monitored.is_some() {
        step.ready(true, &[])?;
    }
    let mut items = Vec::new();
    if let Some(folder) = removal.folder {
        items.push(WorktreeStep {
            step: trash_step(&folder)?,
            monitored: None,
        });
    }
    items.push(WorktreeStep { step, monitored });
    Ok(items)
}

/// The step that moves the item `id` at `source` to the Trash.
fn trashing(source: &Path, id: FileId, stamp: Stamp) -> Step {
    Step {
        id,
        undone: Spot::Path(source.to_path_buf()),
        done: Spot::Trash(None),
        applied: false,
        stamp,
        keep: None,
    }
}

/// A Move to Trash item a crash may have cut short before its record
/// reached the disk: in the Trash, found by its identity, or nowhere Monodrive
/// can find. `None` while it's still where it was, so continuing the job
/// moves it. An entry in `claimed`, which another of the job's items took,
/// isn't this one's, as when a path is named twice or two hard links went.
fn settle_trashed(work: &Work, claimed: &mut HashSet<PathBuf>) -> Option<Work> {
    let id = work.id?;
    if disk::id(&work.source) == Some(id) {
        return None;
    }
    let found = disk::find_in_trash(id, &work.source, |there| claimed.contains(there))
        .inspect(|there| {
            claimed.insert(there.clone());
        })
        .and_then(|there| Some((disk::stamp(&there).ok()?.1, there)));
    let mut work = work.clone();
    work.done = Some(match found {
        Some((stamp, there)) => {
            work.steps = vec![Step {
                done: Spot::Trash(Some(there.clone())),
                applied: true,
                ..trashing(&work.source, id, stamp)
            }];
            Done::To(there)
        }
        None => Done::Failed(format!(
            "{}: Monodrive stopped partway and can't find where this went.",
            work.source.display()
        )),
    });
    Some(work)
}

/// `why`, after sending the unfinished item at `temp`, if it's there, to the
/// Trash.
fn unfinished(why: String, temp: &Path, kind: Kind) -> String {
    if disk::id(temp).is_none() {
        return why;
    }
    let made = kind.made();
    match disk::trash(temp) {
        Ok(landed) => format!(
            "{why} The unfinished {made} went to the Trash at {}.",
            landed.display()
        ),
        Err(e) => format!("{why} The unfinished {made} is still at {e}"),
    }
}

pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

impl Engine {
    /// Accepts a copy, move, compression or extraction as a queued job, or
    /// queues a stopped one again.
    pub(super) fn queue(&mut self, submission: Submission) -> Result<Outcome, String> {
        let op = self.next;
        let emptying = self.emptying();
        let record = match &submission.request {
            Request::Retry { job, conflict } => {
                let stopped_with = self
                    .job_mut(*job)
                    .ok_or_else(|| format!("No job {job}."))?
                    .continuable(emptying)?;
                Record::Continue {
                    op,
                    submission: submission.clone(),
                    job: *job,
                    conflict: conflict.unwrap_or(stopped_with),
                    at: now(),
                }
            }
            request => Record::Job {
                op,
                submission: submission.clone(),
                spec: match request {
                    Request::EmptyTrash { items } => self.erase_spec(items)?,
                    Request::Trash { paths } => Spec::trash(paths, &self.paths.trash)?,
                    Request::RemoveWorktree {
                        repo,
                        path,
                        confirmed,
                        with_folder,
                    } => Spec::worktree(repo, path, confirmed, *with_folder, &self.paths.trash)?,
                    request => Spec::new(request)?,
                },
                at: now(),
            },
        };
        self.write(&record)?;
        self.fold(&record);
        Ok(self.finished[&submission.id].1.clone())
    }

    /// An Empty Trash as a job. Refused while another empties the Trash, and
    /// when nothing it names can be erased.
    fn erase_spec(&self, items: &[TrashItem]) -> Result<Spec, String> {
        if self.emptying() {
            return Err(ALREADY_EMPTYING.into());
        }
        if items.is_empty() {
            return Err("The Trash is empty.".into());
        }
        // The job checks each item again; this only needs one it could take.
        let mut kept = Vec::new();
        for item in items {
            match self.erasable(item) {
                Ok(()) => return Ok(Spec::erase(items, &self.paths.trash)),
                Err(Done::Skipped(why) | Done::Failed(why)) => kept.push(why),
                Err(_) => {}
            }
        }
        kept.dedup();
        Err(kept.join("\n"))
    }

    /// Marks the oldest queued job running and returns it, while fewer than
    /// `RUNNING` run.
    fn begin_next(&mut self) -> Option<u64> {
        let running = self
            .jobs
            .iter()
            .filter(|job| job.state() == State::Running)
            .count();
        if running >= RUNNING {
            return None;
        }
        self.jobs
            .iter_mut()
            .find(|job| job.state() == State::Queued)
            .map(Entry::begin)
    }

    /// Whether an Empty Trash is queued or running.
    fn emptying(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| job.erases() && job.state().active())
    }

    pub(super) fn cancel(&mut self, job: u64) -> Result<Outcome, String> {
        let running = self
            .job_mut(job)
            .ok_or_else(|| format!("No job {job}."))?
            .stop()?;
        // A running job stops itself after its item; one queued or waiting
        // at a conflict has nothing on the way.
        if !running {
            let record = Record::Finish {
                op: job,
                state: State::Cancelled,
            };
            self.write(&record)?;
            self.fold(&record);
        }
        Ok(Outcome {
            op: job,
            title: "Cancel".into(),
            items: Vec::new(),
            interrupted: false,
            job: false,
        })
    }

    /// The newest jobs first: every one still going, and the last finished.
    pub(super) fn jobs(&self) -> Vec<Job> {
        let mut shown = 0;
        self.jobs
            .iter()
            .rev()
            .filter(|job| {
                let active = job.state().active();
                shown += usize::from(!active);
                active || shown <= SHOWN
            })
            .map(Entry::public)
            .collect()
    }

    /// Jobs still going.
    pub(super) fn busy(&self) -> bool {
        self.jobs.iter().any(|job| job.state().active())
    }

    /// For each job the last owner didn't finish, where each of its items
    /// got to, from the disk. Nothing is repeated, and an unfinished hidden
    /// copy, archive or extraction goes to the Trash.
    pub(super) fn settle_jobs(&self) -> Vec<Record> {
        self.jobs
            .iter()
            .filter(|job| job.state().active())
            .flat_map(Entry::settle)
            .collect()
    }
}
