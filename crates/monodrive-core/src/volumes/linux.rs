//! Volumes on Linux: `/proc/self/mountinfo`, sysfs for the disk under each,
//! udisks for unmounting and powering off, and the mount table's poll for
//! changes.

#[cfg(feature = "rules")]
mod rules_impl {
    use super::super::{Volume, VolumeId, whole_disk};
    use std::ffi::{CString, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    /// One line of `/proc/self/mountinfo`.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Mount {
        pub(super) path: PathBuf,
        /// The kernel's `major:minor` for it.
        pub(super) number: String,
        pub(super) kind: String,
        pub(super) source: String,
        pub(super) read_only: bool,
    }

    /// Every real volume that's mounted, or with `hidden` false only those a
    /// file manager shows: `/`, drives under `/media`, `/run/media` and `/mnt`,
    /// anything mounted in the home folder, and network shares. Pseudo
    /// filesystems such as `/proc` never count. A filesystem mounted more than
    /// once, as Btrfs subvolumes are, shows once, at its shortest path.
    pub(crate) fn mounted(hidden: bool) -> Vec<Volume> {
        let Ok(table) = std::fs::read("/proc/self/mountinfo") else {
            return Vec::new();
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut mounts: Vec<Mount> = parse(&table)
            .into_iter()
            .filter(real)
            .filter(|mount| hidden || shown(mount, home.as_deref()))
            .collect();
        if !hidden {
            mounts.sort_by_key(|mount| mount.path.components().count());
            let mut seen = std::collections::HashSet::new();
            mounts.retain(|mount| !is_block(mount) || seen.insert(mount.source.clone()));
        }
        let mut volumes: Vec<Volume> = mounts.into_iter().map(volume).collect();
        volumes.extend(gvfs_shares());
        volumes.sort_by_key(|volume| !volume.startup);
        volumes
    }

    /// The SMB shares GVfs has mounted, each a folder of its FUSE mount named
    /// like `smb-share:server=nas.local,share=media`.
    fn gvfs_shares() -> Vec<Volume> {
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
            return Vec::new();
        };
        let Ok(items) = std::fs::read_dir(Path::new(&runtime).join("gvfs")) else {
            return Vec::new();
        };
        items
            .filter_map(Result::ok)
            .filter_map(|item| {
                let name = item.file_name().into_string().ok()?;
                let address = gvfs_address(&name)?;
                let mount = item.path();
                let (total, free) = capacity(&mount).unwrap_or((0, 0));
                let share = address.rsplit('/').next().unwrap_or(&address).to_owned();
                Some(Volume {
                    name: share,
                    disk: None,
                    id: Some(VolumeId::Url(address)),
                    total,
                    free,
                    read_only: false,
                    network: true,
                    ejectable: false,
                    removable: false,
                    startup: false,
                    system: None,
                    mount,
                })
            })
            .collect()
    }

    /// `smb://[user@]server[:port]/share` for a GVfs folder's name.
    pub(super) fn gvfs_address(name: &str) -> Option<String> {
        let keys = name.strip_prefix("smb-share:")?;
        let value = |key: &str| {
            keys.split(',')
                .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        };
        let user = value("user")
            .map(|user| format!("{user}@"))
            .unwrap_or_default();
        let port = value("port")
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        Some(format!(
            "smb://{user}{}{port}/{}",
            value("server")?,
            value("share")?
        ))
    }

    pub(super) fn parse(table: &[u8]) -> Vec<Mount> {
        String::from_utf8_lossy(table)
            .lines()
            .filter_map(|line| {
                let (before, after) = line.split_once(" - ")?;
                let mut fields = before.split(' ');
                let number = fields.nth(2)?.to_owned();
                let path = fields.nth(1)?;
                let options = fields.next()?;
                let mut rest = after.split(' ');
                let kind = rest.next()?.to_owned();
                let source = unescape(rest.next()?);
                Some(Mount {
                    path: PathBuf::from(OsStr::from_bytes(&unescape_bytes(path))),
                    number,
                    kind,
                    source,
                    read_only: options.split(',').any(|option| option == "ro"),
                })
            })
            .collect()
    }

    /// The kernel writes a space, tab, newline or backslash in a path as three
    /// octal digits after a backslash.
    fn unescape_bytes(field: &str) -> Vec<u8> {
        let bytes = field.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let octal = bytes.get(i + 1..i + 4).and_then(|digits| {
                let digits = std::str::from_utf8(digits).ok()?;
                u8::from_str_radix(digits, 8).ok()
            });
            match (bytes[i], octal) {
                (b'\\', Some(byte)) => {
                    out.push(byte);
                    i += 4;
                }
                (byte, _) => {
                    out.push(byte);
                    i += 1;
                }
            }
        }
        out
    }

    fn unescape(field: &str) -> String {
        String::from_utf8_lossy(&unescape_bytes(field)).into_owned()
    }

    const NETWORK: [&str; 8] = [
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "smbfs",
        "fuse.sshfs",
        "fuse.rclone",
        "9p",
    ];

    fn network(mount: &Mount) -> bool {
        NETWORK.contains(&mount.kind.as_str())
    }

    fn is_block(mount: &Mount) -> bool {
        mount.source.starts_with("/dev/")
    }

    /// A filesystem with files and room of its own: on a disk, on a share, or in
    /// memory, as `/tmp` often is.
    pub(super) fn real(mount: &Mount) -> bool {
        (is_block(mount) && mount.kind != "squashfs") || network(mount) || in_memory(mount)
    }

    fn in_memory(mount: &Mount) -> bool {
        mount.kind == "tmpfs"
    }

    pub(super) fn shown(mount: &Mount, home: Option<&Path>) -> bool {
        if in_memory(mount) {
            return false;
        }
        let path = &mount.path;
        path == Path::new("/")
            || network(mount)
            || ["/media", "/run/media", "/mnt"]
                .iter()
                .any(|top| path.starts_with(top))
            || home.is_some_and(|home| path.starts_with(home) && path != home)
    }

    fn volume(mount: Mount) -> Volume {
        let device = is_block(&mount).then(|| block_device(&mount)).flatten();
        let block = device
            .as_deref()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .map(str::to_owned);
        let disk = block.as_deref().map(|block| physical(block, 0));
        let (total, free) = capacity(&mount.path).unwrap_or((0, 0));
        let id = if network(&mount) {
            Some(VolumeId::Url(super::super::without_password(&mount.source)))
        } else {
            device
                .as_deref()
                .and_then(|device| linked_name("/dev/disk/by-uuid", device))
                .map(VolumeId::Uuid)
        };
        let label = device
            .as_deref()
            .and_then(|device| linked_name("/dev/disk/by-label", device));
        let startup = mount.path == Path::new("/");
        let name = label.unwrap_or_else(|| match mount.path.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => "File System".into(),
        });
        let disk_name = disk.as_deref();
        Volume {
            name,
            disk: disk_name.and_then(dev_number),
            id,
            total,
            free,
            read_only: mount.read_only,
            network: network(&mount),
            ejectable: disk_name
                .is_some_and(|disk| disk.starts_with("sr") || disk.starts_with("loop")),
            removable: disk_name.is_some_and(removable),
            startup,
            system: None,
            mount: mount.path,
        }
    }

    /// The block device a mount is on, by the kernel's number for it: a root
    /// mounted as `/dev/root` may name no file, or a node with no entry in
    /// `/sys/class/block`. Btrfs gives its mounts a number of its own, so those
    /// go by the device they name.
    pub(super) fn block_device(mount: &Mount) -> Option<PathBuf> {
        std::fs::canonicalize(Path::new("/sys/dev/block").join(&mount.number))
            .ok()
            .and_then(|sys| Some(Path::new("/dev").join(sys.file_name()?)))
            .or_else(|| std::fs::canonicalize(&mount.source).ok())
    }

    /// The disk under the block device `name`: a partition's disk, and for a
    /// device mapper or RAID device, the disk under what it's made from.
    fn physical(name: &str, depth: u8) -> String {
        let class = Path::new("/sys/class/block").join(name);
        if depth < 8
            && let Some(under) = std::fs::read_dir(class.join("slaves"))
                .ok()
                .and_then(|mut items| items.next()?.ok())
        {
            return physical(&under.file_name().to_string_lossy(), depth + 1);
        }
        if class.join("partition").exists()
            && let Ok(real) = std::fs::canonicalize(&class)
            && let Some(parent) = real.parent().and_then(Path::file_name)
        {
            return parent.to_string_lossy().into_owned();
        }
        name.to_owned()
    }

    /// The disk's device number, which names it for as long as it's attached.
    fn dev_number(disk: &str) -> Option<u64> {
        let dev =
            std::fs::read_to_string(Path::new("/sys/class/block").join(disk).join("dev")).ok()?;
        let (major, minor) = dev.trim().split_once(':')?;
        Some((major.parse::<u64>().ok()? << 32) | minor.parse::<u64>().ok()?)
    }

    /// Whether the disk can be unplugged: the kernel says so, or it's on USB.
    fn removable(disk: &str) -> bool {
        let class = Path::new("/sys/class/block").join(disk);
        std::fs::read_to_string(class.join("removable")).is_ok_and(|flag| flag.trim() == "1")
            || std::fs::canonicalize(&class)
                .is_ok_and(|real| real.to_string_lossy().contains("/usb"))
    }

    /// The name of the link in `dir` that leads to `device`, as udev names
    /// labels and UUIDs, with its `\x20`-style escapes undone.
    fn linked_name(dir: &str, device: &Path) -> Option<String> {
        std::fs::read_dir(dir)
            .ok()?
            .filter_map(Result::ok)
            .find(|link| std::fs::canonicalize(link.path()).is_ok_and(|to| to == device))
            .map(|link| udev_unescape(&link.file_name().to_string_lossy()))
    }

    pub(super) fn udev_unescape(name: &str) -> String {
        let mut out = Vec::with_capacity(name.len());
        let bytes = name.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let hex = bytes
                .get(i..i + 4)
                .filter(|escape| escape.starts_with(b"\\x"))
                .and_then(|escape| {
                    u8::from_str_radix(std::str::from_utf8(&escape[2..]).ok()?, 16).ok()
                });
            match hex {
                Some(byte) => {
                    out.push(byte);
                    i += 4;
                }
                None => {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn capacity(mount: &Path) -> Option<(u64, u64)> {
        let path = CString::new(mount.as_os_str().as_bytes()).ok()?;
        // SAFETY: an all-zero statvfs is valid, and the call writes only into it.
        let mut fs: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut fs) } != 0 {
            return None;
        }
        Some((
            fs.f_blocks.saturating_mul(fs.f_frsize),
            fs.f_bavail.saturating_mul(fs.f_frsize),
        ))
    }

    /// An internal disk's partitions are the system's, mounted from fstab, so
    /// only shares and drives that eject or unplug offer Eject.
    pub(crate) const FIXED_DISKS_EJECT: bool = false;

    /// Unmounts `volume` through udisks, as a file manager does, letting the
    /// session's polkit agent ask for a password where udisks wants one, and powers off
    /// its disk when `ejected_with` says the whole disk goes. A share mounted
    /// through FUSE goes with `fusermount3`, and any other with `umount`. Never
    /// forces.
    pub fn unmount(volume: &Volume) -> Result<(), String> {
        let mount = mount_of(&volume.mount);
        let run = |program: &str, args: &[&OsStr]| -> Result<(), String> {
            let out = std::process::Command::new(program)
                .args(args)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("{}: couldn't run {program}: {e}", volume.mount.display()))?;
            if out.status.success() {
                Ok(())
            } else {
                let why = reason(&String::from_utf8_lossy(&out.stderr));
                Err(format!("{}: {why}", volume.mount.display()))
            }
        };
        let path = volume.mount.as_os_str();
        // A GVfs share is a folder of GVfs's one FUSE mount, which gio unmounts.
        if mount.is_none()
            && gvfs_address(
                &volume
                    .mount
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            )
            .is_some()
        {
            return run("gio", &["mount".as_ref(), "-u".as_ref(), path]);
        }
        match mount {
            Some(mount) if is_block(&mount) => {
                let source = OsStr::new(&mount.source);
                run("udisksctl", &["unmount".as_ref(), "-b".as_ref(), source])?;
                if whole_disk(volume)
                    && let Some(block) = std::fs::canonicalize(&mount.source)
                        .ok()
                        .and_then(|device| Some(physical(device.file_name()?.to_str()?, 0)))
                {
                    let disk = Path::new("/dev").join(block);
                    run(
                        "udisksctl",
                        &["power-off".as_ref(), "-b".as_ref(), disk.as_os_str()],
                    )?;
                }
                Ok(())
            }
            Some(mount) if mount.kind.starts_with("fuse") => {
                run("fusermount3", &["-u".as_ref(), path])
                    .or_else(|_| run("fusermount", &["-u".as_ref(), path]))
            }
            _ => run("umount", &[path]),
        }
    }

    /// What a failed command says went wrong. udisksctl leads with its failing
    /// to start a text agent where there's no terminal, which isn't why, and
    /// names the D-Bus error before the reason.
    pub(super) fn reason(stderr: &str) -> String {
        let why = stderr
            .lines()
            .filter(|line| !line.starts_with("Error creating textual authentication agent"))
            .collect::<Vec<_>>()
            .join("\n");
        let why = why
            .split_once("GDBus.Error:")
            .and_then(|(_, error)| error.split_once(": "))
            .map_or(why.as_str(), |(_, why)| why);
        why.trim().to_owned()
    }

    fn mount_of(path: &Path) -> Option<Mount> {
        let table = std::fs::read("/proc/self/mountinfo").ok()?;
        parse(&table)
            .into_iter()
            .rev()
            .find(|mount| mount.path == path)
    }
}

#[cfg(feature = "rules")]
pub use rules_impl::unmount;
#[cfg(feature = "rules")]
pub(crate) use rules_impl::{FIXED_DISKS_EJECT, mounted};

#[cfg(all(feature = "rules", feature = "test-support"))]
pub mod parity {
    use super::rules_impl;
    use serde::Serialize;
    use std::path::{Path, PathBuf};

    #[derive(Serialize)]
    pub struct ParsedMount {
        pub path: PathBuf,
        pub number: String,
        pub kind: String,
        pub source: String,
        pub read_only: bool,
        pub real: bool,
        pub shown: bool,
    }

    pub fn parse_mounts(table: &[u8], home: Option<&Path>) -> Vec<ParsedMount> {
        rules_impl::parse(table)
            .into_iter()
            .map(|m| {
                let real = rules_impl::real(&m);
                let shown = rules_impl::shown(&m, home);
                ParsedMount {
                    path: m.path,
                    number: m.number,
                    kind: m.kind,
                    source: m.source,
                    read_only: m.read_only,
                    real,
                    shown,
                }
            })
            .collect()
    }

    pub fn gvfs_address(name: &str) -> Option<String> {
        rules_impl::gvfs_address(name)
    }

    pub fn udisks_reason(stderr: &str) -> String {
        rules_impl::reason(stderr)
    }
}

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// Calls `changed` on its own thread each time a volume is mounted,
/// unmounted or changes, which the kernel signals on the mount table: no
/// polling, and nothing read. Hidden volumes count too, so `list` again to
/// see whether what's shown changed. Dropping it stops the thread.
pub struct Watch {
    stop: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub fn watch(changed: impl Fn() + Send + 'static) -> io::Result<Watch> {
    let table = std::fs::File::open("/proc/self/mountinfo")?;
    // SAFETY: eventfd has no preconditions; the descriptor is owned here.
    let stop = match unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) } {
        -1 => return Err(io::Error::last_os_error()),
        fd => unsafe { OwnedFd::from_raw_fd(fd) },
    };
    let stop_fd = stop.as_raw_fd();
    let thread = std::thread::spawn(move || {
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: table.as_raw_fd(),
                    events: libc::POLLPRI,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: two pollfds, both open while this runs.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if fds[1].revents != 0 {
                return;
            }
            // The table signals until it's read again from the start.
            let _ = std::io::Read::read_to_end(&mut (&table), &mut Vec::new());
            let _ = std::io::Seek::rewind(&mut (&table));
            changed();
        }
    });
    Ok(Watch {
        stop,
        thread: Some(thread),
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the eventfd is open until this returns.
        unsafe { libc::eventfd_write(self.stop.as_raw_fd(), 1) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(all(test, feature = "rules"))]
mod tests {
    use super::rules_impl::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn mountinfo_lines_are_read_with_their_escapes_and_btrfs_shows_once() {
        let table = b"\
24 1 0:22 / / rw,noatime - btrfs /dev/mapper/root rw\n\
25 24 0:22 /@home /home rw,noatime - btrfs /dev/mapper/root rw\n\
26 24 0:5 / /proc rw - proc proc rw\n\
27 24 8:17 / /run/media/me/My\\040Drive ro,nosuid shared:1 - exfat /dev/sdb1 ro\n\
28 24 0:40 / /tmp rw,nosuid - tmpfs tmpfs rw\n";
        let mounts = parse(table);
        assert_eq!(mounts.len(), 5);
        assert_eq!(mounts[3].path, Path::new("/run/media/me/My Drive"));
        assert!(mounts[3].read_only && !mounts[0].read_only);
        assert_eq!(mounts[1].source, "/dev/mapper/root");
        assert_eq!(mounts[3].number, "8:17");
        let shown: Vec<&Mount> = mounts
            .iter()
            .filter(|mount| real(mount) && shown(mount, Some(Path::new("/home/me"))))
            .collect();
        assert_eq!(
            shown
                .iter()
                .map(|mount| mount.path.as_path())
                .collect::<Vec<_>>(),
            [Path::new("/"), Path::new("/run/media/me/My Drive")]
        );
        assert!(real(&mounts[4]), "files in /tmp aren't on the main disk");
        assert!(!real(&mounts[2]));
    }

    /// Azure's runners mount their root from a `/dev/root` node that
    /// `/sys/class/block` doesn't list, so the name finds no disk.
    #[test]
    fn a_mount_finds_its_device_by_number_whatever_its_source_is_called() {
        let Some(number) = std::fs::read_dir("/sys/dev/block")
            .ok()
            .and_then(|mut items| items.next()?.ok())
            .map(|item| item.file_name().to_string_lossy().into_owned())
        else {
            return;
        };
        let device = std::fs::canonicalize(format!("/sys/dev/block/{number}")).unwrap();
        let mount = Mount {
            path: PathBuf::from("/"),
            number,
            kind: "ext4".into(),
            source: "/dev/null".into(),
            read_only: false,
        };
        assert_eq!(
            block_device(&mount),
            Some(Path::new("/dev").join(device.file_name().unwrap()))
        );
    }

    #[test]
    fn a_gvfs_folder_names_its_share() {
        assert_eq!(
            gvfs_address("smb-share:server=nas.local,share=media").as_deref(),
            Some("smb://nas.local/media")
        );
        assert_eq!(
            gvfs_address("smb-share:port=445,server=nas,share=a,user=me").as_deref(),
            Some("smb://me@nas:445/a")
        );
        assert_eq!(gvfs_address("sftp:host=nas"), None);
    }

    #[test]
    fn a_udisks_failure_says_why_without_the_text_agent() {
        let stderr = "Error creating textual authentication agent: Error opening current \
controlling terminal for the process (`/dev/tty'): No such device or address \
(polkit-error-quark, 0)\n\
Error unmounting /dev/dm-1: GDBus.Error:org.freedesktop.UDisks2.Error.NotAuthorizedCanObtain: \
Not authorized to perform operation\n";
        assert_eq!(reason(stderr), "Not authorized to perform operation");
        assert_eq!(
            reason("umount: /mnt/a: target is busy.\n"),
            "umount: /mnt/a: target is busy."
        );
    }

    #[test]
    fn udev_escapes_are_undone() {
        assert_eq!(udev_unescape("My\\x20Disk\\x2f2"), "My Disk/2");
    }
}
