//! The window's own buttons. macOS draws traffic lights at the title bar's
//! left, which Monodrive pins to Monocode's spacing. Linux leaves window
//! buttons to the compositor, so the title bar starts at the edge.

#[cfg_attr(target_os = "macos", path = "traffic_lights/macos.rs")]
#[cfg_attr(target_os = "linux", path = "traffic_lights/linux.rs")]
mod platform;
pub use platform::*;
