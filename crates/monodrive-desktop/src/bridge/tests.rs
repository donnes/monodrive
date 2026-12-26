use super::*;
use crate::service::Event;

pub(super) fn desk() -> Desk {
    Desk::new(
        Sender::new(|_, _: Event| {}),
        IndexGate::system(),
        Arc::default(),
        Arc::default(),
    )
}

pub(super) fn begin(desk: &Desk, run: u64) {
    lock(&desk.runs).insert(run, Stop::default());
}

#[test]
fn a_reviewed_change_is_handed_over_once_and_not_kept_for_a_dismissed_request() {
    let desk = desk();
    let ask = |run: u64, ask: serde_json::Value| {
        let ask = serde_json::to_vec(&serde_json::json!({ "Plans": { "ask": ask } })).unwrap();
        desk.answer(run, &ask)
    };
    let hold = serde_json::json!({ "Hold": { "change": "{}" } });
    let take = serde_json::json!({ "TakeHeld": { "token": 7 } });
    begin(&desk, 7);
    begin(&desk, 8);
    ask(7, hold.clone()).unwrap().unwrap();
    assert_eq!(ask(8, take.clone()).unwrap().unwrap(), br#""{}""#);
    assert_eq!(ask(8, take.clone()).unwrap().unwrap(), b"null");
    desk.cancel(7);
    assert!(ask(7, hold).is_none());
    assert_eq!(ask(8, take).unwrap().unwrap(), b"null");
}

#[test]
fn a_cancelled_or_ended_run_gets_no_answer() {
    let desk = desk();
    let ask = br#"{"Overview":{"ask":"Env"}}"#;
    begin(&desk, 7);
    assert!(desk.answer(7, ask).is_some());
    desk.cancel(7);
    assert!(desk.answer(7, ask).is_none());
    assert!(desk.answer(9, ask).is_none());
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
