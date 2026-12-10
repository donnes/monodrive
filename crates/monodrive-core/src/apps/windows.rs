//! Open With on Windows: opening files with a chosen program. Which apps
//! can open a type, and its default, aren't read yet.

use super::App;
use std::path::{Path, PathBuf};

pub fn can_open(_file: &Path) -> Vec<App> {
    Vec::new()
}

pub fn default_for(_file: &Path) -> Option<App> {
    None
}

pub fn with_bundle_id(_id: &str) -> Option<App> {
    None
}

/// Opens `files` in the program at `app`.
pub fn open_with(files: &[PathBuf], app: &Path) -> Result<(), String> {
    std::process::Command::new(app)
        .args(files)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{}: it couldn't be opened: {e}", app.display()))
}

pub fn make_default(app: &Path, _like: &Path) -> Result<(), String> {
    Err(format!(
        "{}: changing the default app isn't available on Windows yet",
        app.display()
    ))
}
