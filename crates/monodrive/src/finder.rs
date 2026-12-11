//! Standing in for the system's file manager. On macOS: other apps' Show in
//! Finder, and Open in Monodrive in Finder's right-click menu. Both arrive as
//! files to show, which land in the window in front. `docs/finder.md` has why
//! it works this way. On Linux: being the app that opens folders, answering
//! other apps' Show in Folder over D-Bus, and taking what a second launch
//! asks for, so one copy runs. Windows has none of it.

use crate::workspace;
use gpui::{App, Global};
use std::path::{Path, PathBuf};

#[cfg_attr(target_os = "macos", path = "finder/macos.rs")]
#[cfg_attr(target_os = "linux", path = "finder/linux.rs")]
#[cfg_attr(windows, path = "finder/windows.rs")]
mod platform;
#[cfg(target_os = "macos")]
pub use platform::reveal;
pub use platform::{GROUP, OFFER, claim, set, status};

/// Whether Monodrive can become the default file browser. Where it can't,
/// nothing offers it, so `status` and `set` are never reached.
pub const AVAILABLE: bool = !cfg!(windows);

/// Who gets other apps' Show in Finder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Viewer {
    Finder,
    Monodrive,
    /// Another app, by name, or by bundle ID when it isn't installed.
    Other(String),
}

/// Why this copy can't take Show in Finder. A key naming an app that's gone
/// stops Show in Finder in every app, with nothing saying why, so only a
/// copy that stays put takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// Not built by `scripts/release`.
    DevBuild,
    /// In Downloads, on a disk image, or anywhere else it gets moved from.
    #[cfg(target_os = "macos")]
    OutsideApplications,
    /// No desktop entry names Monodrive, so the desktop can't launch it.
    #[cfg(target_os = "linux")]
    NoDesktopEntry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub viewer: Viewer,
    /// Why switching it on would do nothing. Never set while Monodrive has
    /// it: switching off always works.
    pub blocked: Option<Blocked>,
    /// Why switching it on just now failed.
    pub failed: Option<String>,
}

/// Files another app asked to see.
pub struct Request {
    paths: Vec<PathBuf>,
    from: Asker,
    /// The activation token the asking app passed, which lets the window
    /// answering it take focus on Wayland.
    token: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asker {
    /// Another app's Show in Finder, or `open -a Monodrive <path>`.
    ShowInFinder,
    /// Open in Monodrive, in Finder's right-click menu.
    Service,
    /// Send with LocalSend, in another app's share menu.
    LocalSend,
    /// Another launch, of the app without a folder: a new window.
    #[cfg(target_os = "linux")]
    Launch,
    /// FileManager1's ShowItems: each item selected in its folder, folders
    /// too.
    #[cfg(target_os = "linux")]
    ShowItems,
    /// FileManager1's ShowItemProperties: selected, with Get Info open.
    #[cfg(target_os = "linux")]
    Properties,
}

impl Request {
    /// The items `urls` name, as `from` asked to see them.
    #[cfg(target_os = "linux")]
    fn of(urls: &[String], from: Asker) -> Self {
        let paths = urls
            .iter()
            .filter_map(|url| platform::path_of(url))
            .collect();
        Self {
            paths,
            from,
            token: None,
        }
    }

    /// The request, with the activation token FileManager1's `startup_id`
    /// carries, when it carries one.
    #[cfg(target_os = "linux")]
    fn with_token(self, startup_id: &str) -> Self {
        Self {
            token: (!startup_id.is_empty()).then(|| startup_id.to_owned()),
            ..self
        }
    }

    /// What an open-documents event carries: one `file://` URL a file.
    /// Monodrive declares no document types, so these come from Show in
    /// Finder or `open`.
    pub fn opened(urls: &[String]) -> Self {
        if let Some(paths) = urls.iter().find_map(|url| to_send(url)) {
            return Self {
                paths,
                from: Asker::LocalSend,
                token: None,
            };
        }
        let paths = urls
            .iter()
            .filter_map(|url| platform::path_of(url))
            .collect();
        Self {
            paths,
            from: Asker::ShowInFinder,
            token: None,
        }
    }
}

/// The files in the `monodrive://localsend?path=…` URL the share extension
/// opens this app with.
fn to_send(url: &str) -> Option<Vec<PathBuf>> {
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

/// Where a request takes the window: a folder, and what to select in it.
#[derive(Debug, PartialEq, Eq)]
pub struct Move {
    pub folder: PathBuf,
    pub select: Vec<PathBuf>,
    pub new_tab: bool,
    /// Get Info opens on what's selected.
    pub info: bool,
}

/// Turns what was asked for into moves. A file shows selected in its folder,
/// and a folder opens in a new tab, so where the window was survives. Show
/// in Finder keeps the current tab for files, which share one folder there:
/// files elsewhere are left out. Open in Monodrive opens a tab for each
/// folder the files are in, since they were picked on purpose.
fn plan(items: Vec<(PathBuf, bool)>, from: Asker) -> Vec<Move> {
    let mut files: Vec<Move> = Vec::new();
    let mut folders = Vec::new();
    let opens_folders = from_opens_folders(from);
    for (path, is_folder) in items {
        if is_folder && opens_folders {
            folders.push(Move {
                folder: path,
                select: Vec::new(),
                new_tab: true,
                info: false,
            });
            continue;
        }
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            continue;
        };
        match files.iter_mut().find(|group| group.folder == parent) {
            Some(group) => group.select.push(path),
            None => {
                // Each folder of what's named gets a tab, past the first.
                let new_tab = from == Asker::Service || (!opens_folders && !files.is_empty());
                files.push(Move {
                    folder: parent,
                    select: vec![path],
                    new_tab,
                    info: shows_info(from),
                });
            }
        }
    }
    if from == Asker::ShowInFinder {
        files.truncate(1);
    }
    files.extend(folders);
    files
}

/// Whether `from` opens a folder it names, rather than selecting it.
fn from_opens_folders(from: Asker) -> bool {
    match from {
        #[cfg(target_os = "linux")]
        Asker::ShowItems | Asker::Properties => false,
        _ => true,
    }
}

/// Whether `from` asked for Get Info.
fn shows_info(from: Asker) -> bool {
    match from {
        #[cfg(target_os = "linux")]
        Asker::Properties => true,
        _ => false,
    }
}

/// Whether each path opens as a folder. An app or other package, or a link
/// to a folder, shows selected in its folder, as Finder does. Reads the
/// disk, so call it off the UI thread.
fn sort_out(paths: Vec<PathBuf>) -> Vec<(PathBuf, bool)> {
    paths
        .into_iter()
        .map(|path| {
            let is_folder = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir())
                && !workspace::is_package(&path);
            (path, is_folder)
        })
        .collect()
}

/// What waits for a browser window, as on a launch that onboarding holds
/// back: moves, files to send with LocalSend, and the token that lets the
/// window take focus.
#[derive(Default)]
pub(crate) struct Waiting {
    pub(crate) moves: Vec<Move>,
    pub(crate) sending: Vec<PathBuf>,
    pub(crate) token: Option<String>,
}
impl Global for Waiting {}

/// Lands each request that `arrived` in the window in front, and answers
/// Open in Monodrive. `requests` is the sending end, for the service.
pub fn serve(
    requests: async_channel::Sender<Request>,
    arrived: async_channel::Receiver<Request>,
    cx: &mut App,
) {
    platform::offer_service(requests);
    cx.spawn(async move |cx| {
        while let Ok(request) = arrived.recv().await {
            let from = request.from;
            #[cfg(target_os = "linux")]
            if from == Asker::Launch {
                cx.update(|cx| cx.dispatch_action(&crate::commands::NewWindow));
                continue;
            }
            if from == Asker::LocalSend {
                cx.update(|cx| {
                    cx.default_global::<Waiting>().sending = request.paths;
                    crate::deliver(cx);
                });
                continue;
            }
            let token = request.token;
            let items = cx
                .background_executor()
                .spawn(async move { sort_out(request.paths) })
                .await;
            cx.update(|cx| {
                let waiting = cx.default_global::<Waiting>();
                waiting.moves.extend(plan(items, from));
                if token.is_some() {
                    waiting.token = token;
                }
                crate::deliver(cx);
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_share_extension_url_gives_back_its_paths_and_nothing_else_does() {
        let root = if cfg!(windows) { "C:" } else { "" };
        let url = format!(
            "monodrive://localsend?path={root}/Users/me/a%20b%2Bc%26d.txt&path={root}/Users/me/relat%C3%B3rio&path=notes.txt"
        );
        assert_eq!(
            to_send(&url),
            Some(vec![
                PathBuf::from(format!("{root}/Users/me/a b+c&d.txt")),
                PathBuf::from(format!("{root}/Users/me/relatório")),
            ])
        );
        assert_eq!(to_send("file:///Users/me/a.txt"), None);
        assert_eq!(to_send("monodrive://localsend"), None);
        assert_eq!(to_send("monodrive://other?path=/a"), None);
    }

    fn items(paths: &[(&str, bool)]) -> Vec<(PathBuf, bool)> {
        paths
            .iter()
            .map(|(path, folder)| (PathBuf::from(path), *folder))
            .collect()
    }

    fn to(folder: &str, select: &[&str], new_tab: bool) -> Move {
        Move {
            folder: folder.into(),
            select: select.iter().map(PathBuf::from).collect(),
            new_tab,
            info: false,
        }
    }

    #[test]
    fn show_in_finder_selects_files_here_and_opens_folders_in_tabs() {
        let asked = items(&[
            ("/a/one.txt", false),
            ("/b/docs", true),
            ("/a/two.txt", false),
            ("/c/three.txt", false),
        ]);
        assert_eq!(
            plan(asked, Asker::ShowInFinder),
            [
                to("/a", &["/a/one.txt", "/a/two.txt"], false),
                to("/b/docs", &[], true),
            ]
        );
    }

    #[test]
    fn open_in_monodrive_gives_each_folder_a_tab() {
        let asked = items(&[
            ("/a/one.txt", false),
            ("/c/three.txt", false),
            ("/b/docs", true),
        ]);
        assert_eq!(
            plan(asked, Asker::Service),
            [
                to("/a", &["/a/one.txt"], true),
                to("/c", &["/c/three.txt"], true),
                to("/b/docs", &[], true),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn show_items_selects_folders_in_theirs_and_properties_opens_get_info() {
        let asked = || {
            items(&[
                ("/b/docs", true),
                ("/b/notes.txt", false),
                ("/c/more.txt", false),
            ])
        };
        assert_eq!(
            plan(asked(), Asker::ShowItems),
            [
                to("/b", &["/b/docs", "/b/notes.txt"], false),
                to("/c", &["/c/more.txt"], true),
            ]
        );
        let info = |to: Move| Move { info: true, ..to };
        assert_eq!(
            plan(asked(), Asker::Properties),
            [
                info(to("/b", &["/b/docs", "/b/notes.txt"], false)),
                info(to("/c", &["/c/more.txt"], true)),
            ]
        );
    }
}
