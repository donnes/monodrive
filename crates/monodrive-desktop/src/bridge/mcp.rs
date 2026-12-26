//! What Blood's MCP server asks for, over one session that lasts as long as the
//! desk.

use super::{Answer, Run, files::Session, json, lock};
use monodrive_core::{ops, places};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    sync::mpsc,
    time::Duration,
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Where this user's session keeps things.
    Paths,
    /// Starts the session.
    Open { paths: Paths },
    /// A name nobody can guess.
    NewToken,
    /// Arms a journal watcher before reading jobs.
    WatchJournal,
    /// Waits up to `wait_ms` ms for the owner's journal to change.
    WaitJournal { wait_ms: u64 },
    /// Whether copying each `(from, into)` pair shares blocks.
    Clones { pairs: Vec<(PathBuf, PathBuf)> },
    /// Why `line` isn't JSON.
    Misread { line: String },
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
                *lock(&run.desk.session) = Some(Session::default());
                json(&())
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
            Self::Misread { line } => {
                let read = serde_json::from_str::<Value>(&line);
                json(&read.err().map(|e| e.to_string()))
            }
        }
    }
}
