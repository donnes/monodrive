//! What's held down right now, as AppKit knows it. While AppKit runs a drag,
//! the window hears no mouse-up or key change, and AppKit still knows.

use gpui::Modifiers;
use objc2_app_kit::{NSEvent, NSEventModifierFlags};

pub fn left_button() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}

pub fn any_button() -> bool {
    NSEvent::pressedMouseButtons() != 0
}

/// Only ⌥ and ⌘, the keys that change what a drop does.
pub fn drop_keys() -> Modifiers {
    let flags = NSEvent::modifierFlags_class();
    Modifiers {
        alt: flags.contains(NSEventModifierFlags::Option),
        platform: flags.contains(NSEventModifierFlags::Command),
        ..Modifiers::default()
    }
}
