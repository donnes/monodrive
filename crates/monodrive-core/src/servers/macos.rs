//! Mounting a share through NetFS.

use super::{CANCELLED, Cancel, Ended, Prompt, mounted};
use crate::volumes;
use block2::{Block, RcBlock};
use objc2_foundation::{NSArray, NSMutableDictionary, NSString, NSURL};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

#[link(name = "NetFS", kind = "framework")]
unsafe extern "C" {
    fn NetFSMountURLAsync(
        url: *const c_void,
        mountpath: *const c_void,
        user: *const c_void,
        passwd: *const c_void,
        open_options: *const c_void,
        mount_options: *const c_void,
        request: *mut *mut c_void,
        dispatchq: *mut c_void,
        report: &Block<dyn Fn(i32, *mut c_void, *const NSArray<NSString>)>,
    ) -> i32;
    fn NetFSMountURLCancel(request: *mut c_void) -> i32;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
}

/// The share at `address` where it's mounted, mounting it if it isn't yet.
/// Waits for macOS, and for the person at any prompt, so call it off the UI
/// thread.
pub fn mount(address: &str, prompt: Prompt, cancel: &Arc<Cancel>) -> Result<PathBuf, String> {
    if let Some(volume) = mounted(address, &volumes::list()) {
        return Ok(volume.mount.clone());
    }
    let (waiting, done) = mpsc::channel();
    let finished = {
        let cancel = cancel.clone();
        RcBlock::new(
            move |status: i32, _: *mut c_void, mounts: *const NSArray<NSString>| {
                // SAFETY: NetFS passes an array of paths, or null on failure.
                let first = unsafe { mounts.as_ref() }.and_then(NSArray::firstObject);
                let at = first.map(|path| PathBuf::from(path.to_string()));
                // Holding the lock waits for `start` to have noted the id.
                let mut attempt = cancel.attempt();
                attempt.request = None;
                attempt.end(Ended::Reported { status, at });
            },
        )
    };
    start(address, prompt, cancel, waiting, &finished)?;
    let (status, at) = match done.recv() {
        Ok(Ended::Reported { status, at }) => (status, at),
        Ok(Ended::Cancelled) => return Err(CANCELLED.into()),
        Err(_) => return Err(format!("{address}: macOS didn't answer.")),
    };
    match (status, at) {
        (0, Some(at)) => Ok(at),
        // Under an address other than this one, such as a Bonjour name.
        (libc::EEXIST, _) => Err(format!("{address} is already connected.")),
        (0, None) => Err(format!("{address}: macOS didn't say where it mounted.")),
        (status, _) => Err(failure(address, status, prompt)),
    }
}

/// Asks NetFS to mount, with no user or password so that it finds them or
/// asks for them itself. Returns once it's on its way.
fn start(
    address: &str,
    prompt: Prompt,
    cancel: &Cancel,
    waiting: Sender<Ended>,
    finished: &Block<dyn Fn(i32, *mut c_void, *const NSArray<NSString>)>,
) -> Result<(), String> {
    objc2::rc::autoreleasepool(|_| {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(address)) else {
            return Err(format!("{address} isn't a server address."));
        };
        let open = NSMutableDictionary::<NSString, NSString>::new();
        let ui = match prompt {
            Prompt::Allow => "AllowUI",
            Prompt::Never => "NoUI",
        };
        // SAFETY: both are valid strings, and the dictionary copies the key.
        unsafe {
            open.setObject_forKey(
                &NSString::from_str(ui),
                objc2::runtime::ProtocolObject::from_ref(&*NSString::from_str("UIOption")),
            );
        }
        let mut attempt = cancel.attempt();
        if attempt.cancelled {
            return Err(CANCELLED.into());
        }
        let mut request = std::ptr::null_mut();
        let url: *const NSURL = &*url;
        let open: *const NSMutableDictionary<NSString, NSString> = &*open;
        let none = std::ptr::null();
        // SAFETY: NSURL and NSMutableDictionary are toll-free bridged to the
        // CF types NetFS takes; NetFS copies the block, and null leaves the
        // mount point, user, password and mount options to macOS.
        let status = unsafe {
            NetFSMountURLAsync(
                url.cast(),
                none,
                none,
                none,
                open.cast(),
                none,
                &mut request,
                dispatch_get_global_queue(0, 0),
                finished,
            )
        };
        if status != 0 {
            return Err(failure(address, status, prompt));
        }
        attempt.request = Some(request as usize);
        attempt.waiting = Some(waiting);
        Ok(())
    })
}

pub(super) const USER_CANCELLED: i32 = -128;
const PASSWORD_NEEDS_CHANGE: i32 = -5045;
const ACCOUNT_RESTRICTED: i32 = -5999;
const NO_SHARES: i32 = -5998;
const NO_AUTH_METHOD: i32 = -5997;
const NO_PROTOCOL_VERSION: i32 = -5996;

/// What NetFS's status means, for the person or agent.
pub(super) fn failure(address: &str, status: i32, prompt: Prompt) -> String {
    let needs_someone = matches!(
        status,
        libc::EAUTH | libc::EACCES | libc::EPERM | USER_CANCELLED | PASSWORD_NEEDS_CHANGE
    );
    if prompt == Prompt::Never && needs_someone {
        return format!(
            "{address} needs credentials, and macOS can only ask for them on screen. Connect once from Monodrive's window (⇧⌘K) and keep them in the Keychain."
        );
    }
    let why = match status {
        USER_CANCELLED | libc::ECANCELED => return CANCELLED.into(),
        libc::EAUTH | libc::EACCES | libc::EPERM => {
            "the server refused these credentials, or this account has no permission.".to_string()
        }
        PASSWORD_NEEDS_CHANGE => "the account's password needs changing.".into(),
        ACCOUNT_RESTRICTED => "the account is locked or restricted right now.".into(),
        NO_SHARES => "no shares are available to this account.".into(),
        NO_AUTH_METHOD => "the server offers no sign-in method macOS can use.".into(),
        NO_PROTOCOL_VERSION => "the server offers no protocol version macOS can use.".into(),
        libc::ENOENT => "there's no such server or share.".into(),
        libc::ETIMEDOUT
        | libc::EHOSTDOWN
        | libc::EHOSTUNREACH
        | libc::ENETUNREACH
        | libc::ECONNREFUSED => {
            format!(
                "the server didn't answer ({}).",
                std::io::Error::from_raw_os_error(status)
            )
        }
        status if status > 0 => std::io::Error::from_raw_os_error(status).to_string(),
        status => format!("NetFS error {status}."),
    };
    format!("{address}: {why}")
}

/// Asks NetFS to drop the mount `request`.
pub(super) fn stop(request: usize) {
    // SAFETY: NetFS's report clears the id under the attempt's lock, which
    // the caller holds, so it's still in flight here.
    unsafe { NetFSMountURLCancel(request as *mut c_void) };
}
