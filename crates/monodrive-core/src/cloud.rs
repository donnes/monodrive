//! Items iCloud Drive or a File Provider app, such as Dropbox, Google
//! Drive or OneDrive, keeps in the cloud. A placeholder is a dataless item:
//! `lstat` gives its name, size and dates, but reading it makes macOS
//! download it first, and listing a placeholder folder fetches its items.
//! Nothing here reads contents; downloading and removing a download ask
//! macOS through NSFileManager. docs/cloud.md records what reads what.
//! Linux has no placeholders, so there everything is local and nothing is
//! in a cloud folder.

use serde::Serialize;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

#[cfg_attr(target_os = "macos", path = "cloud/macos.rs")]
#[cfg_attr(target_os = "linux", path = "cloud/linux.rs")]
#[cfg_attr(windows, path = "cloud/windows.rs")]
mod platform;
pub use platform::{
    HERE, download, folders, free_space, fully_downloaded, progress, remove_download,
    without_downloads,
};

/// `SF_DATALESS` from <sys/stat.h>, which libc doesn't export: the kernel
/// sets it on every placeholder, whichever provider made it.
const SF_DATALESS: u32 = 0x4000_0000;

/// A folder iCloud Drive or a File Provider app keeps on this Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudFolder {
    pub name: String,
    pub path: PathBuf,
}

impl CloudFolder {
    /// Whether [`free_space`] asks this folder's provider what's left. Only
    /// iCloud Drive answers: no File Provider API gives a quota.
    pub fn reports_free_space(&self) -> bool {
        self.path.ends_with(ICLOUD_DRIVE)
    }
}

/// What a folder that [`reports_free_space`](CloudFolder::reports_free_space)
/// said about its account.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Quota {
    Free(u64),
    Failed,
}

/// Where iCloud Drive keeps its files under the home folder.
pub(crate) const ICLOUD_DRIVE: &str = "Library/Mobile Documents/com~apple~CloudDocs";

/// Whether an item's contents are on this Mac.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Availability {
    #[default]
    Local,
    /// Only its metadata is here.
    Placeholder,
    /// A placeholder macOS is downloading. Only `info` asks; a listing
    /// says `Placeholder`.
    Downloading,
    /// Not read, such as for a search result: the index keeps no flags.
    Unknown,
}

impl Availability {
    /// What the metadata from `lstat` says, which a listing already has.
    pub fn of(meta: &Metadata) -> Self {
        platform::availability(meta)
    }

    pub(crate) fn from_flags(flags: u32) -> Self {
        if flags & SF_DATALESS == 0 {
            Availability::Local
        } else {
            Availability::Placeholder
        }
    }

    pub fn is_local(self) -> bool {
        self == Availability::Local
    }
}

const NOT_DOWNLOADED: &str = " isn't downloaded. Download it first.";

pub(crate) fn not_in_cloud(path: &Path) -> String {
    format!(
        "{} isn't in iCloud Drive or a File Provider folder.",
        path.display()
    )
}

/// Why `path` isn't read: reading it would download it unseen.
pub fn not_downloaded(path: &Path) -> String {
    format!("{}{NOT_DOWNLOADED}", path.display())
}

/// The path a refusal from `not_downloaded` names, so whoever shows it can
/// offer to download it.
pub fn refused(why: &str) -> Option<PathBuf> {
    why.strip_suffix(NOT_DOWNLOADED).map(PathBuf::from)
}

/// Refuses to open `path` for reading when what it leads to is a
/// placeholder; opening follows links. When it can't be found, opening it
/// says why.
pub fn refuse_placeholder(path: &Path) -> Result<(), String> {
    std::fs::metadata(path).map_or(Ok(()), |meta| readable(path, Availability::of(&meta)))
}

fn readable(path: &Path, availability: Availability) -> Result<(), String> {
    match availability {
        Availability::Local => Ok(()),
        _ => Err(not_downloaded(path)),
    }
}

/// Reading `path` failed with `e`: as `not_downloaded` when `without_downloads`
/// stopped it from downloading.
pub fn read_error(path: &Path, e: &std::io::Error) -> String {
    if cfg!(unix) && e.raw_os_error() == Some(libc::EDEADLK) {
        not_downloaded(path)
    } else {
        format!("{}: {e}", path.display())
    }
}

/// Refuses `path` when it or anything in it is a placeholder, for work that
/// reads contents, such as a copy. Links aren't followed, and a placeholder
/// folder isn't listed. Folders that can't be read are left to that work.
pub fn refuse_placeholders(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !HERE {
        return Ok(());
    }
    if !Availability::of(&meta).is_local() {
        return Err(not_downloaded(path));
    }
    let mut folders = Vec::new();
    if meta.is_dir() {
        folders.push(path.to_path_buf());
    }
    while let Some(folder) = folders.pop() {
        let Ok(items) = std::fs::read_dir(&folder) else {
            continue;
        };
        for item in items.filter_map(Result::ok) {
            // DirEntry::metadata doesn't follow links.
            let Ok(meta) = item.metadata() else { continue };
            if !Availability::of(&meta).is_local() {
                return Err(not_downloaded(&item.path()));
            }
            if meta.is_dir() {
                folders.push(item.path());
            }
        }
    }
    Ok(())
}

/// What asking macOS to download or remove a download came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// macOS took the request and does the work in the background; `info`
    /// shows when it's done and why it failed if it does.
    Requested,
    /// Nothing to do: it's already downloaded, or already a placeholder.
    Unneeded,
}

/// Whether opening `path`, or where it leads, would read something that
/// isn't downloaded: it's a placeholder, or a folder, such as a document
/// package, that holds one. Reads the disk.
pub fn needs_download(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| {
        !Availability::of(&meta).is_local()
            || (meta.is_dir() && fully_downloaded(path) == Some(false))
    })
}

/// Where a download asked for with `download` stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// On its way, or not started yet.
    Running,
    Done,
    /// The provider's reason, or why `path` can't be read any more.
    Failed(String),
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::platform::{MATERIALIZE, MATERIALIZE_OFF, THREAD, getiopolicy_np};
    use super::*;

    #[test]
    fn cloud_folders_are_icloud_then_the_providers_by_name_and_nothing_else() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(folders(home.path()), []);
        let storage = home.path().join("Library/CloudStorage");
        for name in [
            "OneDrive-Personal",
            "Dropbox",
            ".hidden",
            "GoogleDrive-me@example.com",
            "GoogleDrive-work@example.com",
        ] {
            std::fs::create_dir_all(storage.join(name)).unwrap();
        }
        std::fs::write(storage.join("a file"), "").unwrap();
        let names =
            |home: &Path| -> Vec<String> { folders(home).into_iter().map(|f| f.name).collect() };
        // Two accounts of one provider keep their whole names apart.
        assert_eq!(
            names(home.path()),
            [
                "Dropbox",
                "GoogleDrive-me@example.com",
                "GoogleDrive-work@example.com",
                "OneDrive"
            ]
        );
        assert_eq!(
            folders(home.path())[3].path,
            storage.join("OneDrive-Personal")
        );
        let icloud = home
            .path()
            .join("Library/Mobile Documents/com~apple~CloudDocs");
        std::fs::create_dir_all(&icloud).unwrap();
        assert_eq!(
            folders(home.path())[0],
            CloudFolder {
                name: "iCloud Drive".into(),
                path: icloud
            }
        );
    }

    #[test]
    fn only_the_dataless_flag_makes_a_placeholder() {
        // What `ls -lO` shows as "compressed,dataless" on a placeholder.
        const UF_COMPRESSED: u32 = 0x20;
        assert_eq!(
            Availability::from_flags(UF_COMPRESSED | SF_DATALESS),
            Availability::Placeholder
        );
        assert_eq!(Availability::from_flags(UF_COMPRESSED), Availability::Local);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let meta = std::fs::symlink_metadata(dir.path().join("a.txt")).unwrap();
        assert_eq!(Availability::of(&meta), Availability::Local);
        assert_eq!(refuse_placeholders(dir.path()), Ok(()));
        // Outside the cloud, fileproviderd has nothing to say about a folder.
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert_eq!(fully_downloaded(dir.path()), None);
        assert!(!needs_download(&dir.path().join("a.txt")));
        assert!(!needs_download(&dir.path().join("sub")));
        // What's here is done; what's gone fails, rather than waiting forever.
        assert_eq!(progress(&dir.path().join("a.txt")), Progress::Done);
        assert_eq!(progress(&dir.path().join("sub")), Progress::Done);
        let gone = dir.path().join("gone.txt");
        assert_eq!(
            progress(&gone),
            Progress::Failed(format!(
                "{}: No such file or directory (os error 2)",
                gone.display()
            ))
        );
    }

    #[test]
    fn reading_refuses_what_isnt_downloaded_and_says_so_when_macos_stops_it() {
        let path = Path::new("/x/photo.jpg");
        let refused = Err("/x/photo.jpg isn't downloaded. Download it first.".to_string());
        assert_eq!(readable(path, Availability::Placeholder), refused);
        assert_eq!(readable(path, Availability::Downloading), refused);
        assert_eq!(readable(path, Availability::Unknown), refused);
        assert_eq!(readable(path, Availability::Local), Ok(()));
        assert_eq!(
            super::refused(&not_downloaded(path)),
            Some(path.to_path_buf())
        );
        assert_eq!(super::refused("/x/photo.jpg: Permission denied"), None);
        let stopped = std::io::Error::from_raw_os_error(libc::EDEADLK);
        assert_eq!(Err(read_error(path, &stopped)), refused);
        let gone = std::io::Error::from_raw_os_error(libc::ENOENT);
        assert_eq!(
            read_error(path, &gone),
            "/x/photo.jpg: No such file or directory (os error 2)"
        );

        let policy = || unsafe { getiopolicy_np(MATERIALIZE, THREAD) };
        let before = policy();
        assert_eq!(without_downloads(policy), MATERIALIZE_OFF);
        assert_eq!(policy(), before);
    }
}
