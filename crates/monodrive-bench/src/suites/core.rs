//! Monodrive's own services, called as the window and MCP call them:
//! `list_dir`, `sort`, Suggest Names, and whole copy, duplicate, move and
//! trash jobs through an owner. The owner runs in this process on its own
//! `ops::Paths` of its own, so it never joins the user's owner or journal.
//! Trashing would fill the user's Trash or Recycle Bin, so it happens only on
//! a disk image the suite attaches, a sparse APFS image on macOS and a VHDX
//! on Windows, and on Linux in a home Trash inside the fixture, as
//! `XDG_DATA_HOME` places it.

use crate::format::Measured;
use crate::measure::{self, Sample};
use crate::rng::Rng;
use crate::suites::owner::Jobs;
use crate::suites::{delete_fixture, walk_count};
use monodrive_core::entries::{Entry, Sort, SortBy, list_dir, sort};
use monodrive_core::ops::Request;
#[cfg(target_os = "macos")]
use std::ffi::CString;
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", windows))]
use std::process::Command;

const LISTS: [usize; 3] = [1_000, 10_000, 100_000];
const SORTED: usize = 10_000;
/// Files selected at once for Move to Trash, and for a move.
const TRASHED_FILES: usize = 1_000;
#[cfg(target_os = "macos")]
const IMAGE: &str = "trash.sparseimage";
#[cfg(windows)]
const IMAGE: &str = "trash.vhdx";
const VOLUME: &str = "trash-volume";
#[cfg(any(target_os = "macos", windows))]
const TRASH_GROUP: &str = "Move to Trash, on a disk image";
#[cfg(target_os = "linux")]
const TRASH_GROUP: &str = "Move to Trash, in the home Trash";

fn list_folder(fixture: &Path, count: usize) -> PathBuf {
    fixture.join(format!("list-{count}"))
}

/// Names shaped like a real folder's: mixed case, numbered runs, a spread of
/// extensions, and one folder for every ten files.
fn name(i: usize) -> (String, bool) {
    const STEMS: [&str; 6] = [
        "IMG_",
        "report ",
        "Screenshot ",
        "notes-",
        "Invoice",
        "build",
    ];
    const EXTS: [&str; 6] = ["jpg", "pdf", "png", "md", "txt", "rs"];
    let stem = STEMS[i % STEMS.len()];
    if i.is_multiple_of(10) {
        (format!("{stem}{i}"), true)
    } else {
        (format!("{stem}{i}.{}", EXTS[i % EXTS.len()]), false)
    }
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

const TEXTS: [(&str, &str, usize); 5] = [
    ("notes.md", "# Trip notes\n\nWe left on Tuesday.\n", 200),
    ("page.html", "<html><title>Lease</title></html>", 200),
    ("scan.txt", "Invoice 4471\nAmount due.\n", 2000),
    ("main.rs", "// Parses the budget.\nfn main() {}\n", 200),
    ("data.csv", "name,email,total\nAda,a@b.c,3\n", 2000),
];

#[cfg(target_os = "macos")]
pub(super) fn hdiutil(args: &[&str]) -> Result<(), String> {
    let out = Command::new("hdiutil")
        .args(args)
        .output()
        .map_err(|e| format!("hdiutil: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "hdiutil {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

pub fn prepare(fixture: &Path, seed: u64, tree_entries: usize) -> Result<(), String> {
    for count in LISTS {
        let dir = list_folder(fixture, count);
        std::fs::create_dir(&dir).map_err(io(&dir))?;
        for i in 0..count {
            let (name, is_dir) = name(i);
            let path = dir.join(name);
            if is_dir {
                std::fs::create_dir(&path).map_err(io(&path))?;
            } else {
                std::fs::write(&path, i.to_le_bytes()).map_err(io(&path))?;
            }
        }
    }
    let texts = fixture.join("texts");
    std::fs::create_dir(&texts).map_err(io(&texts))?;
    for (name, text, times) in TEXTS {
        let path = texts.join(name);
        std::fs::write(&path, text.repeat(times)).map_err(io(&path))?;
    }
    let shape = crate::tree::load(&crate::suites::shapes(), "node_modules")?;
    let nodes = crate::tree::plan(&shape, seed, tree_entries);
    let tree = fixture.join("jobs/node_modules");
    std::fs::create_dir_all(fixture.join("jobs/into")).map_err(io(fixture))?;
    crate::tree::write(&tree, &nodes).map_err(io(&tree))?;
    let files = fixture.join("jobs/files");
    std::fs::create_dir(&files).map_err(io(&files))?;
    for i in 0..TRASHED_FILES {
        let path = files.join(format!("file {i}.txt"));
        std::fs::write(&path, i.to_le_bytes()).map_err(io(&path))?;
    }

    let volume = fixture.join(VOLUME);
    std::fs::create_dir(&volume).map_err(io(&volume))?;
    #[cfg(any(target_os = "macos", windows))]
    attach(fixture, &volume)?;
    let masters = volume.join("masters");
    std::fs::create_dir(&masters).map_err(io(&masters))?;
    crate::tree::write(&masters.join("node_modules"), &nodes).map_err(io(&masters))?;
    let files = masters.join("files");
    std::fs::create_dir(&files).map_err(io(&files))?;
    for i in 0..TRASHED_FILES {
        let path = files.join(format!("file {i}.txt"));
        std::fs::write(&path, i.to_le_bytes()).map_err(io(&path))?;
    }
    Ok(())
}

/// The Trash's own volume: a sparse APFS image, kept out of Finder's sidebar
/// and Spotlight, attached at the folder `volume`.
#[cfg(target_os = "macos")]
fn attach(fixture: &Path, volume: &Path) -> Result<(), String> {
    let image = fixture.join(IMAGE);
    let (image_text, volume_text) = (image.to_string_lossy(), volume.to_string_lossy());
    hdiutil(&[
        "create",
        "-quiet",
        "-size",
        "4g",
        "-fs",
        "APFS",
        "-type",
        "SPARSE",
        "-volname",
        "MonodriveBenchTrash",
        &image_text,
    ])?;
    hdiutil(&[
        "attach",
        "-quiet",
        "-nobrowse",
        "-noautoopen",
        "-mountpoint",
        &volume_text,
        &image_text,
    ])
}

/// The Recycle Bin's own volume: an NTFS VHDX that grows as it's written,
/// mounted in the folder `volume` and at no drive letter, so Explorer
/// doesn't list it. Making one takes an administrator, as `diskpart` does.
#[cfg(windows)]
fn attach(fixture: &Path, volume: &Path) -> Result<(), String> {
    vhdx(
        &fixture.join(IMAGE),
        "MDBenchTrash",
        &format!("mount=\"{}\"", volume.display()),
    )
}

/// Makes the NTFS VHDX `image`, which grows as it's written, and attaches
/// it where `assign` says, in `diskpart`'s words: `mount="<folder>"` or
/// `letter=<letter>`.
#[cfg(windows)]
pub(super) fn vhdx(image: &Path, label: &str, assign: &str) -> Result<(), String> {
    diskpart(
        image,
        &format!(
            "create vdisk file=\"{}\" maximum=4096 type=expandable\nattach vdisk\ncreate partition primary\nformat fs=ntfs quick label={label}\nremove all noerr\nassign {assign}\n",
            image.display()
        ),
    )
}

/// Runs `script` through `diskpart`, from a file beside `image`.
#[cfg(windows)]
fn diskpart(image: &Path, script: &str) -> Result<(), String> {
    let file = image.with_extension("diskpart");
    std::fs::write(&file, script).map_err(io(&file))?;
    let out = Command::new("diskpart").arg("/s").arg(&file).output();
    #[expect(
        clippy::disallowed_methods,
        reason = "the suite's own diskpart script, never the user's files"
    )]
    let _ = std::fs::remove_file(&file);
    let out = out.map_err(|e| format!("diskpart: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "diskpart, which needs an administrator, failed: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        ))
    }
}

#[cfg(target_os = "macos")]
pub fn finish(fixture: &Path) -> Result<(), String> {
    detach(&fixture.join(VOLUME))
}

#[cfg(windows)]
pub fn finish(fixture: &Path) -> Result<(), String> {
    detach(&fixture.join(IMAGE))
}

/// Detaches the VHDX `image` a suite attached, if it made one.
#[cfg(windows)]
pub(super) fn detach(image: &Path) -> Result<(), String> {
    if !image.exists() {
        return Ok(());
    }
    diskpart(
        image,
        &format!(
            "select vdisk file=\"{}\"\ndetach vdisk noerr\n",
            image.display()
        ),
    )
}

/// Detaches the disk image a suite attached at `volume`, if one is there:
/// a mount point is on another device than the folder holding it.
#[cfg(target_os = "macos")]
pub(super) fn detach(volume: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| std::fs::metadata(path).map(|meta| meta.dev()).ok();
    if device(volume).is_none() || device(volume) == volume.parent().and_then(device) {
        return Ok(());
    }
    let volume = volume.to_string_lossy();
    // Spotlight or Finder may still hold the volume for a moment.
    hdiutil(&["detach", "-quiet", &volume])
        .or_else(|_| hdiutil(&["detach", "-quiet", "-force", &volume]))
}

fn measured(
    bench: &str,
    title: &str,
    group: &str,
    items: usize,
    sample: Sample,
    check: String,
) -> Measured {
    Measured::warm(bench, title, group, Some(items as u64), sample, check)
}

fn listing(fixture: &Path, out: &mut Vec<Measured>) -> Result<(), String> {
    for count in LISTS {
        let dir = list_folder(fixture, count);
        let (sample, entries) = measure::here(|| list_dir(&dir, false, Sort::default()));
        let entries = entries.map_err(io(&dir))?;
        out.push(measured(
            &format!("list_dir/{count}"),
            &format!(
                "List {} entries, sorted by name",
                crate::report::thousands(count)
            ),
            "List a folder",
            count,
            sample,
            format!("{} entries", entries.len()),
        ));
    }
    Ok(())
}

fn sorting(fixture: &Path, out: &mut Vec<Measured>) -> Result<(), String> {
    let dir = list_folder(fixture, SORTED);
    let mut entries: Vec<Entry> = list_dir(&dir, false, Sort::default()).map_err(io(&dir))?;
    // `list_dir` hands them back sorted by name, with equal sizes and near
    // equal dates: shuffle them and spread both, so no column starts sorted.
    let mut rng = Rng::new(7);
    for entry in &mut entries {
        entry.size = rng.next() % 50_000_000;
        entry.modified = 1_700_000_000 + rng.next() % 100_000_000;
    }
    for i in (1..entries.len()).rev() {
        entries.swap(i, rng.below(i + 1));
    }
    for (by, id) in [
        (SortBy::Name, "name"),
        (SortBy::Kind, "kind"),
        (SortBy::Size, "size"),
        (SortBy::Modified, "modified"),
    ] {
        let mut shuffled = entries.clone();
        let order = Sort {
            by,
            ..Sort::default()
        };
        let (sample, ()) = measure::here(|| sort(&mut shuffled, order));
        out.push(measured(
            &format!("sort/{id}"),
            &format!("Sort 10,000 shuffled entries by {id}"),
            "Sort a listing",
            SORTED,
            sample,
            format!("{} entries, first {}", shuffled.len(), shuffled[0].name),
        ));
    }
    Ok(())
}

fn naming(fixture: &Path, out: &mut Vec<Measured>) -> Result<(), String> {
    use monodrive_core::naming::{Style, suggest};
    let texts = fixture.join("texts");
    let (sample, names) = measure::here(|| {
        TEXTS
            .iter()
            .map(|(name, _, _)| suggest(&texts.join(name), Style::Hyphens))
            .collect::<Result<Vec<String>, String>>()
    });
    out.push(measured(
        "naming/suggest",
        "Suggest names for five text files",
        "Suggest Names",
        TEXTS.len(),
        sample,
        names?.join(" "),
    ));
    Ok(())
}

/// How much of `tree` a copy shares with its source: on APFS, which reports
/// it per file, the bytes not shared, 0 for a whole clone. Elsewhere this
/// says nothing: NTFS has no clones, and ext4 neither.
#[cfg(target_os = "macos")]
fn sharing(tree: &Path) -> Result<String, String> {
    Ok(format!(", {} bytes not shared", private_bytes(tree)?))
}

#[cfg(not(target_os = "macos"))]
fn sharing(_tree: &Path) -> Result<String, String> {
    Ok(String::new())
}

/// Bytes in `tree`'s files that aren't shared with another file: 0 for a
/// whole clone. APFS reports it per file, as `ATTR_CMNEXT_PRIVATESIZE`.
#[cfg(target_os = "macos")]
fn private_bytes(tree: &Path) -> Result<u64, String> {
    #[repr(C, packed(4))]
    struct Reply {
        length: u32,
        private: libc::off_t,
    }
    let mut total = 0;
    let mut folders = vec![tree.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for item in std::fs::read_dir(&folder).map_err(io(&folder))? {
            let item = item.map_err(io(&folder))?;
            let kind = item.file_type().map_err(io(&folder))?;
            if kind.is_dir() {
                folders.push(item.path());
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let path =
                CString::new(item.path().as_os_str().as_bytes()).map_err(|e| e.to_string())?;
            let mut list = libc::attrlist {
                bitmapcount: libc::ATTR_BIT_MAP_COUNT,
                reserved: 0,
                commonattr: 0,
                volattr: 0,
                dirattr: 0,
                fileattr: 0,
                // ATTR_CMNEXT_PRIVATESIZE
                forkattr: 0x0000_0008,
            };
            let mut reply = Reply {
                length: 0,
                private: 0,
            };
            // SAFETY: the list asks for one off_t, which `reply` has room for.
            let read = unsafe {
                libc::getattrlist(
                    path.as_ptr(),
                    (&raw mut list).cast(),
                    (&raw mut reply).cast(),
                    size_of::<Reply>(),
                    libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW,
                )
            };
            if read != 0 {
                return Err(format!(
                    "{}: {}",
                    item.path().display(),
                    std::io::Error::last_os_error()
                ));
            }
            total += reply.private.max(0) as u64;
        }
    }
    Ok(total)
}

fn one(paths: Vec<PathBuf>, what: &str) -> Result<PathBuf, String> {
    match <[PathBuf; 1]>::try_from(paths) {
        Ok([path]) => Ok(path),
        Err(paths) => Err(format!("{what}: {} results, not 1", paths.len())),
    }
}

fn jobs(fixture: &Path, out: &mut Vec<Measured>) -> Result<(), String> {
    let mut jobs = Jobs::start(fixture)?;
    let tree = fixture.join("jobs/node_modules");
    let into = fixture.join("jobs/into");
    let entries = walk_count(&tree).map_err(io(&tree))?;
    let group = "Jobs through the owner";

    let (sample, done) = measure::here(|| {
        jobs.run(Request::Copy {
            paths: vec![tree.clone()],
            into: into.clone(),
            conflict: Default::default(),
        })
    });
    let copy = one(done?, "copy")?;
    let (copied, shared) = (walk_count(&copy).map_err(io(&copy))?, sharing(&copy)?);
    delete_fixture(&copy)?;
    out.push(measured(
        "job/copy",
        "Copy a node_modules",
        group,
        entries,
        sample,
        format!("{copied} entries{shared}"),
    ));

    let (sample, done) = measure::here(|| {
        jobs.run(Request::Duplicate {
            paths: vec![tree.clone()],
        })
    });
    let duplicate = one(done?, "duplicate")?;
    let (copied, shared) = (
        walk_count(&duplicate).map_err(io(&duplicate))?,
        sharing(&duplicate)?,
    );
    delete_fixture(&duplicate)?;
    out.push(measured(
        "job/duplicate",
        "Duplicate it",
        group,
        entries,
        sample,
        format!("{copied} entries{shared}"),
    ));

    let (sample, done) = measure::here(|| {
        jobs.run(Request::Move {
            paths: vec![tree.clone()],
            into: into.clone(),
            conflict: Default::default(),
        })
    });
    let moved = one(done?, "move")?;
    let count = walk_count(&moved).map_err(io(&moved))?;
    std::fs::rename(&moved, &tree).map_err(io(&moved))?;
    out.push(measured(
        "job/move",
        "Move it to another folder",
        group,
        entries,
        sample,
        format!("{count} entries moved"),
    ));

    // After the Trash's cases, so the 1,000 tasks it leaves in every job
    // listing don't weigh on theirs, which a build without it never carries.
    trash(fixture, &mut jobs, out)?;

    let files = fixture.join("jobs/files");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&files)
        .map_err(io(&files))?
        .map(|item| item.map(|item| item.path()))
        .collect::<Result<_, _>>()
        .map_err(io(&files))?;
    paths.sort();
    let (sample, done) = measure::here(|| {
        jobs.run(Request::Move {
            paths: paths.clone(),
            into: into.clone(),
            conflict: Default::default(),
        })
    });
    let moved = done?;
    for (from, to) in paths.iter().zip(&moved) {
        std::fs::rename(to, from).map_err(io(to))?;
    }
    out.push(measured(
        "job/move-files",
        "Move 1,000 selected files to another folder",
        group,
        TRASHED_FILES,
        sample,
        format!("{} moved", moved.len()),
    ));
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn clone_into(from: &Path, to: &Path) -> Result<(), String> {
    let (a, b) = (
        CString::new(from.as_os_str().as_bytes()).map_err(|e| e.to_string())?,
        CString::new(to.as_os_str().as_bytes()).map_err(|e| e.to_string())?,
    );
    // SAFETY: two NUL-terminated paths.
    if unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), crate::suites::CLONE_NOFOLLOW) } == 0 {
        Ok(())
    } else {
        Err(format!(
            "{}: {}",
            to.display(),
            std::io::Error::last_os_error()
        ))
    }
}

/// Monodrive's own copy, links as links, outside what's measured: NTFS has
/// no clones, and on Linux it clones where the filesystem can.
#[cfg(not(target_os = "macos"))]
pub(super) fn clone_into(from: &Path, to: &Path) -> Result<(), String> {
    monodrive_core::disk::copy(from, to, None).map_err(io(to))
}

fn trash(fixture: &Path, jobs: &mut Jobs, out: &mut Vec<Measured>) -> Result<(), String> {
    let volume = fixture.join(VOLUME);
    let round = volume.join(format!("round-{}", std::process::id()));
    std::fs::create_dir(&round).map_err(io(&round))?;
    let tree = round.join("node_modules");
    let files = round.join("files");
    clone_into(&volume.join("masters/node_modules"), &tree)?;
    clone_into(&volume.join("masters/files"), &files)?;
    let entries = walk_count(&tree).map_err(io(&tree))?;
    let group = TRASH_GROUP;

    let (sample, done) = measure::here(|| {
        jobs.run(Request::Trash {
            paths: vec![tree.clone()],
        })
    });
    let landed = one(done?, "trash")?;
    if !landed.starts_with(&volume) {
        return Err(format!(
            "{} went to {}, off the image",
            tree.display(),
            landed.display()
        ));
    }
    out.push(measured(
        "trash/folder",
        "Move a node_modules to the Trash",
        group,
        entries,
        sample,
        format!(
            "{} entries in the Trash",
            walk_count(&landed).map_err(io(&landed))?
        ),
    ));

    let mut paths: Vec<PathBuf> = std::fs::read_dir(&files)
        .map_err(io(&files))?
        .map(|item| item.map(|item| item.path()))
        .collect::<Result<_, _>>()
        .map_err(io(&files))?;
    paths.sort();
    let (sample, done) = measure::here(|| jobs.run(Request::Trash { paths }));
    let trashed = done?;
    let left = std::fs::read_dir(&files).map_err(io(&files))?.count();
    out.push(measured(
        "trash/files",
        "Move 1,000 selected files to the Trash",
        group,
        TRASHED_FILES,
        sample,
        format!("{} trashed, {left} left", trashed.len()),
    ));
    // Out of the image's Trash, exactly what this round put there.
    delete_fixture(&landed)?;
    for file in trashed.iter().filter(|path| path.starts_with(&volume)) {
        #[expect(
            clippy::disallowed_methods,
            reason = "a fixture this round trashed on its own disk image"
        )]
        std::fs::remove_file(file).map_err(io(file))?;
    }
    delete_fixture(&round)
}

pub fn round(fixture: &Path) -> Result<Vec<Measured>, String> {
    #[cfg(target_os = "linux")]
    // SAFETY: a round runs alone in its `run-one` process, before it starts
    // a thread.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", fixture.join(VOLUME).join("data"));
    }
    let mut out = Vec::new();
    listing(fixture, &mut out)?;
    sorting(fixture, &mut out)?;
    naming(fixture, &mut out)?;
    jobs(fixture, &mut out)?;
    Ok(out)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn a_clone_shares_its_bytes_and_a_copy_doesnt() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("a"), vec![1u8; 100_000]).unwrap();
        let cloned = dir.path().join("cloned");
        clone_into(&from, &cloned).unwrap();
        assert_eq!(private_bytes(&cloned).unwrap(), 0);
        let copied = dir.path().join("copied");
        std::fs::create_dir(&copied).unwrap();
        // Not std::fs::copy, which clones on APFS.
        std::fs::write(copied.join("a"), std::fs::read(from.join("a")).unwrap()).unwrap();
        assert!(private_bytes(&copied).unwrap() >= 100_000);
    }
}
