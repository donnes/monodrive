//! macOS platform integration: LaunchServices via `/usr/bin/open` and
//! `monodrive_core::apps` (`NSWorkspace`). macOS enforces single-instance
//! delivery natively, so `register` is a no-op.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const APPLE_TERMINAL_ID: &str = "com.apple.Terminal";

/// Guard representing the active app instance. macOS needs no D-Bus setup.
pub(crate) struct Instance;

/// macOS keeps one copy of a bundled app running natively.
pub(crate) fn register(
    _folder: Option<PathBuf>,
    _receive: impl Fn(Vec<PathBuf>, monodrive_core::reveal::Asker) + Send + Sync + 'static,
) -> Result<Option<Instance>, String> {
    Ok(Some(Instance))
}

/// Whether macOS Reduce Motion is on, read at launch.
pub(crate) fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// Opens `path` with its default macOS application (or launches an `.app` bundle).
pub(crate) fn open(path: &Path) -> Result<(), String> {
    let abs = super::existing_path(path)?;
    run_open(&abs)
}

/// Opens a URL (such as `https://` or `x-apple.systempreferences:`) through `/usr/bin/open`.
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    let out = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't open {url}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let reason = stderr.trim();
    if reason.is_empty() {
        Err(format!(
            "couldn't open {url}: /usr/bin/open exited with {}",
            out.status
        ))
    } else {
        Err(format!("couldn't open {url}: {reason}"))
    }
}

/// Launches a fresh copy of this app (or `target` after an update) after a
/// brief pause so this copy can exit first.
pub(crate) fn relaunch(target: Option<&Path>) -> Result<(), String> {
    let launch = match target {
        Some(path) => path.to_path_buf(),
        None => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            exe.ancestors()
                .skip(1)
                .find(|dir| dir.extension().is_some_and(|ext| ext == "app"))
                .unwrap_or(&exe)
                .to_path_buf()
        }
    };
    let pid = std::process::id();
    let script = if launch.extension().is_some_and(|ext| ext == "app") {
        r#"while kill -0 "$1" 2>/dev/null; do sleep 0.1; done; exec /usr/bin/open -n "$2""#
    } else {
        r#"while kill -0 "$1" 2>/dev/null; do sleep 0.1; done; exec "$2""#
    };
    Command::new("/bin/sh")
        .args(["-c", script, "monodrive-relaunch", &pid.to_string()])
        .arg(&launch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't relaunch Monodrive: {e}"))?;
    Ok(())
}

/// Opens the configured macOS terminal at `folder`, reusing `monodrive_core::apps`'s `NSWorkspace` path.
pub(crate) fn terminal(folder: &Path, chosen: Option<&str>) -> Result<(), String> {
    let abs = super::existing_dir(folder)?;
    let (bundle_id, name) = match chosen.unwrap_or("terminal") {
        "iterm" => ("com.googlecode.iterm2", "iTerm"),
        "ghostty" => ("com.mitchellh.ghostty", "Ghostty"),
        "warp" => ("dev.warp.Warp-Stable", "Warp"),
        _ => (APPLE_TERMINAL_ID, "Terminal"),
    };
    let app = monodrive_core::apps::with_bundle_id(bundle_id)
        .ok_or_else(|| format!("{name} isn't installed."))?;
    monodrive_core::apps::open_with(&[abs], &app.path)
}

/// Reveals `path` selected in Finder, reusing `monodrive_core::apps`'s
/// `NSWorkspace` path so `NSFileViewer` doesn't loop reveals back to Monodrive.
pub(crate) fn reveal(path: &Path) -> Result<(), String> {
    let abs = super::existing_entry(path)?;
    monodrive_core::apps::reveal_in_finder(&[abs]);
    Ok(())
}

fn run_open(abs: &Path) -> Result<(), String> {
    let out = Command::new("/usr/bin/open")
        .arg(abs)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: couldn't run /usr/bin/open: {e}", abs.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let reason = stderr.trim();
    if reason.is_empty() {
        Err(format!(
            "{}: /usr/bin/open exited with {}",
            abs.display(),
            out.status
        ))
    } else {
        Err(format!("{}: {reason}", abs.display()))
    }
}
