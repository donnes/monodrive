//! How Blood asks `monodrive_core` for something: one blocking call, from any
//! of Blood's threads, answered with core's own types. Each module takes one
//! area's asks. Wording, sorting, grouping and sequencing belong to Blood.

pub(crate) mod archives;
mod browse;
mod changes;
mod disk;
pub(crate) mod edits;
mod files;
mod host;
mod linux;
mod localsend;
mod markdown;
mod mcp;
pub(crate) mod media;
mod names;
mod notices;
mod overview;
mod owner;
pub(crate) mod plans;
mod proc;
mod remote;
mod settings;
mod sharing;
mod space;

use crate::{
    onboarding::IndexGate,
    platform,
    service::{Event, PagesEvent, Sender},
};
use monodrive_core::{
    disk::Watch,
    entries::Entry,
    ops,
    servers::Cancel,
    sizes::{self, Sizes},
    storage::Progress,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

#[derive(Deserialize)]
enum Ask {
    Archives { ask: archives::Ask },
    Browse { ask: browse::Ask },
    Changes { ask: changes::Ask },
    Disk { ask: disk::Ask },
    Edits { ask: edits::Ask },
    Files { ask: files::Ask },
    LocalSend { ask: localsend::Ask },
    Host { ask: host::Ask },
    Linux { ask: linux::Ask },
    Markdown { ask: markdown::Ask },
    Mcp { ask: mcp::Ask },
    Media { ask: media::Ask },
    Names { ask: names::Ask },
    Notices { ask: notices::Ask },
    Overview { ask: overview::Ask },
    Owner { ask: owner::Ask },
    Plans { ask: plans::Ask },
    Proc { ask: proc::Ask },
    Remote { ask: remote::Ask },
    Settings { ask: settings::Ask },
    Sharing { ask: sharing::Ask },
    Space { ask: space::Ask },
}

impl Ask {
    /// Gives back what an earlier ask took, which a cancelled run still has to.
    fn releases(&self) -> bool {
        match self {
            Self::Proc { ask } => ask.releases(),
            Self::Remote { ask } => ask.releases(),
            _ => false,
        }
    }
}

/// Core's answer as JSON, or as a frame of bytes where JSON would be slow.
type Answer = Result<Vec<u8>, String>;

fn json(value: &impl Serialize) -> Answer {
    serde_json::to_vec(value).map_err(|e| e.to_string())
}

fn absolute(path: &Path) -> Result<&Path, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{}: paths must be absolute.", path.display()))
    }
}

/// An absolute path that opens without a privacy prompt.
fn allowed(path: &Path) -> Result<&Path, String> {
    if sizes::needs_consent(absolute(path)?) {
        return Err("Open this folder to grant access first.".into());
    }
    Ok(path)
}

/// What the calls of one attached desktop share.
pub(crate) struct Desk {
    replies: Sender,
    gate: Arc<IndexGate>,
    localsend: localsend::State,
    sizes: Arc<Sizes>,
    client: Mutex<Option<ops::Client>>,
    window: Arc<AtomicU64>,
    runs: Mutex<HashMap<u64, Stop>>,
    scans: Mutex<HashMap<u64, Arc<Progress>>>,
    /// The owner's journal, once a wait for a job watches it, and what tells of
    /// its changes.
    journal: Mutex<Option<(Watch, mpsc::Receiver<()>)>>,
    /// An agent's session, for a desk that serves MCP instead of windows.
    session: Mutex<Option<files::Session>>,
    /// The operation owner, for a desk that serves its clients.
    owner: owner::State,
    /// Running child processes, keyed by id.
    proc: proc::Table,
    /// Child processes, local file handles and locks for Blood's SFTP client.
    remote: remote::State,
    /// Open canvases for Blood's picture and video edit lanes.
    edits: edits::State,
    /// Live media players for Blood's media lane.
    media: media::State,
    /// Single-instance handle, OS watches and Linux portal dialogs.
    host: host::Host,
}

/// What a `Dismiss` stops a request's calls with. A mount takes its own.
#[derive(Clone, Default)]
struct Stop {
    progress: Arc<Progress>,
    mount: Arc<Cancel>,
}

impl Stop {
    fn now(&self) {
        self.progress.cancel();
        self.mount.cancel();
    }
}

/// The window's request a call is part of, by the id it's dismissed with.
struct Run<'a> {
    id: u64,
    desk: &'a Desk,
    progress: Arc<Progress>,
    mount: Arc<Cancel>,
    /// What `core.Ask.Carry` carried.
    bytes: &'a [u8],
}

impl Run<'_> {
    /// Keeps a reviewed change, unless the window already dismissed it. Its
    /// `Dismiss` cancels the run before it drops what's held.
    fn hold(&self, change: String) {
        self.desk.replies.hold(self.id, change);
        if self.progress.is_cancelled() {
            self.desk.replies.take(self.id);
        }
    }

    /// The progress of a scan that says how far it is and that `Desk::stop`
    /// ends early, keeping what it found.
    fn scan(&self) -> Arc<Progress> {
        let scan = self.desk.scan(self.id);
        if self.progress.is_cancelled() {
            scan.cancel();
        }
        scan
    }

    fn with_client<T>(
        &self,
        run: impl FnOnce(&mut ops::Client) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut guard = lock(&self.desk.client);
        let client = match guard.as_mut() {
            Some(client) => client,
            None => {
                let paths = ops::Paths::user().ok_or("Couldn’t locate the operation journal.")?;
                guard.insert(ops::Client::new(paths, monodrive_core::current_exe().ok()))
            }
        };
        run(client)
    }
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Desk {
    pub(crate) fn new(
        replies: Sender,
        gate: Arc<IndexGate>,
        sizes: Arc<Sizes>,
        window: Arc<AtomicU64>,
    ) -> Self {
        Self {
            replies,
            gate,
            localsend: localsend::State::default(),
            sizes,
            client: Mutex::default(),
            window,
            runs: Mutex::default(),
            scans: Mutex::default(),
            journal: Mutex::default(),
            session: Mutex::default(),
            owner: owner::State::default(),
            proc: proc::Table::default(),
            remote: remote::State::default(),
            edits: edits::State::default(),
            media: media::State::default(),
            host: host::Host::default(),
        }
    }

    pub(crate) fn dismiss(&self, token: u64) {
        self.replies.take(token);
    }

    pub(crate) fn post_done(&self, id: u64) {
        self.replies.post(id, Event::Done);
    }

    pub(crate) fn cancel(&self, run: u64) {
        if let Some(stop) = lock(&self.runs).get(&run) {
            stop.now();
        }
        if let Some(scan) = lock(&self.scans).get(&run) {
            scan.cancel();
        }
    }

    fn stop(&self, run: u64) {
        if lock(&self.runs).contains_key(&run) {
            self.scan(run).cancel();
        }
    }

    fn scan(&self, run: u64) -> Arc<Progress> {
        let replies = &self.replies;
        let start = || {
            let replies = replies.clone();
            Arc::new_cyclic(|scan: &Weak<Progress>| {
                let scan = scan.clone();
                Progress::notifying(move || {
                    if let Some(scan) = scan.upgrade() {
                        let (items, read) = (scan.items(), scan.read());
                        let event = PagesEvent::DuplicatesProgress { items, read };
                        replies.post(run, Event::Pages { event });
                    }
                })
            })
        };
        Arc::clone(lock(&self.scans).entry(run).or_insert_with(start))
    }

    /// What the index finds by name, in fsearch's own language, if it's
    /// running: the agent's own in its session, the window's anywhere else.
    fn find(&self, words: &str, limit: usize) -> Option<Result<Vec<Entry>, String>> {
        match lock(&self.session).as_ref() {
            Some(session) => Some(session.index()?.named(words, limit)),
            None => Some(self.gate.running()?.named(words, limit)),
        }
    }

    /// `None` once the run is cancelled, whatever core answered.
    fn answer(&self, id: u64, packet: &[u8]) -> Option<Answer> {
        let Stop { progress, mount } = lock(&self.runs).get(&id)?.clone();
        let (ask, bytes) = unpacked(packet);
        let ask = serde_json::from_slice::<Ask>(ask).map_err(|e| e.to_string());
        if progress.is_cancelled() && !ask.as_ref().is_ok_and(Ask::releases) {
            return None;
        }
        let run = Run {
            bytes,
            id,
            desk: self,
            progress,
            mount,
        };
        let answer = catch_unwind(AssertUnwindSafe(|| match ask? {
            Ask::Archives { ask } => ask.answer(&run),
            Ask::Browse { ask } => ask.answer(&run),
            Ask::Changes { ask } => ask.answer(&run),
            Ask::Disk { ask } => ask.answer(&run),
            Ask::Edits { ask } => ask.answer(&run),
            Ask::Files { ask } => ask.answer(&run),
            Ask::LocalSend { ask } => ask.answer(&run),
            Ask::Host { ask } => ask.answer(&run),
            Ask::Linux { ask } => ask.answer(&run),
            Ask::Markdown { ask } => ask.answer(&run),
            Ask::Mcp { ask } => ask.answer(&run),
            Ask::Media { ask } => ask.answer(&run),
            Ask::Names { ask } => ask.answer(),
            Ask::Notices { ask } => ask.answer(),
            Ask::Overview { ask } => ask.answer(),
            Ask::Owner { ask } => self.owner.answer(ask, run.bytes),
            Ask::Plans { ask } => ask.answer(&run),
            Ask::Proc { ask } => self.proc.answer(ask),
            Ask::Remote { ask } => self.remote.answer(ask, &run),
            Ask::Settings { ask } => ask.answer(&run),
            Ask::Sharing { ask } => ask.answer(&run),
            Ask::Space { ask } => ask.answer(&run),
        }))
        .unwrap_or_else(|_| Err("The desktop service failed.".into()));
        (!run.progress.is_cancelled()).then_some(answer)
    }
}

/// An ask and the bytes it carries, as `core.packet_of` writes them.
fn unpacked(packet: &[u8]) -> (&[u8], &[u8]) {
    let Some((length, rest)) = packet
        .strip_prefix(&[0])
        .and_then(|packet| packet.split_first_chunk::<8>())
    else {
        return (packet, &[]);
    };
    let length = usize::try_from(u64::from_le_bytes(*length)).unwrap_or(usize::MAX);
    rest.split_at(length.min(rest.len()))
}

static DESKS: Mutex<BTreeMap<u64, Arc<Desk>>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(crate) fn open(desk: Arc<Desk>) -> u64 {
    monodrive_core::survive_broken_pipes();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    lock(&DESKS).insert(id, desk);
    id
}

pub(crate) fn close(id: u64) {
    if let Some(desk) = lock(&DESKS).remove(&id) {
        desk.localsend.shutdown();
        for stop in lock(&desk.runs).values() {
            stop.now();
        }
        for scan in lock(&desk.scans).values() {
            scan.cancel();
        }
        desk.host.shutdown();
    }
}

fn desk(id: u64) -> Option<Arc<Desk>> {
    lock(&DESKS).get(&id).cloned()
}

/// Blood's thread pool is as wide as the computer has cores, and a thread
/// stays taken while it's in a C call, as the window's is while it waits for
/// events. Without spare ones, background work would never run on a small
/// machine. The pool reads this when its first task starts.
#[unsafe(no_mangle)]
extern "C" fn monodrive_core_threads(least: u64) {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    if cores < least {
        // SAFETY: `main` calls this first, while the process has one thread.
        unsafe { std::env::set_var("BLOOD_THREADS", least.to_string()) };
    }
}

/// Opens a desk with no window, for `monodrive mcp`.
#[unsafe(no_mangle)]
extern "C" fn monodrive_core_open() -> u64 {
    open(Arc::new(Desk::new(
        Sender::new(|_, _| {}),
        IndexGate::system(),
        Arc::default(),
        Arc::default(),
    )))
}

/// Closes such a desk, and with it the session's index and connections.
#[unsafe(no_mangle)]
extern "C" fn monodrive_core_close(desk: u64) {
    close(desk);
}

#[unsafe(no_mangle)]
extern "C" fn monodrive_core_begin(desk_id: u64, run: u64) {
    if let Some(desk) = desk(desk_id) {
        lock(&desk.runs).insert(run, Stop::default());
    }
}

#[unsafe(no_mangle)]
extern "C" fn monodrive_core_end(desk_id: u64, run: u64) {
    // Every request of the app's own is 0, and one may still be underway.
    if run == 0 {
        return;
    }
    if let Some(desk) = desk(desk_id) {
        lock(&desk.runs).remove(&run);
        lock(&desk.scans).remove(&run);
    }
}

/// Ends a run's scan early. What it found by then is still answered.
#[unsafe(no_mangle)]
extern "C" fn monodrive_core_stop(desk_id: u64, run: u64) {
    if let Some(desk) = desk(desk_id) {
        desk.stop(run);
    }
}

/// Has the window look at what a lane posted.
#[unsafe(no_mangle)]
extern "C" fn monodrive_core_wake(desk_id: u64) {
    if let Some(desk) = desk(desk_id) {
        platform::wake(desk.window.load(Ordering::Acquire));
    }
}

const ANSWERED: u8 = 0;
const FAILED: u8 = 1;
const CANCELLED: u8 = 2;

/// Answers an ask and says where the answer is, for `monodrive_core_take`.
#[unsafe(no_mangle)]
unsafe extern "C" fn monodrive_core_call(
    desk_id: u64,
    run: u64,
    ask: *const u8,
    len: usize,
    answer: *mut u64,
    slots: usize,
) -> u8 {
    if ask.is_null() || answer.is_null() || slots != 2 {
        return CANCELLED;
    }
    // SAFETY: Blood lends both slices for this call only.
    let (ask, answer) = unsafe {
        (
            std::slice::from_raw_parts(ask, len),
            std::slice::from_raw_parts_mut(answer, slots),
        )
    };
    let (how, bytes) = match desk(desk_id).and_then(|desk| desk.answer(run, ask)) {
        Some(Ok(bytes)) => (ANSWERED, bytes),
        Some(Err(error)) => (FAILED, error.into_bytes()),
        None => (CANCELLED, Vec::new()),
    };
    answer[1] = bytes.len() as u64;
    answer[0] = Box::into_raw(bytes.into_boxed_slice()).cast::<u8>() as u64;
    how
}

/// Copies an answer out and frees it. Takes each answer exactly once.
#[unsafe(no_mangle)]
unsafe extern "C" fn monodrive_core_take(answer: u64, out: *mut u8, len: usize) {
    // SAFETY: `answer` and `len` are what one `monodrive_core_call` gave, and
    // Blood lends `out`, of that length, for this call only.
    let bytes =
        unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(answer as *mut u8, len)) };
    if len > 0 {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, len) };
    }
}

#[cfg(test)]
mod tests;
