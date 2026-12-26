//! Holds back the first whole-disk crawl while onboarding is up on a Mac
//! without Full Disk Access and without a saved index, and shares the one
//! `Index` across desktop lanes. Onboarding launch rules live in
//! `app/onboarding_data.blood`.

use monodrive_core::index::{self, Index, Status};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// Why a search has no answer yet, for windows opened during onboarding.
const WAITING: &str = "Search starts when you finish setting up Monodrive.";

#[derive(Serialize)]
pub(crate) enum Event {
    IndexStatus { status: Option<Status> },
}

/// Whether the index may start yet, and the one `Index` shared across lanes.
pub(crate) struct IndexGate {
    held: AtomicBool,
    index: OnceLock<Result<Index, String>>,
}

impl IndexGate {
    pub(crate) fn system() -> Arc<Self> {
        Arc::new(Self {
            held: AtomicBool::new(false),
            index: OnceLock::new(),
        })
    }

    pub(crate) fn held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    pub(crate) fn set_held(&self, held: bool) {
        self.held.store(held, Ordering::Release);
    }

    /// Starts the index unless it has already started. Call off the UI thread.
    #[expect(
        clippy::disallowed_methods,
        reason = "the app starts the index once onboarding opens the gate"
    )]
    pub(crate) fn start(&self) -> &Result<Index, String> {
        self.index.get_or_init(Index::start)
    }

    /// The index for a search, started if the gate is open, or `WAITING` while
    /// held by onboarding.
    pub(crate) fn for_search(&self) -> Result<&Index, String> {
        if self.held() && self.index.get().is_none() {
            return Err(WAITING.into());
        }
        self.start().as_ref().map_err(Clone::clone)
    }

    /// The index, if it runs already.
    pub(crate) fn running(&self) -> Option<&Index> {
        self.index.get()?.as_ref().ok()
    }

    pub(crate) fn full_disk_access(&self) -> bool {
        index::has_full_disk_access()
    }

    pub(crate) fn status(&self) -> Option<Status> {
        Some(self.running()?.status())
    }

    /// Starts the index on a background thread once the gate is open, unless
    /// `MONODRIVE_NO_INDEX` is set in a dev build.
    pub(crate) fn spawn_start(self: &Arc<Self>, tx: crate::service::Sender) {
        if monodrive_core::DEV && std::env::var_os("MONODRIVE_NO_INDEX").is_some() {
            return;
        }
        if self.held() || self.index.get().is_some() {
            return;
        }
        let gate = Arc::clone(self);
        std::thread::Builder::new()
            .name("index-start".into())
            .spawn(move || {
                let _ = gate.start();
                tx.post(
                    0,
                    crate::service::Event::Onboarding {
                        event: Event::IndexStatus {
                            status: gate.status(),
                        },
                    },
                );
            })
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_gate_refuses_search_without_starting_index() {
        let gate = IndexGate::system();
        gate.set_held(true);
        assert!(gate.held());
        assert_eq!(gate.for_search().err().as_deref(), Some(WAITING));
        assert!(gate.running().is_none());
        gate.set_held(false);
        assert!(!gate.held());
    }
}
