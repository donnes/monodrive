//! First-launch onboarding service and `IndexGate`: holds back the first
//! whole-disk crawl on a Mac without Full Disk Access and without a saved
//! index until the access is granted or onboarding closes, and reports live
//! index progress for the sidebar foot's status bar.

use monodrive_core::index::{self, Index, Status};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// Raise it to show onboarding once more to everyone who finished this one.
pub(crate) const VERSION: u64 = 3;

/// Why a search has no answer yet, for windows opened during onboarding.
pub(crate) const WAITING: &str = "Search starts when you finish setting up Monodrive.";

#[derive(Serialize)]
pub(crate) enum Event {
    Launch {
        due: bool,
        granted: bool,
        held: bool,
        app_path: String,
        bare: bool,
    },
    IndexStatus {
        status: Option<Status>,
    },
}

/// What onboarding asks of the host, behind a trait so tests never touch real
/// permissions or start the real index.
pub(crate) trait Setup: Send + Sync {
    fn full_disk_access(&self) -> bool;
    fn saved_index(&self) -> bool;
    fn start_index(&self) -> Result<Index, String>;
    fn app(&self) -> PathBuf;
}

pub(crate) struct System;

impl Setup for System {
    fn full_disk_access(&self) -> bool {
        index::has_full_disk_access()
    }

    fn saved_index(&self) -> bool {
        index::saved()
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the app starts the index once onboarding opens the gate"
    )]
    fn start_index(&self) -> Result<Index, String> {
        Index::start()
    }

    fn app(&self) -> PathBuf {
        std::env::current_exe().map_or_else(|_| PathBuf::from("Monodrive"), |exe| app_of(&exe))
    }
}

/// The bundle `exe` runs from, or `exe` itself if it's a bare binary.
pub(crate) fn app_of(exe: &Path) -> PathBuf {
    exe.ancestors()
        .skip(1)
        .find(|dir| dir.extension().is_some_and(|ext| ext == "app"))
        .unwrap_or(exe)
        .to_path_buf()
}

pub(crate) fn is_bare(app: &Path) -> bool {
    app.extension().is_none_or(|ext| ext != "app")
}

/// Whether onboarding is due at launch. A launch on a folder or for a file
/// chooser never shows onboarding, nor does a finished install.
pub(crate) fn due(explicit_folder: bool, chooser: bool, onboarding_version: u64) -> bool {
    !explicit_folder && !chooser && onboarding_version < VERSION
}

/// Whether the index may start yet, and the one `Index` shared across queues.
/// Held only while onboarding is up on a Mac with no saved index and no Full
/// Disk Access.
pub(crate) struct IndexGate {
    setup: Arc<dyn Setup>,
    held: AtomicBool,
    index: OnceLock<Result<Index, String>>,
}

impl IndexGate {
    pub(crate) fn system() -> Arc<Self> {
        Arc::new(Self::new(Arc::new(System), false))
    }

    pub(crate) fn new(setup: Arc<dyn Setup>, held: bool) -> Self {
        Self {
            setup,
            held: AtomicBool::new(held),
            index: OnceLock::new(),
        }
    }

    /// Configures the gate at app startup and reports the onboarding launch
    /// state. Never starts the index itself.
    pub(crate) fn configure_launch(
        &self,
        explicit_folder: bool,
        chooser: bool,
        onboarding_version: u64,
    ) -> Event {
        let is_due = due(explicit_folder, chooser, onboarding_version);
        let app = self.setup.app();
        let bare = is_bare(&app);
        let app_path = app.to_string_lossy().into_owned();
        if !is_due {
            self.held.store(false, Ordering::Release);
            return Event::Launch {
                due: false,
                granted: true,
                held: false,
                app_path,
                bare,
            };
        }
        let granted = self.setup.full_disk_access();
        let held = !granted && !self.setup.saved_index();
        self.held.store(held, Ordering::Release);
        Event::Launch {
            due: true,
            granted,
            held,
            app_path,
            bare,
        }
    }

    pub(crate) fn held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    pub(crate) fn set_held(&self, held: bool) {
        self.held.store(held, Ordering::Release);
    }

    /// Starts the index unless it has already started. Call off the UI thread.
    pub(crate) fn start(&self) -> &Result<Index, String> {
        self.index.get_or_init(|| self.setup.start_index())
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
        self.setup.full_disk_access()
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
    use std::sync::atomic::AtomicUsize;

    struct FakeSetup {
        granted: AtomicBool,
        saved: bool,
        starts: AtomicUsize,
    }

    impl Setup for FakeSetup {
        fn full_disk_access(&self) -> bool {
            self.granted.load(Ordering::SeqCst)
        }

        fn saved_index(&self) -> bool {
            self.saved
        }

        fn start_index(&self) -> Result<Index, String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            Err("Nothing here starts.".into())
        }

        fn app(&self) -> PathBuf {
            "/Applications/Monodrive.app".into()
        }
    }

    #[test]
    fn the_app_is_the_bundle_a_binary_runs_from() {
        assert_eq!(
            app_of(Path::new(
                "/Applications/Monodrive.app/Contents/MacOS/monodrive"
            )),
            Path::new("/Applications/Monodrive.app")
        );
        assert_eq!(
            app_of(Path::new("/repo/target/debug/monodrive")),
            Path::new("/repo/target/debug/monodrive")
        );
        assert!(!is_bare(Path::new("/Applications/Monodrive.app")));
        assert!(is_bare(Path::new("/repo/target/debug/monodrive")));
    }

    #[test]
    fn gate_holds_back_crawl_without_access_or_saved_index_and_releases_on_open() {
        let setup = Arc::new(FakeSetup {
            granted: AtomicBool::new(false),
            saved: false,
            starts: AtomicUsize::new(0),
        });
        let gate = Arc::new(IndexGate::new(setup.clone(), false));
        let launch = gate.configure_launch(false, false, 0);
        assert!(matches!(
            launch,
            Event::Launch {
                due: true,
                granted: false,
                held: true,
                ..
            }
        ));
        assert!(gate.held());
        assert_eq!(gate.for_search().err().as_deref(), Some(WAITING));
        assert_eq!(setup.starts.load(Ordering::SeqCst), 0);

        gate.set_held(false);
        assert!(!gate.held());
        assert_eq!(
            gate.for_search().err().as_deref(),
            Some("Nothing here starts.")
        );
        assert_eq!(setup.starts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn gate_does_not_hold_when_saved_index_exists_or_folder_explicit() {
        let setup = Arc::new(FakeSetup {
            granted: AtomicBool::new(false),
            saved: true,
            starts: AtomicUsize::new(0),
        });
        let gate = IndexGate::new(setup.clone(), false);
        assert!(matches!(
            gate.configure_launch(false, false, 0),
            Event::Launch {
                due: true,
                granted: false,
                held: false,
                ..
            }
        ));
        assert!(!gate.held());

        let no_saved = Arc::new(FakeSetup {
            granted: AtomicBool::new(false),
            saved: false,
            starts: AtomicUsize::new(0),
        });
        let gate2 = IndexGate::new(no_saved, false);
        assert!(matches!(
            gate2.configure_launch(true, false, 0),
            Event::Launch {
                due: false,
                held: false,
                ..
            }
        ));
        assert!(!gate2.held());
    }
}
