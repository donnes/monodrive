use gpui::{Modifiers, Window};

/// GPUI hears every mouse-up on Windows, so a drag ends with its events.
pub fn left_button(_window: &Window) -> Option<bool> {
    None
}

pub fn any_button() -> bool {
    false
}

pub fn drop_keys(window: &Window) -> Modifiers {
    window.modifiers()
}
