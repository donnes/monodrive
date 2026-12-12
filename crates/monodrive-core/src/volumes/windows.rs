//! Drives on Windows: one volume per drive letter. A watch hears drives
//! come and go by asking for the letters every couple of seconds, which
//! reads nothing from the drives.

use super::{Volume, VolumeId};
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

pub(crate) fn mounted(_hidden: bool) -> Vec<Volume> {
    let system = std::env::var_os("SystemDrive").map(PathBuf::from);
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| drive(char::from(b'A' + i), system.as_deref()))
        .collect()
}

fn drive(letter: char, system: Option<&Path>) -> Option<Volume> {
    let mount = PathBuf::from(format!("{letter}:\\"));
    let root: Vec<u16> = mount.as_os_str().encode_wide().chain([0]).collect();
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    let mut label = [0u16; 261];
    let (mut serial, mut flags) = (0u32, 0u32);
    let read = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    } != 0;
    // An empty card reader or optical drive: nothing mounted.
    if !read {
        return None;
    }
    let label = String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)]);
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    let startup = system.is_some_and(|s| s.as_os_str().eq_ignore_ascii_case(format!("{letter}:")));
    Some(Volume {
        name: if label.is_empty() {
            format!("Local Disk ({letter}:)")
        } else {
            format!("{label} ({letter}:)")
        },
        mount,
        disk: None,
        id: Some(VolumeId::Uuid(format!("{serial:08X}"))),
        total,
        free,
        read_only: flags & FILE_READ_ONLY_VOLUME != 0,
        network: kind == DRIVE_REMOTE,
        ejectable: kind == DRIVE_CDROM,
        removable: kind == DRIVE_REMOVABLE,
        startup,
        system: None,
    })
}

/// Explorer ejects only drives that eject or unplug, and disconnects shares.
pub(crate) const FIXED_DISKS_EJECT: bool = false;

/// Disconnects a mapped share as Explorer does, so it isn't mapped again at
/// the next sign-in. Ejects a drive's media once nothing has files open on
/// it, which for a USB drive means it can be unplugged. Never forces.
pub(crate) fn unmount(volume: &Volume) -> Result<(), String> {
    let letter: Vec<u16> = volume.mount.as_os_str().encode_wide().take(2).collect();
    let ejected = if volume.network {
        disconnect(&letter)
    } else {
        eject(&letter)
    };
    ejected.map_err(|e| format!("{}: {e}", volume.name))
}

fn disconnect(letter: &[u16]) -> io::Result<()> {
    use windows_sys::Win32::NetworkManagement::WNet::{
        CONNECT_UPDATE_PROFILE, WNetCancelConnection2W,
    };
    let name: Vec<u16> = letter.iter().copied().chain([0]).collect();
    // SAFETY: the name is NUL-terminated and outlives the call.
    match unsafe { WNetCancelConnection2W(name.as_ptr(), CONNECT_UPDATE_PROFILE, 0) } {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

fn eject(letter: &[u16]) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_STORAGE_EJECT_MEDIA,
        IOCTL_STORAGE_MEDIA_REMOVAL, PREVENT_MEDIA_REMOVAL,
    };
    let device = format!(r"\\.\{}", String::from_utf16_lossy(letter));
    let drive = std::fs::File::options()
        .read(true)
        .write(true)
        .open(device)?;
    let control = |code: u32, input: Option<&PREVENT_MEDIA_REMOVAL>| {
        let (data, size) = input.map_or((std::ptr::null(), 0), |input| {
            (
                std::ptr::from_ref(input).cast(),
                size_of::<PREVENT_MEDIA_REMOVAL>() as u32,
            )
        });
        let mut returned = 0u32;
        // SAFETY: the handle is open, and `data` holds `size` bytes for the call.
        let done = unsafe {
            DeviceIoControl(
                drive.as_raw_handle(),
                code,
                data,
                size,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if done == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    control(FSCTL_LOCK_VOLUME, None)
        .map_err(|_| io::Error::other("a program has files open on it."))?;
    control(FSCTL_DISMOUNT_VOLUME, None)?;
    control(
        IOCTL_STORAGE_MEDIA_REMOVAL,
        Some(&PREVENT_MEDIA_REMOVAL {
            PreventMediaRemoval: false,
        }),
    )?;
    control(IOCTL_STORAGE_EJECT_MEDIA, None)
}

/// Calls `changed` on its own thread when a drive letter comes or goes, by
/// asking for the letters every couple of seconds. Dropping it stops the
/// thread.
pub struct Watch {
    _stop: std::sync::mpsc::Sender<()>,
}

pub fn watch(changed: impl Fn() + Send + 'static) -> io::Result<Watch> {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("monodrive-drives".into())
        .spawn(move || {
            // SAFETY: GetLogicalDrives has no preconditions.
            let mut last = unsafe { GetLogicalDrives() };
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(std::time::Duration::from_secs(2))
            {
                // SAFETY: as above.
                let now = unsafe { GetLogicalDrives() };
                if now != last {
                    last = now;
                    changed();
                }
            }
        })?;
    Ok(Watch { _stop: stop })
}
