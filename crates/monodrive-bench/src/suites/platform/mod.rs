//! What the kernel and file system charge per call, with no Monodrive code:
//! the floor every Monodrive number sits on, and what a Mac, a Linux PC and
//! a Windows PC compare on. Each call is the system's own, through libc or
//! Win32 in `sys`, so the tool builds everywhere without Monodrive.
//!
//! The fixtures are the suite's own files, so it deletes them with the
//! system's delete call, which is also one of the operations it measures.

#[cfg_attr(unix, path = "unix.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod sys;

use crate::format::Measured;
use crate::measure;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(target_os = "macos")]
pub use sys::TREE;

/// Files per operation, split evenly among each count of threads.
const FILES: usize = 4_800;
const THREADS: [usize; 6] = [1, 2, 4, 8, 12, 24];
const FILE_BYTES: usize = 1_024;
const SPAWNS: usize = 20;
const FRESH_SPAWNS: usize = 10;
const FLUSHES: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Create,
    Stat,
    Read,
    Symlink,
    HardLink,
    /// The system's own whole-file copy: a clone on APFS and btrfs, and
    /// `CopyFileW` on Windows, whose NTFS has no clones.
    Clone,
    Copy,
    Delete,
}

impl Op {
    const ALL: [Op; 8] = [
        Op::Create,
        Op::Stat,
        Op::Read,
        Op::Symlink,
        Op::HardLink,
        Op::Clone,
        Op::Copy,
        Op::Delete,
    ];

    fn id(self) -> &'static str {
        match self {
            Op::Create => "create",
            Op::Stat => "stat",
            Op::Read => "read",
            Op::Symlink => "symlink",
            Op::HardLink => "hard-link",
            Op::Clone => sys::CLONE.0,
            Op::Copy => "copy",
            Op::Delete => "delete",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Op::Create => "Create and write a 1 KB file",
            Op::Stat => sys::STAT,
            Op::Read => "Open, read and close",
            Op::Symlink => "Make a symlink",
            Op::HardLink => "Make a hard link",
            Op::Clone => sys::CLONE.1,
            Op::Copy => "Copy a file by read and write",
            // Each file and the four items made from it.
            Op::Delete => "Delete an item",
        }
    }

    /// Items one pass touches: delete removes the file and its four copies.
    fn items(self) -> usize {
        if self == Op::Delete { FILES * 5 } else { FILES }
    }

    fn run(self, dir: &Path, n: usize, data: &[u8]) -> io::Result<()> {
        let path = |stem: &str| dir.join(format!("{stem}{n}"));
        let file = path("f");
        match self {
            Op::Create => sys::create(&file, data),
            Op::Stat => sys::stat(&file),
            Op::Read => sys::read(&file),
            Op::Symlink => sys::symlink(&format!("f{n}"), &path("s")),
            Op::HardLink => sys::hard_link(&file, &path("h")),
            Op::Clone => sys::clone_file(&file, &path("c")),
            Op::Copy => sys::copy(&file, &path("p")),
            Op::Delete => ["f", "s", "h", "c", "p"]
                .into_iter()
                .try_for_each(|stem| sys::delete(&path(stem))),
        }
    }
}

/// Runs `op` on every file, split among `threads`, each in its own folder.
fn spread(op: Op, dirs: &[PathBuf], data: &[u8]) -> io::Result<()> {
    let per = FILES / dirs.len();
    std::thread::scope(|scope| {
        let workers: Vec<_> = dirs
            .iter()
            .map(|dir| scope.spawn(move || (0..per).try_for_each(|n| op.run(dir, n, data))))
            .collect();
        workers.into_iter().try_for_each(|worker| {
            worker
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("a worker panicked")))
        })
    })
}

fn measured(
    bench: String,
    title: String,
    group: &str,
    items: usize,
    sample: measure::Sample,
    check: String,
) -> Measured {
    Measured::warm(bench, title, group, Some(items as u64), sample, check)
}

fn file_ops(scratch: &Path, out: &mut Vec<Measured>) -> io::Result<()> {
    let data: Vec<u8> = (0..FILE_BYTES).map(|i| i as u8).collect();
    for threads in THREADS {
        let root = scratch.join(format!("threads-{threads}"));
        std::fs::create_dir(&root)?;
        let dirs: Vec<PathBuf> = (0..threads).map(|i| root.join(format!("w{i}"))).collect();
        for dir in &dirs {
            std::fs::create_dir(dir)?;
        }
        for op in Op::ALL {
            let (sample, done) = measure::here(|| spread(op, &dirs, &data));
            done?;
            let left = count(&root)?;
            let expected = if op == Op::Delete {
                0
            } else {
                FILES * op_rank(op)
            };
            if left != expected {
                return Err(io::Error::other(format!(
                    "{}: {left} items after {}, not {expected}",
                    root.display(),
                    op.id()
                )));
            }
            out.push(measured(
                format!("{}/{threads}", op.id()),
                if threads == 1 {
                    "1 thread".into()
                } else {
                    format!("{threads} threads")
                },
                op.title(),
                op.items(),
                sample,
                format!("{left} items left"),
            ));
        }
        for dir in dirs.iter().chain([&root]) {
            sys::remove_dir(dir)?;
        }
    }
    Ok(())
}

/// Items each file has made by the end of `op`: the file, a symlink, a hard
/// link, a clone and a copy, in that order.
fn op_rank(op: Op) -> usize {
    match op {
        Op::Create | Op::Stat | Op::Read => 1,
        Op::Symlink => 2,
        Op::HardLink => 3,
        Op::Clone => 4,
        Op::Copy | Op::Delete => 5,
    }
}

fn count(root: &Path) -> io::Result<usize> {
    let mut n = 0;
    for dir in std::fs::read_dir(root)? {
        n += std::fs::read_dir(dir?.path())?.count();
    }
    Ok(n)
}

fn spawns(scratch: &Path, out: &mut Vec<Measured>) -> Result<(), String> {
    let binary = sys::quick_binary();
    let run = |path: &Path| -> Result<(), String> {
        match Command::new(path).stdout(Stdio::null()).status() {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("{}: {status}", path.display())),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    };
    let (sample, done) = measure::here(|| (0..SPAWNS).try_for_each(|_| run(&binary)));
    done?;
    out.push(measured(
        "spawn/same".into(),
        format!("Launch {} again", binary.display()),
        "Launch a process",
        SPAWNS,
        sample,
        format!("{SPAWNS} exits of 0"),
    ));
    // A binary at a path never run before: macOS checks a new executable's
    // signature on its first launch, and Defender scans it.
    let fresh: Vec<PathBuf> = (0..FRESH_SPAWNS)
        .map(|i| scratch.join(format!("fresh-{i}{}", std::env::consts::EXE_SUFFIX)))
        .collect();
    for path in &fresh {
        std::fs::copy(&binary, path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let (sample, done) = measure::here(|| fresh.iter().try_for_each(|path| run(path)));
    done?;
    for path in &fresh {
        sys::delete(path).map_err(|e| e.to_string())?;
    }
    out.push(measured(
        "spawn/fresh".into(),
        "Launch a copy of it written just before".into(),
        "Launch a process",
        FRESH_SPAWNS,
        sample,
        format!("{FRESH_SPAWNS} exits of 0"),
    ));
    Ok(())
}

fn flushes(scratch: &Path, out: &mut Vec<Measured>) -> io::Result<()> {
    let path = scratch.join("flushed");
    let block = [7u8; 4_096];
    for flush in sys::Flush::all() {
        let file = std::fs::File::create_new(&path)?;
        let (sample, done) = measure::here(|| {
            (0..FLUSHES).try_for_each(|_| {
                sys::write_at_start(&file, &block)
                    .and_then(|()| flush.run(&file))
                    .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
            })
        });
        done?;
        drop(file);
        sys::delete(&path)?;
        out.push(measured(
            format!("flush/{}", flush.name()),
            format!("Write 4 KB, then {}", flush.name()),
            "Write and flush",
            FLUSHES,
            sample,
            format!("{FLUSHES} flushes"),
        ));
    }
    Ok(())
}

pub fn round(fixture: &Path) -> Result<Vec<Measured>, String> {
    let scratch = fixture.join(format!("scratch-{}", std::process::id()));
    std::fs::create_dir(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let mut out = Vec::new();
    let done = file_ops(&scratch, &mut out)
        .map_err(|e| e.to_string())
        .and_then(|()| spawns(&scratch, &mut out))
        .and_then(|()| flushes(&scratch, &mut out).map_err(|e| e.to_string()));
    #[cfg(target_os = "macos")]
    let done = done.and_then(|()| sys::tree_clones(fixture, &scratch, &mut out));
    crate::suites::delete_fixture(&scratch)?;
    done.map(|()| out)
}
