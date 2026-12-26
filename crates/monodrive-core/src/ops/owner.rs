//! The owner process and its clients. One owner per user runs every
//! operation; the window and each `monodrive mcp` reach it over a Unix
//! socket, one JSON line each way, in a folder only this user can open.

use super::jobs::{self, Shared};
use super::{Engine, JOURNAL, Job, Outcome, Paths, Request, Submission};
use crate::Origin;
use crate::disk::{Watch, lock, try_lock};
use crate::os_ext::CommandExt as _;
#[cfg(unix)]
use crate::os_ext::{MetadataExt, PermissionsExt};
use crate::remote::{Connector, ssh};
use crate::user_commands::{self, Run, Runs};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::fs::Permissions;
use std::io::{self, BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
use std::os::windows::io::AsRawSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

const SOCKET: &str = "owner.sock";
/// Held by the running owner, so there's only ever one.
const LOCK: &str = "owner.lock";
/// Held by a client while it starts an owner, so two don't race to.
const STARTING: &str = "starting.lock";
/// How long a new owner waits for the client that started it.
const FIRST_CLIENT_MS: i32 = 30_000;
/// A client that stops partway through a line is dropped after this.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// What a client asks the owner, one per line.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Message {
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

/// The owner's end of its clients' connections, whoever answers them.
pub struct Post {
    /// Readable once `wake` is written to.
    woken: UnixStream,
    wake: UnixStream,
    listener: UnixListener,
    socket: PathBuf,
    clients: Vec<(u64, BufReader<UnixStream>)>,
    accepted: u64,
    /// Clients whose next line has arrived.
    waiting: Vec<u64>,
    _lock: crate::disk::Lock,
}

/// What `Post::next` waited for.
pub enum Heard {
    Line {
        client: u64,
        line: String,
    },
    Woken,
    /// The last client left, or none came.
    Alone,
}

/// The one owner's hold on its folder, before clients can reach it.
pub struct Claim {
    dir: PathBuf,
    lock: crate::disk::Lock,
}

impl Claim {
    /// Fails while another owner has `dir`.
    pub fn new(dir: &Path) -> Result<Self, String> {
        private_dir(dir)?;
        let lock = try_lock(&dir.join(LOCK)).map_err(|e| {
            if e.kind() == io::ErrorKind::WouldBlock {
                format!("Another Monodrive owner is running for {}.", dir.display())
            } else {
                format!("{}: {e}", dir.join(LOCK).display())
            }
        })?;
        Ok(Self {
            dir: dir.to_path_buf(),
            lock,
        })
    }

    pub fn listen(self) -> Result<Post, String> {
        let socket = self.dir.join(SOCKET);
        let fail = |e: io::Error| format!("{}: {e}", socket.display());
        if socket.exists() {
            // Left by an owner that crashed; with the lock held, nobody
            // listens on it.
            #[expect(
                clippy::disallowed_methods,
                reason = "the socket is the owner's own, not the user's file"
            )]
            std::fs::remove_file(&socket).map_err(fail)?;
        }
        let listener = UnixListener::bind(&socket).map_err(fail)?;
        listener.set_nonblocking(true).map_err(fail)?;
        let (woken, wake) = UnixStream::pair().map_err(|e| e.to_string())?;
        woken.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Post {
            woken,
            wake,
            listener,
            socket,
            clients: Vec::new(),
            accepted: 0,
            waiting: Vec::new(),
            _lock: self.lock,
        })
    }
}

impl Post {
    /// What wakes `next` when written to.
    pub fn waker(&self) -> Option<UnixStream> {
        self.wake.try_clone().ok()
    }

    /// The next request line, in no order among clients. Never `Alone` while
    /// `busy`; then it says `Woken` once the waker is written to.
    pub fn next(&mut self, busy: bool) -> io::Result<Heard> {
        loop {
            while let Some(client) = self.waiting.pop() {
                if let Some(line) = self.read(client) {
                    return Ok(Heard::Line { client, line });
                }
            }
            let timeout = match (self.clients.is_empty(), self.accepted > 0, busy) {
                (true, true, false) => return Ok(Heard::Alone),
                (true, false, false) => FIRST_CLIENT_MS,
                _ => -1,
            };
            let sockets: Vec<_> = [raw(&self.listener), raw(&self.woken)]
                .into_iter()
                .chain(self.clients.iter().map(|(_, client)| raw(client.get_ref())))
                .collect();
            let fds = match readable(&sockets, timeout) {
                Ok(Some(fds)) => fds,
                Ok(None) => return Ok(Heard::Alone),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let ready = self.clients.iter().zip(&fds[2..]);
            self.waiting = ready
                .filter(|(_, ready)| **ready)
                .map(|((id, _), _)| *id)
                .collect();
            if fds[0] {
                self.accept()?;
            }
            if fds[1] {
                let mut drained = [0; 64];
                while io::Read::read(&mut self.woken, &mut drained).is_ok_and(|n| n > 0) {}
                return Ok(Heard::Woken);
            }
        }
    }

    pub fn reply(&mut self, client: u64, mut line: String) {
        line.push('\n');
        let sent = self
            .clients
            .iter_mut()
            .find(|(id, _)| *id == client)
            .is_some_and(|(_, to)| to.get_mut().write_all(line.as_bytes()).is_ok());
        if !sent {
            self.forget(client);
        }
    }

    fn forget(&mut self, client: u64) {
        self.clients.retain(|(id, _)| *id != client);
    }

    /// A client's line, or `None` once it has gone.
    fn read(&mut self, client: u64) -> Option<String> {
        let mut line = String::new();
        let (_, from) = self.clients.iter_mut().find(|(id, _)| *id == client)?;
        match from.read_line(&mut line) {
            Ok(0) | Err(_) => {
                self.forget(client);
                None
            }
            Ok(_) => Some(line),
        }
    }

    fn accept(&mut self) -> io::Result<()> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(client) = accepted(stream) {
                        self.accepted += 1;
                        self.clients.push((self.accepted, client));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Post {
    /// Before the lock goes, so the next owner never finds a live socket.
    fn drop(&mut self) {
        #[expect(
            clippy::disallowed_methods,
            reason = "the socket is the owner's own, not the user's file"
        )]
        let _ = std::fs::remove_file(&self.socket);
    }
}

pub struct Owner {
    shared: Arc<Shared>,
    /// User commands' runs, which aren't file operations: nothing journals
    /// or undoes them.
    runs: Arc<Runs>,
    paths: Paths,
    post: Post,
}

impl Owner {
    /// Takes ownership of `paths.state`, settles what the last owner left
    /// unfinished, and listens. Fails while another owner has it.
    pub fn bind(paths: Paths) -> Result<Self, String> {
        Self::bind_with(paths, ssh::connector())
    }

    /// `bind`, with remote jobs reaching their sources through `connector`.
    pub fn bind_with(paths: Paths, connector: Connector) -> Result<Self, String> {
        let claim = Claim::new(&paths.state)?;
        let engine = Engine::open(paths.clone())?;
        let post = claim.listen()?;
        Ok(Self {
            runs: Runs::new(post.waker()),
            shared: Shared::with_connector(engine, post.waker(), connector),
            paths,
            post,
        })
    }

    /// Answers clients until the last one leaves and no job is going, or
    /// none comes. Requests are answered one at a time; copies and moves run
    /// as jobs on their own threads, so status keeps coming meanwhile.
    pub fn serve(mut self) -> io::Result<()> {
        loop {
            let busy = self.shared.lock().busy() || self.runs.busy();
            match self.post.next(busy)? {
                Heard::Line { client, line } => match self.answer(&line) {
                    Some(reply) => self.post.reply(client, reply),
                    None => self.post.forget(client),
                },
                Heard::Woken => {}
                Heard::Alone => return Ok(()),
            }
        }
    }

    fn answer(&self, line: &str) -> Option<String> {
        let reply = match serde_json::from_str::<Message>(line) {
            Ok(Message::Submit(submission)) => {
                let outcome = self.shared.lock().submit(submission);
                jobs::start(&self.shared);
                serde_json::to_string(&outcome)
            }
            Ok(Message::Jobs) => serde_json::to_string(&Ok::<_, String>(self.shared.lock().jobs())),
            Ok(Message::RunCommand {
                id,
                origin,
                name,
                paths,
            }) => serde_json::to_string(&self.run_command(id, origin, &name, &paths)),
            Ok(Message::Runs) => serde_json::to_string(&Ok::<_, String>(self.runs.list())),
            Ok(Message::CancelRun { run }) => serde_json::to_string(&self.runs.cancel(run)),
            Ok(Message::Origins { paths }) => {
                serde_json::to_string(&Ok::<_, String>(self.shared.lock().origins(&paths)))
            }
            Err(e) => serde_json::to_string(&Err::<Outcome, _>(format!(
                "Monodrive couldn't read the request: {e}"
            ))),
        };
        reply.ok()
    }

    /// Starts a run of the command saved as `name`, planned again here from
    /// what's saved, so nobody runs a definition that isn't.
    fn run_command(
        &self,
        id: String,
        origin: Origin,
        name: &str,
        paths: &[PathBuf],
    ) -> Result<u64, String> {
        if matches!(origin, Origin::Agent { .. }) && !super::agents_change_files(&self.paths) {
            return Err(
                "Agents can't run commands: Let agents change files is off in Monodrive's Agents settings."
                    .into(),
            );
        }
        let store = self.paths.places();
        let plan = user_commands::preview(&store.command(name)?, paths)?;
        self.runs.start(id, origin, plan)
    }
}

#[cfg(unix)]
fn raw(socket: &impl AsRawFd) -> i32 {
    socket.as_raw_fd()
}

#[cfg(windows)]
fn raw(socket: &impl AsRawSocket) -> usize {
    socket.as_raw_socket() as usize
}

/// Which of `sockets` have something to read, waiting up to `timeout` ms
/// (forever when negative); `None` when none did in time.
#[cfg(unix)]
fn readable(sockets: &[i32], timeout: i32) -> io::Result<Option<Vec<bool>>> {
    let mut fds: Vec<libc::pollfd> = sockets
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    // SAFETY: `fds` holds `fds.len()` initialized pollfds.
    match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } {
        n if n < 0 => Err(io::Error::last_os_error()),
        0 => Ok(None),
        _ => Ok(Some(fds.iter().map(|fd| fd.revents != 0).collect())),
    }
}

/// Which of `sockets` have something to read, waiting up to `timeout` ms
/// (forever when negative); `None` when none did in time.
#[cfg(windows)]
fn readable(sockets: &[usize], timeout: i32) -> io::Result<Option<Vec<bool>>> {
    use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, WSAPOLLFD, WSAPoll};
    let mut fds: Vec<WSAPOLLFD> = sockets
        .iter()
        .map(|&fd| WSAPOLLFD {
            fd,
            events: POLLRDNORM,
            revents: 0,
        })
        .collect();
    // SAFETY: `fds` holds `fds.len()` initialized WSAPOLLFDs.
    match unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout) } {
        n if n < 0 => Err(io::Error::last_os_error()),
        0 => Ok(None),
        _ => Ok(Some(fds.iter().map(|fd| fd.revents != 0).collect())),
    }
}

/// A connection from this user, ready to read; `None` from anyone else.
/// Windows' Unix sockets say nothing of the peer: only this user can reach
/// the socket, in their own `%LOCALAPPDATA%`.
fn accepted(stream: UnixStream) -> Option<BufReader<UnixStream>> {
    #[cfg(unix)]
    if crate::disk::peer_uid(&stream) != Some(euid()) {
        return None;
    }
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
    Some(BufReader::new(stream))
}

#[cfg(unix)]
fn euid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Creates `dir` if needed. `%LOCALAPPDATA%` is already the user's alone.
#[cfg(windows)]
fn private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Creates `dir` if needed and makes it this user's alone.
#[cfg(unix)]
fn private_dir(dir: &Path) -> Result<(), String> {
    let fail = |e: io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(fail)?;
    if std::fs::metadata(dir).map_err(fail)?.uid() != euid() {
        return Err(format!("{}: belongs to another user.", dir.display()));
    }
    std::fs::set_permissions(dir, Permissions::from_mode(0o700)).map_err(fail)
}

/// `monodrive ops`: the owner, started by the first client that needs it.
/// Prints `ready` once clients can connect, or why it can't run.
pub fn run_owner() -> i32 {
    let owner = Paths::user()
        .ok_or_else(|| "No home folder.".to_string())
        .and_then(Owner::bind);
    let mut out = io::stdout();
    match owner {
        Err(e) => {
            let _ = writeln!(out, "{e}");
            1
        }
        Ok(owner) => {
            let _ = writeln!(out, "ready");
            let _ = out.flush();
            match owner.serve() {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("monodrive ops: {e}");
                    1
                }
            }
        }
    }
}

/// A connection to the owner, opened on the first request and kept, which
/// keeps the owner running.
pub struct Client {
    paths: Paths,
    /// The Monodrive binary, to start an owner for `Paths::user` when none
    /// is running. Without it the client only connects.
    exe: Option<PathBuf>,
    conn: Option<BufReader<UnixStream>>,
    /// Makes request ids unique across processes.
    prefix: String,
    sent: u64,
}

impl Client {
    pub fn new(paths: Paths, exe: Option<PathBuf>) -> Self {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        Self {
            paths,
            exe,
            conn: None,
            prefix: format!("{}-{started}", std::process::id()),
            sent: 0,
        }
    }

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
        self.sent += 1;
        let id = match id {
            Some(id) => format!("agent-{id}"),
            None => format!("{}-{}", self.prefix, self.sent),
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
        self.sent += 1;
        let id = format!("{}-{}", self.prefix, self.sent);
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

    /// Calls `changed` each time the owner's journal changes; see `Watch`.
    pub fn watch(&self, changed: impl Fn() + Send + 'static) -> io::Result<Watch> {
        private_dir(&self.paths.state).map_err(io::Error::other)?;
        Watch::start(&self.paths.state, JOURNAL.as_ref(), changed)
    }

    /// Sends `message`, again on a new connection if the first is lost.
    fn ask<T: for<'de> Deserialize<'de>>(&mut self, message: &Message) -> Result<T, String> {
        let mut line = serde_json::to_string(message).map_err(|e| e.to_string())?;
        line.push('\n');
        let reply = self
            .send(&line)
            .or_else(|_| {
                self.conn = None;
                self.send(&line)
            })
            .map_err(|e| format!("Monodrive's file operations aren't reachable: {e}"))?;
        serde_json::from_str::<Result<T, String>>(&reply)
            .map_err(|e| format!("Monodrive's file operations replied oddly: {e}"))?
    }

    /// Sends one line as it is and returns the owner's.
    #[cfg(feature = "test-support")]
    pub fn relay(&mut self, line: &str) -> io::Result<String> {
        self.send(&format!("{line}\n"))
    }

    fn send(&mut self, line: &str) -> io::Result<String> {
        let conn = match &mut self.conn {
            Some(conn) => conn,
            slot @ None => slot.insert(BufReader::new(connect(&self.paths, self.exe.as_deref())?)),
        };
        conn.get_mut().write_all(line.as_bytes())?;
        let mut reply = String::new();
        if conn.read_line(&mut reply)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the owner stopped",
            ));
        }
        Ok(reply)
    }
}

/// Connects to the running owner, or starts one detached and connects.
fn connect(paths: &Paths, exe: Option<&Path>) -> io::Result<UnixStream> {
    let socket = paths.state.join(SOCKET);
    if let Ok(stream) = UnixStream::connect(&socket) {
        return Ok(stream);
    }
    let Some(exe) = exe else {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "no owner is running",
        ));
    };
    private_dir(&paths.state).map_err(io::Error::other)?;
    let _starting = lock(&paths.state.join(STARTING))?;
    // Another client may have started one while this one waited.
    if let Ok(stream) = UnixStream::connect(&socket) {
        return Ok(stream);
    }
    // Its own process group and `/` as its folder, so Ctrl-C in a terminal
    // doesn't stop it and it never keeps a volume from ejecting.
    let mut owner = Command::new(exe)
        .arg("ops")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .detached()
        .spawn()?;
    let mut said = String::new();
    if let Some(out) = owner.stdout.take() {
        BufReader::new(out).read_line(&mut said)?;
    }
    // Reaped when it exits, so it never lingers as a zombie.
    std::thread::spawn(move || owner.wait());
    match said.trim() {
        "ready" => UnixStream::connect(&socket),
        "" => Err(io::Error::other("the owner didn't start")),
        why => Err(io::Error::other(why.to_string())),
    }
}
