//! Monodrive's services. The GPUI app and the MCP server both call these, so
//! anything a user can do from the window an agent can do through MCP.

pub mod apps;
pub mod archives;
pub mod cloud;
pub mod disk;
pub mod edits;
pub mod entries;
pub mod index;
pub mod info;
pub mod localsend;
pub mod mcp;
pub mod naming;
#[cfg(target_os = "linux")]
pub mod omarchy;
pub mod ops;
pub(crate) mod os_ext;
pub mod overview;
pub mod paths;
pub mod places;
pub mod preview;
pub mod remote;
pub mod search;
pub mod servers;
pub mod sizes;
pub mod storage;
pub mod thumbnails;
pub mod updates;
pub mod usage;
pub mod user_commands;
pub mod volumes;
pub mod worktrees;

/// Who asked. An agent is known by the name its MCP client gives, not by
/// the person behind it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Origin {
    Window,
    Agent { client: Option<String> },
}

/// Nightlies carry a version Cargo.toml can't, which `scripts/release` passes in.
pub const VERSION: &str = match option_env!("MONODRIVE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Whether this build came from anywhere but `scripts/release`, the only thing
/// that sets `MONODRIVE_VERSION`. A dev build keeps its own support folder,
/// operation owner and index, so it can run beside the installed app.
/// What a sentence calls the computer Monodrive runs on, as a literal for
/// `concat!`.
#[cfg(target_os = "macos")]
#[macro_export]
macro_rules! this_computer {
    () => {
        "this Mac"
    };
}
#[cfg(not(target_os = "macos"))]
#[macro_export]
macro_rules! this_computer {
    () => {
        "this computer"
    };
}

pub const DEV: bool = option_env!("MONODRIVE_VERSION").is_none();

#[cfg(any(target_os = "macos", windows))]
const INSTALLED: &str = "Monodrive";
#[cfg(target_os = "linux")]
const INSTALLED: &str = "monodrive";

#[cfg(any(target_os = "macos", windows))]
const NAME: &str = if DEV { "Monodrive (Dev)" } else { INSTALLED };
#[cfg(target_os = "linux")]
const NAME: &str = if DEV { "monodrive-dev" } else { INSTALLED };

/// Where apps keep each user's data: `~/Library/Application Support` on
/// macOS, `$XDG_DATA_HOME` or `~/.local/share` on Linux, and
/// `%LOCALAPPDATA%` on Windows.
pub fn data_home() -> Option<std::path::PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        return Some(home.join("Library/Application Support"));
    }
    let xdg = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from);
    Some(
        xdg.filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| home.join(".local/share")),
    )
}

/// Monodrive's folder in `data_home`, a dev build's apart: `Monodrive` and
/// `Monodrive (Dev)` on macOS, `monodrive` and `monodrive-dev` on Linux.
pub fn support_dir() -> Option<std::path::PathBuf> {
    Some(data_home()?.join(NAME))
}

/// Gives a new dev support folder the installed app's settings and a clone of
/// its saved index, so the first run skips onboarding and the disk crawl. Only
/// reads the installed app's files, and fsearch saves `index.bin` by renaming,
/// so a copy is always a whole index; events since then replay when it loads.
pub fn seed_dev_support() {
    let (true, Some(support), Some(library), Some(home)) =
        (DEV, support_dir(), data_home(), std::env::var("HOME").ok())
    else {
        return;
    };
    let seed = |from: std::path::PathBuf, to: std::path::PathBuf| {
        if to.exists() || !from.is_file() {
            return;
        }
        let next = to.with_extension("seeding");
        let copied = to
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::copy(&from, &next))
            .and_then(|_| std::fs::rename(&next, &to));
        if let Err(e) = copied {
            eprintln!("monodrive: couldn't copy {}: {e}", from.display());
        }
    };
    seed(
        library.join(INSTALLED).join("settings.json"),
        support.join("settings.json"),
    );
    seed(
        fsearch::default_dir(&home).join("index.bin"),
        support.join("FSearch/index.bin"),
    );
}

/// Sends stderr that would go to `/dev/null`, as an app opened from Finder's
/// does, to `~/Library/Logs/Monodrive/monodrive.log`, where Console finds it,
/// or on Linux to `$XDG_STATE_HOME/monodrive/monodrive.log`.
/// fsearch reports there each time it relists the disk, and why.
#[cfg(unix)]
pub fn log_to_file() {
    use crate::os_ext::MetadataExt;
    use std::os::fd::{AsFd, AsRawFd};
    const KEEP: u64 = 4 << 20;
    let discarded = std::fs::metadata("/dev/null").is_ok_and(|null| {
        std::io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .and_then(|fd| std::fs::File::from(fd).metadata())
            .is_ok_and(|err| (err.dev(), err.ino()) == (null.dev(), null.ino()))
    });
    let (true, Some(home)) = (discarded, std::env::var_os("HOME")) else {
        return;
    };
    let home = std::path::Path::new(&home);
    let logs = if cfg!(target_os = "macos") {
        home.join("Library/Logs")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(std::path::PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"))
    };
    let dir = logs.join(NAME);
    let log = dir.join("monodrive.log");
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > KEEP) {
        let _ = std::fs::rename(&log, dir.join("monodrive.old.log"));
    }
    let opened = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
    });
    // Nowhere to report a failure: stderr is /dev/null.
    if let Ok(file) = opened {
        // SAFETY: both descriptors are open; dup2 leaves stderr on the file
        // after `file` closes its own.
        unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) };
    }
}

/// A Windows app keeps the stderr it started with.
#[cfg(windows)]
pub fn log_to_file() {}

/// `~` and `~/rest` resolved against `$HOME`; other paths unchanged.
pub fn expand_home(path: &str) -> std::path::PathBuf {
    match (path.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            let mut full = std::path::PathBuf::from(home);
            full.push(rest.trim_start_matches('/'));
            full
        }
        _ => path.into(),
    }
}
