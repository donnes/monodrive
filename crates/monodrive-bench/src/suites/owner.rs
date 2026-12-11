//! An owner of the fixture's own, served on a thread of this process on its
//! own `ops::Paths`, so a job never joins the user's owner or journal.

use monodrive_core::Origin;
use monodrive_core::ops::{Client, Owner, Paths, Request};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// The least time between two looks at a job: how late its end may be seen.
const PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

/// Runs requests through the owner and waits for their jobs.
pub struct Jobs {
    client: Client,
    changed: mpsc::Receiver<()>,
    _watch: monodrive_core::disk::Watch,
    _short: crate::suites::ShortPath,
}

impl Jobs {
    pub fn start(fixture: &Path) -> Result<Self, String> {
        let root = fixture.join(format!("owner-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Trash")).map_err(io(&root))?;
        let short = crate::suites::ShortPath::to(&root, "owner")?;
        let paths = Paths {
            state: short.path().join("state"),
            settings: short.path().join("settings.json"),
            trash: short.path().join("Trash"),
        };
        let owner = Owner::bind(paths.clone())?;
        std::thread::spawn(move || owner.serve());
        let client = Client::new(paths, None);
        let (tx, changed) = mpsc::channel();
        let watch = client.watch(move || {
            let _ = tx.send(());
        });
        let watch = watch.map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            changed,
            _watch: watch,
            _short: short,
        })
    }

    /// Runs `request` and, when it's a job, waits for it to end. Returns
    /// where the items went.
    pub fn run(&mut self, request: Request) -> Result<Vec<PathBuf>, String> {
        let outcome = self.client.submit(Origin::Window, request)?;
        if !outcome.job {
            return outcome.items.into_iter().map(|item| item.result).collect();
        }
        loop {
            let jobs = self.client.jobs()?;
            let found = jobs.into_iter().find(|j| j.id == outcome.op);
            let Some(found) = found else {
                return Err(format!("job {} is gone", outcome.op));
            };
            if !found.state.active() {
                return found
                    .tasks
                    .into_iter()
                    .map(|task| match task.done {
                        Some(monodrive_core::ops::Done::To(path)) => Ok(path),
                        other => Err(format!("{}: {other:?}", task.source.display())),
                    })
                    .collect();
            }
            // The journal changes when the job ends, and as each item does.
            // Asked at each change, the owner would spend the job listing
            // its tasks, which the window asks for once a second.
            let asked = std::time::Instant::now();
            self.changed.recv().map_err(|e| e.to_string())?;
            while let Some(left) = PAUSE.checked_sub(asked.elapsed()) {
                let _ = self.changed.recv_timeout(left);
            }
            while self.changed.try_recv().is_ok() {}
        }
    }
}
