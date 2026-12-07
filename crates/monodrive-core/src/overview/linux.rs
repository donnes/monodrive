//! Where Linux keeps what the Overview measures: XDG's folders in Home, and
//! the Filesystem Hierarchy Standard's on the startup disk.

/// Home's folders the user fills, as `xdg-user-dirs` names them.
pub(super) const KNOWN_FOLDERS: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Videos",
    "Music",
    "Pictures",
];
/// Where developer tools keep what they download and build: relative paths
/// are in Home, absolute ones on the startup disk. Those in `.local/share`
/// would otherwise count as app data.
pub(super) const DEVELOPER_TOOLS: &[&str] = &[
    ".local/share/mise",
    ".local/share/pnpm",
    "Android",
    "/usr/local",
];
/// Apps installed apart from the system's packages, which are in `/usr`.
pub(super) const APPLICATIONS: &[&str] = &[
    "/opt",
    "/var/lib/flatpak",
    ".local/share/flatpak",
    "/var/lib/snapd/snaps",
];
/// The folders in Home whose folders are each an app's data: XDG's config,
/// data and cache folders, and Flatpak apps' own.
pub(super) const APP_DATA: &[&str] = &[".config", ".local/share", ".cache", ".var/app"];
pub(super) const SYSTEM_FILES: &[&str] = &["/usr", "/var", "/etc", "/boot"];
pub(super) const CLOUD_HOMES: &[&str] = &[];
/// The folder in Home the Trash is in, measured as the Trash: its `files`
/// and the `info` beside them.
pub(super) const TRASH_HOMES: &[&str] = &[".local/share/Trash"];
/// Downloads each tool fetches again when it needs them, and whose cleanup it
/// doesn't own. The pnpm store isn't here: `node_modules` folders hard-link
/// into it, and only pnpm knows what's unused.
pub(super) const TOOL_CACHES: &[(&str, &str)] = &[
    ("Homebrew", ".cache/Homebrew"),
    ("pip", ".cache/pip"),
    ("Yarn", ".cache/yarn"),
    ("Go", ".cache/go-build"),
    ("npm", ".npm/_cacache"),
    ("Cargo", ".cargo/registry/cache"),
];
