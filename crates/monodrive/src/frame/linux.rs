use gpui::{App, Size, Window};

/// Whether a person is looking at the app. Linux doesn't say which app is in
/// front, so a notice always goes out.
pub fn in_front() -> bool {
    false
}

/// Leaves an open window's size alone. Wayland gives an app no say in where
/// its window sits, so a window resized here grows from its corner off the
/// screen, and a tiled one is cropped. Default size applies to new windows.
pub(super) fn resize(_part: Size<f32>, _in_place: bool, _window: &mut Window, _cx: &App) {}
