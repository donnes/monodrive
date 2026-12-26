//! Updates on macOS. curl, codesign, spctl, hdiutil and ditto do the work, so
//! an update trusts what macOS trusts: a download only replaces the app once
//! Apple's notary and this team's signature both vouch for it.

#[cfg(feature = "rules")]
use super::{Release, download};
use super::{clear, run};
use semver::Version;
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The Developer ID team that signs releases.
const SIGNED_BY_US: &str =
    "=anchor apple generic and certificate leaf[subject.OU] = \"YNNZS92R87\"";

/// The release's disk image.
#[cfg(feature = "rules")]
pub(super) fn asset(version: &Version) -> String {
    let prefix = if version.pre.as_str().starts_with("blood") {
        "Monodrive-Blood"
    } else {
        "Monodrive"
    };
    format!("{prefix}-{version}-arm64.dmg")
}

/// What a restart after an update runs: the app at its own path, as GPUI
/// finds it.
pub fn restart_into(_app: &Path) -> Option<PathBuf> {
    None
}

/// The app bundle this process runs from, if it's a release that can update
/// itself. Debug and ad hoc builds aren't. Runs codesign, so call it off the
/// UI thread.
pub fn installed_app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app = exe.ancestors().nth(3)?;
    // Not --strict: it rejects the Finder information a custom icon from
    // Settings puts on the bundle, which the seal doesn't cover.
    let signed = run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "-R", SIGNED_BY_US])
        .arg(app));
    (app.extension() == Some(OsStr::new("app")) && signed.is_ok()).then(|| app.into())
}

fn signed_by_us(path: &Path) -> Result<(), String> {
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "-R", SIGNED_BY_US])
        .arg(path))
    .map(drop)
}

/// Installs a disk image Blood already downloaded, verifying Apple's notary
/// and this team's signature before swapping it in for `app`.
pub fn install_downloaded(
    image: &Path,
    _published: &str,
    version: &str,
    app: &Path,
) -> Result<(), String> {
    let version = Version::parse(version).map_err(|e| e.to_string())?;
    let work = image.parent().ok_or("The download has no folder.")?;
    let staged = app.with_file_name(format!(".Monodrive-{version}.app"));
    clear(&staged)?;
    let result = verify_and_stage(image, work, &staged, &version).and_then(|()| swap(&staged, app));
    let cleaned = clear(&staged).and_then(|()| clear(work));
    result.and(cleaned)
}

/// Downloads `release` and swaps it in for `app`, which takes effect on the
/// next launch. Nothing changes unless every check passes. `progress` hears
/// how much of the download has arrived, from 0 to 1, each time that passes
/// another percent. Blocks on the network and the disk, so call it off the
/// UI thread.
#[cfg(feature = "rules")]
pub fn install(release: &Release, app: &Path, progress: impl FnMut(f32)) -> Result<(), String> {
    let work = crate::support_dir()
        .ok_or("HOME isn't set.")?
        .join("Updates");
    let staged = app.with_file_name(format!(".Monodrive-{}.app", release.version));
    clear(&work)?;
    clear(&staged)?;
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = stage(release, &work, &staged, progress).and_then(|()| swap(&staged, app));
    // After a swap, this is the old app. Monodrive made every path here.
    let cleaned = clear(&staged).and_then(|()| clear(&work));
    result.and(cleaned)
}

#[cfg(feature = "rules")]
fn stage(
    release: &Release,
    work: &Path,
    staged: &Path,
    progress: impl FnMut(f32),
) -> Result<(), String> {
    let image = work.join("Monodrive.dmg");
    download(release, &image, progress)?;
    verify_and_stage(&image, work, staged, &release.version)
}

fn verify_and_stage(
    image: &Path,
    work: &Path,
    staged: &Path,
    version: &Version,
) -> Result<(), String> {
    signed_by_us(image)?;
    // The same check `scripts/release` ends on: Apple notarized this image.
    run(Command::new("/usr/sbin/spctl")
        .args(["--assess", "--type", "open"])
        .args(["--context", "context:primary-signature"])
        .arg(image))?;

    let mount = work.join("mount");
    run(Command::new("/usr/bin/hdiutil")
        .args(["attach", "-quiet", "-nobrowse", "-readonly", "-noautoopen"])
        .arg("-mountpoint")
        .arg(&mount)
        .arg(image))?;
    let bundle = if version.pre.as_str().starts_with("blood") {
        "Monodrive Blood.app"
    } else {
        "Monodrive.app"
    };
    let copied = run(Command::new("/usr/bin/ditto")
        .arg(mount.join(bundle))
        .arg(staged));
    let detached = run(Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(&mount));
    copied?;
    detached?;

    signed_by_us(staged)?;
    // --version opens no window, so it doesn't start the index.
    let reported = run(Command::new(staged.join("Contents/MacOS/monodrive")).arg("--version"))?;
    let reported = String::from_utf8_lossy(&reported);
    if reported.trim() != format!("Monodrive {version}") {
        return Err(format!(
            "The download reports \"{}\", expected {version}.",
            reported.trim()
        ));
    }
    Ok(())
}

/// Swaps two paths at once, so the app is whole at every moment.
fn swap(a: &Path, b: &Path) -> Result<(), String> {
    let path = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let (a, b) = (path(a)?, path(b)?);
    crate::disk::swap(&a, &b).map_err(|e| e.to_string())
}
