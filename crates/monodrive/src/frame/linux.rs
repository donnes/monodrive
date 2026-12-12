use gpui::{App, Size, Window};

/// Whether a person is looking at the app. Only macOS is asked, so here a
/// notice always goes out.
pub fn in_front() -> bool {
    false
}

/// Leaves an open window's size alone: GPUI can't move a window here, so one
/// resized would grow from its corner off the screen, and a tiled one would
/// be cropped. Default size applies to new windows.
pub(super) fn resize(_part: Size<f32>, _in_place: bool, _window: &mut Window, _cx: &App) {}
