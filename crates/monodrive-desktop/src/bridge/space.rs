//! What storage_scan, folder_size and finding duplicates read. A scan's files
//! stay here, and Blood names each by its place in the scan.

use super::{Answer, Run, json};
use crate::service::Pending;
use monodrive_core::{
    ops::{Copies, Request},
    sizes,
    storage::{self, Compare, MAX_ITEMS, Report, Stop, Summary, Usage, Verified},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const EXPIRED: &str = "This scan has expired.";

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Adds up `folder` for `seconds` at most.
    Measure { folder: PathBuf, seconds: u64 },
    /// Scans `folder` for `seconds` at most, and answers with its `largest`
    /// files and `depth` levels of folders, `limit` of each.
    Scan {
        folder: PathBuf,
        seconds: u64,
        largest: usize,
        depth: usize,
        limit: usize,
    },
    /// Meets every file in the folder, and keeps them for the asks below,
    /// which share its `seconds`.
    Meet {
        folder: PathBuf,
        seconds: Option<u64>,
    },
    /// The files met of `least` bytes and up, and of one of `sizes` when
    /// given, that are as large as another.
    SameSize { least: u64, sizes: Option<Vec<u64>> },
    /// Which of `files` have the same contents.
    Read { files: Vec<usize>, whole: bool },
    /// What each of `files` is.
    Look { files: Vec<usize> },
    /// Forgets the scan but for those of `files` it read whole, which
    /// `HoldCleanup` can name.
    Keep { files: Vec<usize> },
    /// Holds a cleanup of what the request `scan`, or this one, kept.
    HoldCleanup {
        scan: Option<u64>,
        groups: Vec<Chosen>,
    },
    /// Forgets what this request kept.
    Forget,
}

#[derive(Deserialize)]
pub(super) struct Chosen {
    keep: Vec<usize>,
    trash: Vec<usize>,
}

#[derive(Serialize)]
struct Measured {
    bytes: u64,
    on_disk: u64,
    files: u64,
    folders: u64,
    unreadable: u64,
    placeholders: u64,
    complete: bool,
}

#[derive(Serialize)]
struct Used {
    path: String,
    bytes: u64,
    on_disk: u64,
    unshared: u64,
    placeholders: u64,
}

impl Used {
    fn new(path: &Path, usage: &Usage) -> Self {
        Self {
            path: shown(path),
            bytes: usage.bytes,
            on_disk: usage.on_disk,
            unshared: usage.unshared,
            placeholders: usage.placeholders,
        }
    }
}

/// A folder in the tree of the largest, each before those inside it.
#[derive(Serialize)]
struct Branch {
    /// How deep it is, 0 for one directly in the folder scanned.
    level: usize,
    used: Used,
    unreadable: bool,
    /// How many folders are directly inside it.
    folders: usize,
}

#[derive(Serialize)]
struct Scanned {
    total: Used,
    files: u64,
    folders: usize,
    /// How many folders are directly inside it.
    top: usize,
    largest: Vec<Used>,
    tree: Vec<Branch>,
    unreadable: Vec<String>,
    stopped: Option<Stop>,
    /// How many files and folders a scan meets before it stops.
    most: usize,
    summary: Summary,
}

#[derive(Serialize)]
struct Met {
    path: String,
    files: u64,
    unreadable: usize,
    stopped: Option<Stop>,
    most: usize,
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn deadline(seconds: u64) -> Option<Instant> {
    Instant::now().checked_add(Duration::from_secs(seconds))
}

fn branches(report: &Report, at: usize, level: usize, last: usize, limit: usize) -> Vec<Branch> {
    let mut out = Vec::new();
    if level == last {
        return out;
    }
    for &child in report.folders[at].children.iter().take(limit) {
        let folder = &report.folders[child];
        out.push(Branch {
            level,
            used: Used::new(&folder.path, &folder.usage),
            unreadable: folder.unreadable,
            folders: folder.children.len(),
        });
        out.append(&mut branches(report, child, level + 1, last, limit));
    }
    out
}

/// Runs `look` over the scan this request met.
fn with(run: &Run, look: impl FnOnce(&Compare) -> Answer) -> Answer {
    let scan = run.desk.replies.held(run.id, |held| match held {
        Pending::Compare(scan) => Some(Arc::clone(scan)),
        _ => None,
    });
    look(&*scan.ok_or(EXPIRED)?)
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Measure { folder, seconds } => {
                let size = sizes::measure(&folder, run.progress.flag(), deadline(seconds))?;
                json(&Measured {
                    bytes: size.bytes,
                    on_disk: size.on_disk,
                    files: size.files,
                    folders: size.folders,
                    unreadable: size.unreadable,
                    placeholders: size.placeholders,
                    complete: size.complete,
                })
            }
            Self::Scan {
                folder,
                seconds,
                largest,
                depth,
                limit,
            } => {
                let report = storage::scan(&folder, &run.progress, deadline(seconds))?;
                let root = report.root();
                json(&Scanned {
                    total: Used::new(&root.path, &root.usage),
                    files: root.usage.files,
                    folders: report.folders.len() - 1,
                    top: root.children.len(),
                    largest: report
                        .largest(largest)
                        .iter()
                        .map(|file| Used::new(&file.path, &file.usage))
                        .collect(),
                    tree: branches(&report, 0, 0, depth, limit),
                    stopped: report.stopped,
                    most: MAX_ITEMS,
                    summary: report.summary(),
                    unreadable: report.unreadable,
                })
            }
            Self::Meet { folder, seconds } => {
                let end = seconds.and_then(deadline);
                let report = storage::scan(&folder, &run.scan(), end)?;
                let met = Met {
                    path: shown(&report.root().path),
                    files: report.root().usage.files,
                    unreadable: report.unreadable.len(),
                    stopped: report.stopped,
                    most: MAX_ITEMS,
                };
                run.keep(Pending::Compare(Arc::new(Compare::new(report, end))));
                json(&met)
            }
            Self::SameSize { least, sizes } => with(run, |scan| {
                let wanted = |size| {
                    size >= least && sizes.as_ref().is_none_or(|sizes| sizes.contains(&size))
                };
                let mut out = Vec::new();
                for found in scan.same_size(wanted) {
                    let (dev, ino) = found.id.parts();
                    let row = [
                        found.file as u64,
                        found.size,
                        dev,
                        ino,
                        u64::from(found.placeholder),
                    ];
                    out.extend(row.iter().flat_map(|n| n.to_le_bytes()));
                }
                Ok(out)
            }),
            Self::Read { files, whole } => {
                with(run, |scan| json(&scan.read(&files, whole, &run.scan())))
            }
            Self::Look { files } => with(run, |scan| {
                let mut out = Vec::new();
                for looked in scan.look(&files) {
                    let path = looked.path.to_string_lossy();
                    for n in [looked.on_disk, looked.unshared, path.len() as u64] {
                        out.extend(n.to_le_bytes());
                    }
                    out.extend(path.as_bytes());
                }
                Ok(out)
            }),
            Self::Keep { files } => with(run, |scan| {
                run.keep(Pending::Verified(scan.verified(&files)));
                json(&())
            }),
            Self::HoldCleanup { scan, groups } => {
                let held = run
                    .desk
                    .replies
                    .held(scan.unwrap_or(run.id), |held| match held {
                        Pending::Verified(seen) => Some(cleanup(seen, &groups)),
                        _ => None,
                    });
                run.hold(held.ok_or(EXPIRED)??);
                json(&())
            }
            Self::Forget => {
                run.desk.replies.take(run.id);
                json(&())
            }
        }
    }
}

/// Only what was read whole, as it was then, can be in a cleanup, and only
/// beside a copy with the same contents that stays.
fn cleanup(read: &HashMap<usize, Verified>, groups: &[Chosen]) -> Result<Request, String> {
    let copies = |chosen: &Chosen| {
        let named = |files: &[usize]| {
            files
                .iter()
                .map(|file| read.get(file))
                .collect::<Option<Vec<_>>>()
                .ok_or("That copy wasn't read whole, so it stays.")
        };
        let (keep, trash) = (named(&chosen.keep)?, named(&chosen.trash)?);
        let stays = keep.first().ok_or("One copy has to stay.")?;
        if keep
            .iter()
            .chain(&trash)
            .any(|file| file.contents != stays.contents)
            || chosen.trash.iter().any(|file| chosen.keep.contains(file))
        {
            return Err("Those files aren't copies of each other, so they stay.".to_string());
        }
        let seen =
            |files: Vec<&Verified>| files.into_iter().map(|file| file.seen.clone()).collect();
        Ok(Copies {
            keep: seen(keep),
            trash: seen(trash),
        })
    };
    Ok(Request::TrashDuplicates {
        groups: groups.iter().map(copies).collect::<Result<_, String>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bridge::{
            Desk,
            tests::{begin, desk},
        },
        onboarding::IndexGate,
        service::{Event, PagesEvent, Sender},
    };
    use monodrive_core::{disk, paths};
    use serde_json::{Value, json};
    use std::fs;

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical(dir.path()).unwrap();
        (dir, root)
    }

    fn ask(desk: &Desk, run: u64, ask: Value) -> Result<Vec<u8>, String> {
        let ask = serde_json::to_vec(&json!({ "Space": { "ask": ask } })).unwrap();
        desk.answer(run, &ask).expect("the run was cancelled")
    }

    fn said(desk: &Desk, run: u64, what: Value) -> Value {
        serde_json::from_slice(&ask(desk, run, what).unwrap()).unwrap()
    }

    fn meet(desk: &Desk, run: u64, folder: &Path) -> Value {
        begin(desk, run);
        said(
            desk,
            run,
            json!({ "Meet": { "folder": folder, "seconds": null } }),
        )
    }

    /// The places of the files as large as another, by their sizes.
    fn same_size(desk: &Desk, run: u64, least: u64) -> Vec<(u64, u64)> {
        let rows = ask(desk, run, json!({ "SameSize": { "least": least } })).unwrap();
        rows.chunks(40)
            .map(|row| {
                let number = |at: usize| u64::from_le_bytes(row[at..at + 8].try_into().unwrap());
                (number(0), number(8))
            })
            .collect()
    }

    #[test]
    fn a_cleanup_holds_files_as_they_were_read_whole_and_no_others() {
        let (_dir, root) = folder();
        let [a, b, solo] = ["a", "b", "solo"].map(|name| root.join(name));
        fs::write(&a, "same bytes").unwrap();
        fs::write(&b, "same bytes").unwrap();
        fs::write(&solo, "other size").unwrap();
        fs::write(root.join("alone"), "alone").unwrap();
        let desk = desk();
        assert_eq!(meet(&desk, 7, &root)["files"], 4);
        assert_eq!(same_size(&desk, 7, 11), []);
        let files: Vec<u64> = same_size(&desk, 7, 1)
            .iter()
            .map(|(file, size)| {
                assert_eq!(*size, 10);
                *file
            })
            .collect();
        let place = |path: &Path| {
            let shown = |file: &&u64| {
                let row = ask(&desk, 7, json!({ "Look": { "files": [file] } })).unwrap();
                &row[24..] == path.to_str().unwrap().as_bytes()
            };
            *files.iter().find(shown).unwrap()
        };
        let (a_at, b_at, solo_at) = (place(&a), place(&b), place(&solo));
        let read = said(
            &desk,
            7,
            json!({ "Read": { "files": [a_at, b_at], "whole": true } }),
        );
        assert_eq!(read["same"][0], read["same"][1]);
        assert_eq!(read["whole"], json!([true, true]));
        let scanned = [&a, &b].map(|path| disk::stamp(path).unwrap());
        fs::write(&b, "edited since it was read").unwrap();
        said(&desk, 7, json!({ "Keep": { "files": files } }));
        let hold = |run: u64, trash: u64| {
            begin(&desk, run);
            let groups = json!([{ "keep": if trash == a_at { vec![] } else { vec![a_at] }, "trash": [trash] }]);
            ask(
                &desk,
                run,
                json!({ "HoldCleanup": { "scan": 7, "groups": groups } }),
            )
        };
        let why = hold(8, solo_at).unwrap_err();
        assert!(why.contains("wasn't read whole"), "{why}");
        assert!(desk.replies.take(8).is_none());
        assert_eq!(hold(12, a_at).unwrap_err(), "One copy has to stay.");
        // A scan stays there to plan from again.
        for run in [9, 10] {
            hold(run, b_at).unwrap();
            let Some(Pending::Operation(Request::TrashDuplicates { groups })) =
                desk.replies.take(run)
            else {
                panic!("not a cleanup");
            };
            let [Copies { keep, trash }] = groups.as_slice() else {
                panic!("not one group");
            };
            assert_eq!((&keep[0].path, keep[0].found), (&a, scanned[0]));
            assert_eq!((&trash[0].path, trash[0].found), (&b, scanned[1]));
        }
        said(&desk, 7, json!("Forget"));
        assert_eq!(hold(11, b_at).unwrap_err(), EXPIRED);
    }

    #[test]
    fn a_file_with_other_contents_is_never_a_copy_whatever_blood_says() {
        let (_dir, root) = folder();
        for (name, text) in [
            ("a", "same bytes"),
            ("b", "same bytes"),
            ("c", "other data"),
        ] {
            fs::write(root.join(name), text).unwrap();
        }
        let desk = desk();
        meet(&desk, 7, &root);
        let files: Vec<u64> = same_size(&desk, 7, 1)
            .iter()
            .map(|(file, _)| *file)
            .collect();
        let read = said(
            &desk,
            7,
            json!({ "Read": { "files": files, "whole": true } }),
        );
        let odd = (0..3)
            .find(|&n| {
                (0..3)
                    .filter(|&m| read["same"][m] == read["same"][n])
                    .count()
                    == 1
            })
            .unwrap();
        let twins: Vec<u64> = files
            .iter()
            .copied()
            .filter(|&file| file != files[odd])
            .collect();
        said(&desk, 7, json!({ "Keep": { "files": files } }));
        for (run, keep, trash) in [
            (8, vec![twins[0]], vec![files[odd]]),
            (9, vec![files[odd]], vec![twins[0]]),
            (10, vec![twins[0], files[odd]], vec![twins[1]]),
            (11, vec![twins[0]], vec![twins[0]]),
        ] {
            begin(&desk, run);
            let hold = json!({ "HoldCleanup": { "scan": 7, "groups": [{ "keep": keep, "trash": trash }] } });
            let why = ask(&desk, run, hold).unwrap_err();
            assert!(why.contains("aren't copies"), "{why}");
            assert!(desk.replies.take(run).is_none());
        }
    }

    #[test]
    fn a_dismissed_scan_keeps_nothing() {
        let desk = desk();
        begin(&desk, 10);
        let stop = super::super::lock(&desk.runs)[&10].clone();
        let run = Run {
            bytes: &[],
            id: 10,
            desk: &desk,
            progress: stop.progress,
            mount: stop.mount,
        };
        desk.cancel(10);
        run.hold(Request::Undo);
        assert!(run.scan().is_cancelled());
        assert!(desk.replies.take(10).is_none());
    }

    #[test]
    fn a_long_scan_says_how_many_files_it_met() {
        let (_dir, root) = folder();
        for n in 0..4096 {
            fs::write(root.join(n.to_string()), "").unwrap();
        }
        let (told, said) = std::sync::mpsc::channel();
        let desk = Desk::new(
            Sender::new(move |id, event| {
                if let Event::Pages {
                    event: PagesEvent::DuplicatesProgress { items, .. },
                } = event
                {
                    told.send((id, items)).unwrap();
                }
            }),
            IndexGate::system(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        );
        meet(&desk, 7, &root);
        assert_eq!(said.try_recv(), Ok((7, 4096)));
    }
}
