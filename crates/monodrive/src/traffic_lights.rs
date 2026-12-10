//! The window's own buttons and frame. macOS draws traffic lights at the
//! title bar's left, which Monodrive pins to Monocode's spacing. On Linux the
//! compositor draws them where it offers to; where it doesn't, as on GNOME,
//! Monodrive draws the buttons, a shadow and edges that resize the window.

#[cfg_attr(target_os = "macos", path = "traffic_lights/macos.rs")]
#[cfg_attr(target_os = "linux", path = "traffic_lights/linux.rs")]
#[cfg_attr(windows, path = "traffic_lights/windows.rs")]
mod platform;
pub use platform::*;
