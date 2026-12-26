//! The Rust owner process, which GPUI's app starts as `monodrive ops`.

use super::Engine;
use super::jobs::{self, Shared};
use crate::Origin;
use crate::ops::request::Message;
use crate::ops::{self, Claim, Heard, Outcome, Paths, Post};
use crate::remote::{Connector, ssh};
use crate::user_commands::{self, Runs};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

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
        if matches!(origin, Origin::Agent { .. }) && !ops::agents_change_files(&self.paths) {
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
