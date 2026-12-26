//! What a session's tools share: its connections, its index once started,
//! and the plans its dry runs kept.

#[cfg(feature = "rules")]
use super::contract::{self, JobView, Method, Reply};
use super::contract::{Code, Page, ToolError};
#[cfg(feature = "rules")]
use super::tools;
use crate::Origin;
use crate::disk::{FileId, Watch};
use crate::entries::{self, Entry};
use crate::index::{self, Index, Status};
#[cfg(feature = "rules")]
use crate::localsend::{self, Device};
use crate::ops::{self, Job, Request};
#[cfg(feature = "rules")]
use crate::ops::{organize, rename};
use crate::places;
use crate::remote::{self, Connection, Connections, RemoteError, RemotePath};
#[cfg(feature = "rules")]
use crate::storage::Cleanup;
use crate::user_commands::Run;
#[cfg(feature = "rules")]
use crate::volumes::{self, Volume};
#[cfg(feature = "rules")]
use crate::worktrees::Git;
#[cfg(feature = "rules")]
use serde_json::Value;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

/// How long a call may hold its reply for a job.
#[cfg(feature = "rules")]
const MOST_WAIT: u64 = 60;

/// How many previews a session keeps, and for how long.
const PREVIEWS_KEPT: usize = 16;
const PREVIEW_LIFE: Duration = Duration::from_secs(600);

struct JournalWatch {
    _watch: Watch,
    told: Receiver<()>,
}

pub struct Session {
    /// Started on the first tool that needs it, so connecting an agent
    /// never kicks off a disk crawl by itself.
    index: Option<Result<Index, String>>,
    /// Connects to the operation owner on the first change.
    ops: ops::Client,
    /// The name the agent's MCP client gave, to attribute its changes.
    pub(super) client: Option<String>,
    #[cfg(feature = "rules")]
    pub(super) places: places::Store,
    /// Where the startup disk's own folders are, which the Overview measures.
    #[cfg(feature = "rules")]
    pub(super) root: PathBuf,
    /// The home folder the Overview measures.
    #[cfg(feature = "rules")]
    pub(super) home: PathBuf,
    /// The volumes the Overview reads.
    #[cfg(feature = "rules")]
    pub(super) volumes: Box<dyn Fn() -> Vec<Volume> + Send>,
    /// Found on the first Git tool, and again until one is found.
    #[cfg(feature = "rules")]
    git: Option<Git>,
    /// What dry runs planned, oldest first, so a confirm runs only that.
    previews: Vec<Kept>,
    /// Each opened on the first tool that needs it; each session its own.
    pub(super) remote: Connections,
    /// This Mac's LocalSend identity, read on the first LocalSend tool.
    localsend: Option<Arc<crate::localsend::Identity>>,
    /// The LocalSend devices this session listed, which it may send to.
    #[cfg(feature = "rules")]
    nearby: Vec<Device>,
    /// The folder `list_dir` last read whole, for the pages after its first.
    listed: Option<Listed>,
    /// Watches the owner's journal so job waits wake on events, never a clock.
    journal: Option<JournalWatch>,
}

/// A folder as `list_dir` read it, and how, when it was the item `id` and its
/// own modification time was `modified`.
struct Listed {
    folder: PathBuf,
    id: FileId,
    hidden: bool,
    order: entries::Sort,
    modified: SystemTime,
    entries: Vec<Entry>,
}

struct Kept {
    token: String,
    made: Instant,
    preview: Preview,
    /// The request id that ran it, so a retry of that call reaches the
    /// owner, which answers with what it did the first time.
    ran: Option<String>,
}

/// A plan a dry run showed, kept for the confirm that runs exactly it.
#[derive(Clone)]
pub(super) enum Preview {
    #[cfg(feature = "rules")]
    Rename {
        paths: Vec<PathBuf>,
        rule: rename::Rule,
        fingerprint: rename::Fingerprint,
        skip_problems: bool,
    },
    #[cfg(feature = "rules")]
    Cleanup(Cleanup),
    #[cfg(feature = "rules")]
    Organize(Vec<organize::Group>),
    /// What the dry run of `tool`, which Blood answers, would do.
    Held {
        tool: String,
        request: Request,
    },
    Command {
        name: String,
        paths: Vec<PathBuf>,
    },
    #[cfg(feature = "rules")]
    Worktree(crate::ops::Request),
}

impl Session {
    pub fn new(ops: ops::Client, places: places::Store) -> Self {
        Self {
            index: None,
            ops,
            client: None,
            remote: Connections::new(places.clone(), remote::ssh::connector()),
            #[cfg(feature = "rules")]
            places,
            #[cfg(feature = "rules")]
            root: crate::paths::startup_disk(),
            #[cfg(feature = "rules")]
            home: std::env::var_os("HOME").map(Into::into).unwrap_or_default(),
            #[cfg(feature = "rules")]
            volumes: Box::new(volumes::list),
            previews: Vec::new(),
            #[cfg(feature = "rules")]
            git: None,
            localsend: None,
            #[cfg(feature = "rules")]
            nearby: Vec::new(),
            listed: None,
            journal: None,
        }
    }

    /// The name the agent's MCP client gave.
    pub fn named(&mut self, client: Option<String>) {
        self.client = client;
    }

    /// `tools/call`'s result for the tool `name`, or `None` when there's no
    /// such tool here.
    #[cfg(feature = "rules")]
    pub fn call(&mut self, name: &str, arguments: Value) -> Option<Value> {
        let tool = tools::TOOLS.iter().find(|tool| tool.name == name)?;
        Some(tools::answer(tool.run(self, arguments)))
    }

    /// Whether this session has the SSH server `id` open.
    pub fn is_connected(&self, id: &str) -> bool {
        self.remote.is_connected(id)
    }

    /// `page` of `folder` as `list_dir` pages it, and the cursor for the
    /// next. A page after the first of a listing by name or kind takes its
    /// rows from the listing the one before it read, while the folder is
    /// the same and its modification time says nothing was added, removed
    /// or renamed in it, and reads each row it returns again, since an edit
    /// in place leaves the folder's time alone. So paging through a big
    /// folder lists it once rather than once a page. Sizes and dates change
    /// without the folder's time, so those orders list it each page.
    pub(super) fn listed_page(
        &mut self,
        folder: &Path,
        hidden: bool,
        order: entries::Sort,
        page: &Page,
    ) -> std::io::Result<(Vec<Entry>, Option<String>)> {
        let meta = std::fs::metadata(folder)?;
        let (id, modified) = (FileId::of(&meta), meta.modified()?);
        // NTFS moves a folder's time on only some while after its items change.
        let reuse = cfg!(unix)
            && page.offset > 0
            && matches!(order.by, entries::SortBy::Name | entries::SortBy::Kind)
            && self.listed.as_ref().is_some_and(|listed| {
                listed.folder == folder
                    && listed.id == id
                    && listed.hidden == hidden
                    && listed.order == order
                    && listed.modified == modified
            });
        let listed = match self.listed.take() {
            Some(listed) if reuse => {
                // Taking read permission away changes neither the folder's
                // identity nor its time; a fresh listing would be refused.
                std::fs::File::open(folder)?;
                listed
            }
            _ => Listed {
                folder: folder.to_path_buf(),
                id,
                hidden,
                order,
                modified,
                entries: entries::list_dir(folder, hidden, order)?,
            },
        };
        let (rows, next) = page.of(&self.listed.insert(listed).entries);
        let rows = rows
            .iter()
            .map(|row| match reuse {
                true => entries::entry_at(&row.path).unwrap_or_else(|_| row.clone()),
                false => row.clone(),
            })
            .collect();
        Ok((rows, next))
    }

    pub(super) fn origin(&self) -> Origin {
        Origin::Agent {
            client: self.client.clone(),
        }
    }

    /// Runs a change through the operation owner.
    pub fn submit(
        &mut self,
        request: Request,
        request_id: Option<&str>,
    ) -> Result<ops::Outcome, ToolError> {
        let origin = self.origin();
        Ok(self.ops.submit_as(request_id, origin, request)?)
    }

    /// Arms a watcher on the owner's journal and drains stale events, before
    /// reading jobs so no write between the two is missed.
    pub fn watch_journal(&mut self) -> bool {
        if self.journal.is_none() {
            let (tell, told) = std::sync::mpsc::channel();
            if let Ok(_watch) = self.ops.watch(move || {
                let _ = tell.send(());
            }) {
                self.journal = Some(JournalWatch { _watch, told });
            }
        }
        if let Some(journal) = &self.journal {
            while journal.told.try_recv().is_ok() {}
            true
        } else {
            false
        }
    }

    /// Waits for the owner's journal to change, up to `wait_ms` milliseconds.
    pub fn wait_journal(&mut self, wait_ms: u64) -> bool {
        let Some(journal) = &self.journal else {
            return false;
        };
        if journal
            .told
            .recv_timeout(Duration::from_millis(wait_ms))
            .is_err()
        {
            return false;
        }
        while journal.told.try_recv().is_ok() {}
        true
    }

    /// A change the owner makes at once. The call fails only when no item
    /// changed; otherwise each item says how it went.
    #[cfg(feature = "rules")]
    pub(super) fn change(
        &mut self,
        request: Request,
        request_id: Option<&str>,
    ) -> Result<Reply<contract::Change>, ToolError> {
        let outcome = self.submit(request, request_id)?;
        // Many items to the Trash run as a job; the reply waits for it.
        let change = if outcome.job {
            contract::Change::of_job(&self.wait(outcome.op, MOST_WAIT)?)
        } else {
            contract::Change::of(&outcome)
        };
        if change.failed > 0 && change.failed == change.items.len() {
            let first = &change.items[0];
            let why = change.text();
            return Err(ToolError::from(why).at(first.path.clone()));
        }
        Ok(Reply::new(change.text(), change))
    }

    /// Queues a job, waits up to `wait_seconds` for it to end, and replies
    /// with where it's got.
    #[cfg(feature = "rules")]
    pub(super) fn queue(
        &mut self,
        request: Request,
        request_id: Option<&str>,
        wait_seconds: u64,
    ) -> Result<Reply<JobView>, ToolError> {
        let outcome = self.submit(request, request_id)?;
        self.job_reply(outcome.op, wait_seconds)
    }

    /// The job `id`, once it ends or `wait_seconds` pass, whichever is first.
    #[cfg(feature = "rules")]
    pub(super) fn job_reply(
        &mut self,
        id: u64,
        wait_seconds: u64,
    ) -> Result<Reply<JobView>, ToolError> {
        let job = self.wait(id, wait_seconds)?;
        let view = JobView::of_job(&job, |source| method(&job, source));
        Ok(Reply::new(view.text(), view))
    }

    /// Waits on the owner's journal, which it writes as each item ends,
    /// never on a clock.
    #[cfg(feature = "rules")]
    fn wait(&mut self, id: u64, wait_seconds: u64) -> Result<Job, ToolError> {
        let deadline = Instant::now() + Duration::from_secs(wait_seconds.min(MOST_WAIT));
        let (tell, told) = std::sync::mpsc::channel();
        let _watch = (wait_seconds > 0)
            .then(|| {
                self.ops.watch(move || {
                    let _ = tell.send(());
                })
            })
            .and_then(Result::ok);
        loop {
            let job = self
                .ops
                .jobs()?
                .into_iter()
                .find(|job| job.id == id)
                .ok_or_else(|| ToolError::new(Code::NotFound, format!("No job {id}.")))?;
            let left = deadline.saturating_duration_since(Instant::now());
            if !job.state.active() || _watch.is_none() || left.is_zero() {
                return Ok(job);
            }
            if told.recv_timeout(left).is_err() {
                return self.wait(id, 0);
            }
            // A job writes the journal once per item; one look covers them all.
            while told.try_recv().is_ok() {}
        }
    }

    /// Refuses before anything is written when agents may not change files.
    #[cfg(feature = "rules")]
    pub(super) fn can_change(&self) -> Result<(), ToolError> {
        self.may("change files")
    }

    /// Refuses `what` when agents may not change files.
    pub fn may(&self, what: &str) -> Result<(), ToolError> {
        if self.ops.agents_change_files() {
            Ok(())
        } else {
            Err(ToolError::new(
                Code::AgentsDisabled,
                format!(
                    "Agents can't {what}: Let agents change files is off in Monodrive's Agents settings."
                ),
            ))
        }
    }

    /// Ejects the volume mounted at `mount` for this session's agent.
    pub fn eject(&mut self, mount: &Path) -> Result<String, ToolError> {
        let origin = self.origin();
        Ok(self.ops.eject(mount, &origin)?)
    }

    /// Connects to an SSH server and saves it if new.
    pub fn connect_sftp(
        &self,
        host: &str,
        start: Option<&str>,
    ) -> Result<places::Source, ToolError> {
        Ok(self.remote.add(host, start, || false)?)
    }

    /// Ends this session's connection to an SSH server.
    pub fn disconnect_sftp(&self, id: &str) -> bool {
        self.remote.disconnect(id)
    }

    /// Renames `qualified` on its SSH server to `name`.
    pub fn remote_rename(
        &self,
        qualified: &str,
        name: &str,
    ) -> Result<(String, String), ToolError> {
        let (open, at) = self.remote_at(qualified)?;
        let to = at
            .parent()
            .ok_or_else(|| ToolError::invalid(format!("{at} has no name to change.")))?
            .join(name)?;
        open.rename(&at, &to)?;
        Ok((at.to_string(), to.to_string()))
    }

    /// Creates the folder `qualified` on its SSH server.
    pub fn remote_mkdir(&self, qualified: &str) -> Result<String, ToolError> {
        let (open, at) = self.remote_at(qualified)?;
        open.mkdir(&at)?;
        Ok(at.to_string())
    }

    /// Starts the saved command `name` on `paths` for this session's agent.
    pub(super) fn run_command(
        &mut self,
        name: &str,
        paths: Vec<PathBuf>,
    ) -> Result<u64, ToolError> {
        let origin = self.origin();
        Ok(self.ops.run_command(origin, name, paths)?)
    }

    pub fn jobs(&mut self) -> Result<Vec<Job>, ToolError> {
        Ok(self.ops.jobs()?)
    }

    pub fn runs(&mut self) -> Result<Vec<Run>, ToolError> {
        Ok(self.ops.runs()?)
    }

    pub fn cancel_run(&mut self, run: u64) -> Result<(), ToolError> {
        Ok(self.ops.cancel_run(run)?)
    }

    /// Adds what a look found to the devices this session may send to,
    /// each once.
    #[cfg(feature = "rules")]
    pub(super) fn heard(&mut self, devices: &[Device]) {
        for device in devices {
            match self
                .nearby
                .iter_mut()
                .find(|known| known.fingerprint == device.fingerprint)
            {
                Some(known) => {
                    if let Some(merged) = localsend::merged(known, device.clone()) {
                        *known = merged;
                    }
                }
                None => self.nearby.push(device.clone()),
            }
        }
    }

    /// A device this session listed, by its fingerprint in any case.
    #[cfg(feature = "rules")]
    pub(super) fn nearby(&self, fingerprint: &str) -> Option<Device> {
        self.nearby
            .iter()
            .find(|device| device.fingerprint.eq_ignore_ascii_case(fingerprint))
            .cloned()
    }

    /// The connection for `qualified`, and the path; `source:` alone means
    /// where the source starts.
    pub(super) fn remote_at(
        &self,
        qualified: &str,
    ) -> Result<(Arc<Connection>, RemotePath), RemoteError> {
        if let Some(source) = qualified.strip_suffix(':') {
            let open = self.remote.connect(source)?;
            let at = open.start()?;
            return Ok((open, at));
        }
        let at = RemotePath::parse(qualified)?;
        Ok((self.remote.connect(at.source())?, at))
    }

    /// Keeps a dry run's plan under a new token, for one confirm.
    pub(super) fn keep(&mut self, preview: Preview) -> String {
        let token = format!(
            "{:016x}",
            RandomState::new().hash_one((self.previews.len(), Instant::now()))
        );
        self.previews
            .retain(|kept| kept.made.elapsed() < PREVIEW_LIFE);
        if self.previews.len() >= PREVIEWS_KEPT {
            self.previews.remove(0);
        }
        self.previews.push(Kept {
            token: token.clone(),
            made: Instant::now(),
            preview,
            ran: None,
        });
        token
    }

    /// The plan a dry run kept under `token`, until it runs. It stays kept
    /// when the owner refuses it whole, so it can be confirmed again, and a
    /// run's own request id may send it again.
    pub(super) fn kept(
        &mut self,
        token: &str,
        request_id: Option<&str>,
    ) -> Result<Preview, ToolError> {
        self.previews
            .retain(|kept| kept.made.elapsed() < PREVIEW_LIFE);
        self.previews
            .iter()
            .find(|kept| kept.token == token && (kept.ran.is_none() || kept.ran.as_deref() == request_id))
            .map(|kept| kept.preview.clone())
            .ok_or_else(|| {
                ToolError::new(
                    Code::ChangedSincePreview,
                    "No plan with that token in this session. A plan runs once, within 10 minutes; dry run again.",
                )
            })
    }

    /// Marks the plan under `token` as run by `request_id`.
    pub(super) fn spent(&mut self, token: &str, request_id: Option<&str>) {
        match request_id {
            Some(id) => self
                .previews
                .iter_mut()
                .filter(|kept| kept.token == token)
                .for_each(|kept| kept.ran = Some(id.to_owned())),
            None => self.previews.retain(|kept| kept.token != token),
        }
    }

    /// Keeps what the dry run of `tool`, which Blood answers, would do, for
    /// the one `confirm` that gives the token back.
    pub fn hold(&mut self, tool: String, request: Request) -> String {
        self.keep(Preview::Held { tool, request })
    }

    /// Submits what the dry run of `tool` held under `token`, without marking
    /// it spent yet so a failed job doesn't spend the plan.
    pub fn confirm_held(
        &mut self,
        tool: &str,
        token: &str,
        request_id: Option<&str>,
    ) -> Result<ops::Outcome, ToolError> {
        let request = match self.kept(token, request_id)? {
            Preview::Held {
                tool: held,
                request,
            } if held == tool => request,
            _ => return Err(ToolError::invalid("That token is another tool's plan.")),
        };
        self.submit(request, request_id)
    }

    /// Marks the plan under `token` as run by `request_id`.
    pub fn spend(&mut self, token: &str, request_id: Option<&str>) {
        self.spent(token, request_id);
    }

    pub fn localsend(&mut self) -> Result<Arc<crate::localsend::Identity>, ToolError> {
        if let Some(identity) = &self.localsend {
            return Ok(identity.clone());
        }
        let identity = Arc::new(crate::localsend::Identity::user().map_err(ToolError::from)?);
        self.localsend = Some(identity.clone());
        Ok(identity)
    }

    #[cfg(feature = "rules")]
    pub(super) fn git(&mut self) -> Result<Git, ToolError> {
        let git = match self.git.take() {
            Some(git) => git,
            None => Git::find()?,
        };
        self.git = Some(git.clone());
        Ok(git)
    }

    /// Searches the session's index, starting it on first use.
    pub fn index_find(
        &mut self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, String> {
        let index = self.index().map_err(|e| e.message)?;
        let entries = index.named(query, limit)?;
        Ok(entries
            .into_iter()
            .map(|entry| (entry.name, entry.path.to_string_lossy().into_owned()))
            .collect())
    }

    pub fn keep_command(&mut self, name: String, paths: Vec<PathBuf>) -> String {
        self.keep(Preview::Command { name, paths })
    }

    pub fn kept_command(&mut self, token: &str) -> Result<(String, Vec<String>), ToolError> {
        let Preview::Command { name, paths } = self.kept(token, None)? else {
            return Err(ToolError::invalid("That token is another tool's plan."));
        };
        Ok((
            name,
            paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
        ))
    }

    pub fn start_command(&mut self, name: &str, paths: Vec<PathBuf>) -> Result<Run, ToolError> {
        let run = self.run_command(name, paths)?;
        self.runs()?
            .into_iter()
            .find(|started| started.id == run)
            .ok_or_else(|| ToolError::from(format!("No run {run}.")))
    }

    pub fn confirm_command(&mut self, token: &str) -> Result<Run, ToolError> {
        let Preview::Command { name, paths } = self.kept(token, None)? else {
            return Err(ToolError::invalid("That token is another tool's plan."));
        };
        let started = self.start_command(&name, paths)?;
        self.spent(token, None);
        Ok(started)
    }

    #[cfg(feature = "rules")]
    pub(super) fn overview_env(&self) -> crate::overview::Env {
        crate::overview::Env {
            root: self.root.clone(),
            ..crate::overview::Env::new(
                self.home.clone(),
                self.ops.trash().to_path_buf(),
                self.places.clone(),
            )
        }
    }

    /// Where the index is, without starting it.
    pub fn status(&self) -> Result<Status, ToolError> {
        match &self.index {
            None => Ok(Status::not_started(index::saved())),
            Some(index) => index
                .as_ref()
                .map(Index::status)
                .map_err(|e| ToolError::new(Code::IndexUnavailable, e.clone())),
        }
    }

    /// The index if this session already started it, for tools that must
    /// never start one.
    pub fn started_index(&self) -> Option<&Index> {
        self.index.as_ref().and_then(|index| index.as_ref().ok())
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "each agent session's server starts the index on its first search"
    )]
    pub(super) fn index(&mut self) -> Result<&Index, ToolError> {
        self.index
            .get_or_insert_with(Index::start)
            .as_ref()
            .map_err(|e| ToolError::new(Code::IndexUnavailable, e.clone()))
    }
}

/// How a finished copy's data was written. Copies to or from a server
/// never clone; moves and archives aren't copies.
#[cfg(feature = "rules")]
fn method(job: &Job, source: &Path) -> Option<Method> {
    match job.kind {
        ops::JobKind::Copy if ops::clones(source, &job.into) => Some(Method::Clone),
        ops::JobKind::Copy | ops::JobKind::Download | ops::JobKind::Upload => Some(Method::Copy),
        _ => None,
    }
}
