//! Platform integration for `monodrive-desktop`: opening files, terminals,
//! revealing items in the system file manager, single-instance handoff, and
//! Linux's `xdg-desktop-portal` FileChooser dialog service.

use std::path::{Path, PathBuf};

unsafe extern "C" {
    fn blood_ui_post_event(host: u64, kind: u64, mods: u64, a: i64, b: i64) -> u64;
}

pub(crate) fn post_event(host: u64, kind: u64, mods: u64, id: u64) {
    // Blood's thread-safe inbox rejects stale handles. HostEvent carries the node ID in two halves.
    unsafe { blood_ui_post_event(host, kind, mods, i64::from(id as u32), (id >> 32) as i64) };
}

/// Has the window whose handle `host` is run a turn, so it reads what's
/// waiting for it. Nothing listens before the first window opens.
pub(crate) fn wake(host: u64) {
    const EV_TICK: u64 = 1;
    if host != 0 {
        post_event(host, EV_TICK, 0, 0);
    }
}

#[cfg(target_os = "linux")]
mod accessibility;
pub(crate) mod appearance;
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
mod imp;

#[cfg(target_os = "macos")]
pub(crate) use imp::{
    Instance, open, open_url, reduce_motion, register, relaunch, reveal, terminal,
};
#[cfg(target_os = "linux")]
pub(crate) use imp::{Instance, register, register_chooser, sync_file_browser_bus};

/// Converts `path` to an absolute path so CLI helpers never parse a leading
/// `-` as an option flag.
pub(super) fn abs_path(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("path is empty".into());
    }
    std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(target_os = "macos")]
pub(super) fn existing_path(path: &Path) -> Result<PathBuf, String> {
    let abs = abs_path(path)?;
    std::fs::metadata(&abs).map_err(|e| format!("{}: {e}", abs.display()))?;
    Ok(abs)
}

#[cfg(target_os = "macos")]
pub(super) fn existing_entry(path: &Path) -> Result<PathBuf, String> {
    let abs = abs_path(path)?;
    std::fs::symlink_metadata(&abs).map_err(|e| format!("{}: {e}", abs.display()))?;
    Ok(abs)
}

#[cfg(target_os = "macos")]
pub(super) fn existing_dir(path: &Path) -> Result<PathBuf, String> {
    let abs = abs_path(path)?;
    let meta = std::fs::metadata(&abs).map_err(|e| format!("{}: {e}", abs.display()))?;
    if !meta.is_dir() {
        return Err(format!("{}: not a folder", abs.display()));
    }
    Ok(abs)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn missing_paths_and_non_directories_fail_before_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert!(open(&missing).is_err());
        assert!(reveal(&missing).is_err());
        assert!(terminal(&missing, None).is_err());

        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "hi").unwrap();
        let err = terminal(&file, None).unwrap_err();
        assert!(err.contains("not a folder"), "{err}");

        assert!(open(Path::new("")).is_err());
        assert!(abs_path(Path::new("-leading-dash")).unwrap().is_absolute());
    }
}
