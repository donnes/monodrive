//! Updates aren't installed on Windows yet: there is no release to install.

use super::Release;
use semver::Version;
use std::path::{Path, PathBuf};

pub(super) fn asset(version: &Version) -> String {
    format!("Monodrive-{version}-windows-x86_64.zip")
}

pub fn installed_app() -> Option<PathBuf> {
    None
}

pub fn restart_into(_app: &Path) -> Option<PathBuf> {
    None
}

pub fn install(_release: &Release, _app: &Path, _progress: impl FnMut(f32)) -> Result<(), String> {
    Err("Updates aren't installed on Windows yet.".into())
}
