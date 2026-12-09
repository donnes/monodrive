//! Linux's default file browser is the app `mimeapps.list` names for
//! `inode/directory`: what opens a folder from a browser's downloads, an
//! editor or a terminal's `xdg-open`. Show in Folder in other apps is
//! freedesktop.org's FileManager1 interface on the session bus, which the
//! default browser answers.
//!
//! The first launch owns Monodrive's own bus name and serves FileManager1
//! under it; a later one hands its folder to that one and exits, as a Mac
//! keeps one copy of an app running.

use super::{Asker, Blocked, Request, Status, Viewer};
use monodrive_core::apps;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use zbus::blocking::Connection;
use zbus::fdo::RequestNameFlags;

/// Monodrive's desktop entry, as `scripts/install-linux` installs it, named
/// for the windows' app ID.
const DESKTOP_ID: &str = "monodrive.desktop";

/// Settings' group for the switch, and what it offers before the status loads.
pub const GROUP: &str = "File Browser";
pub const OFFER: &str = "Folders other apps open, open here.";

/// Who opens folders now, read each time: another app may have taken it.
pub fn status() -> Status {
    let viewer = match apps::default_for(&crate::home()) {
        // A dev build shares the release's desktop entry, but the folders it
        // names open in the release.
        Some(app) if app.bundle_id.as_deref() == Some(DESKTOP_ID) && !monodrive_core::DEV => {
            Viewer::Monodrive
        }
        Some(app) => Viewer::Other(app.name),
        None => Viewer::Finder,
    };
    let blocked = (viewer != Viewer::Monodrive).then(blocker).flatten();
    Status {
        viewer,
        blocked,
        failed: None,
    }
}

impl Status {
    /// Who opens folders now, or why that can't change, in a sentence.
    pub fn summary(&self) -> String {
        if let Some(why) = &self.failed {
            return why.clone();
        }
        match (&self.blocked, &self.viewer) {
            (Some(Blocked::DevBuild), _) => {
                "Only Monodrive installed from a release can open your folders.".into()
            }
            (Some(Blocked::NoDesktopEntry), _) => {
                "Install Monodrive's desktop entry to open your folders here.".into()
            }
            (None, Viewer::Monodrive) => "Folders other apps open, open here.".into(),
            (None, Viewer::Other(name)) => {
                format!("Folders other apps open, open here instead of {name}.")
            }
            (None, Viewer::Finder) => "Folders other apps open, open here.".into(),
        }
    }
}

fn blocker() -> Option<Blocked> {
    if monodrive_core::DEV {
        return Some(Blocked::DevBuild);
    }
    apps::with_bundle_id(DESKTOP_ID)
        .is_none()
        .then_some(Blocked::NoDesktopEntry)
}

/// Makes Monodrive what opens folders, or hands that back to the app that
/// had it, and says who has it after. Call it off the UI thread.
pub fn set(on: bool) -> Status {
    let now = status();
    let home = crate::home();
    let mut failed = None;
    match (on, &now.viewer) {
        (true, Viewer::Monodrive) | (false, Viewer::Other(_) | Viewer::Finder) => {}
        (true, _) if now.blocked.is_some() => {}
        (true, _) => {
            if let Some(before) = apps::default_for(&home).and_then(|app| app.bundle_id) {
                remember(&before);
            }
            let result = apps::with_bundle_id(DESKTOP_ID)
                .ok_or_else(|| "Monodrive's desktop entry isn't installed.".to_string())
                .and_then(|app| room_to_set_aside().map(|()| app))
                .and_then(|app| apps::make_default(&app.path, &home))
                .and_then(|()| answer_show_in_folder(true));
            failed = result.err();
        }
        (false, Viewer::Monodrive) => {
            let back = remembered()
                .and_then(|id| apps::with_bundle_id(&id))
                .or_else(|| {
                    apps::can_open(&home)
                        .into_iter()
                        .find(|app| app.bundle_id.as_deref() != Some(DESKTOP_ID))
                });
            if let Some(app) = back {
                failed = apps::make_default(&app.path, &home)
                    .and_then(|()| answer_show_in_folder(false))
                    .err();
            }
        }
    }
    Status { failed, ..status() }
}

fn before_path() -> Option<PathBuf> {
    Some(monodrive_core::support_dir()?.join("file-browser-before"))
}

fn remember(id: &str) {
    if id == DESKTOP_ID {
        return;
    }
    if let Some(path) = before_path() {
        let _ = std::fs::write(path, id);
    }
}

fn remembered() -> Option<String> {
    let id = std::fs::read_to_string(before_path()?).ok()?;
    Some(id.trim().to_owned()).filter(|id| !id.is_empty())
}

/// The name the running copy owns, which a second launch finds it by.
const OWN_NAME: &str = if monodrive_core::DEV {
    "dev.donnes.Monodrive.Dev"
} else {
    "dev.donnes.Monodrive"
};
const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";

/// This copy's connection to the session bus, once it owns `OWN_NAME`.
static BUS: OnceLock<Connection> = OnceLock::new();

/// Show in Folder, from any app.
struct FileManager {
    requests: async_channel::Sender<Request>,
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_folders(&self, uris: Vec<String>, startup_id: &str) {
        let _ = self
            .requests
            .try_send(Request::opened(&uris).with_token(startup_id));
    }

    fn show_items(&self, uris: Vec<String>, startup_id: &str) {
        let _ = self
            .requests
            .try_send(Request::of(&uris, Asker::ShowItems).with_token(startup_id));
    }

    fn show_item_properties(&self, uris: Vec<String>, startup_id: &str) {
        let _ = self
            .requests
            .try_send(Request::of(&uris, Asker::Properties).with_token(startup_id));
    }
}

/// What only another launch of Monodrive asks.
struct Launches {
    requests: async_channel::Sender<Request>,
}

#[zbus::interface(name = "dev.donnes.Monodrive")]
impl Launches {
    fn new_window(&self) {
        let _ = self.requests.try_send(Request {
            paths: Vec::new(),
            from: Asker::Launch,
            token: None,
        });
    }
}

/// Makes this the copy that runs: it owns Monodrive's name on the session
/// bus and answers there, and Show in Folder too while it opens folders.
/// When another copy owns the name, hands it `folder`, or asks it for a
/// window, and exits. Without a session bus, runs alone.
pub fn claim(requests: &async_channel::Sender<Request>, folder: Option<&Path>) {
    let built = zbus::blocking::connection::Builder::session()
        .and_then(|bus| {
            bus.serve_at(
                PATH,
                FileManager {
                    requests: requests.clone(),
                },
            )
        })
        .and_then(|bus| {
            bus.serve_at(
                PATH,
                Launches {
                    requests: requests.clone(),
                },
            )
        })
        .and_then(|bus| bus.build());
    let Ok(bus) = built else {
        return;
    };
    let flags = RequestNameFlags::DoNotQueue.into();
    match bus.request_name_with_flags(OWN_NAME, flags) {
        Ok(_) => {}
        Err(zbus::Error::NameTaken) => {
            hand_off(&bus, folder);
            std::process::exit(0);
        }
        Err(_) => return,
    }
    if status().viewer == Viewer::Monodrive {
        take_file_manager(&bus);
    }
    let _ = BUS.set(bus);
}

/// Gives the copy that runs what this launch was asked to open, with the
/// activation token whoever launched this one passed, so its window takes
/// focus.
fn hand_off(bus: &Connection, folder: Option<&Path>) {
    let uri = folder.and_then(|folder| url::Url::from_file_path(folder).ok());
    let token = std::env::var("XDG_ACTIVATION_TOKEN")
        .or_else(|_| std::env::var("DESKTOP_STARTUP_ID"))
        .unwrap_or_default();
    let sent = match uri {
        Some(uri) => bus.call_method(
            Some(OWN_NAME),
            PATH,
            Some(FILE_MANAGER),
            "ShowFolders",
            &(vec![uri.to_string()], token.as_str()),
        ),
        None => bus.call_method(
            Some(OWN_NAME),
            PATH,
            Some("dev.donnes.Monodrive"),
            "NewWindow",
            &(),
        ),
    };
    if let Err(e) = sent {
        eprintln!("monodrive: the running copy didn't answer: {e}");
    }
}

/// Answers Show in Folder from now on, taking it from the file manager
/// that has it if that one lets go, or waiting in line until it quits.
fn take_file_manager(bus: &Connection) {
    let flags = RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement;
    let _ = bus.request_name_with_flags(FILE_MANAGER, flags);
}

/// Where the session bus looks first for what starts FileManager1, ahead of
/// the file manager the system installed.
fn activation_file() -> Option<PathBuf> {
    Some(monodrive_core::data_home()?.join("dbus-1/services/org.freedesktop.FileManager1.service"))
}

/// Makes Show in Folder start and reach this copy, or hands it back. The
/// bus reads the activation file again on ReloadConfig.
fn answer_show_in_folder(on: bool) -> Result<(), String> {
    let file = activation_file().ok_or("HOME isn't set.")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if on {
        let service = service_for(&exe);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        // One the user had is put aside, to come back when this is off.
        if present(&file) && !ours(&file, &exe) {
            monodrive_core::disk::rename_new(&file, &set_aside(&file))
                .map_err(|e| format!("{}: {e}", file.display()))?;
        }
        std::fs::write(&file, service).map_err(|e| format!("{}: {e}", file.display()))?;
    } else if ours(&file, &exe) {
        forget(&file)?;
        let aside = set_aside(&file);
        if present(&aside) {
            monodrive_core::disk::rename_new(&aside, &file)
                .map_err(|e| format!("{}: {e}", aside.display()))?;
        }
    }
    if let Some(bus) = BUS.get() {
        if on {
            take_file_manager(bus);
        } else {
            release_file_manager(bus);
        }
        if let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(bus) {
            let _ = proxy.reload_config();
        }
    }
    Ok(())
}

/// Stops answering Show in Folder, and leaves the line for it. zbus forgets
/// a name another connection took, though the bus keeps this one waiting.
fn release_file_manager(bus: &Connection) {
    if bus.release_name(FILE_MANAGER).unwrap_or(false) {
        return;
    }
    if let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(bus) {
        let name = zbus::names::WellKnownName::from_static_str_unchecked(FILE_MANAGER);
        let _ = proxy.release_name(name);
    }
}

/// The activation file Monodrive writes for the binary at `exe`.
fn service_for(exe: &Path) -> String {
    let exec = exe.to_string_lossy();
    let exec = if exec.contains(' ') {
        format!("\"{exec}\"")
    } else {
        exec.into_owned()
    };
    format!("[D-BUS Service]\nName={FILE_MANAGER}\nExec={exec}\n")
}

/// Whether the activation file at `file` is the one Monodrive wrote: a file
/// of its own, never a link.
fn ours(file: &Path, exe: &Path) -> bool {
    std::fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file())
        && std::fs::read_to_string(file).is_ok_and(|service| service == service_for(exe))
}

/// Whether anything is at `path`, a link that leads nowhere included.
fn present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Refuses to set aside another activation file while one already waits
/// there, which would be lost.
fn room_to_set_aside() -> Result<(), String> {
    let (Some(file), Ok(exe)) = (activation_file(), std::env::current_exe()) else {
        return Ok(());
    };
    if present(&file) && !ours(&file, &exe) && present(&set_aside(&file)) {
        return Err(format!(
            "{} is already set aside. Move it before switching this on.",
            set_aside(&file).display()
        ));
    }
    Ok(())
}

/// Where an activation file Monodrive replaced waits.
fn set_aside(file: &Path) -> PathBuf {
    file.with_extension("service.before-monodrive")
}

#[expect(
    clippy::disallowed_methods,
    reason = "the activation file Monodrive wrote, never the user's"
)]
fn forget(file: &Path) -> Result<(), String> {
    std::fs::remove_file(file).map_err(|e| format!("{}: {e}", file.display()))
}

/// Linux file browsers have no menu of other apps' services to answer.
pub(super) fn offer_service(_requests: async_channel::Sender<Request>) {}

/// The path a `file://` URL names.
pub(super) fn path_of(url: &str) -> Option<PathBuf> {
    url::Url::parse(url).ok()?.to_file_path().ok()
}
