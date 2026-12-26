//! Which files are copies of each other, and what a cleanup of them may move
//! to the Trash. The Blood desktop has its own (`app/core_duplicates.blood`)
//! over what `compare` reads.

use super::{Progress, Report, SAMPLE, Stop};
use crate::disk::{FileId, Stamp};
use crate::ops::{self, Request, Seen};
use crate::wire;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

impl Report {
    /// Groups the files whose size `wanted` takes that have the same
    /// contents. Files of one size are candidates; reading 64 KiB at each
    /// one's start, middle and end splits them; reading them whole, and
    /// finding them unchanged after, verifies them. A file no larger than
    /// its three samples is read whole the first time. Hard links to one
    /// file are that file, never its duplicates. A cloud placeholder is
    /// never read: one the size of another file is listed as not
    /// downloaded instead. Stops when cancelled or at `deadline`; a group
    /// it hadn't finished reading stays as it was.
    pub fn duplicates(
        &self,
        wanted: &dyn Fn(u64) -> bool,
        progress: &Progress,
        deadline: Option<Instant>,
    ) -> Duplicates {
        let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
        for (i, file) in self.files.iter().enumerate() {
            if file.usage.bytes > 0 && wanted(file.usage.bytes) {
                by_size.entry(file.usage.bytes).or_default().push(i);
            }
        }
        let mut not_downloaded = Vec::new();
        let mut groups: Vec<(Match, Vec<usize>)> = by_size
            .into_values()
            .filter_map(|mut files| {
                files.sort_by_key(|&i| self.files[i].id);
                files.dedup_by(|a, b| {
                    let id = self.files[*a].id;
                    id.known() && id == self.files[*b].id
                });
                if files.len() < 2 {
                    return None;
                }
                let (cloud, local): (Vec<usize>, Vec<usize>) =
                    files.into_iter().partition(|&i| self.files[i].placeholder);
                not_downloaded.extend(cloud.iter().map(|&i| self.path(&self.files[i])));
                (local.len() > 1).then_some((Match::Size, local))
            })
            .collect();
        not_downloaded.sort();
        let mut unreadable = Vec::new();
        let mut found: HashMap<usize, (FileId, Stamp)> = HashMap::new();
        let mut stopped = None;
        for from in [Match::Size, Match::Sample] {
            let picked: Vec<usize> = groups
                .iter()
                .filter(|(matched, _)| *matched == from)
                .flat_map(|(_, files)| files.iter().copied())
                .collect();
            let (read, stop) = self.read(&picked, from == Match::Sample, progress, deadline);
            let mut digests: HashMap<usize, blake3::Hash> = HashMap::new();
            let mut failed = HashSet::new();
            for (i, result) in read {
                match result {
                    Ok(read) => {
                        digests.insert(i, read.hash);
                        if let Some(stamp) = read.found {
                            found.insert(i, stamp);
                        }
                    }
                    Err(why) => {
                        failed.insert(i);
                        unreadable.push(why);
                    }
                }
            }
            groups = groups
                .into_iter()
                .flat_map(|(matched, mut files)| {
                    if matched != from {
                        return vec![(matched, files)];
                    }
                    files.retain(|i| !failed.contains(i));
                    if files.len() < 2 {
                        return Vec::new();
                    }
                    if files.iter().any(|i| !digests.contains_key(i)) {
                        return vec![(matched, files)];
                    }
                    let small = self.files[files[0]].usage.bytes <= 3 * SAMPLE;
                    let next = if small || from == Match::Sample {
                        Match::Content
                    } else {
                        Match::Sample
                    };
                    split(next, files, &digests)
                })
                .filter(|(_, files)| files.len() > 1)
                .collect();
            if stop.is_some() {
                stopped = stop;
                break;
            }
        }
        let mut groups: Vec<Group> = groups
            .into_iter()
            .map(|(matched, files)| {
                let size = self.files[files[0]].usage.bytes;
                let mut members: Vec<Member> = files
                    .into_iter()
                    .map(|i| Member {
                        path: self.path(&self.files[i]),
                        on_disk: self.files[i].usage.on_disk,
                        unshared: self.files[i].usage.unshared,
                        found: found.get(&i).copied().filter(|_| matched == Match::Content),
                    })
                    .collect();
                members.sort_by(|a, b| a.path.cmp(&b.path));
                Group {
                    size,
                    matched,
                    members,
                }
            })
            .collect();
        groups.sort_by(|a, b| {
            (b.matched == Match::Content)
                .cmp(&(a.matched == Match::Content))
                .then(b.wasted().cmp(&a.wasted()))
                .then(a.members[0].path.cmp(&b.members[0].path))
        });
        unreadable.sort();
        Duplicates {
            groups,
            unreadable,
            not_downloaded,
            stopped: stopped.or(self.stopped),
        }
    }
}

/// Splits `files` by their digests into groups that match as `matched`.
/// Files without one have dropped out.
fn split(
    matched: Match,
    files: Vec<usize>,
    digests: &HashMap<usize, blake3::Hash>,
) -> Vec<(Match, Vec<usize>)> {
    let mut by: HashMap<blake3::Hash, Vec<usize>> = HashMap::new();
    for i in files {
        if let Some(hash) = digests.get(&i) {
            by.entry(*hash).or_default().push(i);
        }
    }
    by.into_values().map(|files| (matched, files)).collect()
}

/// How much two or more files were found to have in common.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Match {
    /// The same size; not read.
    Size,
    /// The same size, start, middle and end; not read whole.
    Sample,
    /// Read whole and found the same: verified, and so offered for cleanup.
    Content,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Member {
    #[serde(serialize_with = "wire::path")]
    pub path: PathBuf,
    pub on_disk: u64,
    /// What trashing it alone frees once the Trash is emptied: less than
    /// its size when it's an APFS clone or a snapshot holds it.
    pub unshared: u64,
    /// The file and its stamp, as verified, which a cleanup checks again.
    #[serde(skip)]
    found: Option<(FileId, Stamp)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Group {
    /// Each member's length.
    pub size: u64,
    pub matched: Match,
    /// By path.
    pub members: Vec<Member>,
}

impl Group {
    /// The bytes all but one of them hold.
    pub fn wasted(&self) -> u64 {
        self.size * (self.members.len() as u64 - 1)
    }
}

pub struct Duplicates {
    /// Verified groups first, then candidates; each by the space all but
    /// one copy take, most first.
    pub groups: Vec<Group>,
    /// Files left out because they couldn't be read or changed since the
    /// scan, with why.
    pub unreadable: Vec<String>,
    /// Cloud placeholders the size of another file, never read, so neither
    /// verified nor ruled out. By path.
    pub not_downloaded: Vec<PathBuf>,
    /// Why the scan or the reading stopped early, if it did.
    pub stopped: Option<Stop>,
}

impl Duplicates {
    /// A plan to trash exactly `trash`, each a member of a verified group.
    /// Refused whole when a path isn't one, or when it would leave a group
    /// without a copy.
    pub fn cleanup(&self, trash: &[PathBuf]) -> Result<Cleanup, String> {
        if trash.is_empty() {
            return Err("Name at least one copy to trash.".into());
        }
        let mut problems = Vec::new();
        for path in trash {
            let verified = self.groups.iter().any(|group| {
                group.matched == Match::Content && group.members.iter().any(|m| m.path == *path)
            });
            if !verified {
                problems.push(format!(
                    "{}: not a verified duplicate in this scan.",
                    path.display()
                ));
            }
        }
        let mut cleanup = Cleanup {
            groups: Vec::new(),
            frees: 0,
        };
        for group in self.groups.iter().filter(|g| g.matched == Match::Content) {
            let seen = |member: &Member| {
                member.found.map(|found| Seen {
                    path: member.path.clone(),
                    found,
                })
            };
            let (gone, kept): (Vec<&Member>, Vec<&Member>) =
                group.members.iter().partition(|m| trash.contains(&m.path));
            if gone.is_empty() {
                continue;
            }
            if kept.is_empty() {
                problems.push(format!(
                    "Keep at least one of {}.",
                    group
                        .members
                        .iter()
                        .map(|m| m.path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                continue;
            }
            cleanup.frees += gone.iter().map(|m| m.unshared).sum::<u64>();
            cleanup.groups.push(ops::Copies {
                keep: kept.into_iter().filter_map(seen).collect(),
                trash: gone.into_iter().filter_map(seen).collect(),
            });
        }
        if problems.is_empty() {
            Ok(cleanup)
        } else {
            Err(problems.join("\n"))
        }
    }
}

/// Which verified copies go to the Trash and which stay, as a preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Cleanup {
    pub groups: Vec<ops::Copies>,
    /// What trashing them frees once the Trash is emptied, at least: copies
    /// sharing blocks only with each other free those too.
    pub frees: u64,
}

impl Cleanup {
    /// One trash operation for the owner, which refuses each copy that
    /// changed since, and every copy of a group none of whose kept copies
    /// is as it was.
    pub fn request(&self) -> Request {
        Request::TrashDuplicates {
            groups: self.groups.clone(),
        }
    }
}
