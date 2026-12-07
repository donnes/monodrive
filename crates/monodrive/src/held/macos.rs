use gpui::{Modifiers, Window};
use objc2_app_kit::{NSEvent, NSEventModifierFlags};

/// Whether the left button is down, or `None` for a window with no AppKit
/// behind it, as in tests.
pub fn left_button(window: &Window) -> Option<bool> {
    crate::traffic_lights::ns_window(window)?;
    Some(NSEvent::pressedMouseButtons() & 1 != 0)
}

pub fn any_button() -> bool {
    NSEvent::pressedMouseButtons() != 0
}

/// The keys that change what a drop does, ⌥ and ⌘, held now.
pub fn drop_keys(window: &Window) -> Modifiers {
    if crate::traffic_lights::ns_window(window).is_none() {
        return window.modifiers();
    }
    let flags = NSEvent::modifierFlags_class();
    Modifiers {
        alt: flags.contains(NSEventModifierFlags::Option),
        platform: flags.contains(NSEventModifierFlags::Command),
        ..Modifiers::default()
    }
}
