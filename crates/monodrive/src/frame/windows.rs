use gpui::{App, Size, Window};

/// Whether a person is looking at the app. Not asked of Windows yet, so a
/// notice always goes out.
pub fn in_front() -> bool {
    false
}

/// Leaves an open window's size alone: GPUI can resize a window but not move
/// it, so it would grow off the screen. Default size applies to new windows.
pub(super) fn resize(_part: Size<f32>, _in_place: bool, _window: &mut Window, _cx: &App) {}
