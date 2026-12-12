//! What someone on a Mac would use instead: `cp -c`, which clones, `ditto`
//! and `rsync -a` for a copy, `find` and `ls` for a listing, and `rm -rf`
//! for getting a folder out of the way.

use super::{CopyFn, ListFn, RemoveFn, VOLUME, io, lines, process};
use crate::suites::core::{detach as detach_volume, hdiutil};
use std::path::Path;
use std::process::Command;

const IMAGE: &str = "trash.sparseimage";

/// The Trash's own volume: a sparse APFS image, kept out of Finder's sidebar
/// and Spotlight.
pub(super) fn attach(fixture: &Path) -> Result<(), String> {
    let (image, volume) = (fixture.join(IMAGE), fixture.join(VOLUME));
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
        "MonodriveBenchCompare",
        &image_text,
    ])?;
    std::fs::create_dir(&volume).map_err(io(&volume))?;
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

pub(super) fn detach(fixture: &Path) -> Result<(), String> {
    detach_volume(&fixture.join(VOLUME))
}

pub(super) const COPIES: &[(&str, CopyFn)] = &[
    ("cp -c -R", |tree, into| {
        let (sample, _) = process(Command::new("cp").arg("-c").arg("-R").arg(tree).arg(into))?;
        Ok(sample)
    }),
    ("ditto", |tree, into| {
        let to = into.join(tree.file_name().unwrap_or_default());
        let (sample, _) = process(Command::new("ditto").arg(tree).arg(to))?;
        Ok(sample)
    }),
    ("rsync -a", |tree, into| {
        let (sample, _) = process(Command::new("rsync").arg("-a").arg(tree).arg(into))?;
        Ok(sample)
    }),
];

pub(super) const LISTS: &[(&str, ListFn)] = &[
    ("find, unsorted", |dir| {
        let (sample, printed) =
            process(
                Command::new("find")
                    .arg(dir)
                    .args(["-mindepth", "1", "-maxdepth", "1"]),
            )?;
        Ok((sample, lines(&printed)))
    }),
    ("ls -1, sorted", |dir| {
        let (sample, printed) = process(Command::new("ls").arg("-1").arg(dir))?;
        Ok((sample, lines(&printed)))
    }),
];

pub(super) const REMOVALS: &[(&str, RemoveFn)] = &[("rm -rf", |folder| {
    let (sample, _) = process(Command::new("rm").arg("-rf").arg(folder))?;
    Ok((sample, format!("{} left", u8::from(folder.exists()))))
})];
