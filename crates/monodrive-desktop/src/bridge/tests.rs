use super::*;
use crate::service::Event;
use std::path::PathBuf;

pub(super) fn desk() -> Desk {
    Desk::new(
        Sender::new(|_, _: Event| {}),
        IndexGate::system(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
    )
}

pub(super) fn begin(desk: &Desk, run: u64) {
    lock(&desk.runs).insert(run, Stop::default());
}

#[test]
fn a_reviewed_removal_is_held_with_its_risk_under_the_requests_id() {
    let desk = desk();
    let hold = |with_folder: bool| {
        serde_json::to_vec(&serde_json::json!({
            "Worktrees": {
                "ask": {
                    "HoldRemoval": {
                        "repo": "/tmp/app/.git",
                        "path": "/tmp/fix",
                        "confirmed": {
                            "files": ["? new.txt"],
                            "paths": 1,
                            "changed": 42,
                            "commits": [],
                            "unpushed": 0,
                            "detached": false
                        },
                        "with_folder": with_folder
                    }
                }
            }
        }))
        .unwrap()
    };
    begin(&desk, 7);
    desk.answer(7, &hold(true)).unwrap().unwrap();
    let Some(Pending::Operation(ops::Request::RemoveWorktree {
        repo,
        path,
        confirmed,
        with_folder,
    })) = desk.replies.take(7)
    else {
        panic!("nothing held");
    };
    assert_eq!(
        (repo, path),
        (PathBuf::from("/tmp/app/.git"), PathBuf::from("/tmp/fix"))
    );
    assert_eq!(confirmed.files, ["? new.txt"]);
    assert_eq!(confirmed.changed, 42);
    assert!(with_folder);

    begin(&desk, 9);
    desk.answer(9, &hold(false)).unwrap().unwrap();
    assert!(matches!(
        desk.replies.take(9),
        Some(Pending::Operation(ops::Request::RemoveWorktree {
            with_folder: false,
            ..
        }))
    ));
}

#[test]
fn a_cancelled_or_ended_run_gets_no_answer() {
    let desk = desk();
    let ask = br#"{"Overview":{"ask":"Volumes"}}"#;
    begin(&desk, 7);
    assert!(desk.answer(7, ask).is_some());
    desk.cancel(7);
    assert!(desk.answer(7, ask).is_none());
    assert!(desk.answer(9, ask).is_none());
}

#[test]
fn saves_at_the_same_time_each_keep_what_the_other_changed() {
    let dir = tempfile::tempdir().unwrap();
    let desk = desk();
    let save = |run: u64| {
        begin(&desk, run);
        let settings = serde_json::json!({ (run.to_string()): run });
        let ask = serde_json::json!({
            "Settings": { "ask": { "Save": { "support": dir.path(), "settings": settings } } }
        });
        desk.answer(run, &serde_json::to_vec(&ask).unwrap())
            .unwrap()
            .unwrap();
    };
    std::thread::scope(|scope| {
        for lane in 0..4 {
            let save = &save;
            scope.spawn(move || (0..25).for_each(|n| save(lane * 25 + n)));
        }
    });
    let saved = crate::settings::read(&dir.path().join("settings.json")).unwrap();
    assert_eq!(saved.0.len(), 100);
}

#[test]
fn dismissing_a_request_stops_the_mount_it_waits_for() {
    let desk = desk();
    begin(&desk, 7);
    let mount = lock(&desk.runs)[&7].mount.clone();
    assert!(!mount.is_cancelled());
    desk.cancel(7);
    assert!(mount.is_cancelled());
}

#[test]
fn a_quota_crosses_as_blood_reads_a_variants_value() {
    let quota = Some(monodrive_core::cloud::Quota::Free(5));
    assert_eq!(
        serde_json::to_string(&quota).unwrap(),
        r#"{"Free":{"0":5}}"#
    );
}

#[test]
fn markdown_bridge_streams_binary_events_and_fences() {
    let dir = tempfile::tempdir().unwrap();
    let md = dir.path().join("doc.md");
    std::fs::write(&md, "# Hi\n\n```rust\nfn x() {}\n```\n").unwrap();

    let desk = desk();
    begin(&desk, 12);
    let ask_events = serde_json::to_vec(&serde_json::json!({
        "Markdown": { "ask": { "MarkdownEvents": { "path": md } } }
    }))
    .unwrap();
    let events = desk.answer(12, &ask_events).unwrap().unwrap();
    assert!(!events.is_empty());

    let ask_fences = serde_json::to_vec(&serde_json::json!({
        "Markdown": { "ask": { "HighlightFences": { "blocks": [{ "info": "rust", "text": "fn x() {}" }] } } }
    }))
    .unwrap();
    let fences = desk.answer(12, &ask_fences).unwrap().unwrap();
    assert_eq!(u32::from_le_bytes(fences[0..4].try_into().unwrap()), 1);
    assert!(u32::from_le_bytes(fences[4..8].try_into().unwrap()) >= 1);
}

#[test]
fn an_ask_carries_bytes_beside_its_words() {
    let packet = [&[0][..], &4u64.to_le_bytes(), b"{\"a\"", b"\0bytes"].concat();
    assert_eq!(super::unpacked(&packet), (&b"{\"a\""[..], &b"\0bytes"[..]));
    assert_eq!(super::unpacked(b"{}"), (&b"{}"[..], &b""[..]));
}
