//! Monodrive against what someone would use instead, each with its fastest
//! documented flags: a copy, a listing and Move to Trash, beside the tools
//! `rivals` names for the platform. Losses stay in the report. Each row's
//! Monodrive variant is called the way the window and MCP call it. The
//! others run as processes, as a person or agent runs them, so their rows
//! include starting a process, which `platform` measures alone; Explorer's
//! run in this process, since its engine is a library.

#[cfg_attr(target_os = "macos", path = "compare/macos.rs")]
#[cfg_attr(windows, path = "compare/windows.rs")]
mod rivals;

use crate::format::Measured;
use crate::measure::{self, Sample};
use crate::suites::core::clone_into;
use crate::suites::owner::Jobs;
use crate::suites::{delete_fixture, walk_count};
use monodrive_core::entries::{Sort, list_dir};
use monodrive_core::ops::Request;
use std::path::Path;
use std::process::Command;

const LISTED: usize = 100_000;
/// Where the suite's disk image is mounted, in the fixture.
const VOLUME: &str = "trash-volume";

/// Copies the folder `tree` into the folder `into`, under its own name.
type CopyFn = fn(tree: &Path, into: &Path) -> Result<Sample, String>;
/// Lists a folder, and says how many items it found.
type ListFn = fn(dir: &Path) -> Result<(Sample, usize), String>;
/// Gets a folder out of the way, and says what became of it.
type RemoveFn = fn(folder: &Path) -> Result<(Sample, String), String>;

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

pub fn prepare(fixture: &Path, seed: u64, tree_entries: usize) -> Result<(), String> {
    let listed = fixture.join("listed");
    std::fs::create_dir(&listed).map_err(io(&listed))?;
    for i in 0..LISTED {
        let path = listed.join(format!("file {i}.txt"));
        std::fs::write(&path, i.to_le_bytes()).map_err(io(&path))?;
    }
    let shape = crate::tree::load(&crate::suites::shapes(), "node_modules")?;
    let nodes = crate::tree::plan(&shape, seed, tree_entries);
    #[cfg(windows)]
    let nodes = rivals::followable(nodes);
    let tree = fixture.join("node_modules");
    crate::tree::write(&tree, &nodes).map_err(io(&tree))?;
    std::fs::create_dir(fixture.join("into")).map_err(io(fixture))?;
    rivals::attach(fixture)?;
    let volume = fixture.join(VOLUME);
    crate::tree::write(&volume.join("master"), &nodes).map_err(io(&volume))
}

pub fn finish(fixture: &Path) -> Result<(), String> {
    rivals::detach(fixture)
}

fn measured(
    bench: &str,
    title: &str,
    variant: &str,
    items: usize,
    sample: Sample,
    check: String,
) -> Measured {
    Measured {
        variant: variant.into(),
        ..Measured::warm(bench, title, title, Some(items as u64), sample, check)
    }
}

fn process(command: &mut Command) -> Result<(Sample, Vec<u8>), String> {
    let (sample, ran) = measure::child(command)?;
    if ran.success() {
        Ok((sample, ran.stdout))
    } else {
        Err(format!("{command:?} failed"))
    }
}

/// The lines a tool printed, one per item it listed.
fn lines(printed: &[u8]) -> usize {
    printed
        .split(|b| *b == b'\n')
        .filter(|line| !line.trim_ascii().is_empty())
        .count()
}

fn copies(fixture: &Path, jobs: &mut Jobs, out: &mut Vec<Measured>) -> Result<(), String> {
    let tree = fixture.join("node_modules");
    let into = fixture.join("into");
    let entries = walk_count(&tree).map_err(io(&tree))?;
    let title = "Copy a node_modules";
    let to = into.join("node_modules");
    let check = |sample: Sample, variant: &str, out: &mut Vec<Measured>| -> Result<(), String> {
        let copied = walk_count(&to).map_err(io(&to))?;
        delete_fixture(&to)?;
        out.push(measured(
            "copy",
            title,
            variant,
            entries,
            sample,
            format!("{copied} entries"),
        ));
        Ok(())
    };
    let (sample, done) = measure::here(|| {
        jobs.run(Request::Copy {
            paths: vec![tree.clone()],
            into: into.clone(),
            conflict: Default::default(),
        })
    });
    done?;
    check(sample, "Monodrive", out)?;
    for (variant, copy) in rivals::COPIES {
        check(copy(&tree, &into)?, variant, out)?;
    }
    Ok(())
}

fn listing(fixture: &Path, out: &mut Vec<Measured>) -> Result<(), String> {
    let dir = fixture.join("listed");
    let title = "List 100,000 entries";
    let (sample, entries) = measure::here(|| list_dir(&dir, false, Sort::default()));
    let entries = entries.map_err(io(&dir))?;
    out.push(measured(
        "list",
        title,
        "Monodrive",
        LISTED,
        sample,
        format!("{} entries", entries.len()),
    ));
    for (variant, list) in rivals::LISTS {
        let (sample, found) = list(&dir)?;
        out.push(measured(
            "list",
            title,
            variant,
            LISTED,
            sample,
            format!("{found} entries"),
        ));
    }
    Ok(())
}

/// Move to Trash is one rename per item, so it should beat deleting a big
/// folder file by file. On the suite's own disk image.
fn trash(fixture: &Path, jobs: &mut Jobs, out: &mut Vec<Measured>) -> Result<(), String> {
    let volume = fixture.join(VOLUME);
    let master = volume.join("master");
    let title = "Get a node_modules out of the way";
    let trashed = volume.join("trashed");
    clone_into(&master, &trashed)?;
    let entries = walk_count(&trashed).map_err(io(&trashed))?;
    let (sample, done) = measure::here(|| {
        jobs.run(Request::Trash {
            paths: vec![trashed.clone()],
        })
    });
    let landed = done?;
    out.push(measured(
        "trash",
        title,
        "Monodrive",
        entries,
        sample,
        format!("{} moved to the Trash", landed.len()),
    ));
    for path in &landed {
        if !path.starts_with(&volume) {
            return Err(format!(
                "{} went to {}, off the image",
                trashed.display(),
                path.display()
            ));
        }
        delete_fixture(path)?;
    }
    for (variant, remove) in rivals::REMOVALS {
        let folder = volume.join("removed");
        clone_into(&master, &folder)?;
        let (sample, check) = remove(&folder)?;
        out.push(measured("trash", title, variant, entries, sample, check));
    }
    Ok(())
}

pub fn round(fixture: &Path) -> Result<Vec<Measured>, String> {
    let mut out = Vec::new();
    let mut jobs = Jobs::start(fixture)?;
    copies(fixture, &mut jobs, &mut out)?;
    listing(fixture, &mut out)?;
    trash(fixture, &mut jobs, &mut out)?;
    Ok(out)
}
