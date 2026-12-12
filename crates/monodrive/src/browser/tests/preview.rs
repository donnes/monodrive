use super::*;
use crate::browser::*;

/// The names Quick Look was asked to show, and the one in front.
fn previewed(
    browser: &Entity<Browser>,
    cx: &mut VisualTestContext,
) -> Option<(Vec<String>, usize)> {
    browser.read_with(cx, |browser, _| {
        let preview = browser.preview.as_ref()?;
        let names = preview
            .items
            .iter()
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        Some((names, preview.index))
    })
}

#[gpui::test]
fn space_previews_the_selection_and_quick_look_follows_it(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    std::fs::write(project.join("b.txt"), "").unwrap();
    std::fs::write(project.join("c.txt"), "").unwrap();
    let (browser, cx) = browse(&project, cx);
    let one = |name: &str| Some((vec![name.to_string()], 0));
    press(cx, "space");
    assert_eq!(previewed(&browser, cx), None);
    // A folder has no preview.
    press(cx, "down space");
    assert_eq!(shown(&browser, cx).1, ["docs"]);
    assert_eq!(previewed(&browser, cx), None);
    press(cx, "down down space");
    assert_eq!(previewed(&browser, cx), one("a.txt"));
    // The arrows still move the selection, and the panel follows; it
    // pages through several from the cursor.
    press(cx, "down");
    assert_eq!(previewed(&browser, cx), one("b.txt"));
    press(cx, "shift-down");
    assert_eq!(
        previewed(&browser, cx),
        Some((vec!["b.txt".into(), "c.txt".into()], 1))
    );
    // Space again leaves it open, as it plays and pauses there; Esc closes
    // it and keeps the selection. ⌘Y opens it too.
    press(cx, "space");
    assert!(previewed(&browser, cx).is_some());
    press(cx, "escape");
    assert_eq!(previewed(&browser, cx), None);
    assert_eq!(shown(&browser, cx).1, ["b.txt", "c.txt"]);
    press(cx, "cmd-y");
    assert!(previewed(&browser, cx).is_some());
    press(cx, "escape");
    assert_eq!(previewed(&browser, cx), None);
    // The arrows moving onto a folder close it.
    press(cx, FIRST);
    press(cx, "down down space up");
    assert_eq!(shown(&browser, cx).1, ["zeta"]);
    assert_eq!(previewed(&browser, cx), None);
    // Going into a folder selects nothing, and going back selects the folder
    // left, so either way it closes.
    press(cx, FIRST);
    press(cx, "cmd-down");
    assert_eq!(shown(&browser, cx), (vec!["inner.md".into()], vec![]));
    press(cx, "down space");
    assert_eq!(previewed(&browser, cx), one("inner.md"));
    press(cx, "cmd-[");
    assert_eq!(previewed(&browser, cx), None);
    press(cx, "down down space");
    assert_eq!(previewed(&browser, cx), one("a.txt"));
    // Space types in the search field, and the panel stays as it was.
    // A lone space searches for nothing, so the index never starts.
    press(cx, "cmd-f space");
    let typed = in_pane(&browser, cx, |b, cx| b.search.read(cx).text().to_string());
    assert_eq!(typed, " ");
    assert_eq!(previewed(&browser, cx), one("a.txt"));
    press(cx, "escape escape");
    assert_eq!(previewed(&browser, cx), None);
    // It types in a name being edited too.
    press(cx, &format!("{LAST} {RENAME} space"));
    assert_eq!(editing(&browser, cx), Some((" .txt".into(), None)));
    assert_eq!(previewed(&browser, cx), None);
}

/// What the pane's preview is showing: its selector on screen.
pub(super) fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

#[gpui::test]
fn the_preview_takes_the_panes_list_and_gives_it_back(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    std::fs::write(project.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(project.join("b.md"), "# Title\n\nBody.\n").unwrap();
    let (browser, cx) = browse(&project, cx);
    press(cx, LAST);
    assert_eq!(shown(&browser, cx).1, ["b.md"]);
    press(cx, "space");
    assert!(drawn(cx, "preview-markdown"));
    assert!(cx.debug_bounds("preview-text").is_none());
    // The keys stayed on the list, so the arrows move what it shows.
    press(cx, "up");
    assert_eq!(shown(&browser, cx).1, ["a.txt"]);
    assert!(drawn(cx, "preview-text"));
    // A click in it isn't a click on the list, which would let go of the file.
    let at = cx.debug_bounds("preview-text").unwrap().center();
    cx.simulate_click(at, with(""));
    assert_eq!(shown(&browser, cx).1, ["a.txt"]);
    press(cx, "escape");
    assert!(!drawn(cx, "preview"));
    assert_eq!(shown(&browser, cx).1, ["a.txt"]);
    // A folder has no preview.
    press(cx, FIRST);
    press(cx, "space");
    assert!(!drawn(cx, "preview"));
}

#[gpui::test]
fn text_dragged_over_or_selected_all_in_the_preview_copies(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    std::fs::write(project.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let (browser, cx) = browse(&project, cx);
    press(cx, &format!("{LAST} space"));
    assert!(drawn(cx, "preview-text"));
    let copied = |cx: &mut VisualTestContext| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    };
    press(cx, "cmd-a cmd-c");
    assert_eq!(copied(cx), "one\ntwo\nthree");
    // The keys stayed on the list, which still has its one file selected.
    assert_eq!(shown(&browser, cx).1, ["a.txt"]);
    // A drag from the start of the first line to past the end of the second,
    // with the keys in the search field: the press brings them back. Rows
    // start below the list's 12 pt of padding.
    press(cx, "cmd-f");
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
    let text = cx.debug_bounds("preview-text").unwrap();
    let row = |n: f32| text.top() + px(12. + (theme::ROW_HEIGHT - 8.) * (n + 0.5));
    let from = gpui::point(text.left() + px(1.), row(0.));
    let to = gpui::point(text.right() - px(1.), row(1.));
    cx.simulate_mouse_down(from, MouseButton::Left, with(""));
    cx.simulate_mouse_move(to, Some(MouseButton::Left), with(""));
    cx.simulate_mouse_up(to, MouseButton::Left, with(""));
    press(cx, "cmd-c");
    assert_eq!(copied(cx), "one\ntwo");
}

#[gpui::test]
fn an_env_file_opens_with_its_values_blurred(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    std::fs::write(project.join("y.env"), "KEY=secret\n").unwrap();
    std::fs::write(project.join("z.env"), "KEY=secret\n# note\n").unwrap();
    let (browser, cx) = browse(&project, cx);
    press(cx, LAST);
    assert_eq!(shown(&browser, cx).1, ["z.env"]);
    press(cx, "space");
    assert!(drawn(cx, "preview-secret"));
    // What shows can be copied, and what's blurred can't.
    press(cx, "cmd-a cmd-c");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("KEY=\n# note"));
    let reveal = cx.debug_bounds("preview-reveal").unwrap().center();
    cx.simulate_click(reveal, with(""));
    assert!(!drawn(cx, "preview-secret"));
    // The next file is blurred again.
    press(cx, "up");
    assert_eq!(shown(&browser, cx).1, ["y.env"]);
    assert!(drawn(cx, "preview-secret"));
}
