mod guard;

use super::{Asker, Blocked, Request, Status, Viewer};
use crate::{pasteboard, workspace};
use monodrive_core::apps;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSPasteboard, NSRegisterServicesProvider, NSWorkspace};
use objc2_core_foundation::{
    CFPreferencesCopyValue, CFPreferencesSetValue, CFPreferencesSynchronize, CFString, CFType,
    kCFPreferencesAnyApplication, kCFPreferencesAnyHost, kCFPreferencesCurrentUser,
};
use objc2_foundation::{
    NSArgumentDomain, NSBundle, NSMutableCopying, NSObject, NSString, NSUserDefaults,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};

/// The global preference naming the app that gets other apps' Show in
/// Finder. Undocumented, and what Path Finder and ForkLift set too.
const VIEWER_KEY: &str = "NSFileViewer";

/// Settings' group for the switch, and what it offers before the status loads.
pub const GROUP: &str = "Finder";
pub const OFFER: &str = "Other apps' Show in Finder opens here instead of Finder.";

/// Every Monodrive's bundle ID starts with this: the release, dev and agent
/// builds.
const MONODRIVE_IDS: &str = "dev.donnes.monodrive";

const FINDER_ID: &str = "com.apple.finder";

/// Who has Show in Finder now, read from macOS each time: another app may
/// have taken it since. Asks LaunchServices for that app's name, so call it
/// off the UI thread.
pub fn status() -> Status {
    let viewer = match viewer_key() {
        None => Viewer::Finder,
        Some(id) if Some(&id) == own_id().as_ref() => Viewer::Monodrive,
        Some(id) if id == FINDER_ID => Viewer::Finder,
        Some(id) => Viewer::Other(apps::with_bundle_id(&id).map_or(id, |app| app.name)),
    };
    let blocked = (viewer != Viewer::Monodrive).then(blocker).flatten();
    Status {
        viewer,
        blocked,
        failed: None,
    }
}

impl Status {
    /// What Show in Finder does now, or why it can't change, in a sentence.
    pub fn summary(&self) -> String {
        if let Some(why) = &self.failed {
            return why.clone();
        }
        match (&self.blocked, &self.viewer) {
            (Some(Blocked::DevBuild), _) => {
                "Only Monodrive installed from a release can open other apps' Show in Finder."
                    .into()
            }
            (Some(Blocked::OutsideApplications), _) => {
                "Move Monodrive to Applications to open other apps' Show in Finder here.".into()
            }
            (None, Viewer::Monodrive) => "Other apps' Show in Finder opens here. A login item hands it back if you delete Monodrive.".into(),
            (None, Viewer::Other(name)) => {
                format!("Other apps' Show in Finder opens here instead of {name}.")
            }
            (None, Viewer::Finder) => {
                "Other apps' Show in Finder opens here instead of Finder.".into()
            }
        }
    }
}

/// Gives Show in Finder to Monodrive, or hands it back, and says who has it
/// after. Taking it first adds the login item that hands it back if
/// Monodrive is deleted, which also keeps who had it before; switching off
/// gives it back to that app if it's still there, and removes the item. Call
/// it off the UI thread.
pub fn set(on: bool) -> Status {
    let now = status();
    let guard = own_id().map(|id| guard::Guard::new(id, bundle_path(), &crate::home()));
    let mut failed = None;
    match (write_for(on, &now), &guard) {
        (Some(Write::Take), Some(guard)) => match guard.install(previous_viewer().as_ref()) {
            Ok(()) => write_viewer_key(Some(&guard.id)),
            Err(why) => failed = Some(why),
        },
        (Some(Write::Release), guard) => {
            let previous = guard
                .as_ref()
                .and_then(guard::Guard::previous)
                .filter(|previous| previous.app.exists());
            write_viewer_key(previous.as_ref().map(|previous| previous.id.as_str()));
        }
        _ => {}
    }
    if let (false, Some(guard)) = (on, &guard) {
        guard.remove();
    }
    Status { failed, ..status() }
}

#[derive(Debug, PartialEq, Eq)]
enum Write {
    Take,
    /// Back to the app that had it before, or removed rather than set to
    /// Finder, which is what macOS does without it.
    Release,
}

/// What switching Show in Finder `on` or off writes. Off never touches
/// another app's key: someone who chose Path Finder keeps it.
fn write_for(on: bool, now: &Status) -> Option<Write> {
    match (on, &now.viewer) {
        (true, Viewer::Monodrive) | (false, Viewer::Finder | Viewer::Other(_)) => None,
        (true, _) => now.blocked.is_none().then_some(Write::Take),
        (false, Viewer::Monodrive) => Some(Write::Release),
    }
}

/// The app that has Show in Finder now, if it's another installed app, so it
/// can have it back later. Finder needs no key, and another Monodrive is
/// never handed it.
fn previous_viewer() -> Option<guard::Previous> {
    let id = viewer_key().filter(|id| id != FINDER_ID && !id.starts_with(MONODRIVE_IDS))?;
    let app = apps::with_bundle_id(&id)?.path;
    Some(guard::Previous { id, app })
}

fn blocker() -> Option<Blocked> {
    if monodrive_core::DEV {
        return Some(Blocked::DevBuild);
    }
    let bundle = bundle_path();
    let user_apps = crate::home().join("Applications");
    let settled = bundle.starts_with("/Applications") || bundle.starts_with(user_apps);
    (!settled).then_some(Blocked::OutsideApplications)
}

fn bundle_path() -> PathBuf {
    PathBuf::from(NSBundle::mainBundle().bundlePath().to_string())
}

fn own_id() -> Option<String> {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|id| id.to_string())
}

/// The key in the global domain, the one `defaults write -g` writes.
fn viewer_key() -> Option<String> {
    // SAFETY: CoreFoundation's constants, read once it's loaded.
    let (any_app, user, any_host) = unsafe {
        (
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        )
    };
    let value = CFPreferencesCopyValue(&CFString::from_str(VIEWER_KEY), any_app, user, any_host)?;
    let id = value.downcast::<CFString>().ok()?.to_string();
    (!id.is_empty()).then_some(id)
}

/// Sets or removes the key, then saves it at once: until then other apps
/// still read the old value.
fn write_viewer_key(id: Option<&str>) {
    // SAFETY: as in `viewer_key`.
    let (any_app, user, any_host) = unsafe {
        (
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        )
    };
    let id = id.map(CFString::from_str);
    let value: Option<&CFType> = id.as_deref().map(|id| &**id);
    // SAFETY: a CFString is a property list value, and None removes the key.
    unsafe {
        CFPreferencesSetValue(
            &CFString::from_str(VIEWER_KEY),
            value,
            any_app,
            user,
            any_host,
        );
    }
    CFPreferencesSynchronize(any_app, user, any_host);
}

/// Shows `paths` selected in Finder.
pub fn reveal(paths: &[PathBuf]) {
    keep_reveals_in_finder();
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&workspace::urls(paths));
}

/// Makes this process's own Reveal in Finder reach Finder while a Monodrive
/// has the key, as it would otherwise come straight back. Naming Finder
/// doesn't work: Finder then opens the file. An empty value in this
/// process's argument domain does a real reveal, after AppKit logs "Finder
/// replacement not found". Never undone, which is right: once another app
/// has the key, Reveal in Finder going to Finder is what it says.
fn keep_reveals_in_finder() {
    static ONCE: Once = Once::new();
    if !viewer_key().is_some_and(|id| id.starts_with(MONODRIVE_IDS)) {
        return;
    }
    ONCE.call_once(|| {
        let defaults = NSUserDefaults::standardUserDefaults();
        // SAFETY: Foundation's constant, read once it's loaded.
        let domain = unsafe { NSArgumentDomain };
        // Setting a volatile domain replaces it: keep what the command line set.
        let merged = defaults.volatileDomainForName(domain).mutableCopy();
        let empty = NSString::from_str("");
        let empty: &AnyObject = &empty;
        let key = NSString::from_str(VIEWER_KEY);
        // SAFETY: a defaults domain maps strings to property list values, and
        // a string is one.
        unsafe {
            merged.setObject_forKey(empty, ProtocolObject::from_ref(&*key));
            defaults.setVolatileDomain_forName(&merged, domain);
        }
    });
}

static SERVICE_REQUESTS: OnceLock<async_channel::Sender<Request>> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Service`
    // doesn't implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MonodriveOpenService"]
    struct Service;

    unsafe impl NSObjectProtocol for Service {}

    impl Service {
        /// `NSMessage` in the bundle's Info.plist, and the arguments every
        /// service method takes.
        #[unsafe(method(openInMonodrive:userData:error:))]
        fn open(&self, pasteboard: &NSPasteboard, _: Option<&NSString>, _: *mut *mut NSString) {
            let paths = pasteboard::files_on(pasteboard);
            if let (false, Some(requests)) = (paths.is_empty(), SERVICE_REQUESTS.get()) {
                let _ = requests.try_send(Request {
                    paths,
                    from: Asker::Service,
                    token: None,
                });
            }
        }
    }
);

thread_local! {
    /// The service's provider, kept for as long as the app runs.
    static PROVIDER: RefCell<Option<Retained<Service>>> = const { RefCell::new(None) };
}

/// Answers Open in Monodrive under the bundle ID, `NSPortName` in the
/// macOS keeps one copy of the app running and sends it what another launch
/// asks for, as open-documents events.
pub fn claim(_requests: &async_channel::Sender<Request>, _folder: Option<&std::path::Path>) {}

/// Info.plist: release and dev builds can run side by side, each with its
/// own menu item. A binary outside a bundle has no Info.plist to offer it.
pub(super) fn offer_service(requests: async_channel::Sender<Request>) {
    let (Some(main), Some(id)) = (MainThreadMarker::new(), own_id()) else {
        return;
    };
    let _ = SERVICE_REQUESTS.set(requests);
    // SAFETY: NSObject's plain init.
    let service: Retained<Service> = unsafe { msg_send![Service::alloc(main), init] };
    // SAFETY: `PROVIDER` keeps it alive for as long as AppKit may call it.
    unsafe { NSRegisterServicesProvider(Some(&service), &NSString::from_str(&id)) };
    PROVIDER.with_borrow_mut(|provider| *provider = Some(service));
}

/// The path a `file://` URL names, resolving a file reference URL.
pub(super) fn path_of(url: &str) -> Option<PathBuf> {
    pasteboard::path_of(&NSString::from_str(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_off_leaves_another_apps_choice_alone() {
        let status = |viewer, blocked| Status {
            viewer,
            blocked,
            failed: None,
        };
        let other = || Viewer::Other("Path Finder".into());
        assert_eq!(write_for(false, &status(other(), None)), None);
        assert_eq!(write_for(false, &status(Viewer::Finder, None)), None);
        assert_eq!(
            write_for(false, &status(Viewer::Monodrive, None)),
            Some(Write::Release)
        );
        assert_eq!(write_for(true, &status(other(), None)), Some(Write::Take));
        assert_eq!(
            write_for(true, &status(Viewer::Finder, Some(Blocked::DevBuild))),
            None
        );
    }
}
