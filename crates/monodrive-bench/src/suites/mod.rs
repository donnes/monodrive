//! The suites. The runner makes each suite's fixtures once, in `prepare`;
//! `run-one` then measures one round on them, in a process of its own, for
//! whichever build is being measured. A fixture's layout is the contract
//! between builds of different commits, so change it only with `format::ROUND`.

#[cfg(unix)]
pub mod archives;
#[cfg(target_os = "macos")]
pub mod compare;
#[cfg(any(target_os = "macos", windows))]
pub mod core;
#[cfg(target_os = "macos")]
pub mod frames;
#[cfg(target_os = "macos")]
pub mod launch;
#[cfg(target_os = "macos")]
pub mod mcp;
pub mod owner;
pub mod platform;
#[cfg(target_os = "macos")]
pub mod search;
#[cfg(target_os = "macos")]
pub mod storage;
pub mod workload;

use crate::format::Measured;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    Platform,
    #[cfg(any(target_os = "macos", windows))]
    Core,
    #[cfg(target_os = "macos")]
    Search,
    #[cfg(target_os = "macos")]
    Storage,
    #[cfg(target_os = "macos")]
    Mcp,
    Workload,
    #[cfg(unix)]
    Archives,
    #[cfg(target_os = "macos")]
    Compare,
    #[cfg(target_os = "macos")]
    Frames,
    #[cfg(target_os = "macos")]
    Launch,
}

impl Suite {
    /// What `scripts/bench` runs with no suite named.
    pub fn defaults() -> Vec<Suite> {
        #[cfg(target_os = "macos")]
        return vec![
            Suite::Platform,
            Suite::Core,
            Suite::Search,
            Suite::Storage,
            Suite::Mcp,
            Suite::Workload,
            Suite::Archives,
            Suite::Compare,
            Suite::Frames,
            Suite::Launch,
        ];
        #[cfg(all(unix, not(target_os = "macos")))]
        return vec![Suite::Platform, Suite::Workload, Suite::Archives];
        #[cfg(windows)]
        return vec![Suite::Platform, Suite::Core, Suite::Workload];
    }

    pub fn name(self) -> &'static str {
        match self {
            Suite::Platform => "platform",
            #[cfg(any(target_os = "macos", windows))]
            Suite::Core => "core",
            #[cfg(target_os = "macos")]
            Suite::Search => "search",
            #[cfg(target_os = "macos")]
            Suite::Storage => "storage",
            #[cfg(target_os = "macos")]
            Suite::Mcp => "mcp",
            Suite::Workload => "workload",
            #[cfg(unix)]
            Suite::Archives => "archives",
            #[cfg(target_os = "macos")]
            Suite::Compare => "compare",
            #[cfg(target_os = "macos")]
            Suite::Frames => "frames",
            #[cfg(target_os = "macos")]
            Suite::Launch => "launch",
        }
    }

    pub fn parse(name: &str) -> Result<Suite, String> {
        match name {
            "platform" => Ok(Suite::Platform),
            #[cfg(any(target_os = "macos", windows))]
            "core" => Ok(Suite::Core),
            #[cfg(target_os = "macos")]
            "search" => Ok(Suite::Search),
            #[cfg(target_os = "macos")]
            "storage" => Ok(Suite::Storage),
            #[cfg(target_os = "macos")]
            "mcp" => Ok(Suite::Mcp),
            "workload" => Ok(Suite::Workload),
            #[cfg(unix)]
            "archives" => Ok(Suite::Archives),
            #[cfg(target_os = "macos")]
            "compare" => Ok(Suite::Compare),
            #[cfg(target_os = "macos")]
            "frames" => Ok(Suite::Frames),
            #[cfg(target_os = "macos")]
            "launch" => Ok(Suite::Launch),
            other => Err(format!(
                "{other}: no such suite on {}",
                std::env::consts::OS
            )),
        }
    }

    /// Makes the suite's fixtures in the empty folder `fixture`.
    pub fn prepare(self, fixture: &Path, made: &Fixtures) -> Result<(), String> {
        let seed = made.seed;
        match self {
            #[cfg(target_os = "macos")]
            Suite::Platform => {
                let shape = crate::tree::load(&shapes(), "node_modules")?;
                let nodes = crate::tree::plan(&shape, seed, made.tree);
                let tree = fixture.join(platform::TREE);
                crate::tree::write(&tree, &nodes).map_err(|e| format!("{}: {e}", tree.display()))
            }
            #[cfg(not(target_os = "macos"))]
            Suite::Platform => Ok(()),
            #[cfg(any(target_os = "macos", windows))]
            Suite::Core => core::prepare(fixture, seed, made.tree),
            #[cfg(target_os = "macos")]
            Suite::Search => search::prepare(fixture, seed),
            #[cfg(target_os = "macos")]
            Suite::Storage => storage::prepare(fixture, seed),
            #[cfg(target_os = "macos")]
            Suite::Mcp => mcp::prepare(fixture, seed),
            Suite::Workload => workload::prepare(fixture, seed),
            #[cfg(unix)]
            Suite::Archives => archives::prepare(fixture, seed, made.tree),
            #[cfg(target_os = "macos")]
            Suite::Compare => compare::prepare(fixture, seed, made.tree),
            #[cfg(target_os = "macos")]
            Suite::Frames => Ok(()),
            #[cfg(target_os = "macos")]
            Suite::Launch => launch::prepare(fixture, seed),
        }
    }

    /// One round, as `run-one` measures it.
    pub fn round(self, fixture: &Path) -> Result<Vec<Measured>, String> {
        match self {
            Suite::Platform => platform::round(fixture),
            #[cfg(any(target_os = "macos", windows))]
            Suite::Core => core::round(fixture),
            #[cfg(target_os = "macos")]
            Suite::Search => search::round(fixture),
            #[cfg(target_os = "macos")]
            Suite::Storage => storage::round(fixture),
            #[cfg(target_os = "macos")]
            Suite::Mcp => mcp::round(fixture),
            Suite::Workload => workload::round(fixture),
            #[cfg(unix)]
            Suite::Archives => archives::round(fixture),
            #[cfg(target_os = "macos")]
            Suite::Compare => compare::round(fixture),
            #[cfg(target_os = "macos")]
            Suite::Frames => frames::round(fixture),
            #[cfg(target_os = "macos")]
            Suite::Launch => launch::round(fixture),
        }
    }

    /// Undoes what `prepare` did outside `fixture`, such as an attached disk
    /// image. The runner deletes `fixture` itself.
    pub fn finish(self, fixture: &Path) -> Result<(), String> {
        match self {
            #[cfg(any(target_os = "macos", windows))]
            Suite::Core => core::finish(fixture),
            #[cfg(target_os = "macos")]
            Suite::Compare => compare::finish(fixture),
            _ => Ok(()),
        }
    }
}

/// What the runner makes fixtures from.
pub struct Fixtures {
    pub seed: u64,
    /// Entries in the generated `node_modules` that whole-folder clones and
    /// jobs copy.
    pub tree: usize,
}

/// `clonefile`'s flag to clone a link rather than what it points to, which
/// libc doesn't define.
#[cfg(target_os = "macos")]
pub const CLONE_NOFOLLOW: u32 = 0x0001;

/// `benchmarks/shapes`, in the checkout the tool was built from.
pub fn shapes() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/shapes")
}

/// Items inside `dir`, without following links.
pub fn walk_count(dir: &Path) -> std::io::Result<usize> {
    let mut count = 0;
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for item in std::fs::read_dir(&folder)? {
            let item = item?;
            count += 1;
            if item.file_type()?.is_dir() {
                folders.push(item.path());
            }
        }
    }
    Ok(count)
}

/// A short path that leads to `target`, a folder in a fixture. A Unix
/// socket's path can't pass 103 bytes (107 on Windows), and the owner's
/// socket sits deep in the fixture, or under `HOME` for the MCP server. Only
/// the link is in the temp folder: a symlink on macOS, and on Windows a
/// junction, which needs no privilege. The files stay in the fixture.
/// Dropping it removes the link.
pub struct ShortPath(std::path::PathBuf);

impl ShortPath {
    #[cfg(unix)]
    pub fn to(target: &Path, name: &str) -> Result<Self, String> {
        let link = std::path::PathBuf::from(format!("/tmp/mdb-{}-{name}", std::process::id()));
        std::os::unix::fs::symlink(target, &link)
            .map_err(|e| format!("{}: {e}", link.display()))?;
        Ok(Self(link))
    }

    #[cfg(windows)]
    pub fn to(target: &Path, name: &str) -> Result<Self, String> {
        let link = std::env::temp_dir().join(format!("mdb-{}-{name}", std::process::id()));
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(target)
            .output()
            .map_err(|e| format!("mklink: {e}"))?;
        if !made.status.success() {
            return Err(format!(
                "{}: {}",
                link.display(),
                String::from_utf8_lossy(&made.stderr).trim()
            ));
        }
        Ok(Self(link))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ShortPath {
    fn drop(&mut self) {
        // A junction goes as a folder does, leaving what it leads to.
        #[expect(
            clippy::disallowed_methods,
            reason = "the benchmark's own link, never the user's files"
        )]
        let _ = if cfg!(windows) {
            std::fs::remove_dir(&self.0)
        } else {
            std::fs::remove_file(&self.0)
        };
    }
}

/// Deletes a folder the benchmark made. Never point it at anything else.
pub fn delete_fixture(path: &Path) -> Result<(), String> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the benchmark's own generated fixture, never the user's files"
    )]
    std::fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
}
