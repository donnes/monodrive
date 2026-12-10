//! What's held down right now, when the window's own events may not say:
//! while AppKit runs a drag, the window hears no mouse-up or key change, and
//! AppKit still knows. Elsewhere, and in tests, the window's events are all
//! there is.

#[cfg_attr(target_os = "macos", path = "held/macos.rs")]
#[cfg_attr(target_os = "linux", path = "held/linux.rs")]
#[cfg_attr(windows, path = "held/windows.rs")]
mod platform;
pub use platform::*;
