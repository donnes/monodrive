//! What each window had open, saved as JSON in the support folder so a relaunch
//! comes back to it. Only `run` turns saving on, so tests and `monodrive <folder>`
//! leave the file as it is. A file from another version or one that doesn't read
//! means starting fresh, and saving replaces it.

use crate::preferences::{Frame, GroupBy, View};
use gpui::{App, Global, Task};
use monodrive_core::disk;
use monodrive_core::entries::Sort;
use monodrive_core::places::Favorite;
use monodrive_core::remote::RemotePath;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const VERSION: u32 = 1;
const SAVE_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    version: u32,
    pub windows: Vec<WindowState>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub tabs: Vec<TabState>,
    pub active: usize,
    pub frame: Option<Frame>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    /// One or two.
    pub panes: Vec<PaneState>,
    pub second_focused: bool,
    pub ratio: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneState {
    pub history: Vec<StopState>,
    pub at: usize,
    pub view: View,
    pub sort: Sort,
    #[serde(default)]
    pub group: Option<GroupBy>,
}

/// A place in a pane's history. The folder is kept as a favorite is, by volume
/// identity, so it's never another drive's that took the path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StopState {
    pub place: Favorite,
    #[serde(alias = "recents", deserialize_with = "shows_or_older")]
    pub shows: Shows,
    /// The server folder shown in front of `place`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteAt>,
}

/// A folder on a saved server: where it starts, until the server has said
/// where that is, then the folder itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAt {
    Start(String),
    At(RemotePath),
}

impl RemoteAt {
    pub fn source(&self) -> &str {
        match self {
            Self::Start(source) => source,
            Self::At(path) => path.source(),
        }
    }
}

/// What a place in the history shows: its folder, or a page in front of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shows {
    #[default]
    Folder,
    Recents,
    Overview,
    Worktrees,
    /// AirDrop's page. Saved as the folder, so a launch never looks for
    /// people nearby.
    AirDrop,
    /// LocalSend's devices nearby. Saved as the folder, so a launch never
    /// looks for them.
    LocalSend,
    /// The copies of each other in `folder`, which reads every file there.
    /// Saved as the folder, so a launch never starts that read.
    Duplicates,
    /// A folder inside a ZIP archive, read only. Saved as the folder that
    /// holds the archive, so it's never saved itself.
    Archive,
    /// A folder on a server, which `StopState::remote` names.
    Remote,
}

/// Sessions saved before Overview said `"recents": true`.
fn shows_or_older<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Shows, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Older(bool),
        Now(Shows),
    }
    Ok(match Saved::deserialize(from)? {
        Saved::Older(true) => Shows::Recents,
        Saved::Older(false) => Shows::Folder,
        Saved::Now(shows) => shows,
    })
}

impl Session {
    pub fn of(windows: Vec<WindowState>) -> Self {
        Self {
            version: VERSION,
            windows,
        }
    }
}

/// `bytes` as a session, with anything that can't be opened left out; `None` if
/// nothing can be.
pub fn decode(bytes: &[u8]) -> Option<Session> {
    let mut session: Session = serde_json::from_slice(bytes).ok()?;
    if session.version != VERSION {
        return None;
    }
    for window in &mut session.windows {
        for tab in &mut window.tabs {
            tab.panes.retain(|pane| !pane.history.is_empty());
            tab.panes.truncate(2);
            for pane in &mut tab.panes {
                pane.at = pane.at.min(pane.history.len() - 1);
            }
            tab.second_focused &= tab.panes.len() == 2;
            tab.ratio = if tab.ratio.is_finite() {
                tab.ratio.clamp(0.1, 0.9)
            } else {
                0.5
            };
        }
        window.tabs.retain(|tab| !tab.panes.is_empty());
        window.active = window.active.min(window.tabs.len().saturating_sub(1));
    }
    session.windows.retain(|window| !window.tabs.is_empty());
    (!session.windows.is_empty()).then_some(session)
}

pub fn load(path: &Path) -> Option<Session> {
    decode(&std::fs::read(path).ok()?)
}

pub fn save(path: &Path, session: &Session) {
    let Ok(json) = serde_json::to_vec_pretty(session) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = disk::replace_file(path, &json);
}

/// Where the session goes, and each open window's state as last said.
struct Store {
    path: PathBuf,
    windows: Vec<(u64, WindowState)>,
    /// The last window to close while no other was open. It's the session
    /// until another opens, so quitting comes back to it.
    last_closed: Option<WindowState>,
    pending: Task<()>,
}
impl Global for Store {}

impl Store {
    fn session(&self) -> Session {
        let mut windows: Vec<_> = self
            .windows
            .iter()
            .map(|(_, state)| state.clone())
            .collect();
        if windows.is_empty() {
            windows.extend(self.last_closed.clone());
        }
        Session::of(windows)
    }
}

pub fn path() -> Option<PathBuf> {
    Some(monodrive_core::support_dir()?.join("windows.json"))
}

/// Turns saving on.
pub fn init(path: PathBuf, cx: &mut App) {
    cx.set_global(Store {
        path,
        windows: Vec::new(),
        last_closed: None,
        pending: Task::ready(()),
    });
    // A save still waiting when the app quits would be lost.
    cx.on_app_quit(|cx| {
        let store = cx.global::<Store>();
        let (path, session) = (store.path.clone(), store.session());
        async move { save(&path, &session) }
    })
    .detach();
}

/// Saving is on.
pub fn enabled(cx: &App) -> bool {
    cx.has_global::<Store>()
}

/// Keeps what window `key` has open, and saves shortly after, off the UI thread.
pub fn update(key: u64, state: WindowState, cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let store = cx.global_mut::<Store>();
    match store.windows.iter_mut().find(|(window, _)| *window == key) {
        Some((_, kept)) if *kept == state => return,
        Some((_, kept)) => *kept = state,
        None => store.windows.push((key, state)),
    }
    schedule(cx);
}

/// Window `key` closed. If no browser is left, even with onboarding still
/// open, its state stays, so quitting comes back to it; any other is gone for
/// good.
pub fn forget(key: u64, browsers_left: bool, cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let store = cx.global_mut::<Store>();
    let closed = store.windows.iter().position(|(window, _)| *window == key);
    let Some(closed) = closed.map(|at| store.windows.remove(at).1) else {
        return;
    };
    if !browsers_left {
        store.last_closed = Some(closed);
    }
    schedule(cx);
}

/// The state of the last window to close, if it's the session now.
pub fn last_closed(cx: &App) -> Option<WindowState> {
    let store = cx.try_global::<Store>()?;
    store
        .windows
        .is_empty()
        .then(|| store.last_closed.clone())
        .flatten()
}

/// Replacing the pending save drops it, so only the last change is written.
fn schedule(cx: &mut App) {
    let timer = cx.background_executor().timer(SAVE_DELAY);
    let store = cx.global::<Store>();
    let (path, session) = (store.path.clone(), store.session());
    let pending = cx.background_executor().spawn(async move {
        timer.await;
        save(&path, &session);
    });
    cx.global_mut::<Store>().pending = pending;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(at: usize, stops: usize) -> PaneState {
        PaneState {
            history: (0..stops)
                .map(|ix| StopState {
                    place: Favorite {
                        path: format!("/stop/{ix}").into(),
                        volume: None,
                    },
                    shows: Shows::Folder,
                    remote: None,
                })
                .collect(),
            at,
            view: View::List,
            sort: Sort::default(),
            group: None,
        }
    }

    #[test]
    fn a_session_from_before_the_overview_still_opens_on_recents() {
        let saved = br#"{"version":1,"windows":[{"tabs":[{"panes":[{"history":[
            {"place":{"path":"/a"},"recents":true},
            {"place":{"path":"/b"},"recents":false},
            {"place":{"path":"/c"},"shows":"overview"}
        ],"at":0,"view":"list","sort":{"by":"name","ascending":true}}],
        "second_focused":false,"ratio":0.5}],"active":0,"frame":null}]}"#;
        let session = decode(saved).unwrap();
        let shows: Vec<Shows> = session.windows[0].tabs[0].panes[0]
            .history
            .iter()
            .map(|stop| stop.shows)
            .collect();
        assert_eq!(shows, [Shows::Recents, Shows::Folder, Shows::Overview]);
    }

    #[test]
    fn a_file_that_is_old_or_broken_means_starting_fresh() {
        assert_eq!(decode(b"not json"), None);
        assert_eq!(decode(b"{}"), None);
        let tab = TabState {
            panes: vec![pane(0, 1)],
            second_focused: false,
            ratio: 0.5,
        };
        let window = WindowState {
            tabs: vec![tab],
            active: 0,
            frame: None,
        };
        let session = Session::of(vec![window]);
        let bytes = serde_json::to_vec(&session).unwrap();
        assert_eq!(decode(&bytes), Some(session.clone()));
        let older = Session {
            version: VERSION + 1,
            ..session
        };
        assert_eq!(decode(&serde_json::to_vec(&older).unwrap()), None);
    }

    #[test]
    fn what_can_not_be_opened_is_left_out_and_positions_stay_inside() {
        let window = WindowState {
            tabs: vec![
                TabState {
                    panes: vec![pane(0, 0)],
                    second_focused: false,
                    ratio: 0.5,
                },
                TabState {
                    panes: vec![pane(9, 2), pane(0, 0), pane(0, 1), pane(0, 1)],
                    second_focused: true,
                    ratio: f32::NAN,
                },
            ],
            active: 7,
            frame: None,
        };
        let bytes = serde_json::to_vec(&Session::of(vec![window])).unwrap();
        // NaN isn't JSON, so serde writes null and the whole file is refused.
        assert_eq!(decode(&bytes), None);
        let fixed = String::from_utf8(bytes).unwrap().replace("null,\"at", "");
        let fixed = fixed.replace("\"ratio\":null", "\"ratio\":2.0");
        let session = decode(fixed.as_bytes()).unwrap();
        let window = &session.windows[0];
        assert_eq!((window.tabs.len(), window.active), (1, 0));
        let tab = &window.tabs[0];
        assert_eq!((tab.panes.len(), tab.panes[0].at, tab.ratio), (2, 1, 0.9));
    }

    #[test]
    fn saving_replaces_the_file_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("support/windows.json");
        let session = Session::of(vec![WindowState {
            tabs: vec![TabState {
                panes: vec![pane(0, 1)],
                second_focused: false,
                ratio: 0.5,
            }],
            active: 0,
            frame: None,
        }]);
        save(&path, &session);
        assert_eq!(load(&path), Some(session));
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|item| item.unwrap().file_name())
            .collect();
        assert_eq!(names, ["windows.json"]);
    }
}
