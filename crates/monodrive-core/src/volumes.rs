//! Mounted volumes as the sidebar lists them: what's mounted, a watch that hears
//! mounts and unmounts, and Eject. Reads volume metadata only, never a
//! volume's contents, so nothing here raises a privacy prompt.

use serde::{Deserialize, Serialize};
#[cfg(any(feature = "rules", not(target_os = "linux")))]
use std::path::Path;
use std::path::PathBuf;

#[cfg_attr(target_os = "macos", path = "volumes/macos.rs")]
#[cfg_attr(target_os = "linux", path = "volumes/linux.rs")]
#[cfg_attr(windows, path = "volumes/windows.rs")]
mod platform;
#[cfg(feature = "rules")]
use platform::FIXED_DISKS_EJECT;
#[cfg(any(feature = "rules", not(target_os = "linux")))]
pub(crate) use platform::mounted;
#[cfg(all(target_os = "linux", feature = "rules", feature = "test-support"))]
pub use platform::parity;
#[cfg(any(feature = "rules", target_os = "macos"))]
pub use platform::unmount;
pub use platform::{Watch, watch};

/// Which volume this is, whatever it's called and wherever it's mounted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeId {
    /// A local file system's UUID.
    Uuid(String),
    /// A network share's address, such as `smb://nas/photos`. macOS gives
    /// shares no lasting UUID.
    Url(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    pub name: String,
    #[serde(serialize_with = "crate::wire::path")]
    pub mount: PathBuf,
    /// The physical disk it's on, as IOKit's id for it. Ejecting the disk
    /// unmounts every volume with the same one. `None` for a network share.
    pub disk: Option<u64>,
    /// `None` when macOS knows none, as for some FAT drives.
    pub id: Option<VolumeId>,
    pub total: u64,
    /// What Finder calls available, purgeable space included.
    pub free: u64,
    pub read_only: bool,
    pub network: bool,
    /// Its media can be ejected, as a disk image or a card can.
    pub ejectable: bool,
    /// Its drive can be unplugged, as a USB drive can.
    pub removable: bool,
    pub startup: bool,
    /// What macOS's own volumes beside it take, for the startup disk.
    pub system: Option<u64>,
}

#[cfg(feature = "rules")]
impl Volume {
    /// Whether Eject is offered for it: never for the startup disk, and a
    /// fixed disk's volume only where the platform ejects those.
    pub fn ejects(&self) -> bool {
        !self.startup && (FIXED_DISKS_EJECT || self.network || self.ejectable || self.removable)
    }
}

/// The volumes Finder shows, the startup disk first. Each read can wait on
/// a slow network share, so call it off the UI thread.
#[cfg(any(feature = "rules", not(target_os = "linux")))]
pub fn list() -> Vec<Volume> {
    mounted(false)
}

/// Every mounted volume, hidden ones too, such as a disk image attached
/// with `-nobrowse`: what holds a path, whether Finder shows it or not.
#[cfg(any(feature = "rules", not(target_os = "linux")))]
pub fn all() -> Vec<Volume> {
    mounted(true)
}

/// The volume `path` is on: the one mounted deepest above it.
#[cfg(any(feature = "rules", not(target_os = "linux")))]
pub fn holding<'a>(volumes: &'a [Volume], path: &Path) -> Option<&'a Volume> {
    volumes
        .iter()
        .filter(|volume| path.starts_with(&volume.mount))
        .max_by_key(|volume| volume.mount.components().count())
}

/// Ejecting takes the whole disk, every volume on it, when its media can
/// be ejected or unplugged; otherwise it unmounts only this volume.
#[cfg(any(feature = "rules", not(target_os = "linux")))]
fn whole_disk(volume: &Volume) -> bool {
    volume.ejectable || volume.removable
}

/// `url` without any password, as macOS's remount address could hold one
/// for a share someone else mounted.
#[cfg(any(feature = "rules", not(target_os = "linux")))]
pub fn without_password(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.into();
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    match authority.rsplit_once('@') {
        Some((user, host)) => {
            let user = user.split(':').next().unwrap_or_default();
            format!("{scheme}://{user}@{host}{path}")
        }
        None => url.into(),
    }
}

/// The volumes ejecting `volume` takes: itself, and the others on its disk
/// when the whole disk goes.
#[cfg(feature = "rules")]
pub(crate) fn ejected_with<'a>(volume: &'a Volume, volumes: &'a [Volume]) -> Vec<&'a Volume> {
    let along = volumes.iter().filter(|other| {
        whole_disk(volume)
            && other.mount != volume.mount
            && other.disk.is_some()
            && other.disk == volume.disk
    });
    std::iter::once(volume).chain(along).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remount_address_loses_any_password_and_nothing_else() {
        assert_eq!(
            without_password("smb://me:secret@nas.local/media/"),
            "smb://me@nas.local/media/"
        );
        assert_eq!(
            without_password("smb://me@nas.local/media"),
            "smb://me@nas.local/media"
        );
        assert_eq!(without_password("smb://nas/a@b"), "smb://nas/a@b");
    }

    proptest::proptest! {
        /// A remount address loses any password, escaped as a URL escapes
        /// one, and one without a password stays as it was.
        #[test]
        fn a_remount_address_never_keeps_a_password(
            scheme in proptest::sample::select(vec!["smb", "afp", "nfs"]),
            user in "[a-z]{0,5}",
            password in "([a-zA-Z0-9:]|%40|%2F|%25|%3A){0,3}[XZ0-9]([a-zA-Z0-9:]|%40|%2F|%25|%3A){0,3}",
            host in "[a-z0-9]{1,6}(\\.local)?(:445)?",
            path in "(/[a-z:@ ]{0,6}){0,2}/?",
        ) {
            let bare = format!("{scheme}://{host}{path}");
            let named = format!("{scheme}://{user}@{host}{path}");
            proptest::prop_assume!(!named.contains(&password));
            proptest::prop_assert_eq!(without_password(&bare), bare.clone());
            proptest::prop_assert_eq!(without_password(&named), named.clone());
            let kept = without_password(&format!("{scheme}://{user}:{password}@{host}{path}"));
            proptest::prop_assert!(!kept.contains(&password), "{}", kept);
        }
    }

    #[test]
    fn the_startup_disk_is_listed_first_with_its_capacity() {
        // A container's root is an overlay, which is no disk to list.
        #[cfg(target_os = "linux")]
        if root_mount().contains(" - overlay ") {
            return;
        }
        let volumes = list();
        let startup = volumes.first().expect("a volume");
        assert!(startup.startup, "{volumes:?}");
        assert_eq!(startup.mount, crate::paths::startup_disk());
        assert!(startup.total > 0 && startup.free <= startup.total);
        // Linux reads it from udev's links, which a container or a CI VM
        // may lack.
        #[cfg(target_os = "macos")]
        assert!(matches!(startup.id, Some(VolumeId::Uuid(_))));
        assert!(!matches!(startup.id, Some(VolumeId::Url(_))));
        assert!(!startup.network);
        #[cfg(not(windows))]
        assert!(startup.disk.is_some(), "{startup:?}\n{}", root_mount());
        #[cfg(target_os = "macos")]
        assert!(startup.system.is_some_and(|system| system > 0));
    }

    /// The system's own account of the root's mount, for a failure to show.
    #[cfg(not(windows))]
    fn root_mount() -> String {
        let table = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        table
            .lines()
            .filter(|line| line.split(' ').nth(4) == Some("/"))
            .map(|line| {
                let number = line.split(' ').nth(2).unwrap_or_default();
                let sys = std::fs::canonicalize(format!("/sys/dev/block/{number}"));
                let source = line
                    .split(" - ")
                    .nth(1)
                    .and_then(|rest| rest.split(' ').nth(1))
                    .unwrap_or_default();
                format!(
                    "{line}\n  /sys/dev/block/{number} -> {sys:?}\n  {source} -> {:?}",
                    std::fs::canonicalize(source)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
