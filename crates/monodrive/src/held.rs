//! What's held down right now, when the window's own events may not say:
//! while AppKit runs a drag, the window hears no mouse-up or key change, and
//! AppKit still knows. Elsewhere, and in tests, the window's events are all
//! there is.

#[cfg_attr(target_os = "macos", path = "held/macos.rs")]
#[cfg_attr(not(target_os = "macos"), path = "held/linux.rs")]
mod platform;
pub use platform::*;
