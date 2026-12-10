//! Where Windows keeps what the Overview measures: the known folders in the
//! user's profile, and the system's on the startup disk.

/// The profile's folders the user fills.
pub(super) const KNOWN_FOLDERS: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Videos",
    "Music",
    "Pictures",
];
/// Where developer tools keep what they download and build: relative paths
/// are in the profile, absolute ones on the startup disk.
pub(super) const DEVELOPER_TOOLS: &[&str] = &[".rustup", ".cargo", "AppData/Local/Android"];
/// Apps the user installed.
pub(super) const APPLICATIONS: &[&str] = &[
    "C:/Program Files",
    "C:/Program Files (x86)",
    "AppData/Local/Programs",
];
/// The folders in the profile whose folders are each an app's data.
pub(super) const APP_DATA: &[&str] = &["AppData/Roaming", "AppData/Local"];
pub(super) const SYSTEM_FILES: &[&str] = &["C:/Windows", "C:/ProgramData"];
pub(super) const CLOUD_HOMES: &[&str] = &[];
/// The Recycle Bin lives at each drive's root, not in the profile.
pub(super) const TRASH_HOMES: &[&str] = &[];
/// Downloads each tool fetches again when it needs them.
pub(super) const TOOL_CACHES: &[(&str, &str)] = &[
    ("pip", "AppData/Local/pip/cache"),
    ("Yarn", "AppData/Local/Yarn/Cache"),
    ("Go", "AppData/Local/go-build"),
    ("npm", "AppData/Local/npm-cache/_cacache"),
    ("Cargo", ".cargo/registry/cache"),
];
