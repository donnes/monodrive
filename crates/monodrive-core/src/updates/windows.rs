//! Updates on Windows: the release's ZIP, checked against the checksum
//! published beside it and against the version its program reports, then
//! put where the running program is. Windows won't replace a running
//! program, but it renames one: the old one steps aside and goes at the
//! next update.

use super::{CURL, Release, clear, download, run};
use semver::Version;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The release's ZIP, as `scripts/release-windows` names it.
pub(super) fn asset(version: &Version) -> String {
    format!("Monodrive-{version}-windows-{}.zip", std::env::consts::ARCH)
}

/// The program this process runs from, if it's a release that can update
/// itself: a dev build isn't, and neither is one in a folder it can't write.
pub fn installed_app() -> Option<PathBuf> {
    if crate::DEV {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    writable(exe.parent()?).then_some(exe)
}

fn writable(folder: &Path) -> bool {
    let probe = folder.join(format!(".monodrive-probe-{}", std::process::id()));
    let made = std::fs::File::create_new(&probe).is_ok();
    if made {
        forget(&probe);
    }
    made
}

/// What a restart after an update runs: the new program, at the installed
/// path.
pub fn restart_into(app: &Path) -> Option<PathBuf> {
    Some(app.to_path_buf())
}

/// Downloads `release` and puts its program at `app`, which takes effect on
/// the next launch. Nothing changes unless every check passes. `progress`
/// hears how much of the download has arrived, from 0 to 1. Blocks on the
/// network and the disk, so call it off the UI thread.
pub fn install(release: &Release, app: &Path, progress: impl FnMut(f32)) -> Result<(), String> {
    let work = crate::support_dir()
        .ok_or("LOCALAPPDATA isn't set.")?
        .join("Updates");
    clear(&work)?;
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = replace(release, &work, app, progress);
    result.and(clear(&work))
}

fn replace(
    release: &Release,
    work: &Path,
    app: &Path,
    progress: impl FnMut(f32),
) -> Result<(), String> {
    let zip = work.join("Monodrive.zip");
    download(release, &zip, progress)?;
    let published = run(Command::new(CURL)
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--max-time", "30"])
        .arg(format!("{}.sha256", release.download)))?;
    put_in_place(
        &zip,
        &String::from_utf8_lossy(&published),
        &release.version,
        app,
    )
}

/// Puts the program in `zip` at `app`, once the ZIP matches the `published`
/// checksum line and its program reports `version`.
fn put_in_place(zip: &Path, published: &str, version: &Version, app: &Path) -> Result<(), String> {
    let expected = published
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if expected.is_empty() || expected != sha256(zip)? {
        return Err("The download doesn't match its published checksum.".into());
    }
    let work = zip.parent().ok_or("The download has no folder.")?;
    run(Command::new("tar.exe")
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(work))?;
    let program = work
        .join(asset(version).trim_end_matches(".zip"))
        .join("monodrive.exe");
    // --version opens no window, so it doesn't start the index.
    let reported = run(Command::new(&program).arg("--version"))?;
    let reported = String::from_utf8_lossy(&reported);
    if reported.trim() != format!("Monodrive {version}") {
        return Err(format!(
            "The download reports \"{}\", expected {version}.",
            reported.trim()
        ));
    }
    // Beside the program, so neither rename crosses volumes.
    let staged = app.with_file_name(format!(".monodrive-{version}.exe"));
    let old = app.with_file_name(".monodrive-old.exe");
    std::fs::copy(&program, &staged).map_err(|e| format!("{}: {e}", staged.display()))?;
    forget(&old);
    std::fs::rename(app, &old).map_err(|e| {
        forget(&staged);
        format!("{}: {e}", app.display())
    })?;
    std::fs::rename(&staged, app).map_err(|e| {
        let _ = std::fs::rename(&old, app);
        forget(&staged);
        format!("{}: {e}", app.display())
    })
}

/// The SHA-256 of `file` in lowercase hex, from Windows' own certutil.
fn sha256(file: &Path) -> Result<String, String> {
    let said = run(Command::new("certutil.exe")
        .arg("-hashfile")
        .arg(file)
        .arg("SHA256"))?;
    String::from_utf8_lossy(&said)
        .lines()
        .map(|line| line.replace(' ', "").to_ascii_lowercase())
        .find(|line| line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "certutil printed no checksum.".into())
}

#[expect(
    clippy::disallowed_methods,
    reason = "the updater's own staged and replaced copies, never the user's files"
)]
fn forget(path: &Path) {
    let _ = std::fs::remove_file(path);
}
