//! The system calls of the operation owner, `monodrive ops`, which Blood runs
//! (`app/owner.blood`). Each ask is one step on the disk, the journal, an
//! archive, a server or the clients' socket. What to do, in which order and
//! what to say about it are Blood's.

use super::{Answer, json, lock};
use monodrive_core::{
    archives::{self, Below},
    cloud,
    disk::{self, FileId, Meter, Stamp},
    info,
    ops::{self, Claim, Heard, Post, Seen},
    paths,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::Write as _,
    os::unix::{
        fs::{FileTypeExt as _, MetadataExt as _},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// What's at each path: its identity and stamp, a folder walked whole.
    Look {
        paths: Vec<PathBuf>,
    },
    /// The item each path holds, or the system's reason.
    Ids {
        paths: Vec<PathBuf>,
    },
    /// The item at `path`, its stamp, and its count and bytes when all of it
    /// can be read.
    Inspect {
        path: PathBuf,
    },
    /// Whether each file opens for reading and, through what's open, is still
    /// as it was seen.
    Readable {
        seen: Vec<Seen>,
    },
    /// Whether `from` and `to` are one name to a volume that ignores case.
    Respelled {
        from: PathBuf,
        to: PathBuf,
    },
    /// Moves an item, never over another. See `disk::shift`.
    Shift {
        from: PathBuf,
        to: Option<PathBuf>,
        stamp: Stamp,
        from_trash: bool,
    },
    /// A rename that never replaces.
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    /// Where the item `id`, once at `original`, is in its volume's Trash,
    /// passing over `taken`.
    FindTrashed {
        id: FileId,
        original: PathBuf,
        taken: Vec<PathBuf>,
    },
    InVolumeTrash {
        path: PathBuf,
    },
    /// Makes an empty folder or file, never replacing one.
    Make {
        path: PathBuf,
        folder: bool,
    },
    /// Copies an item to a new path. A job's can be watched and stopped.
    Copy {
        from: PathBuf,
        to: PathBuf,
        job: Option<u64>,
    },
    /// Erases the item at `path` for good, which the Trash listed as `listed`.
    Erase {
        path: PathBuf,
        listed: PathBuf,
    },
    /// Refuses an item that isn't all on this computer.
    Placeholders {
        path: PathBuf,
    },
    /// The volume `path` is on; with `real`, the one it leads to.
    Volume {
        path: PathBuf,
        real: bool,
    },
    Free {
        path: PathBuf,
    },
    Bytes {
        path: PathBuf,
    },
    /// Whether the item at `path` is a file, and its size and time, which a
    /// folder has none of.
    Sized {
        path: PathBuf,
    },
    IgnoresCase {
        path: PathBuf,
    },
    NameKeys {
        names: Vec<(String, bool)>,
    },
    /// `path` as "name 2", "name 3" and on: the first that's free.
    Numbered {
        path: PathBuf,
    },
    Sockets {
        paths: Vec<PathBuf>,
    },

    ReadJournal {
        path: PathBuf,
    },
    /// Cuts the journal's end off, and waits for the disk.
    CutJournal {
        path: PathBuf,
        length: u64,
    },
    OpenJournal {
        path: PathBuf,
    },
    Append {
        line: String,
        sync: Sync,
    },
    /// Replaces the journal whole.
    WriteJournal {
        path: PathBuf,
        text: String,
    },

    BeginItem {
        job: u64,
    },
    Copied {
        job: u64,
    },
    StopJob {
        job: u64,
    },
    EndJob {
        job: u64,
    },

    PackZip {
        job: u64,
        to: PathBuf,
        parts: Vec<archives::Part>,
    },
    /// Writes the bytes it carries at each offset, as many of them as it says.
    WriteAt {
        to: PathBuf,
        places: Vec<(u64, usize)>,
    },
    /// A tar.zst, or a 7z.
    Pack {
        job: u64,
        to: PathBuf,
        items: Vec<archives::Item>,
        tar: bool,
    },
    /// Opens the folder an extraction writes below: the new folder `to`, which
    /// messages call `fresh`, or the one `to` goes in.
    ExtractInto {
        job: u64,
        to: PathBuf,
        fresh: Option<String>,
    },
    MakeFolders {
        job: u64,
        folders: Vec<archives::Folder>,
    },
    WriteEntries {
        job: u64,
        path: PathBuf,
        format: archives::Format,
        length: u64,
        runs: Vec<archives::Run>,
    },
    FinishFolders {
        job: u64,
        folders: Vec<archives::Folder>,
    },

    /// Takes the folder `state` for this owner, or says who has it.
    Claim {
        state: PathBuf,
    },
    Listen,
    /// Waits for a client's line, a wake, or the last client to leave.
    Next {
        busy: bool,
    },
    Reply {
        client: u64,
        line: String,
    },
    Wake,
    Close,
}

#[derive(Deserialize)]
pub(super) enum Sync {
    /// The next one that waits takes it to the disk.
    Later,
    Now,
    /// Ordered ahead of a change at this path.
    Before {
        path: PathBuf,
    },
}

#[derive(Serialize)]
struct Looked {
    found: Result<(FileId, Stamp), String>,
    folder: bool,
    package: bool,
}

#[derive(Serialize)]
enum Next {
    Line { client: u64, line: String },
    Woken,
    Alone,
}

/// What the asks of one owner share.
#[derive(Default)]
pub(super) struct State {
    journal: Mutex<Option<File>>,
    jobs: Mutex<HashMap<u64, Arc<Job>>>,
    claim: Mutex<Option<Claim>>,
    post: Mutex<Option<Post>>,
    wake: Mutex<Option<UnixStream>>,
}

/// What a job's thread keeps between its asks.
#[derive(Default)]
struct Job {
    cancel: AtomicBool,
    copied: AtomicU64,
    below: Mutex<Option<Arc<Below>>>,
}

impl Job {
    fn meter(&self) -> Meter<'_> {
        Meter {
            copied: &self.copied,
            cancel: &self.cancel,
        }
    }

    fn below(&self) -> Result<Arc<Below>, String> {
        lock(&self.below)
            .clone()
            .ok_or_else(|| "Nothing is being extracted.".into())
    }
}

fn look(path: &Path) -> Looked {
    let folder = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    Looked {
        found: disk::stamp(path).map_err(|e| e.to_string()),
        folder,
        package: folder && info::is_package(path),
    }
}

fn is_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

fn write_journal(path: &Path, text: &str) -> Result<(), String> {
    let part = path.with_extension("jsonl.tmp");
    let mut file = File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", part.display()))?;
    file.sync_all()
        .and_then(|()| std::fs::rename(&part, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

impl State {
    pub(super) fn is_cancelled(&self, id: u64) -> bool {
        lock(&self.jobs)
            .get(&id)
            .is_some_and(|job| job.cancel.load(Ordering::Relaxed))
    }

    pub(super) fn add_copied(&self, id: u64, bytes: u64) {
        if let Some(job) = lock(&self.jobs).get(&id) {
            job.copied.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn job(&self, id: u64) -> Arc<Job> {
        lock(&self.jobs).entry(id).or_default().clone()
    }

    fn append(&self, mut line: String, sync: &Sync) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("Monodrive's journal: {e}");
        line.push('\n');
        let mut journal = lock(&self.journal);
        let journal = journal.as_mut().ok_or("Monodrive's journal isn't open.")?;
        journal.write_all(line.as_bytes()).map_err(fail)?;
        match sync {
            Sync::Later => Ok(()),
            // On the journal's own volume a barrier orders the two at about
            // a seventh of a full sync's cost; on another, only a full sync
            // can.
            Sync::Before { path } if disk::same_volume(journal, path) => {
                disk::barrier(journal).map_err(fail)
            }
            Sync::Now | Sync::Before { .. } => journal.sync_data().map_err(fail),
        }
    }

    pub(super) fn answer(&self, ask: Ask, bytes: &[u8]) -> Answer {
        match ask {
            Ask::Look { paths } => json(&paths.iter().map(|path| look(path)).collect::<Vec<_>>()),
            Ask::Ids { paths } => json(
                &paths
                    .iter()
                    .map(|path| disk::lookup(path).map_err(|e| e.to_string()))
                    .collect::<Vec<_>>(),
            ),
            Ask::Inspect { path } => json(
                &disk::inspect(&path)
                    .map(|seen| (seen.found, seen.tally))
                    .map_err(|e| e.to_string()),
            ),
            Ask::Readable { seen } => json(&seen.iter().map(ops::readable).collect::<Vec<_>>()),
            Ask::Respelled { from, to } => json(&disk::respelled(&from, &to)),
            Ask::Shift {
                from,
                to,
                stamp,
                from_trash,
            } => {
                #[cfg(not(target_os = "linux"))]
                {
                    json(&disk::shift(&from, to.as_deref(), stamp, from_trash)?)
                }
                #[cfg(target_os = "linux")]
                {
                    let _ = from_trash;
                    let dest = to.ok_or("Linux Trash runs in Blood.")?;
                    let now = disk::shift_rename(&from, &dest, stamp)
                        .map_err(|e| format!("{}: {e}", from.display()))?;
                    json(&(dest, now))
                }
            }
            Ask::Rename { from, to } => {
                json(&disk::rename_new(&from, &to).map_err(|e| e.to_string())?)
            }
            Ask::FindTrashed {
                id,
                original,
                taken,
            } => {
                #[cfg(not(target_os = "linux"))]
                {
                    json(&disk::find_in_trash(id, &original, |path| {
                        taken.iter().any(|taken| taken == path)
                    }))
                }
                #[cfg(target_os = "linux")]
                {
                    let _ = (id, original, taken);
                    json(&None::<PathBuf>)
                }
            }
            Ask::InVolumeTrash { path } => {
                #[cfg(not(target_os = "linux"))]
                {
                    json(&disk::in_volume_trash(&path))
                }
                #[cfg(target_os = "linux")]
                {
                    let _ = path;
                    json(&false)
                }
            }
            Ask::Make { path, folder } => {
                let made = if folder {
                    std::fs::create_dir(&path)
                } else {
                    File::create_new(&path).map(drop)
                };
                json(&made.map_err(|e| e.to_string())?)
            }
            Ask::Copy { from, to, job } => {
                let job = job.map(|id| self.job(id));
                let meter = job.as_deref().map(Job::meter);
                json(&disk::copy(&from, &to, meter.as_ref()).map_err(|e| e.to_string())?)
            }
            Ask::Erase { path, listed } => {
                ops::erase(&path)?;
                #[cfg(windows)]
                disk::forget_trashed(&listed);
                #[cfg(not(windows))]
                drop(listed);
                json(&())
            }
            Ask::Placeholders { path } => json(&cloud::refuse_placeholders(&path)?),
            Ask::Volume { path, real: false } => json(&disk::volume(&path).ok()),
            Ask::Volume { path, real: true } => json(
                &paths::canonical(&path)
                    .and_then(|path| disk::volume(&path))
                    .ok(),
            ),
            Ask::Free { path } => json(&disk::free(&path).ok()),
            Ask::Bytes { path } => json(&disk::tally(&path).map_or(0, |(_, bytes)| bytes)),
            Ask::Sized { path } => {
                let meta = std::fs::symlink_metadata(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let sized = if meta.is_dir() {
                    (0, 0)
                } else {
                    (meta.size(), meta.mtime().max(0) as u64)
                };
                json(&(meta.is_file(), sized))
            }
            Ask::IgnoresCase { path } => json(&disk::ignores_case(&path)),
            Ask::NameKeys { names } => json(
                &names
                    .iter()
                    .map(|(name, folded)| disk::name_key(name, *folded))
                    .collect::<Vec<_>>(),
            ),
            Ask::Numbered { path } => json(&disk::numbered(&path)),
            Ask::Sockets { paths } => {
                json(&paths.iter().map(|path| is_socket(path)).collect::<Vec<_>>())
            }

            Ask::ReadJournal { path } => match std::fs::read(&path) {
                Ok(bytes) => Ok(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(e) => Err(format!("{}: {e}", path.display())),
            },
            Ask::CutJournal { path, length } => {
                let cut = File::options().write(true).open(&path).and_then(|file| {
                    file.set_len(length)?;
                    file.sync_all()
                });
                json(&cut.map_err(|e| format!("{}: {e}", path.display()))?)
            }
            Ask::OpenJournal { path } => {
                let file = File::options()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                *lock(&self.journal) = Some(file);
                json(&())
            }
            Ask::Append { line, sync } => json(&self.append(line, &sync)?),
            Ask::WriteJournal { path, text } => json(&write_journal(&path, &text)?),

            Ask::BeginItem { job } => {
                self.job(job).copied.store(0, Ordering::Relaxed);
                json(&())
            }
            Ask::Copied { job } => json(&self.job(job).copied.load(Ordering::Relaxed)),
            Ask::StopJob { job } => {
                self.job(job).cancel.store(true, Ordering::Relaxed);
                json(&())
            }
            Ask::EndJob { job } => {
                lock(&self.jobs).remove(&job);
                json(&())
            }

            Ask::PackZip { job, to, parts } => {
                let job = self.job(job);
                json(&archives::pack_zip(&parts, &to, &job.cancel, &job.copied)?)
            }
            Ask::WriteAt { to, places } => json(&archives::write_at(&to, &places, bytes)?),
            Ask::Pack {
                job,
                to,
                items,
                tar,
            } => {
                let job = self.job(job);
                let pack = if tar {
                    archives::pack_tar
                } else {
                    archives::pack_seven
                };
                json(&pack(&items, &to, &job.cancel, &job.copied)?)
            }
            Ask::ExtractInto { job, to, fresh } => {
                let below = match fresh {
                    Some(said) => Below::new(&to, &said),
                    None => Below::beside(&to),
                };
                *lock(&self.job(job).below) = Some(Arc::new(below?));
                json(&())
            }
            Ask::MakeFolders { job, folders } => {
                let job = self.job(job);
                json(&job.below()?.make(&folders, &job.cancel)?)
            }
            Ask::WriteEntries {
                job,
                path,
                format,
                length,
                runs,
            } => {
                let job = self.job(job);
                let below = job.below()?;
                json(&below.write(&path, format, length, &runs, &job.cancel, &job.copied)?)
            }
            Ask::FinishFolders { job, folders } => json(&self.job(job).below()?.finish(&folders)?),

            Ask::Claim { state } => {
                *lock(&self.claim) = Some(Claim::new(&state)?);
                json(&())
            }
            Ask::Listen => {
                let claim = lock(&self.claim).take().ok_or("Nothing was claimed.")?;
                let post = claim.listen()?;
                *lock(&self.wake) = post.waker();
                *lock(&self.post) = Some(post);
                json(&())
            }
            Ask::Next { busy } => {
                let mut post = lock(&self.post);
                let post = post.as_mut().ok_or("The owner isn't listening.")?;
                json(&match post.next(busy).map_err(|e| e.to_string())? {
                    Heard::Line { client, line } => Next::Line { client, line },
                    Heard::Woken => Next::Woken,
                    Heard::Alone => Next::Alone,
                })
            }
            Ask::Reply { client, line } => {
                if let Some(post) = lock(&self.post).as_mut() {
                    post.reply(client, line);
                }
                json(&())
            }
            Ask::Wake => {
                if let Some(wake) = lock(&self.wake).as_mut() {
                    let _ = wake.write_all(&[0]);
                }
                json(&())
            }
            Ask::Close => {
                *lock(&self.post) = None;
                json(&())
            }
        }
    }
}
