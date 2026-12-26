//! Standing in for the system's file manager. On macOS: other apps' Show in
//! Finder (`NSFileViewer` + login-item guard) and Open in Monodrive in Finder's
//! context menu (`docs/finder.md`). On Linux: default handler for
//! `inode/directory` (`mimeapps.list`), `org.freedesktop.FileManager1`
//! activation, and `xdg-desktop-portal` FileChooser dialogs.

#[cfg_attr(target_os = "macos", path = "finder/macos.rs")]
#[cfg_attr(target_os = "linux", path = "finder/linux.rs")]
mod platform;

#[cfg(target_os = "linux")]
pub(crate) use platform::is_default;
pub(crate) use platform::{GROUP, OFFER, set, status};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(crate) const AVAILABLE: bool = cfg!(any(target_os = "macos", target_os = "linux"));

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Viewer {
    Finder,
    Monodrive,
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    DevBuild,
    #[cfg(target_os = "macos")]
    OutsideApplications,
    #[cfg(target_os = "linux")]
    NoDesktopEntry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) viewer: Viewer,
    pub(crate) blocked: Option<Blocked>,
    pub(crate) failed: Option<String>,
    #[cfg(target_os = "linux")]
    pub(crate) dialogs: bool,
}

#[derive(Deserialize)]
pub(crate) enum Task {
    Status,
    Set { on: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct StatusView {
    pub(crate) available: bool,
    pub(crate) group: String,
    pub(crate) offer: String,
    pub(crate) is_default: bool,
    pub(crate) can_switch: bool,
    pub(crate) summary: String,
    pub(crate) failed: Option<String>,
    pub(crate) dialogs: bool,
}

impl Status {
    pub(crate) fn into_view(self) -> StatusView {
        let summary = self.summary();
        let is_default = self.viewer == Viewer::Monodrive;
        let can_switch = self.blocked.is_none();
        #[cfg(target_os = "linux")]
        let dialogs = self.dialogs;
        #[cfg(not(target_os = "linux"))]
        let dialogs = false;
        StatusView {
            available: AVAILABLE,
            group: GROUP.into(),
            offer: OFFER.into(),
            is_default,
            can_switch,
            summary,
            failed: self.failed,
            dialogs,
        }
    }
}

/// The files in the `monodrive://localsend?path=…` URL the share extension
/// opens this app with.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn to_send(url: &str) -> Option<Vec<PathBuf>> {
    let url = url::Url::parse(url).ok()?;
    if url.scheme() != "monodrive" || url.host_str() != Some("localsend") {
        return None;
    }
    let paths: Vec<PathBuf> = url
        .query_pairs()
        .filter(|(key, _)| key == "path")
        .map(|(_, path)| PathBuf::from(path.into_owned()))
        .filter(|path| path.is_absolute())
        .collect();
    (!paths.is_empty()).then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_share_extension_url_gives_back_its_paths_and_nothing_else_does() {
        let url = "monodrive://localsend?path=/Users/me/a%20b%2Bc%26d.txt&path=/Users/me/relat%C3%B3rio&path=notes.txt";
        assert_eq!(
            to_send(url),
            Some(vec![
                PathBuf::from("/Users/me/a b+c&d.txt"),
                PathBuf::from("/Users/me/relatório"),
            ])
        );
        assert_eq!(to_send("file:///Users/me/a.txt"), None);
        assert_eq!(to_send("monodrive://localsend"), None);
        assert_eq!(to_send("monodrive://other?path=/a"), None);
    }
}
