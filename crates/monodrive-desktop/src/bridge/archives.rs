//! What Blood reads of an archive and puts in one; what it makes of that is in
//! `app/core_archives.blood` and `app/core_zip.blood`.

use super::{Answer, Run, json};
use monodrive_core::{
    archives::{self, Packing},
    cloud, disk,
    entries::{self, Kind},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, Metadata},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(super) enum Ask {
    /// The length of the archive at `path`, then up to `most` of its bytes from
    /// `at`.
    Bytes { path: PathBuf, at: u64, most: u64 },
    /// How many entries a 7z has, and up to `most` of them.
    Seven { path: PathBuf, most: usize },
    /// How many entries a tar has, and up to `most` of them.
    Tar {
        path: PathBuf,
        packing: Packing,
        most: usize,
    },
    /// Which writing of the file at `path` this is.
    Stamp { path: PathBuf },
    /// Where each name sorts among them, and what an item of its kind is called.
    Rank { items: Vec<(String, Kind)> },
    /// What's at each path itself.
    Members { paths: Vec<PathBuf> },
    /// What's directly in a folder, in no order.
    Inside { folder: PathBuf },
}

impl Ask {
    pub(super) fn answer(self, _: &Run) -> Answer {
        match self {
            Self::Bytes { path, at, most } => {
                let (len, bytes) = archives::bytes(&path, at, most)?;
                Ok([&len.to_le_bytes(), bytes.as_slice()].concat())
            }
            Self::Seven { path, most } => json(&archives::seven_items(&path, most)?),
            Self::Tar {
                path,
                packing,
                most,
            } => json(&archives::tar_items(&path, packing, most)?),
            Self::Stamp { path } => json(&stamp(&path)?),
            Self::Rank { items } => json(&rank(&items)),
            Self::Members { paths } => {
                let members = paths.iter().map(|path| member(None, path));
                json(&members.collect::<Vec<_>>())
            }
            Self::Inside { folder } => json(&inside(&folder)?),
        }
    }
}

fn stamp(path: &Path) -> Result<String, String> {
    cloud::refuse_placeholder(path)?;
    cloud::without_downloads(|| {
        let file = File::open(path).map_err(|e| cloud::read_error(path, &e))?;
        let id = disk::stamp_open(&file).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::to_string(&id).map_err(|e| e.to_string())
    })
}

#[derive(Serialize)]
struct Ranked {
    rank: usize,
    label: String,
}

fn rank(items: &[(String, Kind)]) -> Vec<Ranked> {
    let ranks = entries::ranks(items.iter().map(|(name, _)| name.as_str()));
    let labels = items
        .iter()
        .map(|(name, kind)| entries::kind_label(*kind, Path::new(name)));
    let ranked = ranks.into_iter().zip(labels);
    ranked.map(|(rank, label)| Ranked { rank, label }).collect()
}

#[derive(Serialize)]
struct Member {
    name: Option<String>,
    kind: Kind,
    size: u64,
    mode: u32,
    mtime: i64,
    target: Option<String>,
    why: Option<String>,
}

fn member(name: Option<String>, path: &Path) -> Member {
    let read = std::fs::symlink_metadata(path).and_then(|meta| {
        let link = meta.is_symlink().then(|| std::fs::read_link(path));
        Ok((meta, link.transpose()?))
    });
    let (meta, target, why): (Option<Metadata>, _, _) = match read {
        Ok((meta, target)) => (Some(meta), target, None),
        Err(e) => (None, None, Some(e.to_string())),
    };
    let meta = meta.as_ref();
    Member {
        name,
        kind: meta.map_or(Kind::Other, |meta| Kind::of(meta.file_type())),
        size: meta.map_or(0, Metadata::len),
        mode: meta.map_or(0, MetadataExt::mode),
        mtime: meta.map_or(0, MetadataExt::mtime),
        target: target.and_then(|target| target.into_os_string().into_string().ok()),
        why,
    }
}

fn inside(folder: &Path) -> Result<Vec<Member>, String> {
    std::fs::read_dir(folder)
        .and_then(|items| {
            items
                .map(|item| {
                    let item = item?;
                    let name = item.file_name().into_string().ok();
                    Ok(member(name, &item.path()))
                })
                .collect::<std::io::Result<Vec<_>>>()
        })
        .map_err(|e| format!("{}: {e}", folder.display()))
}
