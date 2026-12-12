//! Hands files to the system's file viewer and to terminals: through
//! `NSWorkspace` on macOS, which needs no automation permission, unlike
//! scripting Finder or Terminal with Apple events; by running the terminal
//! on Linux and Windows.

use serde::{Deserialize, Serialize};

#[cfg_attr(target_os = "macos", path = "workspace/macos.rs")]
#[cfg_attr(target_os = "linux", path = "workspace/linux.rs")]
#[cfg_attr(windows, path = "workspace/windows.rs")]
mod platform;
pub use platform::*;

/// The terminal Open in Terminal uses. Each platform offers its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Terminal {
    #[serde(rename = "terminal")]
    Apple,
    Iterm,
    Ghostty,
    Warp,
    /// The desktop's own choice, through `xdg-terminal-exec`.
    System,
    Alacritty,
    Kitty,
    Foot,
    Wezterm,
}

impl Terminal {
    #[cfg(target_os = "macos")]
    pub const ALL: [Terminal; 4] = [
        Terminal::Apple,
        Terminal::Iterm,
        Terminal::Ghostty,
        Terminal::Warp,
    ];
    #[cfg(target_os = "linux")]
    pub const ALL: [Terminal; 6] = [
        Terminal::System,
        Terminal::Ghostty,
        Terminal::Alacritty,
        Terminal::Kitty,
        Terminal::Foot,
        Terminal::Wezterm,
    ];

    #[cfg(windows)]
    pub const ALL: [Terminal; 1] = [Terminal::System];

    /// What's offered before anything else is found installed.
    pub const DEFAULT: Terminal = Terminal::ALL[0];

    pub fn name(&self) -> &'static str {
        match self {
            Terminal::Apple => "Terminal",
            Terminal::Iterm => "iTerm",
            Terminal::Ghostty => "Ghostty",
            Terminal::Warp => "Warp",
            Terminal::System => "Default Terminal",
            Terminal::Alacritty => "Alacritty",
            Terminal::Kitty => "kitty",
            Terminal::Foot => "foot",
            Terminal::Wezterm => "WezTerm",
        }
    }

    /// Its bundle identifier on macOS, and its desktop file ID on Linux.
    pub fn bundle_id(&self) -> &'static str {
        match self {
            Terminal::Apple => "com.apple.Terminal",
            Terminal::Iterm => "com.googlecode.iterm2",
            Terminal::Ghostty if cfg!(target_os = "macos") => "com.mitchellh.ghostty",
            Terminal::Ghostty => "com.mitchellh.ghostty.desktop",
            Terminal::Warp => "dev.warp.Warp-Stable",
            Terminal::System => "",
            Terminal::Alacritty => "Alacritty.desktop",
            Terminal::Kitty => "kitty.desktop",
            Terminal::Foot => "foot.desktop",
            Terminal::Wezterm => "org.wezfurlong.wezterm.desktop",
        }
    }
}
