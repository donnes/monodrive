use super::{Answer, Run, allowed, json};
use monodrive_core::{
    archives::{self, Archive, Refusal},
    cloud, disk,
    entries::{self, Entry, Kind, Sort},
    paths,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// One folder of an archive, as `Level::frame` lays it out.
    Level {
        path: PathBuf,
        folder: String,
        sort: Sort,
    },
    /// Refuses to extract `entries`, or all of an archive when it names none,
    /// where or as the window can't. What the user picked from a page needs the
    /// stamp that page was read with.
    CheckExtract {
        archive: PathBuf,
        into: PathBuf,
        entries: Vec<String>,
        stamp: Option<String>,
    },
}

impl Ask {
    pub(super) fn answer(self, _: &Run) -> Answer {
        match self {
            Self::Level { path, folder, sort } => Level::read(&path, &folder, sort)?.frame(&path),
            Self::CheckExtract {
                archive,
                into,
                entries,
                stamp,
            } => json(&check_extract(&archive, &into, &entries, stamp)?),
        }
    }
}

#[derive(Serialize)]
struct Level {
    /// The archive as it was read, for `extract` to check.
    stamp: String,
    claimed: u64,
    listed: usize,
    total: u64,
    too_large: bool,
    refusal: Option<Refusal>,
    problems: HashMap<PathBuf, String>,
    #[serde(skip)]
    entries: Vec<Entry>,
}

impl Level {
    fn read(path: &Path, folder: &str, sort: Sort) -> Result<Self, String> {
        if allowed(path)?.to_str().is_none() {
            return Err("Choose an archive with an absolute UTF-8 path.".into());
        }
        let parts = if folder.is_empty() {
            Vec::new()
        } else {
            archives::parts(folder)?
        };
        let folder = parts.join("/");
        let stamp = stamp(path)?;
        let open = Archive::open(path)?;
        if self::stamp(path)? != stamp {
            return Err(format!(
                "{} changed while it was being read.",
                path.display()
            ));
        }
        let mut level = open.level(&folder);
        if level.entries.is_empty()
            && let Some((_, above)) = parts.split_last()
        {
            let target = path.join(&folder);
            let upper = open.level(&above.join("/"));
            if upper.problems.contains_key(&target)
                || !upper
                    .entries
                    .iter()
                    .any(|entry| entry.kind == Kind::Dir && entry.path == target)
            {
                return Err(format!(
                    "{} isn’t a folder in the archive.",
                    archives::printable(&folder)
                ));
            }
        }
        entries::sort(&mut level.entries, sort);
        Ok(Self {
            stamp,
            claimed: open.claimed(),
            listed: open.listed(),
            total: open.total,
            too_large: open.too_large(),
            refusal: open.refusal(),
            problems: level.problems,
            entries: level.entries,
        })
    }

    /// The length of the JSON that follows, then each entry: its kind, size
    /// and time, then its name, path inside the archive and label, each after
    /// its length. Numbers are little-endian.
    fn frame(&self, archive: &Path) -> Answer {
        let head = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let mut bytes = Vec::with_capacity(8 + head.len() + self.entries.len() * 96);
        bytes.extend_from_slice(&(head.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&head);
        for entry in &self.entries {
            bytes.push(match entry.kind {
                Kind::File => 0,
                Kind::Dir => 1,
                Kind::Link => 2,
                Kind::Other => 3,
            });
            bytes.extend_from_slice(&entry.size.to_le_bytes());
            bytes.extend_from_slice(&entry.modified.to_le_bytes());
            let inside = entry.path.strip_prefix(archive).unwrap_or(&entry.path);
            for text in [
                entry.name.as_str(),
                &inside.to_string_lossy(),
                &entry.kind_label(),
            ] {
                let len = u32::try_from(text.len()).map_err(|e| e.to_string())?;
                bytes.extend_from_slice(&len.to_le_bytes());
                bytes.extend_from_slice(text.as_bytes());
            }
        }
        Ok(bytes)
    }
}

fn stamp(path: &Path) -> Result<String, String> {
    cloud::refuse_placeholder(path)?;
    cloud::without_downloads(|| {
        let file = File::open(path).map_err(|e| cloud::read_error(path, &e))?;
        let id = disk::stamp_open(&file).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::to_string(&id).map_err(|e| e.to_string())
    })
}

fn check_extract(
    archive: &Path,
    into: &Path,
    entries: &[String],
    expected: Option<String>,
) -> Result<(), String> {
    allowed(archive)?;
    allowed(into)?;
    if disk::home_trash().is_some_and(|trash| is_in_trash(into, &trash)) {
        return Err("Nothing is extracted into the Trash.".into());
    }
    if let Some(expected) = expected {
        if stamp(archive)? != expected {
            return Err(format!(
                "{} changed. Reopen the archive before extracting.",
                archive.display()
            ));
        }
    } else if !entries.is_empty() {
        return Err("Reopen the archive before extracting selected items.".into());
    }
    for entry in entries {
        archives::parts(entry)?;
    }
    Ok(())
}

fn is_in_trash(into: &Path, trash: &Path) -> bool {
    if paths::tidy(into).starts_with(paths::tidy(trash)) {
        return true;
    }
    match (into.canonicalize(), trash.canonicalize()) {
        (Ok(into), Ok(trash)) => into.starts_with(trash),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn zipped(names: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bundle.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        for name in names {
            if name.ends_with('/') {
                zip.add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(b"inside").unwrap();
            }
        }
        zip.finish().unwrap();
        (dir, path)
    }

    #[test]
    fn a_level_opens_only_folders_the_archive_has_and_extracts_nothing() {
        let (dir, path) = zipped(&["docs/file.txt", "empty/"]);
        let read = |folder| Level::read(&path, folder, Sort::default());
        let names = |level: Level| -> Vec<String> {
            level.entries.into_iter().map(|entry| entry.name).collect()
        };
        assert_eq!(names(read("").unwrap()), ["docs", "empty"]);
        assert_eq!(names(read("docs").unwrap()), ["file.txt"]);
        assert!(read("empty").unwrap().entries.is_empty());
        for wrong in ["../docs", "/docs", "missing", "docs/file.txt"] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn extracting_what_was_picked_needs_the_archive_as_read_and_safe_names() {
        let (dir, path) = zipped(&["docs/a.txt", "../escape"]);
        let level = Level::read(&path, "", Sort::default()).unwrap();
        assert_eq!(level.refusal, Some(Refusal::Unextractable(1)));
        assert_eq!(level.problems.len(), 1);
        let pick = |names: &[&str], stamp: Option<&str>| {
            let names: Vec<String> = names.iter().map(ToString::to_string).collect();
            check_extract(&path, dir.path(), &names, stamp.map(str::to_owned))
        };
        let stamp = Some(level.stamp.as_str());
        assert!(pick(&["docs/a.txt"], stamp).is_ok());
        assert!(pick(&["../escape"], stamp).is_err());
        assert!(pick(&["docs/a.txt"], None).is_err());
        assert!(pick(&[], None).is_ok());
        std::fs::write(&path, b"replaced").unwrap();
        assert!(
            pick(&["docs/a.txt"], stamp)
                .unwrap_err()
                .contains("changed")
        );
        assert!(pick(&[], stamp).is_err());
    }

    #[test]
    fn a_folder_that_leads_into_the_trash_is_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("Trash");
        std::fs::create_dir_all(trash.join("old")).unwrap();
        assert!(is_in_trash(&trash.join("x/../old"), &trash));
        assert!(!is_in_trash(&dir.path().join("Trash 2"), &trash));
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(trash.join("old"), &link).unwrap();
            assert!(is_in_trash(&link, &trash));
        }
    }
}
