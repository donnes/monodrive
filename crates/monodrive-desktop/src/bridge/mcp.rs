//! What Blood's MCP server asks for: session state, owner submissions,
//! remote operations and edits, over one session that lasts as long as the desk.

use super::{Answer, Run, json, lock};
use crate::service::Pending;
use monodrive_core::{
    Origin, edits, localsend,
    mcp::{Code, Session, ToolError, local},
    ops, places,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Where this user's session keeps things.
    Paths,
    /// Starts the session.
    Open { paths: Paths },
    /// The local files `paths` name, for `tool`, which works on no others.
    Local { paths: Vec<String>, tool: String },
    /// Hands over the change this request holds, which a dry run showed.
    TakeHeld { skip_problems: bool },
    /// A name nobody can guess.
    NewToken,
    /// Arms a journal watcher before reading jobs.
    WatchJournal,
    /// Waits up to `wait_ms` ms for the owner's journal to change.
    WaitJournal { wait_ms: u64 },
    /// Whether copying each `(from, into)` pair shares blocks.
    Clones { pairs: Vec<(PathBuf, PathBuf)> },
    /// Renames `qualified` on its SSH server to `name`.
    RemoteRename { qualified: String, name: String },
    /// Creates `qualified` on its SSH server.
    RemoteMkdir { qualified: String },
    /// Reads the file stamp an edit starts from.
    OpenEdit { path: PathBuf },
    /// Draws an edited picture into a hidden prepared file beside `source`.
    RenderImage {
        source: PathBuf,
        steps: Vec<edits::Step>,
        extension: String,
    },
    /// Exports an edited video into a hidden prepared file beside `source`.
    RenderVideo {
        source: PathBuf,
        steps: edits::VideoRecipe,
        extension: String,
    },
    /// Removes a hidden prepared edit file that wasn't moved into place.
    DiscardEdit { path: PathBuf },
    /// Which of these SSH servers the session has open.
    Connected { ids: Vec<String> },
    /// The paths the session's index finds by name, in fsearch's own
    /// language, or `None` when no tool has started one.
    Find { name: String, limit: usize },
    /// Searches the session's index, starting it on first use.
    SearchIndex { query: String, limit: usize },
    /// Looks for nearby LocalSend devices using the session's identity.
    LocalsendLook { wait_seconds: u64 },
    /// Sends files or text to a LocalSend device using the session's identity.
    LocalsendSend {
        device: localsend::Device,
        paths: Option<Vec<PathBuf>>,
        text: Option<String>,
        pin: Option<String>,
    },
    /// Why `line` isn't JSON.
    Misread { line: String },
    /// Ejects the volume mounted at `path` for whoever asked.
    Eject { path: PathBuf, origin: Origin },
    /// Connects to an SSH server and saves it if new.
    ConnectSftp { host: String, start: Option<String> },
    /// Ends this session's connection to an SSH server.
    DisconnectSftp { id: String },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Paths {
    state: PathBuf,
    settings: PathBuf,
    trash: PathBuf,
    store: places::Store,
    /// What to run as the operation owner when none is running.
    owner: Option<PathBuf>,
}

impl Paths {
    fn user() -> Option<Self> {
        let ops::Paths {
            state,
            settings,
            trash,
        } = ops::Paths::user()?;
        Some(Self {
            state,
            settings,
            trash,
            store: places::Store::user()?,
            owner: monodrive_core::current_exe().ok(),
        })
    }

    fn client(&self) -> ops::Client {
        let paths = ops::Paths {
            state: self.state.clone(),
            settings: self.settings.clone(),
            trash: self.trash.clone(),
        };
        ops::Client::new(paths, self.owner.clone())
    }

    fn open(self) -> Session {
        Session::new(self.client(), self.store)
    }
}

/// What a tool in Blood goes on with, or the error it replies with.
#[derive(Serialize)]
pub(super) enum Tried<T> {
    Done { value: T },
    Refused { error: ToolError },
}

impl<T> From<Result<T, ToolError>> for Tried<T> {
    fn from(result: Result<T, ToolError>) -> Self {
        match result {
            Ok(value) => Self::Done { value },
            Err(error) => Self::Refused { error },
        }
    }
}

pub(super) fn tried<T: Serialize>(done: Result<T, ToolError>) -> Answer {
    json(&Tried::from(done))
}

#[cfg(target_os = "macos")]
fn render_image(source: &Path, steps: &[edits::Step], into: &Path) -> Result<(), String> {
    edits::flatten(source, steps, into).map(|_| ())
}

#[cfg(not(target_os = "macos"))]
fn render_image(_: &Path, _: &[edits::Step], _: &Path) -> Result<(), String> {
    Err("edit_image isn't available on this platform.".into())
}

#[cfg(target_os = "macos")]
fn render_video(source: &Path, steps: &edits::VideoRecipe, into: &Path) -> Result<(), String> {
    edits::export(source, steps, into, &|| false)
}

#[cfg(not(target_os = "macos"))]
fn render_video(_: &Path, _: &edits::VideoRecipe, _: &Path) -> Result<(), String> {
    Err("edit_video isn't available on this platform.".into())
}

#[derive(Serialize)]
struct SearchHit {
    name: String,
    path: String,
}

#[derive(Serialize)]
struct SearchResult {
    entries: Vec<SearchHit>,
    error: Option<String>,
}

#[derive(Serialize)]
struct WireSent {
    files: usize,
    bytes: u64,
    declined: usize,
}

/// Runs `ask` over the session `Open` started.
pub(super) fn with(run: &Run, ask: impl FnOnce(&mut Session) -> Answer) -> Answer {
    ask(lock(&run.desk.session)
        .as_mut()
        .ok_or("No MCP session is open.")?)
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Paths => {
                monodrive_core::seed_dev_support();
                json(&Paths::user().ok_or("no home folder")?)
            }
            Self::Open { paths } => {
                *lock(&run.desk.client) = Some(paths.client());
                *lock(&run.desk.session) = Some(paths.open());
                json(&())
            }
            Self::Local { paths, tool } => tried(local(&paths, &tool)),
            Self::TakeHeld { skip_problems } => {
                let Some(Pending::Operation(mut request)) = run.desk.replies.take(run.id) else {
                    return Err("There's no plan to keep.".into());
                };
                if skip_problems {
                    super::plans::settle(&mut request, &[], true)?;
                }
                json(&request)
            }
            Self::NewToken => {
                let unique = RandomState::new().hash_one(std::process::id());
                json(&format!("{unique:016x}"))
            }
            Self::WatchJournal => {
                let mut journal = lock(&run.desk.journal);
                if journal.is_none() {
                    let (tell, told) = mpsc::channel();
                    let watch = run.with_client(|client| {
                        let changed = move || {
                            let _ = tell.send(());
                        };
                        client.watch(changed).map_err(|e| e.to_string())
                    });
                    *journal = watch.ok().map(|watch| (watch, told));
                }
                if let Some((_, told)) = journal.as_ref() {
                    while told.try_recv().is_ok() {}
                }
                json(&journal.is_some())
            }
            Self::WaitJournal { wait_ms } => {
                let journal = lock(&run.desk.journal);
                let changed = journal.as_ref().is_some_and(|(_, told)| {
                    let changed = told.recv_timeout(Duration::from_millis(wait_ms)).is_ok();
                    // A job writes it once per item; one look covers them all.
                    while told.try_recv().is_ok() {}
                    changed
                });
                json(&changed)
            }
            Self::Clones { pairs } => json(
                &pairs
                    .iter()
                    .map(|(from, into)| ops::clones(from, into))
                    .collect::<Vec<_>>(),
            ),
            Self::RemoteRename { qualified, name } => with(run, |session| {
                tried(session.remote_rename(&qualified, &name))
            }),
            Self::RemoteMkdir { qualified } => {
                with(run, |session| tried(session.remote_mkdir(&qualified)))
            }
            Self::OpenEdit { path } => tried(ops::Opened::read(&path).map_err(ToolError::from)),
            Self::RenderImage {
                source,
                steps,
                extension,
            } => tried((|| -> Result<PathBuf, ToolError> {
                let folder = source
                    .parent()
                    .ok_or_else(|| ToolError::invalid("That file has no folder."))?;
                let prepared = edits::prepared_path(folder, &extension);
                if let Err(e) = render_image(&source, &steps, &prepared) {
                    edits::discard(&prepared);
                    return Err(ToolError::from(e));
                }
                Ok(prepared)
            })()),
            Self::RenderVideo {
                source,
                steps,
                extension,
            } => tried((|| -> Result<PathBuf, ToolError> {
                let folder = source
                    .parent()
                    .ok_or_else(|| ToolError::invalid("That file has no folder."))?;
                let prepared = edits::prepared_path(folder, &extension);
                if let Err(e) = render_video(&source, &steps, &prepared) {
                    edits::discard(&prepared);
                    return Err(ToolError::from(e));
                }
                Ok(prepared)
            })()),
            Self::DiscardEdit { path } => {
                edits::discard(&path);
                json(&())
            }
            Self::Connected { ids } => with(run, |session| {
                let open = |id: &String| session.is_connected(id);
                json(&ids.into_iter().filter(open).collect::<Vec<_>>())
            }),
            Self::Find { name, limit } => with(run, |session| {
                let Some(index) = session.started_index() else {
                    return json(&None::<()>);
                };
                let found = index.named(&name, limit)?;
                let paths = found.iter().filter_map(|entry| entry.path.to_str());
                json(&Some(paths.collect::<Vec<_>>()))
            }),
            Self::SearchIndex { query, limit } => with(run, |session| {
                let result = match session.index_find(&query, limit) {
                    Ok(entries) => SearchResult {
                        entries: entries
                            .into_iter()
                            .map(|(name, path)| SearchHit { name, path })
                            .collect(),
                        error: None,
                    },
                    Err(error) => SearchResult {
                        entries: Vec::new(),
                        error: Some(error),
                    },
                };
                json(&result)
            }),
            Self::LocalsendLook { wait_seconds } => with(run, |session| {
                let outcome = session
                    .localsend()
                    .map(|identity| localsend::look(identity, Duration::from_secs(wait_seconds)));
                tried(outcome)
            }),
            Self::LocalsendSend {
                device,
                paths,
                text,
                pin,
            } => with(run, |session| {
                let outcome = (|| -> Result<WireSent, ToolError> {
                    let outgoing = match (paths, text) {
                        (Some(paths), None) => localsend::Outgoing::Files(paths),
                        (None, Some(text)) => localsend::Outgoing::Text(text),
                        _ => return Err(ToolError::invalid("Pass either paths or text.")),
                    };
                    let identity = session.localsend()?;
                    let sent = localsend::send(
                        &identity,
                        &device,
                        &outgoing,
                        pin.as_deref(),
                        |_| {},
                        &localsend::Cancel::new(),
                    )
                    .map_err(|e| {
                        let code = match &e {
                            localsend::SendError::Nothing => Code::InvalidArgument,
                            localsend::SendError::NotFound(_) => Code::NotFound,
                            localsend::SendError::Declined => Code::PermissionDenied,
                            localsend::SendError::Pin { .. } => Code::AuthRequired,
                            localsend::SendError::Busy | localsend::SendError::TooManyTries => {
                                Code::Busy
                            }
                            localsend::SendError::Unreachable(_)
                            | localsend::SendError::NoAnswer => Code::Unreachable,
                            localsend::SendError::Cancelled | localsend::SendError::Failed(_) => {
                                Code::Failed
                            }
                        };
                        let error = ToolError::new(code, e.says(&device.alias));
                        match e {
                            localsend::SendError::NotFound(path) => {
                                error.at(path.display().to_string())
                            }
                            _ => error,
                        }
                    })?;
                    Ok(WireSent {
                        files: sent.files,
                        bytes: sent.bytes,
                        declined: sent.declined,
                    })
                })();
                tried(outcome)
            }),
            Self::Misread { line } => {
                let read = serde_json::from_str::<Value>(&line);
                json(&read.err().map(|e| e.to_string()))
            }
            Self::Eject { path, origin } => {
                json(&run.with_client(|client| client.eject(&path, &origin))?)
            }
            Self::ConnectSftp { host, start } => with(run, |session| {
                tried(session.connect_sftp(&host, start.as_deref()))
            }),
            Self::DisconnectSftp { id } => with(run, |session| json(&session.disconnect_sftp(&id))),
        }
    }
}
