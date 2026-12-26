//! Linux session D-Bus server: single-instance handoff (`OWN_NAME`),
//! `org.freedesktop.FileManager1`, and the `xdg-desktop-portal` FileChooser
//! backend registration. Path/app/terminal/relaunch logic lives in Blood
//! (`app/core_linux_platform.blood`).

use crate::chooser;
use monodrive_core::reveal::Asker;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use zbus::blocking::Connection;
use zbus::fdo::RequestNameFlags;

static BUS: OnceLock<Connection> = OnceLock::new();

/// Not Monodrive's own name: a launch hands itself to whichever copy holds
/// the name, so sharing it would open Blood's window for Monodrive.
const OWN_NAME: &str = if monodrive_core::DEV {
    "dev.donnes.Monodrive.Blood.Dev"
} else {
    "dev.donnes.Monodrive.Blood"
};
const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";
const LAUNCHES: &str = "dev.donnes.Monodrive";

type Handler = Arc<dyn Fn(Vec<PathBuf>, Asker) + Send + Sync>;

/// Keeps the session D-Bus connection alive while this process is the primary
/// instance. Dropping it releases `OWN_NAME` and any claimed portal name.
pub(crate) struct Instance {
    _bus: Connection,
}

struct FileManager {
    receive: Handler,
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_folders(&self, uris: Vec<String>, _startup_id: &str) {
        (self.receive)(decode_uris(&uris), Asker::ShowInFinder);
    }

    fn show_items(&self, uris: Vec<String>, _startup_id: &str) {
        (self.receive)(decode_uris(&uris), Asker::ShowItems);
    }

    fn show_item_properties(&self, uris: Vec<String>, _startup_id: &str) {
        (self.receive)(decode_uris(&uris), Asker::Properties);
    }
}

struct Launches {
    receive: Handler,
}

#[zbus::interface(name = "dev.donnes.Monodrive")]
impl Launches {
    fn new_window(&self) {
        (self.receive)(Vec::new(), Asker::Launch);
    }

    /// Claims the FileChooser portal bus name on the running primary instance
    /// when D-Bus activates a second `--file-chooser` process, without opening
    /// a regular browser window.
    async fn claim_chooser(&self, #[zbus(connection)] bus: &zbus::Connection) {
        let flags = RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement;
        let _ = bus.request_name_with_flags(chooser::NAME, flags).await;
    }
}

/// Claims Monodrive's session D-Bus name, or hands `folder` (or a new-window
/// request) off to the already-running instance and returns `Ok(None)`.
pub(crate) fn register(
    folder: Option<PathBuf>,
    receive: impl Fn(Vec<PathBuf>, Asker) + Send + Sync + 'static,
) -> Result<Option<Instance>, String> {
    register_with(folder, false, receive)
}

/// Registers a `--file-chooser` invocation on the session D-Bus.
pub(crate) fn register_chooser(
    receive: impl Fn(Vec<PathBuf>, Asker) + Send + Sync + 'static,
) -> Result<Option<Instance>, String> {
    register_with(None, true, receive)
}

fn register_with(
    folder: Option<PathBuf>,
    choosing: bool,
    receive: impl Fn(Vec<PathBuf>, Asker) + Send + Sync + 'static,
) -> Result<Option<Instance>, String> {
    let receive: Handler = Arc::new(receive);
    let bus = zbus::blocking::connection::Builder::session()
        .and_then(|bus| {
            bus.serve_at(
                FILE_MANAGER_PATH,
                FileManager {
                    receive: Arc::clone(&receive),
                },
            )
        })
        .and_then(|bus| bus.serve_at(FILE_MANAGER_PATH, Launches { receive }))
        .and_then(|bus| bus.serve_at(chooser::PATH, chooser::Portal))
        .and_then(|bus| bus.build())
        .map_err(|e| format!("couldn't connect to session D-Bus: {e}"))?;

    let flags = RequestNameFlags::DoNotQueue.into();
    match bus.request_name_with_flags(OWN_NAME, flags) {
        Ok(_) => {
            let flags = RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement;
            if choosing {
                bus.request_name_with_flags(chooser::NAME, flags)
                    .map_err(|e| {
                        format!("couldn't claim {} on session D-Bus: {e}", chooser::NAME)
                    })?;
            }
            let _ = BUS.set(bus.clone());
            Ok(Some(Instance { _bus: bus }))
        }
        Err(zbus::Error::NameTaken) => {
            if choosing {
                signal_chooser(&bus)?;
            } else {
                hand_off(&bus, folder.as_deref())?;
            }
            Ok(None)
        }
        Err(e) => Err(format!("couldn't claim {OWN_NAME} on session D-Bus: {e}")),
    }
}

/// Claims or releases `org.freedesktop.FileManager1` and the FileChooser
/// portal name on the running session D-Bus connection, and asks the bus to
/// reload activation files.
pub(crate) fn sync_file_browser_bus(on: bool) {
    let Some(bus) = BUS.get() else {
        return;
    };
    if on {
        let flags = RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement;
        for name in [FILE_MANAGER, chooser::NAME] {
            let _ = bus.request_name_with_flags(name, flags);
        }
    } else {
        for name in [FILE_MANAGER, chooser::NAME] {
            if bus.release_name(name).unwrap_or(false) {
                continue;
            }
            if let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(bus) {
                let name = zbus::names::WellKnownName::from_static_str_unchecked(name);
                let _ = proxy.release_name(name);
            }
        }
    }
    if let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(bus) {
        let _ = proxy.reload_config();
    }
}

fn hand_off(bus: &Connection, folder: Option<&Path>) -> Result<(), String> {
    let token = std::env::var("XDG_ACTIVATION_TOKEN")
        .or_else(|_| std::env::var("DESKTOP_STARTUP_ID"))
        .unwrap_or_default();
    let sent = match folder {
        Some(folder) => {
            let abs = super::abs_path(folder)?;
            let uri = url::Url::from_file_path(&abs)
                .map(String::from)
                .map_err(|()| format!("{}: not an absolute file path", abs.display()))?;
            bus.call_method(
                Some(OWN_NAME),
                FILE_MANAGER_PATH,
                Some(FILE_MANAGER),
                "ShowFolders",
                &(vec![uri], token.as_str()),
            )
        }
        None => bus.call_method(
            Some(OWN_NAME),
            FILE_MANAGER_PATH,
            Some(LAUNCHES),
            "NewWindow",
            &(),
        ),
    };
    sent.map(|_| ())
        .map_err(|e| format!("the running Monodrive instance didn't answer: {e}"))
}

fn signal_chooser(bus: &Connection) -> Result<(), String> {
    bus.call_method(
        Some(OWN_NAME),
        FILE_MANAGER_PATH,
        Some(LAUNCHES),
        "ClaimChooser",
        &(),
    )
    .map(|_| ())
    .map_err(|e| format!("the running Monodrive instance didn't answer: {e}"))
}

fn decode_uris(uris: &[String]) -> Vec<PathBuf> {
    uris.iter()
        .filter_map(|uri| url::Url::parse(uri).ok()?.to_file_path().ok())
        .collect()
}
