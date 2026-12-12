//! Compressing to ZIP, 7z and tar.zst and extracting ZIP, through an owner
//! as the window and MCP run those jobs, beside the tools someone would use
//! instead: Info-ZIP's `zip` and `unzip`, libarchive's `bsdtar`, GNU tar
//! with `zstd`, and on macOS `ditto`, which Finder's Archive Utility runs. A tool that isn't installed is left
//! out of the run. The others run as processes, so their rows include
//! starting one.
//!
//! Three kinds of folder, because they stress different things: a
//! `node_modules` of small text files, photos that don't compress, and one
//! big log that does. Every round extracts the same archives, made in
//! `prepare`, so a change to compression doesn't change what extraction
//! measures.

use crate::format::Measured;
use crate::measure::{self, Sample};
use crate::rng::Rng;
use crate::suites::owner::Jobs;
use crate::suites::{delete_fixture, walk_count};
use monodrive_core::archives::Make;
use monodrive_core::ops::Request;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const PHOTOS: usize = 16;
const PHOTO_BYTES: usize = 4 << 20;
const LOG_BYTES: usize = 64 << 20;

/// The folders, by name in `sources`, with what a reader sees.
const FOLDERS: [(&str, &str); 3] = [
    ("node_modules", "a node_modules"),
    ("photos", "16 photos"),
    ("logs", "a 64 MB log"),
];

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// Words that repeat as they do in code and logs, so text compresses about
/// as well as real text does.
const WORDS: &[&str] = &[
    "const",
    "function",
    "return",
    "export",
    "import",
    "default",
    "value",
    "options",
    "error",
    "request",
    "response",
    "module",
    "require",
    "string",
    "number",
    "undefined",
    "null",
    "true",
    "false",
    "this",
    "props",
    "state",
    "config",
    "index",
    "length",
    "push",
    "map",
    "filter",
    "async",
    "await",
    "promise",
    "resolve",
    "reject",
    "callback",
    "buffer",
    "stream",
    "path",
    "name",
    "type",
    "data",
    "result",
    "item",
    "list",
    "key",
    "id",
    "user",
    "session",
    "cache",
];

fn text(rng: &mut Rng, size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size + 16);
    while out.len() < size {
        out.extend_from_slice(rng.pick(WORDS).as_bytes());
        out.push(match rng.below(8) {
            0 => b'\n',
            1 => b'.',
            2 => b'(',
            _ => b' ',
        });
    }
    out.truncate(size);
    out
}

fn noise(rng: &mut Rng, size: usize) -> Vec<u8> {
    let mut out: Vec<u8> = (0..size.div_ceil(8))
        .flat_map(|_| rng.next().to_le_bytes())
        .collect();
    out.truncate(size);
    out
}

fn sources(fixture: &Path) -> PathBuf {
    fixture.join("sources")
}

/// The archive every round extracts, one per folder.
fn reference(fixture: &Path, folder: &str) -> PathBuf {
    fixture.join("reference").join(format!("{folder}.zip"))
}

pub fn prepare(fixture: &Path, seed: u64, tree_entries: usize) -> Result<(), String> {
    let sources = sources(fixture);
    std::fs::create_dir(&sources).map_err(io(&sources))?;
    let mut rng = Rng::new(seed);

    let shape = crate::tree::load(&crate::suites::shapes(), "node_modules")?;
    let nodes = crate::tree::plan(&shape, seed, tree_entries);
    let tree = sources.join("node_modules");
    crate::tree::write_filled(&tree, &nodes, |path, file, size| {
        // Pictures and PDFs hold compressed data, which deflate can't shrink.
        let binary = path
            .extension()
            .is_some_and(|extension| extension == "png" || extension == "pdf");
        file.write_all(&if binary {
            noise(&mut rng, size as usize)
        } else {
            text(&mut rng, size as usize)
        })
    })
    .map_err(io(&tree))?;

    let photos = sources.join("photos");
    std::fs::create_dir(&photos).map_err(io(&photos))?;
    for i in 1..=PHOTOS {
        let path = photos.join(format!("IMG_{i:04}.jpg"));
        std::fs::write(&path, noise(&mut rng, PHOTO_BYTES)).map_err(io(&path))?;
    }

    let logs = sources.join("logs");
    std::fs::create_dir(&logs).map_err(io(&logs))?;
    let mut log = Vec::with_capacity(LOG_BYTES + 256);
    let mut second = 0u64;
    while log.len() < LOG_BYTES {
        second += rng.below(3) as u64;
        let line = format!(
            "2026-12-10T{:02}:{:02}:{:02}Z {} {} /api/{}/{} id={} ms={}\n",
            second / 3600 % 24,
            second / 60 % 60,
            second % 60,
            rng.pick(&["INFO", "INFO", "INFO", "WARN", "DEBUG"]),
            rng.pick(&["GET", "GET", "POST", "PUT"]),
            rng.pick(WORDS),
            rng.pick(WORDS),
            rng.next() % 100_000,
            rng.below(900),
        );
        log.extend_from_slice(line.as_bytes());
    }
    log.truncate(LOG_BYTES);
    let path = logs.join("server.log");
    std::fs::write(&path, log).map_err(io(&path))?;

    let into = fixture.join("reference");
    std::fs::create_dir(&into).map_err(io(&into))?;
    std::fs::create_dir(fixture.join("out")).map_err(io(fixture))?;
    let mut jobs = Jobs::start(fixture)?;
    for (folder, _) in FOLDERS {
        let made = one(jobs.run(Request::Compress {
            paths: vec![sources.join(folder)],
            make: Make::Zip,
        })?)?;
        std::fs::rename(&made, reference(fixture, folder)).map_err(io(&made))?;
    }
    Ok(())
}

fn one(paths: Vec<PathBuf>) -> Result<PathBuf, String> {
    match <[PathBuf; 1]>::try_from(paths) {
        Ok([path]) => Ok(path),
        Err(paths) => Err(format!("{} results, not 1", paths.len())),
    }
}

/// Whether `tool` is on the `PATH`.
fn installed(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}

fn process(command: &mut Command) -> Result<Sample, String> {
    let (sample, ran) = measure::child(command)?;
    if ran.success() {
        Ok(sample)
    } else {
        Err(format!("{command:?} failed"))
    }
}

fn measured(
    bench: String,
    title: String,
    variant: &str,
    items: usize,
    sample: Sample,
    check: String,
) -> Measured {
    Measured {
        variant: variant.into(),
        ..Measured::warm(bench, title, "Archives", Some(items as u64), sample, check)
    }
}

pub fn round(fixture: &Path) -> Result<Vec<Measured>, String> {
    let mut jobs = Jobs::start(fixture)?;
    let mut out = Vec::new();
    for (folder, shown) in FOLDERS {
        compress(fixture, &mut jobs, folder, shown, &mut out)?;
        extract(fixture, &mut jobs, folder, shown, &mut out)?;
    }
    Ok(out)
}

fn compress(
    fixture: &Path,
    jobs: &mut Jobs,
    folder: &str,
    shown: &str,
    out: &mut Vec<Measured>,
) -> Result<(), String> {
    let sources = sources(fixture);
    let source = sources.join(folder);
    let entries = walk_count(&source).map_err(io(&source))? + 1;
    let (bench, title) = (format!("compress/{folder}"), format!("Compress {shown}"));
    let to = fixture.join("out").join(format!("{folder}.zip"));
    let mut record = |sample: Sample, variant: &str, made: &Path| -> Result<(), String> {
        let bytes = std::fs::metadata(made).map_err(io(made))?.len();
        #[expect(
            clippy::disallowed_methods,
            reason = "an archive the benchmark just made in its fixture"
        )]
        std::fs::remove_file(made).map_err(io(made))?;
        out.push(measured(
            bench.clone(),
            title.clone(),
            variant,
            entries,
            sample,
            format!("{bytes} bytes"),
        ));
        Ok(())
    };

    for (make, variant) in [
        (Make::Zip, "Monodrive"),
        (Make::SevenZip, "Monodrive 7z"),
        (Make::TarZst, "Monodrive tar.zst"),
    ] {
        let (sample, made) = measure::here(|| {
            jobs.run(Request::Compress {
                paths: vec![source.clone()],
                make,
            })
        });
        record(sample, variant, &one(made?)?)?;
    }
    if installed("zip") {
        let sample = process(
            Command::new("zip")
                .args(["-q", "-r", "-y"])
                .arg(&to)
                .arg(folder)
                .current_dir(&sources),
        )?;
        record(sample, "zip -r", &to)?;
    }
    if installed("bsdtar") {
        let sample = process(
            Command::new("bsdtar")
                .args(["-c", "--format", "zip", "-f"])
                .arg(&to)
                .arg(folder)
                .current_dir(&sources),
        )?;
        record(sample, "bsdtar", &to)?;
    }
    if installed("tar") && installed("zstd") {
        let zst = fixture.join("out").join(format!("{folder}.tar.zst"));
        let sample = process(
            Command::new("tar")
                .args(["-I", "zstd -T0", "-c", "-f"])
                .arg(&zst)
                .arg(folder)
                .current_dir(&sources),
        )?;
        record(sample, "tar, zstd -T0", &zst)?;
    }
    if installed("ditto") {
        let sample = process(
            Command::new("ditto")
                .args(["-c", "-k", "--keepParent"])
                .arg(&source)
                .arg(&to),
        )?;
        record(sample, "ditto -c -k", &to)?;
    }
    Ok(())
}

fn extract(
    fixture: &Path,
    jobs: &mut Jobs,
    folder: &str,
    shown: &str,
    out: &mut Vec<Measured>,
) -> Result<(), String> {
    let archive = reference(fixture, folder);
    let into = fixture.join("out");
    let made = into.join(folder);
    let entries = walk_count(&sources(fixture).join(folder)).map_err(io(fixture))? + 1;
    let (bench, title) = (format!("extract/{folder}"), format!("Extract {shown}"));
    let mut record = |sample: Sample, variant: &str| -> Result<(), String> {
        let extracted = walk_count(&made).map_err(io(&made))? + 1;
        delete_fixture(&made)?;
        out.push(measured(
            bench.clone(),
            title.clone(),
            variant,
            entries,
            sample,
            format!("{extracted} entries"),
        ));
        Ok(())
    };

    let (sample, done) = measure::here(|| {
        jobs.run(Request::Extract {
            archive: archive.clone(),
            entries: Vec::new(),
            into: into.clone(),
            conflict: Default::default(),
        })
    });
    one(done?)?;
    record(sample, "Monodrive")?;
    if installed("unzip") {
        let sample = process(
            Command::new("unzip")
                .arg("-q")
                .arg(&archive)
                .arg("-d")
                .arg(&into),
        )?;
        record(sample, "unzip")?;
    }
    if installed("bsdtar") {
        let sample = process(
            Command::new("bsdtar")
                .arg("-x")
                .arg("-f")
                .arg(&archive)
                .arg("-C")
                .arg(&into),
        )?;
        record(sample, "bsdtar")?;
    }
    if installed("ditto") {
        let sample = process(
            Command::new("ditto")
                .args(["-x", "-k"])
                .arg(&archive)
                .arg(&into),
        )?;
        record(sample, "ditto -x -k")?;
    }
    Ok(())
}
