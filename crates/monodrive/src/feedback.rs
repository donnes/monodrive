//! Taps on the trackpad, and Finder's and AirDrop's sounds. A Force Touch trackpad taps only
//! under a finger, so haptics go with what the pointer does: a drag that opens
//! a folder, flips between move and copy, finds a slot, or lands. Sounds play
//! as macOS's own interface sounds, at the alert volume and only while "Play
//! user interface sound effects" is on.
//!
//! Linux has neither: no trackpad haptics, and no interface sounds every
//! desktop plays.
//!
//! Only the app installs `Feedback`, so tests, snapshots and benchmarks, which
//! draw the same views without it, stay still and silent.

#[cfg_attr(target_os = "macos", path = "feedback/macos.rs")]
#[cfg_attr(target_os = "linux", path = "feedback/linux.rs")]
#[cfg_attr(windows, path = "feedback/windows.rs")]
mod platform;
pub use platform::{Feedback, haptic, sound};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Haptic {
    /// Something happened: a drop landed.
    Generic,
    /// Something snapped into place: an insertion line found a new slot.
    Alignment,
    /// Something went a step deeper or changed kind: a folder opened under a
    /// drag, or ⌥ turned a move into a copy.
    LevelChange,
}

#[derive(Clone, Copy)]
pub enum Sound {
    MoveToTrash,
    EmptyTrash,
    /// A device offers this Mac something, as AirDrop chimes.
    Invite,
}
