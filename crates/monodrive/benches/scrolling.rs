//! Scrolling a 10,000-entry folder in the list, the grid and the column with
//! the keys in column view, beside the first file's preview, through GPUI's
//! headless Metal renderer. Each run opens a fresh window, scrolls a fixed
//! distance one wheel event per frame, and reports frame and draw times.
//! Another scrolls the list beside the open inspector. A last run carries a
//! file over the list instead, one move per frame, with the pill and the
//! outline drawn. The last close and open the sidebar over the list and the
//! grid, so the panes relay out to its edge each frame.
//! `cargo bench -p monodrive --bench scrolling`
//!
//! Benchmarks have no asset source, so the chrome's SVG icons draw nothing;
//! file type icons come from their own table and do draw.

use gpui::{
    BenchAppContext, Focusable, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px,
};
use monodrive::browser::Browser;
use monodrive::commands::{SelectNext, ToggleSidebar};
use monodrive::preferences::{Preferences, View};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const ENTRIES: usize = 10_000;
/// Wheel events per run, each one frame.
const FRAMES: u64 = 120;
/// About three list rows per event, a brisk trackpad flick.
const STEP: f32 = 90.;

fn fill(dir: &Path) {
    const EXTS: [&str; 6] = ["jpg", "pdf", "png", "md", "txt", "rs"];
    for i in 0..ENTRIES {
        let path = dir.join(format!("file {i}.{}", EXTS[i % EXTS.len()]));
        std::fs::write(path, []).unwrap();
    }
}

fn scroll(view: View, show_inspector: bool, cx: &mut BenchAppContext) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fill(dir.path());
    cx.update(|cx| {
        cx.set_global(Preferences {
            view,
            show_inspector,
            // Pictures would decode from empty files; this measures icons.
            thumbnails: false,
            ..Preferences::default()
        });
    });
    cx.run_until_idle();
    cx.bench_renderer_session(
        Duration::from_secs(30),
        |cx| {
            // Sessions don't close their windows, so the last run's goes here,
            // untimed, before it can draw alongside this one.
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            });
            cx.run_until_idle();
            let mut window = cx.add_empty_window();
            let folder = dir.path().to_path_buf();
            window.update(|window, cx| {
                window.replace_root(cx, |_, cx| Browser::new(folder, cx));
            });
            // The listing lands and the first frame draws untimed.
            window.run_until_idle();
            if view == View::Columns {
                // The last column previews the first file.
                window.update(|window, cx| window.dispatch_action(Box::new(SelectNext), cx));
                window.run_until_idle();
            }
            let handle = window.window_handle();
            let stop = Arc::new(AtomicBool::new(false));
            (stop.clone(), handle, stop)
        },
        |stop, frame, window, cx| {
            let size = window.viewport_size();
            // Over the listing, clear of the sidebar: in column view, the
            // middle of the first column, after the 240 pt sidebar.
            let x = match view {
                View::Columns => px(240. + 110.),
                _ => size.width * 0.6,
            };
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: point(x, size.height * 0.5),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-STEP))),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            );
            if frame + 1 >= FRAMES {
                stop.store(true, Ordering::Release);
            }
        },
    );
}

fn drag(cx: &mut BenchAppContext) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fill(dir.path());
    std::fs::create_dir(dir.path().join("A folder")).unwrap();
    cx.update(|cx| {
        cx.set_global(Preferences {
            thumbnails: false,
            ..Preferences::default()
        });
    });
    cx.run_until_idle();
    // Over the name of the third row, then up and down the rows above it.
    let at = |row: f32| point(px(300.), px(73. + 28. * (row + 0.5)));
    let moved = move |row: f32| {
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at(row),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })
    };
    cx.bench_renderer_session(
        Duration::from_secs(30),
        |cx| {
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, cx| {
                        cx.stop_active_drag(window);
                        window.remove_window();
                    });
                }
            });
            cx.run_until_idle();
            let mut window = cx.add_empty_window();
            let folder = dir.path().to_path_buf();
            window.update(|window, cx| {
                window.replace_root(cx, |_, cx| Browser::new(folder, cx));
            });
            window.run_until_idle();
            // The press and the move that starts the drag draw untimed.
            window.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: at(2.),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
            });
            window.run_until_idle();
            window.update(|window, cx| window.dispatch_event(moved(1.5), cx));
            window.run_until_idle();
            let handle = window.window_handle();
            let stop = Arc::new(AtomicBool::new(false));
            (stop.clone(), handle, stop)
        },
        |stop, frame, window, cx| {
            // Target and pill change each frame, as a fast hand makes them.
            window.dispatch_event(moved((frame % 2) as f32), cx);
            if frame + 1 >= FRAMES {
                stop.store(true, Ordering::Release);
            }
        },
    );
}

/// Loop turns between toggles, more than a slide's frames, so most slides
/// settle and some may be caught and reversed.
const TOGGLE_EVERY: u64 = 200;
/// Two closes and two opens.
const TOGGLES: u64 = 4;

fn slide(view: View, cx: &mut BenchAppContext) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fill(dir.path());
    cx.update(|cx| {
        cx.set_global(Preferences {
            view,
            thumbnails: false,
            ..Preferences::default()
        });
    });
    cx.run_until_idle();
    cx.bench_renderer_session(
        Duration::from_secs(30),
        |cx| {
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            });
            cx.run_until_idle();
            let mut window = cx.add_empty_window();
            let folder = dir.path().to_path_buf();
            // The keys start in the list, as when the app opens a window, so the
            // toggle reaches the browser.
            window.update(|window, cx| {
                let browser = window.replace_root(cx, |_, cx| Browser::new(folder, cx));
                window.focus(&browser.focus_handle(cx), cx);
            });
            window.run_until_idle();
            let handle = window.window_handle();
            let stop = Arc::new(AtomicBool::new(false));
            (stop.clone(), handle, stop)
        },
        |stop, frame, window, cx| {
            if frame % TOGGLE_EVERY == 0 {
                window.dispatch_action(Box::new(ToggleSidebar), cx);
            }
            if frame + 1 >= TOGGLE_EVERY * TOGGLES {
                stop.store(true, Ordering::Release);
            }
        },
    );
}

#[gpui::bench]
fn scroll_list(cx: &mut BenchAppContext) {
    scroll(View::List, false, cx);
}

#[gpui::bench]
fn scroll_list_with_inspector(cx: &mut BenchAppContext) {
    scroll(View::List, true, cx);
}

#[gpui::bench]
fn scroll_grid(cx: &mut BenchAppContext) {
    scroll(View::Grid, false, cx);
}

#[gpui::bench]
fn scroll_columns(cx: &mut BenchAppContext) {
    scroll(View::Columns, false, cx);
}

#[gpui::bench]
fn drag_over_list(cx: &mut BenchAppContext) {
    drag(cx);
}

#[gpui::bench]
fn slide_sidebar_list(cx: &mut BenchAppContext) {
    slide(View::List, cx);
}

#[gpui::bench]
fn slide_sidebar_grid(cx: &mut BenchAppContext) {
    slide(View::Grid, cx);
}

gpui::bench_group!(
    benches,
    scroll_list,
    scroll_list_with_inspector,
    scroll_grid,
    scroll_columns,
    drag_over_list,
    slide_sidebar_list,
    slide_sidebar_grid
);
gpui::bench_main!(benches);
