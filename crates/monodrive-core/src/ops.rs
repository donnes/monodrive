//! File operations: move to Trash, put back, rename, batch rename, new
//! folder and file, duplicate, copy, move, compress and extract jobs, undo
//! and redo. One owner
//! process runs them for the window and every `monodrive mcp` server, so
//! they share one journal, one list of jobs and one undo history.
//! docs/operations.md records why.

mod eject;
mod jobs;
pub mod organize;
mod owner;
pub mod rename;

pub use jobs::{Conflict, Done, Job, Kind as JobKind, State, Task, Transfer};
pub use owner::{Client, Owner, run_owner};

use crate::Origin;
use crate::disk::{self, FileId, Stamp};
use crate::places;
use crate::remote::RemotePath;
use crate::worktrees;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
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
        let home = PathBuf::from(std::env::var_os("HOME")?);
        Some(Self {
            state: support.join("ops"),
            settings: support.join("settings.json"),
            trash: home.join(".Trash"),
        })
    }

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
    /// Compresses the items, all in one folder, into a new ZIP archive
    /// beside them, as a job: "name.zip" for one item, "Archive.zip" for
    /// more, numbered as Finder does when the name is taken.
    Compress {
        paths: Vec<PathBuf>,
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
    /// keeps for it, as one operation, so one undo brings the worktree back.
    /// The branch stays. Refused unless `worktrees::removal` still allows it
    /// and finds exactly the risk the person confirmed, and the folder going
    /// too or not, as they were told.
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

/// An item in the Trash as Empty Trash counted it. Only that same item is
/// erased, never another put there under its name since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashItem {
    pub path: PathBuf,
    pub id: FileId,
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
        let (id, stamp) = existing(path)?;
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

/// Where an item is while its operation is done or undone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Spot {
    Path(PathBuf),
    /// In the Trash, where macOS put it; `None` until it first goes there.
    /// What an operation created waits in the Trash while it's undone.
    Trash(Option<PathBuf>),
}

/// One item an operation moved, and the two places it can be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Step {
    id: FileId,
    undone: Spot,
    done: Spot,
    /// At `done` rather than `undone`.
    applied: bool,
    /// How the item was when Monodrive last moved or made it, so neither
    /// undo nor redo moves it once it's been edited since.
    stamp: Stamp,
    /// A duplicate's copies kept beside it: it goes to the Trash, first or
    /// on redo, only while one of them is still there to read. `None` for
    /// every other item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep: Option<Vec<Seen>>,
}

impl Step {
    fn spot(&self, done: bool) -> &Spot {
        if done { &self.done } else { &self.undone }
    }

    fn spot_mut(&mut self, done: bool) -> &mut Spot {
        if done {
            &mut self.done
        } else {
            &mut self.undone
        }
    }

    /// The item's path now, if it's known.
    fn here(&self) -> Option<&Path> {
        match self.spot(self.applied) {
            Spot::Path(path) | Spot::Trash(Some(path)) => Some(path),
            Spot::Trash(None) => None,
        }
    }

    /// Checks that the item can move to its `done` (or `undone`) spot: it's
    /// still where and what it was, and nothing is in its way.
    /// Something in the way is fine if it's one of `leaving`, which move
    /// first.
    fn ready(&self, done: bool, leaving: &[FileId]) -> Result<PathBuf, String> {
        let here = self
            .here()
            .ok_or("Monodrive doesn't know where this item is.")?;
        if disk::id(here) != Some(self.id) {
            return Err(format!(
                "{} is no longer the item Monodrive moved: it was moved, replaced or deleted since.",
                here.display()
            ));
        }
        if disk::stamp(here).map(|(_, now)| now).ok() != Some(self.stamp) {
            return Err(format!(
                "{} changed since Monodrive last moved or made it.",
                here.display()
            ));
        }
        if let Spot::Path(to) = self.spot(done)
            && disk::id(to).is_some_and(|there| {
                !leaving.contains(&there) && (there != self.id || !disk::respelled(here, to))
            })
        {
            return Err(format!("{} already exists.", to.display()));
        }
        if done
            && let Some(keep) = &self.keep
            && !keep.iter().any(readable)
        {
            return Err(format!(
                "{}: stays, since no copy kept beside it still opens as the scan found it. Scan again.",
                here.display()
            ));
        }
        Ok(here.to_path_buf())
    }

    /// Moves the item to its `done` (or `undone`) spot, checking first.
    fn shift(&mut self, done: bool) -> Result<PathBuf, String> {
        let from = self.ready(done, &[])?;
        self.place(&from, done)
    }

    /// Moves the item from `from` to its `done` (or `undone`) spot, unchecked.
    fn place(&mut self, from: &Path, done: bool) -> Result<PathBuf, String> {
        // A folder's own share of its stamp is swapped after the move rather
        // than walking what it holds again; anything else takes one lstat
        // either way.
        let before = self
            .stamp
            .holds_items()
            .then(|| std::fs::symlink_metadata(from).ok())
            .flatten();
        let to = match self.spot(done) {
            Spot::Path(to) => {
                disk::rename_new(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
                to.clone()
            }
            Spot::Trash(_) => {
                let landed = disk::trash(from)?;
                *self.spot_mut(done) = Spot::Trash(Some(landed.clone()));
                landed
            }
        };
        self.applied = done;
        let now = before.and_then(|before| Some((before, std::fs::symlink_metadata(&to).ok()?)));
        match now {
            Some((before, now)) => self.stamp = self.stamp.moved(&before, &now),
            None => self.restamp(&to),
        }
        Ok(to)
    }

    /// After a crash: finds where the item ended up, without moving it.
    fn locate(&mut self) -> Result<PathBuf, String> {
        if let Some(here) = self.here()
            && disk::id(here) == Some(self.id)
        {
            return Err(format!(
                "{}: Monodrive stopped before this changed.",
                here.display()
            ));
        }
        let original = match (&self.undone, &self.done) {
            (Spot::Path(path), _) | (_, Spot::Path(path)) => path.clone(),
            _ => PathBuf::new(),
        };
        let there = match self.spot(!self.applied) {
            Spot::Path(path) => Some(path.clone()).filter(|path| disk::id(path) == Some(self.id)),
            Spot::Trash(Some(path)) if disk::id(path) == Some(self.id) => Some(path.clone()),
            Spot::Trash(_) => disk::find_in_trash(self.id, &original, |_| false),
        };
        let there = there.ok_or_else(|| {
            format!(
                "{}: Monodrive stopped partway and can't find where this went.",
                original.display()
            )
        })?;
        if let Spot::Trash(_) = self.spot(!self.applied) {
            *self.spot_mut(!self.applied) = Spot::Trash(Some(there.clone()));
        }
        self.applied = !self.applied;
        self.restamp(&there);
        Ok(there)
    }

    /// After a move, which can change a folder's own mtime.
    fn restamp(&mut self, path: &Path) {
        if let Ok((_, stamp)) = disk::stamp(path) {
            self.stamp = stamp;
        }
    }
}

/// A hidden name an operation parks one of its items at while another
/// takes the item's place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Temp {
    step: usize,
    path: PathBuf,
}

/// One line of the journal.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
enum Record {
    /// Written and synced before anything on disk changes. `steps` are the
    /// items about to move (for undo and redo, all of `target`'s),
    /// `creates` the paths about to be created or copied, and `temps` where
    /// steps may wait on the way.
    Begin {
        op: u64,
        submission: Submission,
        target: Option<u64>,
        steps: Vec<Step>,
        creates: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        temps: Vec<Temp>,
        /// When, in seconds since 1970; 0 in journals from before.
        #[serde(default)]
        at: u64,
    },
    /// How it ended: the items it moved, or for undo and redo all of the
    /// target's items as they are now.
    End {
        op: u64,
        outcome: Outcome,
        steps: Vec<Step>,
    },
    /// A copy, move, compress or extract job, accepted and queued.
    Job {
        op: u64,
        submission: Submission,
        spec: jobs::Spec,
        /// When, in seconds since 1970; 0 in journals from before.
        #[serde(default)]
        at: u64,
    },
    /// A stopped job queued again under its own id. Its next changes join
    /// the history as operation `op`.
    Continue {
        op: u64,
        submission: Submission,
        job: u64,
        conflict: Conflict,
        #[serde(default)]
        at: u64,
    },
    /// One of a job's items as it stands: written before each change it
    /// makes and after.
    Work {
        op: u64,
        index: usize,
        work: jobs::Work,
    },
    /// A job stopped; its changes join the undo history.
    Finish { op: u64, state: State },
}

impl Record {
    fn op(&self) -> u64 {
        match self {
            Record::Begin { op, .. }
            | Record::End { op, .. }
            | Record::Job { op, .. }
            | Record::Continue { op, .. }
            | Record::Work { op, .. }
            | Record::Finish { op, .. } => *op,
        }
    }
}

struct Begun {
    submission: Submission,
    target: Option<u64>,
    steps: Vec<Step>,
    creates: Vec<PathBuf>,
    temps: Vec<Temp>,
}

/// An operation undo can reach.
struct Undoable {
    op: u64,
    title: &'static str,
    steps: Vec<Step>,
}

const JOURNAL: &str = "journal.jsonl";
/// A Move to Trash of this many items runs as a job, with progress and
/// Cancel. Fewer take well under a tenth of a second, so they answer at once.
pub(crate) const TRASH_JOB_AT: usize = 100;
/// Past this many finished operations, opening the journal trims it to the
/// most recent `KEEP`. Undo reaches back that far at most.
const TRIM_AT: usize = 1000;
const KEEP: usize = 500;

/// Runs requests against the disk and the journal. Only the owner has one.
struct Engine {
    paths: Paths,
    journal: File,
    next: u64,
    /// Operations started but not known to have ended.
    begun: HashMap<u64, Begun>,
    /// Finished operations by request id, with what they asked.
    finished: HashMap<String, (Request, Outcome)>,
    /// Oldest first.
    history: Vec<Undoable>,
    /// How many at the end of `history` are undone, for redo.
    undone: usize,
    /// Copy, move, compress and extract jobs, oldest first.
    jobs: Vec<jobs::Entry>,
}

impl Engine {
    /// The lists saved beside the app's settings.
    fn places(&self) -> places::Store {
        self.paths.places()
    }

    /// Reads the journal, settles operations a crash left unfinished, and
    /// trims it once it's long.
    fn open(paths: Paths) -> Result<Self, String> {
        let at = paths.state.join(JOURNAL);
        let records = read_journal(&at)?;
        let mut engine = Self::load(paths, &records)?;
        let mut unfinished: Vec<u64> = engine.begun.keys().copied().collect();
        unfinished.sort_unstable();
        let mut records = records;
        let mut settled: Vec<Record> = unfinished.into_iter().map(|op| engine.settle(op)).collect();
        settled.extend(engine.settle_jobs());
        for record in settled {
            engine.write(&record)?;
            engine.fold(&record);
            records.push(record);
        }
        if engine.finished.len() > TRIM_AT {
            // The last to end, in the order they ended rather than by id: a
            // job ends after operations that started long after it, and its
            // records all carry its first id.
            let ends: Vec<u64> = records
                .iter()
                .filter(|r| matches!(r, Record::End { .. } | Record::Finish { .. }))
                .map(Record::op)
                .collect();
            let keep: std::collections::HashSet<u64> = ends[ends.len().saturating_sub(KEEP)..]
                .iter()
                .copied()
                .collect();
            records.retain(|r| match r {
                Record::Continue { job, .. } => keep.contains(job),
                r => keep.contains(&r.op()),
            });
            let tmp = at.with_extension("jsonl.tmp");
            let mut file = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
            for record in &records {
                let line = serde_json::to_string(record).map_err(|e| e.to_string())?;
                writeln!(file, "{line}").map_err(|e| format!("{}: {e}", tmp.display()))?;
            }
            file.sync_all()
                .and_then(|()| std::fs::rename(&tmp, &at))
                .map_err(|e| format!("{}: {e}", at.display()))?;
            engine = Self::load(engine.paths, &records)?;
        }
        Ok(engine)
    }

    fn load(paths: Paths, records: &[Record]) -> Result<Self, String> {
        let at = paths.state.join(JOURNAL);
        let journal = File::options()
            .create(true)
            .append(true)
            .open(&at)
            .map_err(|e| format!("{}: {e}", at.display()))?;
        let mut engine = Self {
            paths,
            journal,
            next: 1,
            begun: HashMap::new(),
            finished: HashMap::new(),
            history: Vec::new(),
            undone: 0,
            jobs: Vec::new(),
        };
        for record in records {
            engine.fold(record);
        }
        Ok(engine)
    }

    /// Applies one journal record to what's in memory.
    fn fold(&mut self, record: &Record) {
        match record.clone() {
            Record::Begin {
                op,
                submission,
                target,
                steps,
                creates,
                temps,
                at: _,
            } => {
                self.next = self.next.max(op + 1);
                self.begun.insert(
                    op,
                    Begun {
                        submission,
                        target,
                        steps,
                        creates,
                        temps,
                    },
                );
            }
            Record::End { op, outcome, steps } => {
                let Some(begun) = self.begun.remove(&op) else {
                    return;
                };
                let request = begun.submission.request;
                let target = begun
                    .target
                    .and_then(|target| self.history.iter().position(|u| u.op == target));
                // An undo or redo that moved nothing leaves the operation
                // where it was, so the next undo tries it again.
                let moved =
                    |old: &[Step]| old.iter().zip(&steps).any(|(a, b)| a.applied != b.applied);
                match (&request, target) {
                    (Request::Undo | Request::UndoOf { .. }, Some(at)) => {
                        if moved(&self.history[at].steps) {
                            self.undone = self.history.len() - at;
                        }
                        self.history[at].steps = steps;
                    }
                    (Request::Redo, Some(at)) => {
                        if moved(&self.history[at].steps) {
                            self.undone = self.history.len() - at - 1;
                        }
                        self.history[at].steps = steps;
                    }
                    (Request::Undo | Request::UndoOf { .. } | Request::Redo, None) => {}
                    _ if steps.is_empty() => {}
                    _ => {
                        // A new operation ends the redo trail.
                        self.history.truncate(self.history.len() - self.undone);
                        self.undone = 0;
                        self.history.push(Undoable {
                            op,
                            title: request.title(),
                            steps,
                        });
                    }
                }
                self.finished
                    .insert(begun.submission.id, (request, outcome));
            }
            Record::Job {
                op,
                submission,
                spec,
                at,
            } => {
                self.next = self.next.max(op + 1);
                let accepted = Outcome {
                    op,
                    title: submission.request.title().to_string(),
                    items: Vec::new(),
                    interrupted: false,
                    job: true,
                };
                self.finished.insert(
                    submission.id.clone(),
                    (submission.request.clone(), accepted),
                );
                // Owners before Continue retried a job as a new one, which
                // took over its remaining items. The old one is done with;
                // its changes are already in the history.
                if let Request::Retry { job, .. } = submission.request {
                    self.jobs.retain(|old| old.id != job);
                }
                self.jobs
                    .push(jobs::Entry::new(op, submission.origin, spec, at));
            }
            Record::Continue {
                op,
                submission,
                job,
                conflict,
                at,
            } => {
                self.next = self.next.max(op + 1);
                let accepted = Outcome {
                    op: job,
                    title: submission.request.title().to_string(),
                    items: Vec::new(),
                    interrupted: false,
                    job: true,
                };
                self.finished
                    .insert(submission.id, (submission.request, accepted));
                if let Some(entry) = self.job_mut(job) {
                    entry.resume(op, conflict, at);
                }
            }
            Record::Work { op, index, work } => {
                if let Some(job) = self.job_mut(op) {
                    job.record(index, work);
                }
            }
            Record::Finish { op, state } => {
                // A waiting job's run already joined the history when it
                // stopped; cancelling it adds nothing.
                let Some((op, title, steps)) = self.job_mut(op).and_then(|job| job.finish(state))
                else {
                    return;
                };
                if !steps.is_empty() {
                    self.history.truncate(self.history.len() - self.undone);
                    self.undone = 0;
                    self.history.push(Undoable { op, title, steps });
                }
            }
        }
    }

    fn job_mut(&mut self, op: u64) -> Option<&mut jobs::Entry> {
        self.jobs.iter_mut().find(|job| job.id == op)
    }

    /// The `End` for an operation the owner didn't finish, worked out from
    /// where its items are. Nothing is redone.
    fn settle(&self, op: u64) -> Record {
        let begun = &self.begun[&op];
        let reversal = begun.target.is_some();
        let mut found = begun.steps.clone();
        let start: Vec<bool> = found.iter().map(|step| step.applied).collect();
        let stuck: Vec<&Path> = begun
            .temps
            .iter()
            .filter(|temp| !unpark(&mut found, &start, temp))
            .map(|temp| temp.path.as_path())
            .collect();
        let mut items = Vec::new();
        let mut steps = Vec::new();
        for mut step in found {
            let path = step.here().map(Path::to_path_buf).unwrap_or_default();
            let before = step.applied;
            let result = match step.locate() {
                Ok(at) if stuck.contains(&at.as_path()) => Err(format!(
                    "{}: Monodrive stopped partway and left this here; undo puts it back.",
                    at.display()
                )),
                result => result,
            };
            if reversal || step.applied != before {
                steps.push(step);
            }
            items.push(Item { path, result });
        }
        items.extend(begun.creates.iter().map(|path| Item {
            path: path.clone(),
            result: Err(format!(
                "{}: Monodrive stopped partway, so check whether this was created or copied.",
                path.display()
            )),
        }));
        let title = match begun.target {
            Some(target) => {
                let of = self
                    .history
                    .iter()
                    .find(|u| u.op == target)
                    .map_or("", |u| u.title);
                format!("{} {of}", begun.submission.request.title())
            }
            None => begun.submission.request.title().to_string(),
        };
        Record::End {
            op,
            outcome: Outcome {
                op,
                title,
                items,
                interrupted: true,
                job: false,
            },
            steps,
        }
    }

    /// Appends a record and waits for it to reach the disk.
    fn write(&mut self, record: &Record) -> Result<(), String> {
        self.append(record)?;
        self.journal
            .sync_data()
            .map_err(|e| format!("Monodrive's journal: {e}"))
    }

    /// Appends a record that must reach the disk before the change it's
    /// about to make at `changing` does, though not necessarily at once. On
    /// the journal's own volume a barrier orders the two at about a seventh
    /// of a full sync's cost; on another, only a full sync can.
    fn write_before(&mut self, record: &Record, changing: &Path) -> Result<(), String> {
        let journal = self.journal.metadata().map(|meta| meta.dev());
        let changed = std::fs::metadata(changing).map(|meta| meta.dev());
        if journal.is_err() || journal.ok() != changed.ok() {
            return self.write(record);
        }
        self.append(record)?;
        // SAFETY: the journal is open for the call.
        match unsafe { libc::fcntl(self.journal.as_raw_fd(), libc::F_BARRIERFSYNC) } {
            -1 => Err(format!(
                "Monodrive's journal: {}",
                std::io::Error::last_os_error()
            )),
            _ => Ok(()),
        }
    }

    /// Appends a record without waiting for the disk: the next `write`
    /// takes it there. Only for a record a crash may lose.
    fn append(&mut self, record: &Record) -> Result<(), String> {
        let mut line = serde_json::to_string(record).map_err(|e| e.to_string())?;
        line.push('\n');
        self.journal
            .write_all(line.as_bytes())
            .map_err(|e| format!("Monodrive's journal: {e}"))
    }

    fn submit(&mut self, submission: Submission) -> Result<Outcome, String> {
        if let Some((request, outcome)) = self.finished.get(&submission.id) {
            return if *request == submission.request {
                Ok(outcome.clone())
            } else {
                Err(format!(
                    "Request {} was already used for another operation.",
                    submission.id
                ))
            };
        }
        // Stopping a job changes nothing, so agents may always.
        let changes = !matches!(submission.request, Request::Cancel { .. });
        if changes
            && matches!(submission.origin, Origin::Agent { .. })
            && !agents_change_files(&self.paths)
        {
            return Err(
                "Agents can't change files: Let agents change files is off in Monodrive's Agents settings."
                    .into(),
            );
        }
        let erases = match &submission.request {
            Request::EmptyTrash { .. } => true,
            Request::Retry { job, .. } => self.jobs.iter().any(|j| j.id == *job && j.erases()),
            _ => false,
        };
        if erases && matches!(submission.origin, Origin::Agent { .. }) {
            return Err("Only a person can empty the Trash, from Monodrive's window.".into());
        }
        match submission.request {
            Request::Undo => self.reverse(submission, false, None),
            Request::UndoOf { op } => self.reverse(submission, false, Some(op)),
            Request::Redo => self.reverse(submission, true, None),
            Request::Copy { .. }
            | Request::Move { .. }
            | Request::Compress { .. }
            | Request::Extract { .. }
            | Request::Download { .. }
            | Request::Upload { .. }
            | Request::EmptyTrash { .. }
            | Request::Retry { .. } => self.queue(submission),
            Request::Trash { ref paths } if paths.len() >= TRASH_JOB_AT => self.queue(submission),
            Request::Cancel { job } => self.cancel(job),
            Request::RenameMany { .. } => self.rename_many(submission),
            _ => self.run(submission),
        }
    }

    fn run(&mut self, submission: Submission) -> Result<Outcome, String> {
        let plans = self.plan(&submission.request);
        // A folder made with items is all or nothing.
        let whole = matches!(
            submission.request,
            Request::NewFolderWith { .. }
                | Request::Organize { .. }
                | Request::SaveEdit { .. }
                | Request::RemoveWorktree { .. }
        );
        // A worktree's registration goes only once its folder has.
        let in_order = matches!(submission.request, Request::RemoveWorktree { .. });
        let mut stopped = false;
        if plans.iter().all(|(_, plan)| plan.is_err())
            || (whole && plans.iter().any(|(_, plan)| plan.is_err()))
        {
            let refused: Vec<String> = plans.into_iter().filter_map(|(_, p)| p.err()).collect();
            return Err(refused.join("\n"));
        }
        let mut steps = Vec::new();
        let mut creates = Vec::new();
        for (path, plan) in &plans {
            match plan {
                Ok(Plan::Move(step)) => steps.push(step.clone()),
                Ok(Plan::Create(_)) => creates.push(path.clone()),
                Err(_) => {}
            }
        }
        let op = self.begin(&submission, None, steps, creates, Vec::new())?;
        let mut items = Vec::new();
        let mut steps = Vec::new();
        for (path, plan) in plans {
            let plan = if stopped {
                Err(format!(
                    "{}: left in place, since what came before it didn't move.",
                    path.display()
                ))
            } else {
                plan
            };
            let result = plan.and_then(|plan| match plan {
                Plan::Move(mut step) => {
                    let to = step.shift(true)?;
                    // An edit in place is like anything else made: Undo sends it to
                    // the Trash, and leaves no hidden file behind. The journal
                    // already holds the hidden name, for a crash before this.
                    if matches!(&step.undone, Spot::Path(from) if is_prepared(from)) {
                        step.undone = Spot::Trash(None);
                    }
                    steps.push(step);
                    Ok(to)
                }
                Plan::Create(make) => {
                    let made = make.run(&path)?;
                    let (id, stamp) =
                        disk::stamp(&made).map_err(|e| format!("{}: {e}", made.display()))?;
                    steps.push(Step {
                        id,
                        undone: Spot::Trash(None),
                        done: Spot::Path(made.clone()),
                        applied: true,
                        stamp,
                        keep: None,
                    });
                    Ok(made)
                }
            });
            stopped |= in_order && result.is_err();
            items.push(Item { path, result });
        }
        let placed: Vec<PathBuf> = steps
            .iter()
            .filter_map(|s| s.here())
            .map(Path::to_path_buf)
            .collect();
        let placed: Vec<&Path> = placed.iter().map(PathBuf::as_path).collect();
        restamp_holders(&mut steps, &placed);
        let title = submission.request.title().to_string();
        Ok(self.end(op, title, items, steps))
    }

    /// Checks each item of a request against the disk now.
    fn plan(&self, request: &Request) -> Vec<(PathBuf, Result<Plan, String>)> {
        let each = |paths: &[PathBuf], plan: &dyn Fn(&Path) -> Result<Plan, String>| {
            paths
                .iter()
                .map(|path| (path.clone(), plan(path)))
                .collect()
        };
        match request {
            Request::Trash { paths } => each(paths, &plan_trash),
            Request::TrashDuplicates { groups } => groups.iter().flat_map(plan_copies).collect(),
            Request::PutBack { paths } => {
                let from = self.trashed_from();
                each(paths, &|path| Self::plan_put_back(path, &from))
            }
            Request::Rename { path, name } => vec![(path.clone(), plan_rename(path, name))],
            Request::NewFolder { path } => vec![(path.clone(), plan_new(path, Make::Folder))],
            Request::NewFile { path } => vec![(path.clone(), plan_new(path, Make::File))],
            Request::NewFolderWith { path, items } => {
                let mut plans = vec![(path.clone(), plan_new(path, Make::Folder))];
                plans.extend(
                    items
                        .iter()
                        .map(|item| (item.clone(), plan_into_new(item, path))),
                );
                plans
            }
            Request::Organize { groups } => groups.iter().flat_map(organize::plan_group).collect(),
            Request::SaveEdit {
                source,
                prepared,
                save,
            } => plan_save_edit(source, prepared, save),
            Request::Duplicate { paths } => each(paths, &|path| {
                existing(path).map(|_| Plan::Create(Make::Copy))
            }),
            Request::RemoveWorktree {
                repo,
                path,
                confirmed,
                with_folder,
            } => plan_worktree(repo, path, confirmed, *with_folder),
            _ => Vec::new(),
        }
    }

    /// Where each item Monodrive's history left in the Trash was before, by
    /// its identity and where it is there, the latest move winning: one
    /// walk of the history however many items are asked about.
    fn trashed_from(&self) -> HashMap<(FileId, &Path), &Path> {
        let mut from = HashMap::new();
        for step in self.history.iter().rev().flat_map(|u| &u.steps) {
            if let (Spot::Trash(Some(trashed)), Spot::Path(original)) =
                (step.spot(step.applied), step.spot(!step.applied))
            {
                from.entry((step.id, trashed.as_path()))
                    .or_insert(original.as_path());
            }
        }
        from
    }

    /// What `plan_put_back` would find for each path, reading only each
    /// item's identity.
    fn origins(&self, paths: &[PathBuf]) -> Vec<Option<PathBuf>> {
        let from = self.trashed_from();
        paths
            .iter()
            .map(|path| Some(from.get(&(disk::id(path)?, path.as_path()))?.to_path_buf()))
            .collect()
    }

    /// Puts back an item from where Monodrive's history last left it in
    /// the Trash.
    fn plan_put_back(path: &Path, from: &HashMap<(FileId, &Path), &Path>) -> Result<Plan, String> {
        let (id, stamp) = existing(path)?;
        let original = from.get(&(id, path)).map(|from| from.to_path_buf()).ok_or_else(|| {
            format!(
                "{}: Monodrive didn't move this to the Trash, so it doesn't know where it came from.",
                path.display()
            )
        })?;
        movable(Step {
            id,
            undone: Spot::Trash(Some(path.to_path_buf())),
            done: Spot::Path(original),
            applied: false,
            stamp,
            keep: None,
        })
    }

    /// Whether Empty Trash may erase `item` now: only the counted item,
    /// directly in a Trash that's a real folder, since one that became a link
    /// would lead the erase somewhere else. Otherwise how it ends instead.
    fn erasable(&self, item: &TrashItem) -> Result<(), Done> {
        let (trash, path) = (&self.paths.trash, &item.path);
        if !std::fs::symlink_metadata(trash).is_ok_and(|meta| meta.is_dir()) {
            return Err(Done::Failed(format!(
                "{}: isn't the Trash folder it was, so nothing was erased.",
                trash.display()
            )));
        }
        if path.parent() != Some(trash.as_path()) {
            return Err(Done::Failed(format!(
                "{}: not in the Trash.",
                path.display()
            )));
        }
        match disk::id(path) {
            Some(id) if id == item.id => Ok(()),
            Some(_) => Err(Done::Skipped(format!(
                "{}: skipped, since it isn't the item that was counted.",
                path.display()
            ))),
            None => Err(Done::Skipped(format!(
                "{}: no longer in the Trash.",
                path.display()
            ))),
        }
    }

    /// Claims `item` for job `op`'s Empty Trash: checks it and moves it to a
    /// hidden name in the Trash. The caller holds the engine meanwhile, so no
    /// Put Back or Move to Trash of the owner's comes between the two.
    /// Something outside the owner still could, so the item under the hidden
    /// name is checked again, and goes back if it isn't the one counted.
    fn claim(&self, item: &TrashItem, op: u64, index: usize) -> Result<PathBuf, Done> {
        let hidden = self.paths.trash.join(format!(".monodrive-{op}-{index}"));
        match self.erasable(item) {
            Ok(()) => {}
            // Claimed by a run that stopped partway through erasing it.
            Err(Done::Skipped(_)) if disk::id(&hidden) == Some(item.id) => return Ok(hidden),
            Err(kept) => return Err(kept),
        }
        disk::rename_new(&item.path, &hidden)
            .map_err(|e| Done::Failed(format!("{}: {e}", item.path.display())))?;
        if disk::id(&hidden) == Some(item.id) {
            return Ok(hidden);
        }
        // Back under its name, or named where it still is if that was taken.
        let at = match disk::rename_new(&hidden, &item.path) {
            Ok(()) => &item.path,
            Err(_) => &hidden,
        };
        Err(Done::Skipped(format!(
            "{}: skipped, since it isn't the item that was counted.",
            at.display()
        )))
    }

    /// Undoes or redoes the next operation in line, which must be
    /// `expected` when that's given.
    fn reverse(
        &mut self,
        submission: Submission,
        redo: bool,
        expected: Option<u64>,
    ) -> Result<Outcome, String> {
        let verb = if redo { "redo" } else { "undo" };
        let at = if redo {
            (self.undone > 0).then(|| self.history.len() - self.undone)
        } else {
            self.history.len().checked_sub(self.undone + 1)
        };
        let at = at.ok_or_else(|| format!("Nothing to {verb}."))?;
        let target = &self.history[at];
        if expected.is_some_and(|op| op != target.op) {
            return Err(format!("Can't {verb}: something else changed files since."));
        }
        let (of, target_op) = (target.title, target.op);
        // Undo moves back what the operation moved, last change first; redo
        // what undo did, in the order it first happened.
        let mut moving: Vec<usize> = (0..target.steps.len())
            .filter(|&i| target.steps[i].applied != redo)
            .collect();
        if !redo {
            moving.reverse();
        }
        // A replaced item goes back where its replacement leaves first.
        let leaving: Vec<FileId> = moving.iter().map(|&i| target.steps[i].id).collect();
        let refused: Vec<String> = moving
            .iter()
            .filter_map(|&i| target.steps[i].ready(redo, &leaving).err())
            .collect();
        if !refused.is_empty() {
            return Err(format!("Can't {verb} {of}: {}", refused.join(" ")));
        }
        let mut steps = target.steps.clone();
        let (order, temps) = route(&steps, &moving, redo, self.next);
        let op = self.begin(
            &submission,
            Some(target_op),
            steps.clone(),
            Vec::new(),
            temps.clone(),
        )?;
        let items = shift_all(&mut steps, &order, &temps, redo)
            .into_iter()
            .map(|(_, item)| item)
            .collect();
        let title = format!("{} {of}", submission.request.title());
        Ok(self.end(op, title, items, steps))
    }

    /// Records what's about to change, before it does.
    fn begin(
        &mut self,
        submission: &Submission,
        target: Option<u64>,
        steps: Vec<Step>,
        creates: Vec<PathBuf>,
        temps: Vec<Temp>,
    ) -> Result<u64, String> {
        let op = self.next;
        let record = Record::Begin {
            op,
            submission: submission.clone(),
            target,
            steps,
            creates,
            temps,
            at: jobs::now(),
        };
        self.write(&record)?;
        self.fold(&record);
        Ok(op)
    }

    /// Records how an operation ended. The disk has changed by now, so a
    /// journal that can't be written still returns the outcome; the next
    /// owner settles the operation from the disk.
    fn end(&mut self, op: u64, title: String, items: Vec<Item>, steps: Vec<Step>) -> Outcome {
        let outcome = Outcome {
            op,
            title,
            items,
            interrupted: false,
            job: false,
        };
        let record = Record::End {
            op,
            outcome: outcome.clone(),
            steps,
        };
        let _ = self.write(&record);
        self.fold(&record);
        outcome
    }
}

/// Every record in the journal at `at`. A crash mid-append leaves a last
/// line without its newline; that's cut off before anything is appended
/// after it. An append cut short while the owner runs, by a full disk say,
/// leaves the start of a record that the next one joins on its line; that
/// start is dropped. Any other line that doesn't read is an error, not
/// skipped.
fn read_journal(at: &Path) -> Result<Vec<Record>, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", at.display());
    let bytes = match std::fs::read(at) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(fail(e)),
    };
    let whole = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |end| end + 1);
    if whole < bytes.len() {
        let file = File::options().write(true).open(at).map_err(fail)?;
        file.set_len(whole as u64)
            .and_then(|()| file.sync_all())
            .map_err(fail)?;
    }
    bytes[..whole]
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .enumerate()
        .map(|(n, line)| {
            serde_json::from_slice(line).or_else(|e| {
                let start = br#"{"record":"#;
                line.windows(start.len())
                    .rposition(|window| window == start)
                    .filter(|&joined| joined > 0)
                    .and_then(|joined| serde_json::from_slice(&line[joined..]).ok())
                    .ok_or_else(|| format!("{} line {}: {e}", at.display(), n + 1))
            })
        })
        .collect()
}

enum Plan {
    Move(Step),
    /// Creates or copies the item's path.
    Create(Make),
}

fn absolute(path: &Path) -> Result<(), String> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(format!("{}: paths must be absolute.", path.display()))
    }
}

fn existing(path: &Path) -> Result<(FileId, Stamp), String> {
    absolute(path)?;
    disk::stamp(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Refuses what Monodrive never moves to the Trash: a relative path, the disk
/// and the home folder.
fn trashable(path: &Path) -> Result<(), String> {
    absolute(path)?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if path.parent().is_none() || home.as_deref() == Some(path) {
        return Err(format!(
            "{}: Monodrive won't move the disk or your home folder to the Trash.",
            path.display()
        ));
    }
    Ok(())
}

fn plan_trash(path: &Path) -> Result<Plan, String> {
    trashable(path)?;
    let (id, stamp) = existing(path)?;
    Ok(Plan::Move(Step {
        id,
        undone: Spot::Path(path.to_path_buf()),
        done: Spot::Trash(None),
        applied: false,
        stamp,
        keep: None,
    }))
}

/// A worktree's folder, then Git's registration of it, each to the Trash, if
/// Git still allows it and nothing more is at risk than was confirmed.
fn plan_worktree(
    repo: &Path,
    path: &Path,
    confirmed: &worktrees::Risk,
    with_folder: bool,
) -> Vec<(PathBuf, Result<Plan, String>)> {
    let removal = worktrees::Git::find()
        .and_then(|git| worktrees::removal(&git, repo, path))
        .and_then(|removal| {
            if removal.risk == *confirmed && removal.folder.is_some() == with_folder {
                Ok(removal)
            } else {
                Err(format!(
                    "{} changed since its removal was confirmed, so nothing moved. Look again before removing it.",
                    path.display()
                ))
            }
        });
    match removal {
        Err(e) => vec![(path.to_path_buf(), Err(e))],
        Ok(removal) => removal
            .folder
            .iter()
            .chain([&removal.registration])
            .map(|item| (item.clone(), plan_trash(item)))
            .collect(),
    }
}

/// Trashes a group's copies only while one it keeps can still be read as
/// it was found, and each only if it is as found too.
fn plan_copies(copies: &Copies) -> Vec<(PathBuf, Result<Plan, String>)> {
    copies
        .trash
        .iter()
        .map(|seen| {
            let path = &seen.path;
            let plan = if copies.keep.is_empty() {
                Err(format!(
                    "{}: stays, since its group keeps no copy.",
                    path.display()
                ))
            } else if copies.keep.iter().any(|k| k.found.0 == seen.found.0) {
                Err(format!("{}: is a copy kept.", path.display()))
            } else if disk::stamp(path).ok() != Some(seen.found) {
                Err(format!(
                    "{}: changed since the scan, so it stays. Scan again.",
                    path.display()
                ))
            } else {
                plan_trash(path).and_then(|plan| match plan {
                    Plan::Move(step) => movable(Step {
                        keep: Some(copies.keep.clone()),
                        ..step
                    }),
                    plan => Ok(plan),
                })
            };
            (path.clone(), plan)
        })
        .collect()
}

/// Whether `seen` opens for reading and, through what's open, is still the
/// file and stamp it was. Read permission isn't in a stamp. A pipe put
/// there can't block the owner, and a link isn't the copy.
fn readable(seen: &Seen) -> bool {
    File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&seen.path)
        .and_then(|file| disk::stamp_open(&file))
        .is_ok_and(|found| found == seen.found)
}

fn plan_rename(path: &Path, name: &str) -> Result<Plan, String> {
    let (id, stamp) = existing(path)?;
    check_name(name)?;
    let to = path.with_file_name(name);
    if to == path {
        return Err(format!("{} already has that name.", path.display()));
    }
    movable(Step {
        id,
        undone: Spot::Path(path.to_path_buf()),
        done: Spot::Path(to),
        applied: false,
        stamp,
        keep: None,
    })
}

/// Why `name` can't name an item, if it can't. APFS and HFS+ both take 255
/// UTF-16 units.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(format!("{name:?} can't be a name."));
    }
    if name.encode_utf16().count() > 255 {
        return Err("Names can be at most 255 characters.".into());
    }
    Ok(())
}

/// The order to move `moving` in, so each item leaves before another takes
/// its place, and where items wait to break cycles: the first of each
/// parks at a hidden name of operation `op`'s own until its place is free.
/// An item whose name only changes case is a cycle of one, since a volume
/// that ignores case may not rename it in place.
fn route(steps: &[Step], moving: &[usize], done: bool, op: u64) -> (Vec<usize>, Vec<Temp>) {
    let by_id: HashMap<FileId, usize> = moving.iter().map(|&i| (steps[i].id, i)).collect();
    let blocker: HashMap<usize, usize> = moving
        .iter()
        .filter_map(|&i| match steps[i].spot(done) {
            Spot::Path(to) => Some((i, *by_id.get(&disk::id(to)?)?)),
            Spot::Trash(_) => None,
        })
        .collect();
    // Each item has at most one blocker, so following them from any item
    // ends in a cycle or an item with none.
    let mut walked: HashMap<usize, usize> = HashMap::new();
    let mut temps = Vec::new();
    for (walk, &first) in moving.iter().enumerate() {
        let mut at = Some(first);
        while let Some(i) = at.filter(|i| !walked.contains_key(i)) {
            walked.insert(i, walk);
            at = blocker.get(&i).copied();
        }
        if let Some(head) = at.filter(|i| walked[i] == walk)
            && let Some(here) = steps[head].here()
        {
            temps.push(Temp {
                step: head,
                path: here.with_file_name(format!(".monodrive-{op}-{head}")),
            });
        }
    }
    let parked: Vec<usize> = temps.iter().map(|temp| temp.step).collect();
    let mut waiting: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut ready = Vec::new();
    for &i in moving {
        match blocker.get(&i) {
            Some(&j) if !parked.contains(&j) => waiting.entry(j).or_default().push(i),
            _ => ready.push(i),
        }
    }
    let mut order = Vec::with_capacity(moving.len());
    for i in ready {
        let mut next = vec![i];
        while let Some(i) = next.pop() {
            order.push(i);
            next.extend(waiting.remove(&i).unwrap_or_default().into_iter().rev());
        }
    }
    (order, temps)
}

/// Moves the steps `order` names to their `done` (or `undone`) spots,
/// parking the items `temps` names first. Each result comes with its step.
fn shift_all(
    steps: &mut [Step],
    order: &[usize],
    temps: &[Temp],
    done: bool,
) -> Vec<(usize, Item)> {
    let start: Vec<bool> = steps.iter().map(|step| step.applied).collect();
    let leaving: Vec<FileId> = order.iter().map(|&i| steps[i].id).collect();
    let mut parked: HashMap<usize, Result<&Path, String>> = temps
        .iter()
        .map(|temp| {
            let parked = steps[temp.step].ready(done, &leaving).and_then(|from| {
                disk::rename_new(&from, &temp.path)
                    .map(|()| temp.path.as_path())
                    .map_err(|e| format!("{}: {e}", from.display()))
            });
            (temp.step, parked)
        })
        .collect();
    let mut put_back = Vec::new();
    let mut results: Vec<(usize, Item)> = order
        .iter()
        .map(|&i| {
            let from = steps[i].here().map(Path::to_path_buf).unwrap_or_default();
            let result = match parked.remove(&i) {
                Some(Ok(temp)) => steps[i].place(temp, done).map_err(|e| {
                    let (back, returned) = return_parked(steps, &start, i, temp);
                    put_back.extend(back);
                    if returned {
                        return e;
                    }
                    steps[i].applied = !start[i];
                    steps[i].restamp(temp);
                    format!("{e} It's at {} for now; undo puts it back.", temp.display())
                }),
                Some(Err(e)) => Err(e),
                None => steps[i].shift(done),
            };
            if let Ok(to) = &result {
                restamp_holders(steps, &[&from, to]);
            }
            (i, Item { path: from, result })
        })
        .collect();
    for (_, item) in results.iter_mut().filter(|(i, _)| put_back.contains(i)) {
        item.result = Err(format!(
            "{}: put back, since the items renamed in a cycle with it couldn't all be.",
            item.path.display()
        ));
    }
    results
}

/// Puts step `i`'s parked item back where it was, first moving back the
/// operation's items that took its place since. `start` says where each
/// step's item began. Returns the steps moved back, and whether the item
/// went back; if it didn't, its step's other spot becomes `temp`, so the
/// item is still where undo or redo can find it.
fn return_parked(steps: &mut [Step], start: &[bool], i: usize, temp: &Path) -> (Vec<usize>, bool) {
    if let Spot::Path(origin) = steps[i].spot(start[i]).clone() {
        let (back, free) = vacate(steps, start, &origin);
        if free && disk::rename_new(temp, &origin).is_ok() {
            return (back, true);
        }
        *steps[i].spot_mut(!start[i]) = Spot::Path(temp.to_path_buf());
        return (back, false);
    }
    (Vec::new(), false)
}

/// Frees `spot` by moving the operation's item that went there back where
/// it began, freeing that place first the same way. Returns the steps moved
/// back, and whether `spot` is free.
fn vacate(steps: &mut [Step], start: &[bool], spot: &Path) -> (Vec<usize>, bool) {
    let mut chain: Vec<usize> = Vec::new();
    let mut at = spot.to_path_buf();
    while let Some(there) = disk::id(&at) {
        let came = (0..steps.len()).find(|&i| {
            steps[i].id == there
                && !chain.contains(&i)
                && matches!(steps[i].spot(!start[i]), Spot::Path(to) if *to == at)
        });
        let Some(i) = came else {
            return (Vec::new(), false);
        };
        let Spot::Path(began) = steps[i].spot(start[i]) else {
            return (Vec::new(), false);
        };
        at = began.clone();
        chain.push(i);
    }
    let mut back = Vec::new();
    for &i in chain.iter().rev() {
        let (Spot::Path(from), Spot::Path(to)) = (
            steps[i].spot(!start[i]).clone(),
            steps[i].spot(start[i]).clone(),
        ) else {
            return (back, false);
        };
        if disk::rename_new(&from, &to).is_err() {
            return (back, false);
        }
        steps[i].applied = start[i];
        steps[i].restamp(&to);
        back.push(i);
    }
    (back, true)
}

/// After a crash: moves an item off the hidden name its operation parked it
/// at, back where it was, else on where it was going, else back after
/// moving back what took its place. False if it's still there.
fn unpark(steps: &mut [Step], start: &[bool], temp: &Temp) -> bool {
    let Some(step) = steps.get(temp.step) else {
        return true;
    };
    if disk::id(&temp.path) != Some(step.id) {
        return true;
    }
    for spot in [step.spot(step.applied), step.spot(!step.applied)] {
        if let Spot::Path(to) = spot
            && disk::rename_new(&temp.path, to).is_ok()
        {
            return true;
        }
    }
    return_parked(steps, start, temp.step, &temp.path).1
}

/// A move whose destination is free now.
fn movable(step: Step) -> Result<Plan, String> {
    step.ready(true, &[])?;
    Ok(Plan::Move(step))
}

fn is_prepared(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(crate::edits::PREPARED_PREFIX))
}

/// `photo edited.jpg`, or the next free name after it.
fn edited_name(path: &Path, extension: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy();
    let mut name = format!("{stem} edited");
    if let Some(extension) = extension {
        name.push('.');
        name.push_str(&extension.to_string_lossy());
    }
    Some(disk::free_name(&path.with_file_name(name)))
}

fn plan_save_edit(
    source: &Opened,
    prepared: &Path,
    save: &SaveTo,
) -> Vec<(PathBuf, Result<Plan, String>)> {
    let path = &source.path;
    let refuse = |why: String| vec![(path.clone(), Err(why))];
    if disk::stamp(path).ok() != Some((source.id, source.stamp)) {
        return refuse(format!("{} changed since it was opened.", path.display()));
    }
    if !is_prepared(prepared) || disk::id(prepared).is_none() {
        return refuse(format!("{} isn't a prepared edit.", prepared.display()));
    }
    // An ordinary move, so the journal knows the file's identity and both of its
    // places, and a crash partway can still be undone.
    let placed = |target: &Path| -> Result<Plan, String> {
        let (id, stamp) = existing(prepared)?;
        Ok(Plan::Move(Step {
            id,
            undone: Spot::Path(prepared.to_path_buf()),
            done: Spot::Path(target.to_path_buf()),
            applied: false,
            stamp,
            keep: None,
        }))
    };
    let beside = |target: &Path| target.parent() == prepared.parent();
    match save {
        SaveTo::Copy => match edited_name(path, prepared.extension()) {
            Some(target) if beside(&target) => {
                let plan = placed(&target);
                vec![(target, plan)]
            }
            _ => refuse(format!("{}: can't name a copy of this.", path.display())),
        },
        SaveTo::Replace => {
            if !beside(path) {
                return refuse(format!("{} isn't beside its original.", prepared.display()));
            }
            let same_format = match (path.extension(), prepared.extension()) {
                (Some(old), Some(new)) => old.eq_ignore_ascii_case(new),
                _ => false,
            };
            if !same_format {
                return refuse(format!(
                    "{} can't be saved in its own format. Save a copy instead.",
                    path.display()
                ));
            }
            // In order: the move's own check finds the name free by then.
            vec![
                (path.clone(), plan_trash(path)),
                (path.clone(), placed(path)),
            ]
        }
        SaveTo::As { path: target } => {
            if !beside(target) {
                return refuse(format!(
                    "{} isn't beside {}.",
                    prepared.display(),
                    target.display()
                ));
            }
            if disk::id(target).is_some() {
                return refuse(format!("{} already exists.", target.display()));
            }
            vec![(target.clone(), placed(target))]
        }
    }
}

/// Moving `item` into the folder `folder` is about to make, beside it on
/// its volume.
fn plan_into_new(item: &Path, folder: &Path) -> Result<Plan, String> {
    let (id, stamp) = existing(item)?;
    let name = item
        .file_name()
        .ok_or_else(|| format!("{}: has no name to keep.", item.display()))?;
    if folder.starts_with(item) {
        return Err(format!("{} can't go inside itself.", item.display()));
    }
    let parent = folder.parent().unwrap_or(folder);
    if disk::volume(parent).ok() != disk::volume(item).ok() {
        return Err(format!(
            "{} is on another volume than {}; a new folder only takes items from its own.",
            item.display(),
            parent.display()
        ));
    }
    movable(Step {
        id,
        undone: Spot::Path(item.to_path_buf()),
        done: Spot::Path(folder.join(name)),
        applied: false,
        stamp,
        keep: None,
    })
}

/// Restamps each step whose item is a folder holding one of `paths`: an
/// operation moving its own items into or out of a folder it made hasn't
/// edited that folder.
fn restamp_holders(steps: &mut [Step], paths: &[&Path]) {
    for step in steps {
        let Some(here) = step.here().map(Path::to_path_buf) else {
            continue;
        };
        if paths
            .iter()
            .any(|path| *path != here && path.starts_with(&here))
        {
            step.restamp(&here);
        }
    }
}

fn plan_new(path: &Path, make: Make) -> Result<Plan, String> {
    absolute(path)?;
    if disk::id(path).is_some() {
        return Err(format!("{} already exists.", path.display()));
    }
    Ok(Plan::Create(make))
}

enum Make {
    Folder,
    File,
    /// A copy of the path, beside it.
    Copy,
}

impl Make {
    /// Makes it, never replacing anything, and returns its path.
    fn run(&self, path: &Path) -> Result<PathBuf, String> {
        let made = match self {
            Make::Folder => std::fs::create_dir(path).map(|()| path.to_path_buf()),
            Make::File => File::options()
                .write(true)
                .create_new(true)
                .open(path)
                .map(|_| path.to_path_buf()),
            Make::Copy => {
                crate::cloud::refuse_placeholders(path)?;
                let copy = copy_name(path)
                    .ok_or_else(|| format!("{}: can't name a copy of this.", path.display()))?;
                disk::copy(path, &copy, None).map(|()| copy)
            }
        };
        made.map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "Empty Trash is the one permanent erase, confirmed in the window"
)]
fn erase(path: &Path) -> Result<(), String> {
    let folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    let erased = if folder {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    erased.map_err(|e| format!("{}: {e}", path.display()))
}

/// A change an agent made, as the journal has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChange {
    /// The name its MCP client gave.
    pub client: Option<String>,
    /// "Rename", or "Copy".
    pub title: String,
    pub items: usize,
    /// When, in seconds since 1970.
    pub at: u64,
}

/// What agents changed since `since`, newest first, at most `limit`. Reads the
/// journal and needs no owner, so looking starts nothing; a line being written
/// or one it can't read is skipped, since this is only a report.
pub fn agent_changes(paths: &Paths, since: u64, limit: usize) -> Vec<AgentChange> {
    let Ok(bytes) = std::fs::read(paths.state.join(JOURNAL)) else {
        return Vec::new();
    };
    let client = |submission: &Submission| match &submission.origin {
        Origin::Agent { client } => Some(client.clone()),
        Origin::Window => None,
    };
    let mut begun = HashMap::new();
    let mut changes = Vec::new();
    for record in bytes
        .split(|&b| b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Record>(line).ok())
    {
        match record {
            Record::Begin {
                op, submission, at, ..
            } => {
                if let Some(client) = client(&submission).filter(|_| at >= since) {
                    begun.insert(op, (client, at));
                }
            }
            Record::End { op, outcome, .. } => {
                if let Some((client, at)) = begun.remove(&op) {
                    changes.push(AgentChange {
                        client,
                        title: outcome.title,
                        items: outcome.items.iter().filter(|i| i.result.is_ok()).count(),
                        at,
                    });
                }
            }
            Record::Job { submission, at, .. } => {
                let (title, items) = match &submission.request {
                    Request::Copy { paths, .. } => ("Copy", paths.len()),
                    Request::Move { paths, .. } => ("Move", paths.len()),
                    Request::Compress { paths } => ("Compress", paths.len()),
                    Request::Extract { .. } => ("Extract", 1),
                    Request::Trash { paths } => ("Move to Trash", paths.len()),
                    _ => continue,
                };
                if let Some(client) = client(&submission).filter(|_| at >= since) {
                    changes.push(AgentChange {
                        client,
                        title: title.to_string(),
                        items,
                        at,
                    });
                }
            }
            _ => {}
        }
    }
    changes.sort_by_key(|change| std::cmp::Reverse(change.at));
    changes.truncate(limit);
    changes
}

/// What's in the Trash at `trash`, as Empty Trash would erase it. Finder's
/// own .DS_Store isn't counted or erased.
pub fn trash_items(trash: &Path) -> Result<Vec<TrashItem>, String> {
    let fail = |e: std::io::Error| {
        let why = match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                format!("{e}. Monodrive needs Full Disk Access to read the Trash.")
            }
            _ => e.to_string(),
        };
        format!("{}: {why}", trash.display())
    };
    let mut items: Vec<TrashItem> = std::fs::read_dir(trash)
        .map_err(fail)?
        .filter_map(Result::ok)
        .filter(|item| item.file_name() != ".DS_Store")
        .filter_map(|item| {
            let path = item.path();
            let id = disk::id(&path)?;
            Some(TrashItem { path, id })
        })
        .collect();
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

/// Finder's name for a copy: "name copy.ext", then "name copy 2.ext" and
/// on, never a name that's taken. A copy of a copy counts on from it.
fn copy_name(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    let base = stem
        .strip_suffix(" copy")
        .or_else(|| {
            let (base, n) = stem.rsplit_once(" copy ")?;
            n.bytes().all(|b| b.is_ascii_digit()).then_some(base)
        })
        .unwrap_or(stem);
    (1..).find_map(|n: u32| {
        let name = match n {
            1 => format!("{base} copy{ext}"),
            n => format!("{base} copy {n}{ext}"),
        };
        let copy = path.with_file_name(name);
        disk::id(&copy).is_none().then_some(copy)
    })
}

/// Whether a copy of `from` into the folder `into` clones: both on one APFS
/// volume, where `copyfile` shares blocks instead of writing them.
pub fn clones(from: &Path, into: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let device = |path: &Path| std::fs::metadata(path).map(|meta| meta.dev()).ok();
    fn stats(path: &Path) -> Option<libc::statfs> {
        let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: an all-zero statfs is valid, and the call only fills it.
        let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::statfs(path.as_ptr(), &mut stats) } == 0;
        ok.then_some(stats)
    }
    let Some(stats) = stats(from) else {
        return false;
    };
    // SAFETY: statfs fills f_fstypename with a NUL-terminated name.
    let apfs =
        unsafe { std::ffi::CStr::from_ptr(stats.f_fstypename.as_ptr()) }.to_bytes() == b"apfs";
    apfs && device(from).is_some() && device(from) == device(into)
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod rename_tests;
#[cfg(test)]
mod transfer_tests;
