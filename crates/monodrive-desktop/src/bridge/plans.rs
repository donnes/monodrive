use super::{Answer, Run, json};
use crate::service::Pending;
use monodrive_core::{
    Origin, disk,
    ops::{
        self, Request,
        rename::{Fingerprint, Rule},
    },
    volumes::{self, Volume},
    worktrees,
};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Holds a batch rename with what its preview saw, so only the same one can
    /// run.
    Rename {
        paths: Vec<PathBuf>,
        rule: Rule,
        preview: Fingerprint,
    },
    /// Holds exactly the items it counts.
    EmptyTrash,
    /// Holds the reviewed worktree removal under the window's run id for `Confirm`.
    HoldRemoval {
        repo: PathBuf,
        path: PathBuf,
        confirmed: worktrees::Risk,
        with_folder: bool,
    },
    /// Takes the held reviewed request for `token`, settles choices, and submits it.
    Confirm {
        token: u64,
        #[serde(default)]
        folders: Vec<PathBuf>,
        #[serde(default)]
        skip_problems: bool,
    },
}

#[derive(Serialize)]
struct Trashed {
    items: usize,
    hidden: usize,
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Rename {
                paths,
                rule,
                preview,
            } => {
                run.hold(Request::RenameMany {
                    paths,
                    rule,
                    preview: Some(preview),
                    skip_problems: false,
                });
                json(&())
            }
            Self::EmptyTrash => {
                let trash = disk::home_trash().ok_or("Couldn't locate the Trash.")?;
                count_trash(run, &trash, &volumes::list())
            }
            Self::HoldRemoval {
                repo,
                path,
                confirmed,
                with_folder,
            } => {
                run.hold(Request::RemoveWorktree {
                    repo,
                    path,
                    confirmed,
                    with_folder,
                });
                json(&true)
            }
            Self::Confirm {
                token,
                folders,
                skip_problems,
            } => {
                let Some(Pending::Operation(mut request)) = run.desk.replies.take(token) else {
                    return Err("This review has expired.".into());
                };
                settle(&mut request, &folders, skip_problems)?;
                json(&run.with_client(|c| c.submit(Origin::Window, request))?)
            }
        }
    }
}

fn count_trash(run: &Run, home: &Path, volumes: &[Volume]) -> Answer {
    let mut trashes = ops::trashes(home, volumes);
    match std::fs::symlink_metadata(home) {
        Ok(meta) if !meta.is_dir() => {
            return Err(format!(
                "{}: isn't the Trash folder it was, so nothing was erased.",
                home.display()
            ));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => trashes.retain(|trash| trash != home),
        _ => {}
    }
    let items = ops::trash_items(&trashes)?;
    let hidden = items
        .iter()
        .filter_map(|item| item.path.file_name())
        .filter(|name| name.as_encoded_bytes().starts_with(b"."))
        .count();
    let answer = json(&Trashed {
        items: items.len(),
        hidden,
    });
    run.hold(Request::EmptyTrash { items });
    answer
}

/// Applies what the user settled on in the review to the request held for it.
pub(crate) fn settle(request: &mut Request, folders: &[PathBuf], skip: bool) -> Result<(), String> {
    if let Request::Organize { groups } = request {
        if folders.is_empty() {
            return Err("Select at least one folder to organize.".into());
        }
        let offered = |folder: &PathBuf| groups.iter().any(|group| group.folder == *folder);
        if !folders.iter().all(offered) {
            return Err("Choose only folders from this review.".into());
        }
        groups.retain(|group| folders.contains(&group.folder));
    } else if !folders.is_empty() {
        return Err("This review has no folder choices.".into());
    }
    if let Request::RenameMany { skip_problems, .. } = request {
        *skip_problems = skip;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bridge::{
            Desk,
            tests::{begin, desk},
        },
        service::Pending,
    };
    use monodrive_core::paths;
    use serde_json::{Value, json};
    use std::{fs, sync::Arc};

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = paths::canonical(dir.path()).unwrap();
        (dir, root)
    }

    fn ask(desk: &Desk, run: u64, ask: Value) -> Result<Value, String> {
        let ask = serde_json::to_vec(&json!({ "Plans": { "ask": ask } })).unwrap();
        let answer = desk.answer(run, &ask).expect("the run was cancelled")?;
        Ok(serde_json::from_slice(&answer).unwrap())
    }

    fn held(desk: &Desk, run: u64) -> Request {
        match desk.replies.take(run) {
            Some(Pending::Operation(request)) => request,
            _ => panic!("nothing held"),
        }
    }

    #[test]
    fn a_batch_is_held_with_its_preview_and_skips_problems_only_when_told() {
        let (_dir, root) = folder();
        let path = root.join("draft.txt");
        let preview = json!([{ "path": path, "found": null, "name": "final.txt", "ok": true }]);
        let desk = desk();
        begin(&desk, 7);
        let rule = json!({ "type": "replace", "find": "draft", "with": "final" });
        let plan = json!({ "Rename": { "paths": [path], "rule": rule, "preview": preview } });
        ask(&desk, 7, plan).unwrap();

        let mut request = held(&desk, 7);
        let skips = |request: &Request| match request {
            Request::RenameMany {
                preview: seen,
                skip_problems,
                ..
            } => {
                assert_eq!(serde_json::to_value(seen).unwrap(), preview);
                *skip_problems
            }
            _ => panic!("not a batch"),
        };
        assert!(!skips(&request));
        settle(&mut request, &[], true).unwrap();
        assert!(skips(&request));
        settle(&mut request, &[], false).unwrap();
        assert!(!skips(&request));
        settle(&mut request, &[root], false).unwrap_err();
    }

    #[test]
    fn emptying_the_trash_holds_the_exact_items_it_counted() {
        let (_dir, root) = folder();
        let trash = root.join("Trash");
        fs::create_dir(&trash).unwrap();
        for name in [".DS_Store", ".hidden", "old.txt"] {
            fs::write(trash.join(name), name).unwrap();
        }
        let desk = desk();
        begin(&desk, 7);
        let run = Run {
            id: 7,
            desk: &desk,
            bytes: &[],
            progress: Arc::default(),
            mount: Arc::default(),
        };
        let answer = count_trash(&run, &trash, &[]).unwrap();
        assert_eq!(answer, br#"{"items":2,"hidden":1}"#);
        let counted = [".hidden", "old.txt"].map(|name| ops::TrashItem {
            path: trash.join(name),
            id: disk::id(&trash.join(name)).unwrap(),
        });
        fs::rename(trash.join("old.txt"), root.join("kept.txt")).unwrap();
        fs::write(trash.join("old.txt"), "another").unwrap();
        fs::write(trash.join("new.txt"), "new").unwrap();
        let Request::EmptyTrash { items } = held(&desk, 7) else {
            panic!("not Empty Trash");
        };
        assert_eq!(items, counted);

        count_trash(&run, &root.join("missing"), &[]).unwrap();
        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&trash, &link).unwrap();
            desk.replies.take(7);
            let why = count_trash(&run, &link, &[]).unwrap_err();
            assert!(why.contains("isn't the Trash folder it was"), "{why}");
            assert!(desk.replies.take(7).is_none());
        }
    }
}
