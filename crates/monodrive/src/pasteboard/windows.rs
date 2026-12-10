use gpui::Global;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

/// The files Copy put on the clipboard, kept in this process: Explorer's
/// clipboard isn't read or written yet.
#[derive(Default)]
pub struct Pasteboard {
    copied: Mutex<Vec<PathBuf>>,
}
impl Global for Pasteboard {}

impl Pasteboard {
    pub fn general() -> Self {
        Self::default()
    }

    /// A clipboard of its own, which nothing else reads.
    #[cfg(test)]
    pub fn unique() -> Self {
        Self::default()
    }

    /// Replaces what's on the clipboard with these files.
    pub fn write_files(&self, paths: &[PathBuf]) {
        *self.copied.lock().unwrap_or_else(PoisonError::into_inner) = paths.to_vec();
    }

    /// The files Copy put on the clipboard.
    pub fn files(&self) -> Vec<PathBuf> {
        self.copied
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
