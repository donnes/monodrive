//! Open With: the apps the system says can open a file, its default one,
//! opening files with a chosen app, and changing the default for a file's
//! type. Only the window offers these; an agent opens files itself.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// As the system shows it: without `.app` on macOS, the desktop entry's
    /// `Name` on Linux, and the registration's friendly name on Windows.
    pub name: String,
    /// The bundle identifier on macOS, the desktop file ID, such as
    /// `org.gnome.TextEditor.desktop`, on Linux, and the ProgID or the
    /// program's name, such as `notepad.exe`, on Windows.
    pub bundle_id: Option<String>,
    /// The app bundle on macOS, its `.desktop` file on Linux, and its
    /// program on Windows, or for a packaged app, its ProgID's key.
    pub path: PathBuf,
}

#[cfg_attr(target_os = "macos", path = "apps/macos.rs")]
#[cfg_attr(target_os = "linux", path = "apps/linux.rs")]
#[cfg_attr(windows, path = "apps/windows.rs")]
mod platform;
#[cfg(target_os = "linux")]
pub use platform::icon_names;
#[cfg(target_os = "linux")]
pub(crate) use platform::mime_by_name;
pub use platform::{can_open, default_for, make_default, open_with, with_bundle_id};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_file_has_apps_to_open_it_and_a_default_among_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "hello").unwrap();
        let apps = can_open(&file);
        let default = default_for(&file).expect("a default app for .txt");
        assert!(apps.contains(&default), "{default:?} not in {apps:?}");
        assert!(
            !default.name.ends_with(".app") && default.bundle_id.is_some(),
            "{default:?}"
        );
    }
}
