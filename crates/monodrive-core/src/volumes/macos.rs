//! Volumes on macOS: the mount table, NSURL's volume keys, IOKit's disks,
//! NSFileManager's unmount and kqueue's file system events.

use super::{Volume, VolumeId, whole_disk, without_password};
use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSFileManager,
    NSFileManagerUnmountDissentingProcessIdentifierErrorKey, NSFileManagerUnmountOptions, NSNumber,
    NSString, NSURL, NSURLResourceKey, NSURLVolumeAvailableCapacityForImportantUsageKey,
    NSURLVolumeAvailableCapacityKey, NSURLVolumeIsEjectableKey, NSURLVolumeIsLocalKey,
    NSURLVolumeIsReadOnlyKey, NSURLVolumeIsRemovableKey, NSURLVolumeIsRootFileSystemKey,
    NSURLVolumeLocalizedNameKey, NSURLVolumeTotalCapacityKey, NSURLVolumeURLForRemountingKey,
    NSURLVolumeUUIDStringKey,
};
use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Every mounted volume, or with `hidden` false only those Finder shows.
pub(crate) fn mounted(hidden: bool) -> Vec<Volume> {
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: these are Foundation's constant keys.
        let keys = unsafe {
            [
                NSURLVolumeLocalizedNameKey,
                NSURLVolumeUUIDStringKey,
                NSURLVolumeURLForRemountingKey,
                NSURLVolumeTotalCapacityKey,
                NSURLVolumeAvailableCapacityForImportantUsageKey,
                NSURLVolumeAvailableCapacityKey,
                NSURLVolumeIsReadOnlyKey,
                NSURLVolumeIsLocalKey,
                NSURLVolumeIsEjectableKey,
                NSURLVolumeIsRemovableKey,
                NSURLVolumeIsRootFileSystemKey,
            ]
        };
        let keys = NSArray::from_slice(&keys);
        let mut volumes: Vec<Volume> = mounts(hidden)
            .into_iter()
            .filter_map(|(mount, device)| {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&mount.to_string_lossy()));
                let values = url.resourceValuesForKeys_error(&keys).ok()?;
                let disk = device.as_deref().and_then(physical_disk);
                Some(volume(mount, disk, &values))
            })
            .collect();
        volumes.sort_by_key(|volume| !volume.startup);
        volumes
    })
}

/// Where the kernel has volumes mounted, hidden ones only if asked, and the
/// device it's mounted from, such as `disk4s1`. Read from the mount table,
/// not NSFileManager, whose list lags a mount by a moment, so a `watch`
/// callback that lists again sees the new volume.
fn mounts(hidden: bool) -> Vec<(PathBuf, Option<CString>)> {
    // SAFETY: a null buffer asks only for the count.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // Room for a few mounted between the two calls.
    let mut table: Vec<libc::statfs> = Vec::with_capacity(count.max(0) as usize + 8);
    let size = table.capacity() * std::mem::size_of::<libc::statfs>();
    // SAFETY: the buffer holds `size` bytes, and the call fills at most
    // that many entries before `set_len` covers them.
    let filled = unsafe {
        let filled = libc::getfsstat(table.as_mut_ptr(), size as i32, libc::MNT_NOWAIT);
        table.set_len(filled.max(0) as usize);
        filled
    };
    if filled < 0 {
        return Vec::new();
    }
    table
        .iter()
        .filter(|fs| hidden || fs.f_flags & libc::MNT_DONTBROWSE as u32 == 0)
        .map(|fs| {
            // SAFETY: the kernel NUL-terminates both names.
            let (path, from) = unsafe {
                (
                    CStr::from_ptr(fs.f_mntonname.as_ptr()),
                    CStr::from_ptr(fs.f_mntfromname.as_ptr()),
                )
            };
            let device = from.to_bytes().strip_prefix(b"/dev/");
            (
                PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())),
                device.and_then(|name| CString::new(name).ok()),
            )
        })
        .collect()
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOBSDNameMatching(port: libc::mach_port_t, options: u32, name: *const c_char)
    -> *mut c_void;
    fn IOServiceGetMatchingService(port: libc::mach_port_t, matching: *mut c_void) -> u32;
    fn IORegistryEntryGetParentEntry(entry: u32, plane: *const c_char, parent: *mut u32) -> i32;
    fn IORegistryEntryGetRegistryEntryID(entry: u32, id: *mut u64) -> i32;
    fn IOObjectConformsTo(object: u32, class: *const c_char) -> libc::boolean_t;
    fn IOObjectRelease(object: u32) -> i32;
}

/// The physical disk under the device `name`: the outermost storage medium
/// above it in IOKit's registry. An APFS volume sits in a container that
/// sits in a partition of the disk, beside the disk's other partitions.
fn physical_disk(name: &CStr) -> Option<u64> {
    let mut disk = None;
    // SAFETY: port 0 is the default main port; the matching dictionary is
    // consumed by the lookup; each entry is released once it's been asked
    // for its parent.
    unsafe {
        let matching = IOBSDNameMatching(0, 0, name.as_ptr());
        if matching.is_null() {
            return None;
        }
        let mut entry = IOServiceGetMatchingService(0, matching);
        while entry != 0 {
            let mut id = 0;
            if IOObjectConformsTo(entry, c"IOMedia".as_ptr()) != 0
                && IORegistryEntryGetRegistryEntryID(entry, &mut id) == 0
            {
                disk = Some(id);
            }
            let mut parent = 0;
            let found = IORegistryEntryGetParentEntry(entry, c"IOService".as_ptr(), &mut parent);
            IOObjectRelease(entry);
            entry = if found == 0 { parent } else { 0 };
        }
    }
    disk
}

fn volume(
    mount: PathBuf,
    disk: Option<u64>,
    values: &NSDictionary<NSURLResourceKey, AnyObject>,
) -> Volume {
    let get = |key: &NSURLResourceKey| values.objectForKey(key);
    let text = |key| get(key)?.downcast::<NSString>().ok().map(|s| s.to_string());
    let number = |key| get(key)?.downcast::<NSNumber>().ok();
    let flag = |key| number(key).is_some_and(|n| n.boolValue());
    let bytes = |key| number(key).map(|n| n.unsignedLongLongValue());
    // SAFETY: these are Foundation's constant keys.
    unsafe {
        let network = !flag(NSURLVolumeIsLocalKey);
        let share = get(NSURLVolumeURLForRemountingKey)
            .and_then(|url| url.downcast::<NSURL>().ok())
            .and_then(|url| url.absoluteString())
            .map(|url| VolumeId::Url(without_password(&url.to_string())));
        let uuid = text(NSURLVolumeUUIDStringKey).map(VolumeId::Uuid);
        Volume {
            name: text(NSURLVolumeLocalizedNameKey).unwrap_or_else(|| mount.display().to_string()),
            id: if network { share.or(uuid) } else { uuid },
            total: bytes(NSURLVolumeTotalCapacityKey).unwrap_or(0),
            free: bytes(NSURLVolumeAvailableCapacityForImportantUsageKey)
                .filter(|&free| free > 0)
                .or_else(|| bytes(NSURLVolumeAvailableCapacityKey))
                .unwrap_or(0),
            read_only: flag(NSURLVolumeIsReadOnlyKey),
            network,
            ejectable: flag(NSURLVolumeIsEjectableKey),
            removable: flag(NSURLVolumeIsRemovableKey),
            startup: flag(NSURLVolumeIsRootFileSystemKey),
            system: flag(NSURLVolumeIsRootFileSystemKey)
                .then(system_space)
                .flatten(),
            disk,
            mount,
        }
    }
}

/// Where macOS's own volumes are mounted: the sealed System volume at `/`,
/// then Preboot, VM and Update. Recovery isn't mounted, and Data is the
/// user's.
const SYSTEM_VOLUMES: [&str; 4] = [
    "/",
    "/System/Volumes/Preboot",
    "/System/Volumes/VM",
    "/System/Volumes/Update",
];

/// What macOS's own volumes take, which no walk of a folder sees. `None` on a
/// Mac without a separate Data volume, where `/` holds everything.
fn system_space() -> Option<u64> {
    if !Path::new("/System/Volumes/Data").is_dir() {
        return None;
    }
    Some(SYSTEM_VOLUMES.iter().filter_map(|at| space_used(at)).sum())
}

/// What the volume mounted at `mount` takes in its container.
fn space_used(mount: &str) -> Option<u64> {
    #[repr(C, packed(4))]
    struct Reply {
        length: u32,
        used: libc::off_t,
    }
    let path = CString::new(mount).ok()?;
    let mut asked = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_SPACEUSED,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    // SAFETY: all-zero is a valid `Reply`, and getattrlist writes at most
    // its size into it; the path is NUL-terminated and outlives the call.
    let mut reply: Reply = unsafe { std::mem::zeroed() };
    let got = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut asked).cast(),
            (&raw mut reply).cast(),
            size_of::<Reply>(),
            0,
        )
    };
    let used = reply.used;
    (got == 0).then(|| u64::try_from(used).ok()).flatten()
}

/// Finder ejects any volume but the startup disk's.
#[cfg(feature = "rules")]
pub(crate) const FIXED_DISKS_EJECT: bool = true;

/// Unmounts `volume`, with its whole disk when `ejected_with` says so.
/// Never forces, and waits for macOS.
pub fn unmount(volume: &Volume) -> Result<(), String> {
    let mut options = NSFileManagerUnmountOptions::WithoutUI;
    if whole_disk(volume) {
        options |= NSFileManagerUnmountOptions::AllPartitionsAndEjectDisk;
    }
    let (sent, done) = std::sync::mpsc::channel();
    let finished = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: Foundation passes a valid error or null.
        let _ = sent.send(unsafe { error.as_ref() }.map(refusal));
    });
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&volume.mount.to_string_lossy()));
        // SAFETY: the block only sends on a channel, which is thread-safe.
        unsafe {
            NSFileManager::defaultManager()
                .unmountVolumeAtURL_options_completionHandler(&url, options, &finished);
        }
    });
    match done.recv() {
        Ok(None) => Ok(()),
        Ok(Some(why)) => Err(format!("{}: {why}", volume.mount.display())),
        Err(_) => Err(format!("{}: macOS didn't answer.", volume.mount.display())),
    }
}

/// macOS's reason, naming the app that kept the volume busy when it says.
fn refusal(error: &NSError) -> String {
    let why = error.localizedDescription().to_string();
    // SAFETY: the key is Foundation's constant.
    let key = unsafe { NSFileManagerUnmountDissentingProcessIdentifierErrorKey };
    let pid = error
        .userInfo()
        .objectForKey(key)
        .and_then(|pid| pid.downcast::<NSNumber>().ok())
        .map(|pid| pid.intValue());
    match pid.map(|pid| (pid, process_name(pid))) {
        Some((pid, Some(name))) => format!("{why} {name} (pid {pid}) is using it."),
        Some((pid, None)) => format!("{why} Process {pid} is using it."),
        None => why,
    }
}

fn process_name(pid: i32) -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length.
    let n = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&name[..n as usize]).into_owned())
}

/// What `VQ_*` events in `sys/mount.h` mean a volume came, went or changed.
const VQ_MOUNT: u32 = 0x0008;
const VQ_UNMOUNT: u32 = 0x0010;
const VQ_UPDATE: u32 = 0x0100;

/// Calls `changed` on its own thread each time a volume is mounted,
/// unmounted or changes, through the kernel's file system events: no
/// polling, and nothing read. Hidden volumes count too, so `list` again to
/// see whether what's shown changed. Dropping it stops the thread.
pub struct Watch {
    queue: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub fn watch(changed: impl Fn() + Send + 'static) -> io::Result<Watch> {
    // SAFETY: kqueue has no preconditions; the descriptor is owned here.
    let queue = match unsafe { libc::kqueue() } {
        -1 => return Err(io::Error::last_os_error()),
        fd => unsafe { OwnedFd::from_raw_fd(fd) },
    };
    let raw = queue.as_raw_fd();
    change(raw, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0)?;
    change(raw, libc::EVFILT_FS, libc::EV_ADD | libc::EV_CLEAR, 0)?;
    let thread = std::thread::spawn(move || {
        loop {
            // SAFETY: an all-zero kevent is valid, and the call writes at
            // most the one it's given.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            let n =
                unsafe { libc::kevent(raw, std::ptr::null(), 0, &mut event, 1, std::ptr::null()) };
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if n <= 0 || event.filter == libc::EVFILT_USER {
                return;
            }
            if event.fflags & (VQ_MOUNT | VQ_UNMOUNT | VQ_UPDATE) != 0 {
                changed();
            }
        }
    });
    Ok(Watch {
        queue,
        thread: Some(thread),
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = change(
            self.queue.as_raw_fd(),
            libc::EVFILT_USER,
            0,
            libc::NOTE_TRIGGER,
        );
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn change(queue: i32, filter: i16, flags: u16, fflags: u32) -> io::Result<()> {
    // SAFETY: an all-zero kevent is valid.
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    event.filter = filter;
    event.flags = flags;
    event.fflags = fflags;
    // SAFETY: the change list holds one event and the queue is open.
    let n = unsafe {
        libc::kevent(
            queue,
            &raw mut event,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
