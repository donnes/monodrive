use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

/// Icons compiled into the binary, named by file stem: `svg().path("search")`.
pub struct Assets;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

icons!(
    "add-01",
    "agent-amp",
    "agent-antigravity",
    "agent-claude",
    "agent-codex",
    "agent-cursor",
    "agent-gemini",
    "agent-grok",
    "agent-opencode",
    "agent-pi",
    "airdrop",
    "app-window",
    "arrow-down-circle",
    "bell",
    "bot",
    "cancel-01",
    "check-hi",
    "chevron-down-hi",
    "chevron-left",
    "chevron-right",
    "clipboard",
    "clock",
    "cloud",
    "cloud-alert",
    "cloud-download",
    "cloud-downloading",
    "copy",
    "download",
    "eject",
    "external-link",
    "eye",
    "eye-off",
    "file",
    "folder-01",
    "git-branch",
    "git-commit",
    "globe",
    "grip-vertical",
    "hard-drive",
    "keyboard",
    "laptop",
    "link",
    "localsend",
    "lock",
    "palette",
    "pause",
    "pencil",
    "play",
    "rotate-ccw",
    "rotate-cw",
    "search",
    "server",
    "settings",
    "share",
    "sidebar-left",
    "sliders",
    "smartphone",
    "terminal",
    "tool-arrow",
    "tool-box",
    "tool-circle",
    "tool-crop",
    "tool-flip",
    "tool-frame",
    "tool-highlight",
    "tool-mute",
    "tool-pen",
    "tool-redact",
    "tool-rotate",
    "tool-select",
    "tool-text",
    "tool-trim",
    "tool-undo",
    "tool-zoom",
    "trash",
    "volume",
);

/// The app's mark in full color, for `img`.
pub const LOGO: &str = "logo";

macro_rules! sidebar_arts {
    ($($name:literal),* $(,)?) => {
        /// The art behind the sidebar's top, at the paths `AppIcon::sidebar_art` gives.
        const SIDEBAR_ARTS: &[(&str, &[u8])] = &[
            $((
                concat!("sidebars/", $name, ".svg"),
                include_bytes!(concat!("../../../assets/sidebars/", $name, ".svg")),
            )),*
        ];
    };
}

sidebar_arts!(
    "nightly-dark",
    "nightly-light",
    "daylight-dark",
    "daylight-light",
    "aurora-dark",
    "aurora-light",
    "liftoff-dark",
    "liftoff-light",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../../../assets/prod/logo.svg"
            ))));
        }
        Ok(ICONS
            .iter()
            .chain(SIDEBAR_ARTS)
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
