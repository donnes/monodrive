//! Open With: the apps the system says can open a file, its default one,
//! opening files with a chosen app, and changing the default for a file's
//! type. Only the window offers these; an agent opens files itself.

#[cfg(feature = "rules")]
use std::collections::HashSet;
#[cfg(feature = "rules")]
use std::path::Path;
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
use std::path::PathBuf;

#[cfg(any(not(target_os = "linux"), feature = "rules"))]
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

#[cfg(target_os = "macos")]
#[path = "apps/macos.rs"]
mod platform;
#[cfg(all(target_os = "linux", feature = "rules"))]
#[path = "apps/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "apps/windows.rs"]
mod platform;
#[cfg(all(target_os = "linux", feature = "rules"))]
pub(crate) use platform::mime_by_name;
#[cfg(target_os = "macos")]
pub use platform::reveal_in_finder;
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub use platform::{can_open, default_for, make_default, open_with, with_bundle_id};
#[cfg(all(target_os = "linux", feature = "rules"))]
pub use platform::{desktop_icon, globs_for, icon_names, name_matches, with_wm_class};

/// The apps Open With offers.
#[cfg(feature = "rules")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offered {
    /// A to Z, the default first.
    pub apps: Vec<App>,
    /// Whether the first app is the default for every file.
    pub has_default: bool,
}

/// The apps that can open all of `files`. LaunchServices answers by type and a
/// selection can be thousands of files, so regular files with an extension ask
/// once per extension. A link, a folder or a file with no extension may be any
/// type, so each of those asks for itself. Reads the disk.
#[cfg(feature = "rules")]
pub fn offered(
    files: &[PathBuf],
    can_open: impl Fn(&Path) -> Vec<App>,
    default_for: impl Fn(&Path) -> Option<App>,
) -> Offered {
    let mut seen = HashSet::new();
    let of_each: Vec<&PathBuf> = files
        .iter()
        .filter(|file| {
            let regular = std::fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file());
            match file.extension().filter(|_| regular) {
                Some(extension) => seen.insert(extension.to_string_lossy().to_lowercase()),
                None => true,
            }
        })
        .collect();
    let Some((first, rest)) = of_each.split_first() else {
        return Offered::default();
    };
    let mut apps = can_open(first);
    let mut default = default_for(first);
    for file in rest {
        let also = can_open(file);
        apps.retain(|app| also.iter().any(|other| other.path == app.path));
        if default_for(file).map(|app| app.path) != default.as_ref().map(|d| d.path.clone()) {
            default = None;
        }
    }
    apps.sort_by_key(|app| app.name.to_lowercase());
    apps.dedup_by(|a, b| a.path == b.path);
    let default_at = default.and_then(|d| apps.iter().position(|app| app.path == d.path));
    if let Some(at) = default_at {
        apps[..=at].rotate_right(1);
    }
    Offered {
        apps,
        has_default: default_at.is_some(),
    }
}

#[cfg(all(test, any(not(target_os = "linux"), feature = "rules")))]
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
