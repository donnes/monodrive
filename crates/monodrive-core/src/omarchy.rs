//! The look of the theme Omarchy (omarchy.org) applied to the desktop: the
//! colors it generates for every app from the theme's `colors.toml`, the
//! corners Hyprland rounds windows with, and the desktop's font.

use crate::disk::Watch;
#[cfg(feature = "rules")]
use crate::hyprland;
#[cfg(feature = "rules")]
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

/// Where Omarchy keeps the theme it applied: `~/.local/state`, or
/// `~/.config` in older releases. A switch replaces `theme` in it.
fn applied() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    vec![
        home.join(".local/state/omarchy/current"),
        home.join(".config/omarchy/current"),
    ]
}

/// The applied theme's colors, or None off Omarchy.
#[cfg(feature = "rules")]
pub fn colors() -> Option<Colors> {
    applied().into_iter().find_map(|folder| {
        let text = std::fs::read_to_string(folder.join("theme/colors.toml")).ok()?;
        toml::from_str(&text).ok()
    })
}

/// How round Hyprland draws windows' corners, in pixels: what the theme,
/// `omarchy hyprland corners` and the user's own config settle on. None
/// outside Hyprland.
#[cfg(feature = "rules")]
pub fn corners() -> Option<u32> {
    #[derive(Deserialize)]
    struct Rounding {
        int: u32,
    }
    let reply = hyprland::request("j/getoption decoration:rounding").ok()?;
    serde_json::from_str::<Rounding>(&reply)
        .ok()
        .map(|rounding| rounding.int)
}

/// The font Omarchy sets for the desktop, as `omarchy font current` reads it:
/// fontconfig's first choice for monospace.
#[cfg(feature = "rules")]
pub fn font() -> Option<String> {
    let found = std::process::Command::new("fc-match")
        .args(["monospace", "-f", "%{family}"])
        .output()
        .ok()
        .filter(|found| found.status.success())?;
    let families = String::from_utf8(found.stdout).ok()?;
    let family = families.split(',').next()?.trim();
    (!family.is_empty()).then(|| family.to_owned())
}

fn hyprland_events_socket() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let instance = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    Some(
        PathBuf::from(runtime)
            .join("hypr")
            .join(instance)
            .join(".socket2.sock"),
    )
}

/// Calls `changed` on its own thread when another theme is applied, and when
/// Hyprland reloads its config, as a theme switch and a corners change do.
/// None off Omarchy.
pub fn watch(changed: impl Fn() + Send + Sync + 'static) -> Option<Watching> {
    let changed = Arc::new(changed);
    let heard = changed.clone();
    let theme = applied()
        .into_iter()
        .find(|folder| folder.is_dir())
        .and_then(|folder| Watch::start(&folder, OsStr::new("theme"), move || heard()).ok());
    let reloads = hyprland_events_socket()
        .and_then(|path| UnixStream::connect(path).ok())
        .and_then(|socket| {
            let events = BufReader::new(socket.try_clone().ok()?);
            std::thread::spawn(move || {
                for event in events.lines() {
                    match event {
                        Ok(event) if event.starts_with("configreloaded>>") => changed(),
                        Ok(_) => {}
                        Err(_) => return,
                    }
                }
            });
            Some(socket)
        });
    (theme.is_some() || reloads.is_some()).then_some(Watching {
        _theme: theme,
        reloads,
    })
}

/// What `watch` listens with. Dropping it stops listening.
pub struct Watching {
    _theme: Option<Watch>,
    reloads: Option<UnixStream>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        if let Some(socket) = &self.reloads {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[cfg(feature = "rules")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Colors {
    mode: Option<Mode>,
    pub background: Color,
    pub foreground: Color,
    pub accent: Color,
    selection: Option<Color>,
    pub muted: Option<Color>,
    pub red: Option<Color>,
    pub orange: Option<Color>,
    pub yellow: Option<Color>,
    pub green: Option<Color>,
    pub cyan: Option<Color>,
    pub blue: Option<Color>,
    pub magenta: Option<Color>,
    pub bright_red: Option<Color>,
    pub bright_blue: Option<Color>,
    pub bright_magenta: Option<Color>,
}

#[cfg(feature = "rules")]
impl Colors {
    /// What a selection fills with: the theme's own color for it, or its
    /// background where it has none.
    pub fn selection(&self) -> Color {
        self.selection.unwrap_or(self.background)
    }

    /// Whether it's a light theme. One that doesn't say is light when its
    /// background is.
    pub fn light(&self) -> bool {
        match self.mode {
            Some(mode) => mode == Mode::Light,
            None => {
                let [_, r, g, b] = self.background.0.to_be_bytes();
                299 * r as u32 + 587 * g as u32 + 114 * b as u32 > 127_500
            }
        }
    }
}

#[cfg(feature = "rules")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Light,
    Dark,
}

/// `#rrggbb` as `0xrrggbb`. An alpha after it is dropped.
#[cfg(feature = "rules")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String")]
pub struct Color(pub u32);

#[cfg(feature = "rules")]
impl TryFrom<String> for Color {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let hex = text.strip_prefix('#').unwrap_or(&text);
        match (
            hex.len(),
            hex.get(..6).map(|rgb| u32::from_str_radix(rgb, 16)),
        ) {
            (6 | 8, Some(Ok(rgb))) => Ok(Color(rgb)),
            _ => Err(format!("not a color: {text}")),
        }
    }
}

#[cfg(all(test, feature = "rules"))]
mod tests {
    use super::*;

    #[test]
    fn a_generated_theme_reads_with_its_mode_and_without_the_colors_it_lacks() {
        let colors: Colors = toml::from_str(
            r##"
            mode = "light"
            accent = "#1e66f5"
            background = "#eff1f5"
            foreground = "#4c4f69ff"
            red = "#d20f39"
            selection = "#ccd0da"
            "##,
        )
        .unwrap();
        assert!(colors.light());
        assert_eq!(colors.foreground, Color(0x4c4f69));
        assert_eq!((colors.red, colors.orange), (Some(Color(0xd20f39)), None));
    }

    #[test]
    fn a_theme_without_a_mode_is_as_light_as_its_background() {
        let theme = |background: &str| -> Colors {
            toml::from_str(&format!(
                "accent = \"#7aa2f7\"\nforeground = \"#c0caf5\"\nbackground = \"{background}\""
            ))
            .unwrap()
        };
        assert!(!theme("#1a1b26").light());
        assert!(theme("#faf4ed").light());
    }
}
