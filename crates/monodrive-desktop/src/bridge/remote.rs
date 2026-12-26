//! System calls for Blood's SFTP client, remote browsing, remote transfers and
//! preview cache: a table of child processes by id, local file handles for
//! bulk transfers, and cache locks. All protocol framing, pipelining, retries,
//! state and error wording live in Blood.

use super::{Answer, Run, json, lock};
use monodrive_core::{disk, entries::Kind};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{DirBuilder, File, Permissions},
    io::{ErrorKind, Read as _, Write as _},
    os::{
        fd::AsRawFd as _,
        unix::{
            fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
            process::CommandExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

/// How much of a child's stderr is kept: the tail.
const SAID_LIMIT: usize = 16 << 10;
/// How often a poll loop checks for cancellation.
const CANCEL_TICK_MS: u64 = 50;
/// Cap on one pipe or file read ask.
const MAX_READ_ASK: usize = 1 << 20;

const IO_OK: u8 = 0;
const IO_CLOSED: u8 = 1;
const IO_TIMEOUT: u8 = 2;
const IO_CANCELLED: u8 = 3;
const IO_BROKEN_CANCEL: u8 = 4;

#[derive(Deserialize)]
pub(super) enum Ask {
    /// `MONODRIVE_SSH_CONFIG` in dev builds only.
    SshConfig,
    /// Spawns `program` with `args`, piped stdio and its own process group.
    Start {
        program: PathBuf,
        args: Vec<String>,
        lc_all_c: bool,
    },
    /// Writes `run.bytes` (from `Carry`) to child `id`'s stdin.
    Write {
        id: u64,
        timeout_ms: u64,
        job: Option<u64>,
    },
    /// Reads up to `max` bytes from child `id`'s stdout.
    Read {
        id: u64,
        max: usize,
        timeout_ms: u64,
        job: Option<u64>,
    },
    /// Waits up to `wait_ms` for stderr EOF, returns the tail kept so far.
    Stderr {
        id: u64,
        wait_ms: u64,
    },
    /// Kills and reaps child `id` and removes it from the table.
    Stop {
        id: u64,
    },

    /// Opens an existing local file for reading.
    OpenRead {
        path: PathBuf,
    },
    /// Reads up to `max` bytes from open file `id`.
    ReadFile {
        id: u64,
        max: usize,
    },
    /// Stats and closes an open read file.
    FinishRead {
        id: u64,
    },
    /// Creates a new local file (`create_new(true)`, `mode`) for writing.
    CreateWrite {
        path: PathBuf,
        mode: u32,
    },
    /// Writes `run.bytes` (from `Carry`) to open file `id`.
    WriteFile {
        id: u64,
    },
    /// Optionally sets mtime, reads length, and closes an open write file.
    FinishWrite {
        id: u64,
        mtime: Option<u64>,
    },
    /// Closes an open file handle without reporting metadata.
    CloseFile {
        id: u64,
    },
    MakeDir {
        path: PathBuf,
        mode: u32,
    },
    MakeDirAll {
        path: PathBuf,
    },
    MakeSymlink {
        target: String,
        link: PathBuf,
    },
    ReadSymlink {
        path: PathBuf,
    },
    StatLocal {
        path: PathBuf,
    },
    ReadDirs {
        dirs: Vec<PathBuf>,
    },

    Pid,
    TryLock {
        path: PathBuf,
    },
    Unlock {
        id: u64,
    },
    SetReadOnly {
        path: PathBuf,
    },
    RenameFile {
        from: PathBuf,
        to: PathBuf,
    },
    RemoveCache {
        path: PathBuf,
    },
    Nfd {
        names: Vec<String>,
    },
    JobCancelled {
        job: u64,
    },
    AddCopied {
        job: u64,
        bytes: u64,
    },
}

impl Ask {
    pub(super) fn releases(&self) -> bool {
        matches!(
            self,
            Self::Stop { .. }
                | Self::CloseFile { .. }
                | Self::Unlock { .. }
                | Self::RemoveCache { .. }
        )
    }
}

#[derive(Serialize)]
enum Io<T> {
    Ok { value: T },
    Exists,
    Err { message: String },
}

#[derive(Serialize)]
struct FileStamp {
    size: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
}

#[derive(Serialize)]
struct OpenedLocal {
    id: u64,
    size: u64,
    mode: u32,
    mtime_secs: u64,
    mtime_nanos: u32,
}

#[derive(Serialize)]
struct LocalMeta {
    kind: Kind,
    size: u64,
    mode: u32,
}

#[derive(Serialize)]
struct LocalDirEntry {
    name: Option<String>,
    kind: Kind,
    size: u64,
    mode: u32,
}

struct Proc {
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Option<ChildStdout>>,
    child: Mutex<Option<Child>>,
    said: Arc<Mutex<Vec<u8>>>,
    closed: Mutex<Option<Receiver<()>>>,
}

impl Proc {
    fn stop(&self) {
        if let Some(mut child) = lock(&self.child).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(super) struct State {
    procs: Mutex<HashMap<u64, Arc<Proc>>>,
    files: Mutex<HashMap<u64, File>>,
    locks: Mutex<HashMap<u64, disk::Lock>>,
    next: AtomicU64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            procs: Mutex::default(),
            files: Mutex::default(),
            locks: Mutex::default(),
            next: AtomicU64::new(1),
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let procs: Vec<Arc<Proc>> = lock(&self.procs).drain().map(|(_, p)| p).collect();
        for proc in procs {
            proc.stop();
        }
    }
}

fn io_res<T>(res: std::io::Result<T>) -> Io<T> {
    match res {
        Ok(value) => Io::Ok { value },
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Io::Exists,
        Err(e) => Io::Err {
            message: e.to_string(),
        },
    }
}

fn stamp_of(meta: &std::fs::Metadata) -> FileStamp {
    let (mtime_secs, mtime_nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
    FileStamp {
        size: meta.len(),
        mtime_secs,
        mtime_nanos,
    }
}

fn read_dir_entries(dir: &Path) -> Io<Vec<LocalDirEntry>> {
    let iter = match std::fs::read_dir(dir) {
        Ok(iter) => iter,
        Err(e) => return io_res(Err(e)),
    };
    let mut out = Vec::new();
    for item in iter {
        let item = match item {
            Ok(item) => item,
            Err(e) => {
                return Io::Err {
                    message: e.to_string(),
                };
            }
        };
        let name = item.file_name().to_str().map(str::to_owned);
        let path = item.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) => {
                return Io::Err {
                    message: format!("{}: {e}", path.display()),
                };
            }
        };
        out.push(LocalDirEntry {
            name,
            kind: Kind::of(meta.file_type()),
            size: meta.len(),
            mode: meta.mode() & 0o777,
        });
    }
    Io::Ok { value: out }
}

fn is_closed_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
    )
}

impl State {
    fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn start(&self, program: &Path, args: &[String], lc_all_c: bool) -> Result<u64, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if lc_all_c {
            cmd.env("LC_ALL", "C");
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("{}: {e}", program.display()))?;
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ssh's stdio wasn't piped".into());
        };
        if let Err(e) = disk::set_nonblocking(stdin.as_raw_fd())
            .and_then(|()| disk::set_nonblocking(stdout.as_raw_fd()))
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{}: {e}", program.display()));
        }
        let said = Arc::new(Mutex::new(Vec::new()));
        let (done, closed) = mpsc::channel();
        {
            let said = Arc::clone(&said);
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    let mut guard = lock(&said);
                    guard.extend_from_slice(&chunk[..n]);
                    let over = guard.len().saturating_sub(SAID_LIMIT);
                    guard.drain(..over);
                }
                let _ = done.send(());
            });
        }
        let id = self.next_id();
        let proc = Arc::new(Proc {
            stdin: Mutex::new(Some(stdin)),
            stdout: Mutex::new(Some(stdout)),
            child: Mutex::new(Some(child)),
            said,
            closed: Mutex::new(Some(closed)),
        });
        lock(&self.procs).insert(id, proc);
        Ok(id)
    }

    fn cancelled(run: &Run, job: Option<u64>) -> bool {
        run.progress.is_cancelled() || job.is_some_and(|j| run.desk.owner.is_cancelled(j))
    }

    fn write_proc(&self, run: &Run, id: u64, timeout_ms: u64, job: Option<u64>) -> Answer {
        let Some(proc) = lock(&self.procs).get(&id).cloned() else {
            return Ok(vec![IO_CLOSED]);
        };
        let mut guard = lock(&proc.stdin);
        let Some(stdin) = guard.as_mut() else {
            return Ok(vec![IO_CLOSED]);
        };
        let bytes = run.bytes;
        let fd = stdin.as_raw_fd();
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut written = 0usize;
        while written < bytes.len() {
            if Self::cancelled(run, job) {
                return Ok(vec![if written == 0 {
                    IO_CANCELLED
                } else {
                    IO_BROKEN_CANCEL
                }]);
            }
            match stdin.write(&bytes[written..]) {
                Ok(0) => return Ok(vec![IO_CLOSED]),
                Ok(n) => written += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Ok(vec![IO_TIMEOUT]);
                    }
                    let left = deadline.saturating_duration_since(now).as_millis() as u64;
                    let wait = left.clamp(1, CANCEL_TICK_MS) as i32;
                    if let Err(e) = disk::poll_fd(fd, true, wait) {
                        return if is_closed_error(&e) {
                            Ok(vec![IO_CLOSED])
                        } else {
                            Err(e.to_string())
                        };
                    }
                }
                Err(e) if is_closed_error(&e) => return Ok(vec![IO_CLOSED]),
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(vec![IO_OK])
    }

    fn read_proc(
        &self,
        run: &Run,
        id: u64,
        max: usize,
        timeout_ms: u64,
        job: Option<u64>,
    ) -> Answer {
        let Some(proc) = lock(&self.procs).get(&id).cloned() else {
            return Ok(vec![IO_CLOSED]);
        };
        let mut guard = lock(&proc.stdout);
        let Some(stdout) = guard.as_mut() else {
            return Ok(vec![IO_CLOSED]);
        };
        let cap = max.clamp(1, MAX_READ_ASK);
        let mut buf = vec![0u8; 1 + cap];
        let fd = stdout.as_raw_fd();
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if Self::cancelled(run, job) {
                return Ok(vec![IO_CANCELLED]);
            }
            match stdout.read(&mut buf[1..]) {
                Ok(0) => return Ok(vec![IO_CLOSED]),
                Ok(mut total) => {
                    while total < cap {
                        match stdout.read(&mut buf[1 + total..]) {
                            Ok(0) => break,
                            Ok(n) => total += n,
                            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    buf[0] = IO_OK;
                    buf.truncate(1 + total);
                    return Ok(buf);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Ok(vec![IO_TIMEOUT]);
                    }
                    let left = deadline.saturating_duration_since(now).as_millis() as u64;
                    let wait = left.clamp(1, CANCEL_TICK_MS) as i32;
                    if let Err(e) = disk::poll_fd(fd, false, wait) {
                        return if is_closed_error(&e) {
                            Ok(vec![IO_CLOSED])
                        } else {
                            Err(e.to_string())
                        };
                    }
                }
                Err(e) if is_closed_error(&e) => return Ok(vec![IO_CLOSED]),
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    fn stderr_of(&self, id: u64, wait_ms: u64) -> String {
        let Some(proc) = lock(&self.procs).get(&id).cloned() else {
            return String::new();
        };
        if wait_ms > 0
            && let Some(closed) = lock(&proc.closed).take()
        {
            let _ = closed.recv_timeout(Duration::from_millis(wait_ms));
        }
        let said = lock(&proc.said);
        String::from_utf8_lossy(&said).into_owned()
    }

    fn stop_proc(&self, id: u64) {
        if let Some(proc) = lock(&self.procs).remove(&id) {
            proc.stop();
        }
    }

    pub(super) fn answer(&self, ask: Ask, run: &Run) -> Answer {
        match ask {
            Ask::SshConfig => {
                let config = monodrive_core::DEV
                    .then(|| std::env::var("MONODRIVE_SSH_CONFIG").ok())
                    .flatten();
                json(&config)
            }
            Ask::Start {
                program,
                args,
                lc_all_c,
            } => json(&self.start(&program, &args, lc_all_c)?),
            Ask::Write {
                id,
                timeout_ms,
                job,
            } => self.write_proc(run, id, timeout_ms, job),
            Ask::Read {
                id,
                max,
                timeout_ms,
                job,
            } => self.read_proc(run, id, max, timeout_ms, job),
            Ask::Stderr { id, wait_ms } => json(&self.stderr_of(id, wait_ms)),
            Ask::Stop { id } => {
                self.stop_proc(id);
                json(&true)
            }

            Ask::OpenRead { path } => {
                let opened = File::open(&path).and_then(|file| {
                    let meta = file.metadata()?;
                    let stamp = stamp_of(&meta);
                    let id = self.next_id();
                    lock(&self.files).insert(id, file);
                    Ok(OpenedLocal {
                        id,
                        size: stamp.size,
                        mode: meta.mode() & 0o777,
                        mtime_secs: stamp.mtime_secs,
                        mtime_nanos: stamp.mtime_nanos,
                    })
                });
                json(&io_res(opened))
            }
            Ask::ReadFile { id, max } => {
                let cap = max.clamp(1, MAX_READ_ASK);
                let mut buf = vec![0u8; cap];
                let mut guard = lock(&self.files);
                let file = guard.get_mut(&id).ok_or("File handle isn't open.")?;
                let mut total = 0usize;
                while total < cap {
                    match file.read(&mut buf[total..]) {
                        Ok(0) => break,
                        Ok(n) => total += n,
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e.to_string()),
                    }
                }
                buf.truncate(total);
                Ok(buf)
            }
            Ask::FinishRead { id } => {
                let file = lock(&self.files).remove(&id);
                let res = file
                    .ok_or_else(|| std::io::Error::other("File handle isn't open."))
                    .and_then(|file| file.metadata().map(|meta| stamp_of(&meta)));
                json(&io_res(res))
            }
            Ask::CreateWrite { path, mode } => {
                let created = File::options()
                    .write(true)
                    .create_new(true)
                    .mode(mode)
                    .open(&path)
                    .map(|file| {
                        let id = self.next_id();
                        lock(&self.files).insert(id, file);
                        id
                    });
                json(&io_res(created))
            }
            Ask::WriteFile { id } => {
                let mut guard = lock(&self.files);
                let res = match guard.get_mut(&id) {
                    Some(file) => file.write_all(run.bytes),
                    None => Err(std::io::Error::other("File handle isn't open.")),
                };
                json(&io_res(res))
            }
            Ask::FinishWrite { id, mtime } => {
                let file = lock(&self.files).remove(&id);
                let res = file
                    .ok_or_else(|| std::io::Error::other("File handle isn't open."))
                    .and_then(|file| {
                        let written = file.metadata()?.len();
                        if let Some(secs) = mtime {
                            let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(secs));
                        }
                        Ok(written)
                    });
                json(&io_res(res))
            }
            Ask::CloseFile { id } => {
                lock(&self.files).remove(&id);
                json(&true)
            }
            Ask::MakeDir { path, mode } => {
                json(&io_res(DirBuilder::new().mode(mode).create(&path)))
            }
            Ask::MakeDirAll { path } => json(&io_res(std::fs::create_dir_all(&path))),
            Ask::MakeSymlink { target, link } => {
                json(&io_res(std::os::unix::fs::symlink(&target, &link)))
            }
            Ask::ReadSymlink { path } => {
                let res = std::fs::read_link(&path).map(|t| t.into_os_string().into_string().ok());
                json(&io_res(res))
            }
            Ask::StatLocal { path } => {
                let res = std::fs::symlink_metadata(&path).map(|meta| LocalMeta {
                    kind: Kind::of(meta.file_type()),
                    size: meta.len(),
                    mode: meta.mode() & 0o777,
                });
                json(&io_res(res))
            }
            Ask::ReadDirs { dirs } => json(
                &dirs
                    .iter()
                    .map(|dir| read_dir_entries(dir))
                    .collect::<Vec<_>>(),
            ),

            Ask::Pid => json(&std::process::id()),
            Ask::TryLock { path } => {
                let res = disk::try_lock(&path).map(|held| {
                    let id = self.next_id();
                    lock(&self.locks).insert(id, held);
                    id
                });
                json(&io_res(res))
            }
            Ask::Unlock { id } => {
                lock(&self.locks).remove(&id);
                json(&true)
            }
            Ask::SetReadOnly { path } => json(&io_res(std::fs::set_permissions(
                &path,
                Permissions::from_mode(0o400),
            ))),
            Ask::RenameFile { from, to } => json(&io_res(std::fs::rename(&from, &to))),
            Ask::RemoveCache { path } => {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "the preview cache is Monodrive's own, not the user's files"
                )]
                let removed = if path.is_dir() {
                    std::fs::remove_dir_all(&path).is_ok()
                } else {
                    std::fs::remove_file(&path).is_ok()
                };
                json(&removed)
            }
            Ask::Nfd { names } => json(
                &names
                    .iter()
                    .map(|name| disk::name_key(name, false))
                    .collect::<Vec<_>>(),
            ),
            Ask::JobCancelled { job } => json(&run.desk.owner.is_cancelled(job)),
            Ask::AddCopied { job, bytes } => {
                run.desk.owner.add_copied(job, bytes);
                json(&true)
            }
        }
    }
}
