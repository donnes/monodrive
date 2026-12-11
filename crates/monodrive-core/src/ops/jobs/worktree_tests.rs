use super::{Confirmed, WorktreeStep, worktree_items, worktree_ready};
use crate::ops::tests::{engine, moved, paths_of, run, status, submission, trash_fixture};
use crate::ops::*;
use crate::worktrees::tests::{fixture, real_tempdir, repo};
use crate::worktrees::{self, Git, Risk};
use std::fs;
use std::os::unix::net::UnixListener;

fn registration() -> (tempfile::TempDir, PathBuf, PathBuf, Confirmed) {
    let (dir, root) = real_tempdir();
    trash_fixture(&root, &root, 0);
    let main = root.join("repo");
    repo(&main);
    fixture(
        &main,
        &["worktree", "add", "-q", "-b", "feature", "../feature"],
    );
    let registration = main.join(".git/worktrees/feature");
    let confirmed = Confirmed {
        repo: main,
        risk: Risk::default(),
        with_folder: true,
    };
    (dir, root.join("feature"), registration, confirmed)
}

#[test]
fn registration_replaced_after_planning_is_refused() {
    let (_dir, path, admin, confirmed) = registration();
    let mut items = worktree_items(&path, &confirmed).unwrap();
    fs::rename(&admin, admin.with_extension("old")).unwrap();
    fs::create_dir(&admin).unwrap();
    let WorktreeStep {
        mut step,
        monitored,
    } = items.pop().unwrap();
    assert!(worktree_ready(&mut step, monitored.as_ref()).is_err());
}

#[test]
fn only_the_fsmonitor_socket_may_disappear_before_the_registration_moves() {
    let (dir, path, admin, confirmed) = registration();
    let socket = admin.join("fsmonitor--daemon.ipc");
    let short = dir.path().join("ipc");
    let _listener = UnixListener::bind(&short).unwrap();
    fs::rename(short, &socket).unwrap();
    let WorktreeStep {
        mut step,
        monitored,
    } = worktree_items(&path, &confirmed).unwrap().pop().unwrap();
    fs::rename(socket, dir.path().join("gone")).unwrap();
    let mut with_lock = step.clone();
    assert_eq!(
        worktree_ready(&mut step, monitored.as_ref()).unwrap(),
        admin
    );
    assert_eq!(step.stamp, disk::stamp(&admin).unwrap().1);
    fs::write(admin.join("locked"), "busy").unwrap();
    assert!(worktree_ready(&mut with_lock, monitored.as_ref()).is_err());
}

#[test]
fn removing_a_worktree_is_a_job_that_trashes_it_and_its_registration_and_undo_brings_it_back() {
    let (_state, _files, engine) = engine();
    let shared = jobs::Shared::new(engine, None);
    let (_dir, feature, registration, confirmed) = registration();
    let main = confirmed.repo;
    let remove = |confirmed: Risk, with_folder: bool| Request::RemoveWorktree {
        repo: main.clone(),
        path: feature.clone(),
        confirmed,
        with_folder,
    };
    // Queued at once, with git and the walk of its folder left to the job.
    let agent = Origin::Agent {
        client: Some("test".into()),
    };
    let removed = |request: Request| {
        let queued = shared
            .lock()
            .submit(submission(agent.clone(), request))
            .unwrap();
        assert!(queued.job && queued.items.is_empty());
        assert!(feature.exists() && registration.exists());
        jobs::run(&shared, queued.op);
        status(&shared, queued.op)
    };
    let why = |job: &Job| match &job.tasks[0].done {
        Some(Done::Failed(why)) => why.clone(),
        done => panic!("{done:?}"),
    };
    let listed = || {
        worktrees::list(&Git::find().unwrap(), &main)
            .unwrap()
            .worktrees
            .len()
    };

    // Changed since the person looked: nothing moves.
    std::fs::write(feature.join("new"), "").unwrap();
    let refused = removed(remove(Risk::default(), true));
    assert_eq!(refused.state, State::Failed);
    assert!(why(&refused).contains("changed since"), "{refused:?}");
    assert!(feature.exists() && registration.exists());

    let seen = worktrees::risk(&Git::find().unwrap(), &feature).unwrap();
    // Asked to forget it while its folder was away: back now, nothing moves.
    let refused = removed(remove(seen.clone(), false));
    assert!(why(&refused).contains("changed since"), "{refused:?}");
    assert!(feature.exists() && registration.exists());

    #[cfg(target_os = "macos")]
    {
        fixture(&feature, &["fsmonitor--daemon", "start"]);
        assert!(registration.join("fsmonitor--daemon.ipc").exists());
    }
    let done = removed(remove(seen, true));
    assert_eq!(
        (done.title.as_str(), done.state),
        ("Remove Worktree", State::Completed)
    );
    assert!(done.undoable);
    assert!(!feature.exists() && !registration.exists());
    assert_eq!(listed(), 1);
    let changes = agent_changes(&paths_of(&shared), 0, 10);
    assert!(
        changes
            .iter()
            .any(|change| (change.title.as_str(), change.items) == ("Remove Worktree", 1)),
        "{changes:?}"
    );
    assert_eq!(
        fixture(&main, &["branch", "--list", "feature"]).trim(),
        "feature",
        "the branch stays"
    );

    assert_eq!(
        moved(run(&mut shared.lock(), Request::Undo)),
        vec![registration.clone(), feature.clone()],
        "one undo, registration first"
    );
    assert_eq!(listed(), 2);
    assert!(feature.join("new").exists());
    assert_eq!(
        fixture(&feature, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "feature"
    );

    let queued = run(
        &mut shared.lock(),
        Request::RemoveWorktree {
            repo: main.clone(),
            path: main.clone(),
            confirmed: Risk::default(),
            with_folder: true,
        },
    )
    .unwrap();
    jobs::run(&shared, queued.op);
    let main_refused = status(&shared, queued.op);
    assert!(
        why(&main_refused).contains("own checkout"),
        "{main_refused:?}"
    );
    assert!(main.join(".git").exists());
}
