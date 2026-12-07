//! What macOS says about cloud items: FileProvider, iCloud Drive and the
//! `SF_DATALESS` flag.

use super::{Asked, Availability, CloudFolder, ICLOUD_DRIVE, Progress, Quota, not_in_cloud};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{
    NSArray, NSError, NSFileManager, NSNumber, NSString, NSURL, NSURLIsUbiquitousItemKey,
    NSURLResourceKey, NSURLUbiquitousItemDownloadingErrorKey,
    NSURLUbiquitousItemHasUnresolvedConflictsKey, NSURLUbiquitousItemIsUploadedKey,
};
use std::fs::Metadata;
use std::os::macos::fs::MetadataExt;
use std::path::Path;

/// The cloud folders under `home`: iCloud Drive, then what's in
/// `~/Library/CloudStorage` by name. Each goes by the name Finder gives it,
/// such as "Proton Drive", which fileproviderd knows without going inside
/// the folder. Without it, macOS's `Provider-account` folder name goes by its
/// provider. When two share a name, each goes by its whole folder name. It
/// never lists inside those folders, since that can ask for permission or wake
/// the provider. One it can't see isn't listed.
/// Whether this platform has cloud folders. iCloud Drive and File Provider apps keep cloud folders here.
pub const HERE: bool = true;

pub fn folders(home: &Path) -> Vec<CloudFolder> {
    let library = home.join("Library");
    let icloud = home.join(ICLOUD_DRIVE);
    let mut providers: Vec<CloudFolder> = std::fs::read_dir(library.join("CloudStorage"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let path = entry.path();
            (!name.starts_with('.')).then_some(CloudFolder { name, path })
        })
        .collect();
    let short: Vec<String> = providers
        .iter()
        .map(|folder| {
            provider_name(&folder.path).unwrap_or_else(|| {
                let name = &folder.name;
                name.split_once('-')
                    .map_or(name.as_str(), |(provider, _)| provider)
                    .to_owned()
            })
        })
        .collect();
    let names: Vec<String> = short
        .iter()
        .zip(&providers)
        .map(|(name, folder)| {
            let shared = short.iter().filter(|other| *other == name).count() > 1;
            if shared { &folder.name } else { name }.clone()
        })
        .collect();
    for (folder, name) in providers.iter_mut().zip(names) {
        folder.name = name;
    }
    providers.sort_by_key(|folder| folder.name.to_lowercase());
    icloud
        .is_dir()
        .then(|| CloudFolder {
            name: "iCloud Drive".into(),
            path: icloud,
        })
        .into_iter()
        .chain(providers)
        .collect()
}

/// What Finder calls the File Provider folder at `path`, from the private
/// `FPProviderDomain`, since no public API says. `None` outside a File
/// Provider domain, or on a macOS without the class.
fn provider_name(path: &Path) -> Option<String> {
    let class = AnyClass::get(c"FPProviderDomain")?;
    class.class_method(sel!(providerDomainForURL:error:))?;
    with_url(path, |url| {
        // SAFETY: checked above; a URL and an error pointer it may leave
        // alone. It returns nil outside a File Provider domain.
        let domain: Option<Retained<AnyObject>> = unsafe {
            msg_send![class, providerDomainForURL: url, error: std::ptr::null_mut::<*mut NSError>()]
        };
        let domain = domain.filter(|domain| responds(domain, sel!(domainFullDisplayName)))?;
        // SAFETY: checked above; it takes nothing and returns a string.
        let name: Option<Retained<NSString>> = unsafe { msg_send![&domain, domainFullDisplayName] };
        Some(name?.to_string()).filter(|name| !name.is_empty())
    })
}

/// How much is left in the cloud account behind `folder`, in bytes, or
/// `None` for a folder that doesn't report it. iCloud Drive's daemon may ask
/// Apple, which takes about 250 ms, so call it off the UI thread.
pub fn free_space(folder: &CloudFolder) -> Option<Quota> {
    folder
        .reports_free_space()
        .then(|| icloud_free_space().map_or(Quota::Failed, Quota::Free))
}

/// What's left in iCloud Drive, from the private `BRFetchQuotaOperation`
/// that `brctl quota` reads, since no public API says. It never gives the
/// account's total.
fn icloud_free_space() -> Option<u64> {
    // SAFETY: a system framework, which stays loaded.
    let loaded = unsafe {
        libc::dlopen(
            c"/System/Library/PrivateFrameworks/CloudDocs.framework/CloudDocs".as_ptr(),
            libc::RTLD_LAZY,
        )
    };
    if loaded.is_null() {
        return None;
    }
    let class = AnyClass::get(c"BRFetchQuotaOperation")?;
    let (sent, answer) = std::sync::mpsc::channel();
    let finished = RcBlock::new(move |free: *mut NSNumber, error: *mut NSError| {
        // SAFETY: the daemon passes a valid number or null.
        let free = unsafe { free.as_ref() }.filter(|_| error.is_null());
        let _ = sent.send(free.map(|free| free.unsignedLongLongValue()));
    });
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: an NSOperation subclass, which `new` makes.
        let operation: Retained<AnyObject> = unsafe { msg_send![class, new] };
        let setter = sel!(setFetchQuotaCompletionBlock:);
        if !responds(&operation, setter) || !responds(&operation, sel!(start)) {
            return None;
        }
        // SAFETY: checked above; it takes a block of a number and an error,
        // keeps it, and calls it once on its own queue.
        unsafe {
            let _: () = msg_send![&operation, setFetchQuotaCompletionBlock: &*finished];
            let _: () = msg_send![&operation, start];
        }
        // The daemon may never answer, as when iCloud is signed out.
        answer
            .recv_timeout(std::time::Duration::from_secs(10))
            .ok()
            .flatten()
    })
}

fn responds(object: &AnyObject, selector: Sel) -> bool {
    // SAFETY: NSObject's own method, on an NSObject.
    unsafe { msg_send![object, respondsToSelector: selector] }
}

pub(super) fn availability(meta: &Metadata) -> Availability {
    Availability::from_flags(meta.st_flags())
}

/// Whether everything under `path` is on this Mac, as fileproviderd keeps it
/// for Finder's cloud badge: a folder holding a placeholder at any depth
/// isn't. `None` outside iCloud Drive and File Provider folders, or when
/// macOS doesn't say.
///
/// Foundation only says whether a folder itself is downloaded, so this asks
/// the private `FPItemManager`, about 1.5 ms an item. Each message is checked
/// first, so a macOS without it answers `None` instead of crashing.
pub fn fully_downloaded(path: &Path) -> Option<bool> {
    let class = AnyClass::get(c"FPItemManager")?;
    class.class_method(sel!(defaultManager))?;
    with_url(path, |url| {
        // SAFETY: checked above; it takes nothing and returns an object.
        let manager: Option<Retained<AnyObject>> = unsafe { msg_send![class, defaultManager] };
        let manager = manager.filter(|m| responds(m, sel!(itemForURL:error:)))?;
        // SAFETY: checked above; a URL and an error pointer it may leave
        // alone. It returns nil outside a File Provider domain.
        let item: Option<Retained<AnyObject>> = unsafe {
            msg_send![&manager, itemForURL: url, error: std::ptr::null_mut::<*mut NSError>()]
        };
        let item = item.filter(|item| responds(item, sel!(isRecursivelyDownloaded)))?;
        // SAFETY: checked above; it takes nothing and returns a BOOL.
        let downloaded: Bool = unsafe { msg_send![&item, isRecursivelyDownloaded] };
        Some(downloaded.as_bool())
    })
}

// Loads FPItemManager and FPProviderDomain.
#[link(name = "FileProvider", kind = "framework")]
unsafe extern "C" {}

// IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES and IOPOL_SCOPE_THREAD from
// <sys/resource.h>, which libc doesn't export.
pub(super) const MATERIALIZE: libc::c_int = 3;
pub(super) const THREAD: libc::c_int = 1;
pub(super) const MATERIALIZE_OFF: libc::c_int = 1;

unsafe extern "C" {
    pub(super) fn getiopolicy_np(iotype: libc::c_int, scope: libc::c_int) -> libc::c_int;
    fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
}

/// Runs `f` with this thread's reads of placeholders failing with `EDEADLK`
/// instead of downloading, then puts the thread's policy back, in case the
/// file became a placeholder after it was checked.
pub fn without_downloads<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(libc::c_int);
    impl Drop for Restore {
        fn drop(&mut self) {
            if self.0 >= 0 {
                // SAFETY: a plain system call on this thread.
                unsafe { setiopolicy_np(MATERIALIZE, THREAD, self.0) };
            }
        }
    }
    // SAFETY: plain system calls on this thread.
    let _restore = Restore(unsafe { getiopolicy_np(MATERIALIZE, THREAD) });
    unsafe { setiopolicy_np(MATERIALIZE, THREAD, MATERIALIZE_OFF) };
    f()
}

/// Asks iCloud Drive or the File Provider app holding `path` to download
/// it. A folder's request covers what the provider puts under it.
pub fn download(path: &Path) -> Result<Asked, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let local = Availability::of(&meta).is_local();
    if local && !meta.is_dir() {
        return Ok(Asked::Unneeded);
    }
    with_url(path, |url| {
        // SAFETY: Foundation's constant key.
        let [cloud] = flags(url, [unsafe { NSURLIsUbiquitousItemKey }]);
        if !cloud {
            return Err(if local {
                not_in_cloud(path)
            } else {
                format!(
                    "{}: downloading is unsupported for this provider.",
                    path.display()
                )
            });
        }
        NSFileManager::defaultManager()
            .startDownloadingUbiquitousItemAtURL_error(url)
            .map(|()| Asked::Requested)
            .map_err(|e| format!("{}: {}", path.display(), e.localizedDescription()))
    })
}

/// Asks the provider holding `path` to remove its downloaded copy and keep
/// a placeholder, as Finder's Remove Download does. Refuses an item that
/// isn't uploaded yet or has conflicts, whose only copy may be here.
pub fn remove_download(path: &Path) -> Result<Asked, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !Availability::of(&meta).is_local() && !meta.is_dir() {
        return Ok(Asked::Unneeded);
    }
    with_url(path, |url| {
        // SAFETY: Foundation's constant keys.
        let [cloud, uploaded, conflicts] = flags(url, unsafe {
            [
                NSURLIsUbiquitousItemKey,
                NSURLUbiquitousItemIsUploadedKey,
                NSURLUbiquitousItemHasUnresolvedConflictsKey,
            ]
        });
        if !cloud {
            return Err(not_in_cloud(path));
        }
        if !uploaded {
            return Err(format!(
                "{} isn't uploaded yet, so its only copy is on this Mac.",
                path.display()
            ));
        }
        if conflicts {
            return Err(format!(
                "{} has versions in conflict; resolve them first.",
                path.display()
            ));
        }
        NSFileManager::defaultManager()
            .evictUbiquitousItemAtURL_error(url)
            .map(|()| Asked::Requested)
            .map_err(|e| format!("{}: {}", path.display(), e.localizedDescription()))
    })
}

/// Where the download of `path` stands. A folder is done once fileproviderd
/// says nothing under it is a placeholder, or, where it doesn't say, once the
/// folder itself is here. Until then the provider's last error, if any, is a
/// failure: macOS doesn't retry a download on its own.
pub fn progress(path: &Path) -> Progress {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) => return Progress::Failed(format!("{}: {e}", path.display())),
    };
    if Availability::of(&meta).is_local()
        && (!meta.is_dir() || fully_downloaded(path) != Some(false))
    {
        return Progress::Done;
    }
    with_url(path, |url| {
        // SAFETY: Foundation's constant key.
        let key = unsafe { NSURLUbiquitousItemDownloadingErrorKey };
        url.resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
            .ok()
            .and_then(|values| values.objectForKey(key))
            .and_then(|e| e.downcast::<NSError>().ok())
            .map_or(Progress::Running, |e| {
                Progress::Failed(e.localizedDescription().to_string())
            })
    })
}

fn with_url<T>(path: &Path, f: impl FnOnce(&NSURL) -> T) -> T {
    objc2::rc::autoreleasepool(|_| {
        f(&NSURL::fileURLWithPath(&NSString::from_str(
            &path.to_string_lossy(),
        )))
    })
}

/// Yes-or-no resource values, in one query; no where macOS doesn't say.
fn flags<const N: usize>(url: &NSURL, keys: [&NSURLResourceKey; N]) -> [bool; N] {
    let values = url
        .resourceValuesForKeys_error(&NSArray::from_slice(&keys))
        .ok();
    keys.map(|key| {
        values
            .as_ref()
            .and_then(|values| values.objectForKey(key))
            .and_then(|n| n.downcast::<NSNumber>().ok())
            .is_some_and(|n| n.boolValue())
    })
}
