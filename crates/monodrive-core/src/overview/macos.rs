//! Where a Mac keeps what the Overview measures.

/// Home's folders the user fills.
pub(super) const KNOWN_FOLDERS: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Movies",
    "Music",
    "Pictures",
];
/// Where developer tools keep what they download and build: relative paths
/// are in Home, absolute ones on the startup disk.
pub(super) const DEVELOPER_TOOLS: &[&str] = &[
    "Library/Developer",
    "Library/Android",
    "Library/pnpm",
    "/Library/Developer",
    "/opt/homebrew",
    "/usr/local",
];
pub(super) const APPLICATIONS: &[&str] = &["/Applications", "Applications"];
/// The folders in Home whose folders are each an app's data.
pub(super) const APP_DATA: &[&str] = &["Library"];
/// The system's own folders on the Data volume. macOS's volumes are counted
/// from the volumes themselves.
pub(super) const SYSTEM_FILES: &[&str] = &["/Library", "/private"];
/// Folders in Library that cloud folders are in, which are measured as those.
pub(super) const CLOUD_HOMES: &[&str] = &["Library/CloudStorage", "Library/Mobile Documents"];
/// The folder in Home the Trash is in, when it isn't the Trash itself.
pub(super) const TRASH_HOMES: &[&str] = &[];
/// Downloads each tool fetches again when it needs them, and whose cleanup it
/// doesn't own. The pnpm store isn't here: `node_modules` folders hard-link
/// into it, and only pnpm knows what's unused.
pub(super) const TOOL_CACHES: &[(&str, &str)] = &[
    ("Homebrew", "Library/Caches/Homebrew"),
    ("Xcode", "Library/Developer/Xcode/DerivedData"),
    ("pip", "Library/Caches/pip"),
    ("Yarn", "Library/Caches/Yarn"),
    ("CocoaPods", "Library/Caches/CocoaPods"),
    ("Cargo", ".cargo/registry/cache"),
];
