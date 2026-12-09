use gpui::{App, Size, Window};

/// Whether a person is looking at the app. Linux doesn't say which app is in
/// front, so a notice always goes out.
pub fn in_front() -> bool {
    false
}

/// Resizes `window` to `part` of its display, centered there or, `in_place`,
/// around where it is, when the window is the app's to size. A compositor
/// may still place it as it likes.
pub(super) fn resize(part: Size<f32>, in_place: bool, window: &mut Window, cx: &App) {
    if !crate::traffic_lights::floats(window) {
        return;
    }
    let Some(display) = window.display(cx) else {
        return;
    };
    let at = in_place.then(|| window.bounds());
    let fit = super::placed(display.visible_bounds(), part, at);
    window.resize(fit.size);
}
