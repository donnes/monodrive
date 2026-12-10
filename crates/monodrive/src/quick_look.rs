//! Quick Look through AppKit's shared `QLPreviewPanel`, which previews
//! whatever the first responder accepting control of it hands over. A small
//! responder after the window does that: it gives the panel the files' URLs,
//! and passes back the keys the panel doesn't use, so ↑ and ↓ still move
//! the selection. The panel loads previews itself, off the main thread, but
//! opening spins a nested run loop until the first preview loads, and GPUI's
//! tasks run in it. So it opens from a task of its own: inside an action or a
//! draw the app is already borrowed, and the first task to run panics.
//!
//! Linux has no such panel; there the pane's own preview is all there is.

use crate::selection::Selection;
use crate::workspace;
use monodrive_core::entries::{Entry, Kind};
use std::path::PathBuf;

#[cfg_attr(target_os = "macos", path = "quick_look/macos.rs")]
#[cfg_attr(target_os = "linux", path = "quick_look/linux.rs")]
#[cfg_attr(windows, path = "quick_look/windows.rs")]
mod platform;
pub use platform::Panel;

/// Whether this platform has the system's panel.
pub const AVAILABLE: bool = cfg!(target_os = "macos");

/// What the panel shows: the selection in the order shown, without its plain
/// folders, each path with whether it's a package, and the one in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub items: Vec<(PathBuf, bool)>,
    pub index: usize,
}

impl Preview {
    /// The selection's preview, in front on the cursor's entry when that's
    /// selected; `None` with nothing in it to preview. A folder has none, but a
    /// package such as a Pages document or an app does.
    pub fn of(selection: &Selection, entries: &[Entry]) -> Option<Self> {
        let item = |entry: &Entry| (entry.path.clone(), entry.kind == Kind::Dir);
        let previewable =
            |entry: &Entry| entry.kind != Kind::Dir || workspace::is_package(&entry.path);
        // One entry is the usual case, and needn't look up every row.
        if let Some(only) = selection.only() {
            let entry = entries
                .iter()
                .find(|entry| entry.path == only)
                .filter(|entry| previewable(entry))?;
            return Some(Self {
                items: vec![item(entry)],
                index: 0,
            });
        }
        let mut selected = selection.in_order(entries);
        selected.retain(|entry| previewable(entry));
        let index = selection
            .cursor()
            .and_then(|cursor| selected.iter().position(|entry| entry.path == cursor))
            .unwrap_or(0);
        (!selected.is_empty()).then(|| Self {
            items: selected.into_iter().map(item).collect(),
            index,
        })
    }
}
