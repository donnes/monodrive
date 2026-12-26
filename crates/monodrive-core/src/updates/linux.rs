//! Updates on Linux: the release's tarball, checked against the checksum
//! published beside it and against the version its binary reports, then
//! renamed over the installed binary, so a running copy keeps the one it
//! started from.

#[cfg(feature = "rules")]
use super::{Release, download};
use super::{clear, run};
use semver::Version;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The release's tarball for this machine, as `scripts/release-linux` names it.
pub(super) fn asset(version: &Version) -> String {
    let prefix = if version.pre.as_str().starts_with("blood") {
        "Monodrive-Blood"
    } else {
        "Monodrive"
    };
    format!("{prefix}-{version}-{}-linux.tar.gz", std::env::consts::ARCH)
}

/// The binary this process runs from, if it's a release that can update
/// itself: a dev build isn't, an AppImage isn't, and neither is one it can't
/// replace.
pub fn installed_app() -> Option<PathBuf> {
    if crate::DEV || crate::appimage().is_some() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    writable(exe.parent()?).then_some(exe)
}

fn writable(folder: &Path) -> bool {
    let Ok(folder) = std::ffi::CString::new(folder.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: access only reads the NUL-terminated path.
    unsafe { libc::access(folder.as_ptr(), libc::W_OK) == 0 }
}

/// What a restart after an update runs: the new binary at the installed
/// path, since this process's own path now names the replaced one.
pub fn restart_into(app: &Path) -> Option<PathBuf> {
    Some(app.to_path_buf())
}

/// Installs a tarball Blood already downloaded and whose checksum it fetched.
pub fn install_downloaded(
    tarball: &Path,
    published: &str,
    version: &str,
    app: &Path,
) -> Result<(), String> {
    let version = Version::parse(version).map_err(|e| e.to_string())?;
    let work = tarball.parent().ok_or("The download has no folder.")?;
    let result = put_in_place(tarball, published, &version, app);
    result.and(clear(work))
}

/// Downloads `release` and renames it over the binary at `app`, which takes
/// effect on the next launch. Nothing changes unless every check passes.
/// `progress` hears how much of the download has arrived, from 0 to 1.
/// Blocks on the network and the disk, so call it off the UI thread.
#[cfg(feature = "rules")]
pub fn install(release: &Release, app: &Path, progress: impl FnMut(f32)) -> Result<(), String> {
    let work = crate::support_dir()
        .ok_or("HOME isn't set.")?
        .join("Updates");
    clear(&work)?;
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = replace(release, &work, app, progress);
    result.and(clear(&work))
}

#[cfg(feature = "rules")]
fn replace(
    release: &Release,
    work: &Path,
    app: &Path,
    progress: impl FnMut(f32),
) -> Result<(), String> {
    let tarball = work.join("Monodrive.tar.gz");
    download(release, &tarball, progress)?;
    let published = run(Command::new(super::CURL)
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--max-time", "30"])
        .arg(format!("{}.sha256", release.download)))?;
    put_in_place(
        &tarball,
        &String::from_utf8_lossy(&published),
        &release.version,
        app,
    )
}

/// Renames the binary in `tarball` over `app`, once the tarball matches the
/// `published` checksum line and its binary reports `version`.
pub(crate) fn put_in_place(
    tarball: &Path,
    published: &str,
    version: &Version,
    app: &Path,
) -> Result<(), String> {
    let first = |line: &str| {
        line.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let computed = run(Command::new("sha256sum").arg(tarball))?;
    let expected = first(published);
    if expected.is_empty() || expected != first(&String::from_utf8_lossy(&computed)) {
        return Err("The download doesn't match its published checksum.".into());
    }
    let work = tarball.parent().ok_or("The download has no folder.")?;
    run(Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(work))?;
    let folder = asset(version);
    let binary = work
        .join(folder.trim_end_matches(".tar.gz"))
        .join("monodrive");
    // --version opens no window, so it doesn't start the index.
    let reported = run(Command::new(&binary).arg("--version"))?;
    let reported = String::from_utf8_lossy(&reported);
    if reported.trim() != format!("Monodrive {version}") {
        return Err(format!(
            "The download reports \"{}\", expected {version}.",
            reported.trim()
        ));
    }
    // Beside the binary, so the rename never crosses filesystems.
    let staged = app.with_file_name(format!(".monodrive-{version}"));
    std::fs::copy(&binary, &staged).map_err(|e| format!("{}: {e}", staged.display()))?;
    std::fs::rename(&staged, app).map_err(|e| {
        forget(&staged);
        format!("{}: {e}", app.display())
    })
}

#[expect(
    clippy::disallowed_methods,
    reason = "the copy of the update the updater staged, never the user's"
)]
fn forget(staged: &Path) {
    let _ = std::fs::remove_file(staged);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A release tarball whose binary reports `reports`, and its checksum
    /// line.
    fn packed(dir: &Path, version: &Version, reports: &str) -> (PathBuf, String) {
        let name = asset(version);
        let folder = dir.join("build").join(name.trim_end_matches(".tar.gz"));
        std::fs::create_dir_all(&folder).unwrap();
        let binary = folder.join("monodrive");
        std::fs::write(&binary, format!("#!/bin/sh\necho '{reports}'\n")).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let tarball = work.join("Monodrive.tar.gz");
        run(Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(dir.join("build"))
            .arg(name.trim_end_matches(".tar.gz")))
        .unwrap();
        let sum = String::from_utf8(run(Command::new("sha256sum").arg(&tarball)).unwrap()).unwrap();
        (tarball, sum)
    }

    #[test]
    fn only_a_download_that_matches_its_checksum_and_version_replaces_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("monodrive");
        std::fs::write(&app, "old").unwrap();
        let version = Version::parse("0.2.0").unwrap();

        let (tarball, _) = packed(dir.path(), &version, "Monodrive 0.2.0");
        let wrong = format!("{} other", "0".repeat(64));
        assert!(put_in_place(&tarball, &wrong, &version, &app).is_err());
        assert_eq!(std::fs::read_to_string(&app).unwrap(), "old");

        let (tarball, sum) = packed(dir.path(), &version, "Monodrive 0.1.9");
        assert!(put_in_place(&tarball, &sum, &version, &app).is_err());
        assert_eq!(std::fs::read_to_string(&app).unwrap(), "old");

        let (tarball, sum) = packed(dir.path(), &version, "Monodrive 0.2.0");
        put_in_place(&tarball, &sum, &version, &app).unwrap();
        let installed = std::fs::read_to_string(&app).unwrap();
        assert!(installed.contains("Monodrive 0.2.0"), "{installed}");
        assert!(!dir.path().join(".monodrive-0.2.0").exists());
    }
}
