use super::*;

/// Folders `docs` and `zeta`, then `c.md`, `d.md`, `a.txt` and `b.txt`.
fn kinds() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("kinds");
    for sub in ["docs", "zeta"] {
        std::fs::create_dir_all(folder.join(sub)).unwrap();
    }
    for name in ["a.txt", "b.txt", "c.md", "d.md"] {
        std::fs::write(folder.join(name), "").unwrap();
    }
    (dir, folder)
}

/// Lays the pane out again, so the grid knows how many cells fit across.
fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

#[gpui::test]
fn grouped_by_kind_the_grid_steps_down_into_the_next_groups_column(cx: &mut TestAppContext) {
    let (_dir, folder) = kinds();
    let (browser, cx) = browse(&folder, cx);
    cx.dispatch_action(GroupByKind);
    press(cx, "cmd-alt-2");
    draw(cx);
    assert_eq!(
        shown(&browser, cx).0,
        ["docs", "zeta", "c.md", "d.md", "a.txt", "b.txt"]
    );
    // More fit across than the folders, so ↓ without groups would skip
    // past the Markdown files.
    assert!(in_pane(&browser, cx, |pane, _| pane.grid_columns()) > 2);
    press(cx, "down right");
    assert_eq!(shown(&browser, cx).1, ["zeta"]);
    press(cx, "down");
    assert_eq!(shown(&browser, cx).1, ["d.md"]);
    press(cx, "down");
    assert_eq!(shown(&browser, cx).1, ["b.txt"]);
    press(cx, "up up");
    assert_eq!(shown(&browser, cx).1, ["zeta"]);
    // A press on a heading collapses its group to the heading and leaves
    // the selection in another group alone.
    press(cx, "cmd-alt-1 down");
    assert_eq!(shown(&browser, cx).1, ["c.md"]);
    let heading = row(&browser, 0, cx);
    cx.simulate_click(heading, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shown(&browser, cx),
        (
            vec!["c.md".into(), "d.md".into(), "a.txt".into(), "b.txt".into()],
            vec!["c.md".into()]
        )
    );
    cx.simulate_click(heading, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(shown(&browser, cx).0.len(), 6);
    // Choosing the groups in use again goes back to the plain order.
    cx.dispatch_action(GroupByKind);
    cx.run_until_parked();
    assert_eq!(
        shown(&browser, cx).0,
        ["docs", "zeta", "a.txt", "b.txt", "c.md", "d.md"]
    );
}

#[gpui::test]
fn the_grouped_grid_scrolls_to_what_the_keys_select(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("many");
    std::fs::create_dir(&folder).unwrap();
    for extension in ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"] {
        std::fs::write(folder.join(format!("z.{extension}")), "").unwrap();
    }
    let (browser, cx) = browse(&folder, cx);
    cx.dispatch_action(GroupByKind);
    press(cx, "cmd-alt-2");
    draw(cx);
    let down = |cx: &mut VisualTestContext| {
        in_pane(&browser, cx, |pane, _| {
            -pane.scroll.0.borrow().base_handle.offset().y.as_f32()
        })
    };
    assert_eq!(down(cx), 0.);
    press(cx, "alt-down");
    draw(cx);
    assert_eq!(shown(&browser, cx).1, ["z.j"]);
    assert!(down(cx) > 0.);
    press(cx, "alt-up");
    draw(cx);
    assert_eq!(down(cx), 0.);
}
