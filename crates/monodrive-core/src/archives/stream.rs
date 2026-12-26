//! 7z and tar archives, whose data is read in the archive's order: a tar
//! has no index, so listing one reads it through, and a 7z packs files
//! into solid blocks, where each depends on the ones before it. Extraction
//! writes each entry as the pass reaches it.

use super::write::{Below, Held, Put, Run, Writer};
use super::{CHUNK, Format, MAX_RATIO, Packing, platform::Dir};
use serde::Serialize;
use sevenz_rust2::{EncoderMethod, EntryDecision, Password};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Coders Monodrive decodes in a 7z, besides AES, which means encrypted.
const DECODED: &[&[u8]] = &[
    EncoderMethod::ID_COPY,
    EncoderMethod::ID_LZMA,
    EncoderMethod::ID_LZMA2,
    EncoderMethod::ID_DEFLATE,
    EncoderMethod::ID_DELTA,
    EncoderMethod::ID_BCJ_X86,
    EncoderMethod::ID_BCJ2,
    EncoderMethod::ID_BCJ_PPC,
    EncoderMethod::ID_BCJ_IA64,
    EncoderMethod::ID_BCJ_ARM,
    EncoderMethod::ID_BCJ_ARM64,
    EncoderMethod::ID_BCJ_ARM_THUMB,
    EncoderMethod::ID_BCJ_SPARC,
    EncoderMethod::ID_BCJ_RISCV,
];

/// An entry of a 7z archive, as its header says.
#[derive(Serialize)]
pub struct SevenItem {
    pub name: String,
    pub folder: bool,
    /// It says to delete what's there.
    pub anti: bool,
    pub size: u64,
    pub modified: Option<i64>,
    /// Windows' attribute bits, which may hold a Unix mode.
    pub attributes: Option<u32>,
    pub encrypted: bool,
    /// The method its data takes that Monodrive can't decode, if one is.
    pub undecoded: Option<String>,
}

/// How many entries the 7z archive at `path` has, and up to `most` of them,
/// from its header, which may itself be compressed but is never more than the
/// archive.
pub fn seven_items(path: &Path, most: usize) -> Result<(u64, Vec<SevenItem>), String> {
    crate::cloud::refuse_placeholder(path)?;
    crate::cloud::without_downloads(|| {
        let at = |why: String| format!("{}: {why}", path.display());
        let mut file = File::open(path).map_err(|e| crate::cloud::read_error(path, &e))?;
        let read = sevenz_rust2::Archive::read(&mut file, &Password::empty()).map_err(|e| {
            at(match e {
                sevenz_rust2::Error::PasswordRequired
                | sevenz_rust2::Error::MaybeBadPassword(_) => {
                    "is encrypted, and Monodrive doesn't open encrypted archives.".into()
                }
                e => format!("isn't a whole 7z archive: {e}"),
            })
        })?;
        let items = read.files.iter().enumerate().take(most);
        let items = items.map(|(index, item)| SevenItem {
            name: item.name.clone(),
            folder: item.is_directory,
            anti: item.is_anti_item,
            size: item.size,
            modified: item
                .has_last_modified_date
                .then(|| seconds(SystemTime::from(item.last_modified_date))),
            attributes: item
                .has_windows_attributes
                .then_some(item.windows_attributes),
            encrypted: item.has_stream && read.is_file_encrypted(index),
            undecoded: item.has_stream.then(|| undecoded(&read, index)).flatten(),
        });
        Ok((read.files.len() as u64, items.collect()))
    })
}

fn seconds(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        Err(before) => 0i64
            .checked_sub_unsigned(before.duration().as_secs())
            .unwrap_or(i64::MIN),
    }
}

/// The first coder of the block that holds file `index` that can't be decoded.
fn undecoded(read: &sevenz_rust2::Archive, index: usize) -> Option<String> {
    let block = read
        .stream_map
        .file_block_index
        .get(index)
        .copied()
        .flatten()
        .and_then(|block| read.blocks.get(block))?;
    block
        .coders
        .iter()
        .map(sevenz_rust2::Coder::encoder_method_id)
        .find(|id| !DECODED.contains(id))
        .map(|id| {
            EncoderMethod::by_id(id).map_or_else(
                || format!("method {id:02x?}"),
                |method| method.name().to_string(),
            )
        })
}

/// A member of a tar archive, as its headers say.
#[derive(Serialize)]
pub struct TarItem {
    pub index: usize,
    /// Its bytes, with any that aren't UTF-8 replaced.
    pub name: String,
    pub kind: TarKind,
    pub size: u64,
    /// The length of what a link leads to.
    pub target: u64,
    pub modified: Option<i64>,
    pub mode: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TarKind {
    File,
    Dir,
    Link,
    HardLink,
    Sparse,
    Special,
}

/// How many members the tar archive at `path` has, without the headers that
/// only describe others, and up to `most` of them. It's read through, which
/// for a compressed one means decompressing all of it.
pub fn tar_items(
    path: &Path,
    packing: Packing,
    most: usize,
) -> Result<(u64, Vec<TarItem>), String> {
    crate::cloud::refuse_placeholder(path)?;
    crate::cloud::without_downloads(|| {
        let at = |why: String| format!("{}: {why}", path.display());
        let damaged = |e: io::Error| at(format!("isn't a whole tar archive: {e}"));
        let file = File::open(path).map_err(|e| crate::cloud::read_error(path, &e))?;
        let len = file.metadata().map_err(|e| at(e.to_string()))?.len();
        let mut tar = tar::Archive::new(unpacked(file, packing, len).map_err(damaged)?);
        let mut items = Vec::new();
        let mut total = 0u64;
        for (index, item) in tar.entries().map_err(damaged)?.enumerate() {
            let item = item.map_err(damaged)?;
            let header = item.header();
            let kind = header.entry_type();
            if kind.is_pax_global_extensions() || kind.is_pax_local_extensions() {
                continue;
            }
            total += 1;
            if items.len() == most {
                continue;
            }
            items.push(TarItem {
                index,
                name: String::from_utf8_lossy(&item.path_bytes()).into_owned(),
                kind: if kind.is_dir() {
                    TarKind::Dir
                } else if kind.is_symlink() {
                    TarKind::Link
                } else if kind.is_file() || kind.is_contiguous() {
                    TarKind::File
                } else if kind.is_hard_link() {
                    TarKind::HardLink
                } else if kind.is_gnu_sparse() {
                    TarKind::Sparse
                } else {
                    TarKind::Special
                },
                size: item.size(),
                target: item
                    .link_name_bytes()
                    .map_or(0, |target| target.len() as u64),
                modified: header
                    .mtime()
                    .ok()
                    .map(|seconds| i64::try_from(seconds).unwrap_or(i64::MAX)),
                mode: header.mode().ok(),
            });
        }
        Ok((total, items))
    })
}

/// What reads the tar inside `file`, decompressed, refusing to expand by
/// more than `MAX_RATIO` times the `len` it has on the disk.
fn unpacked(file: File, packing: Packing, len: u64) -> io::Result<Box<dyn Read>> {
    let raw = BufReader::with_capacity(CHUNK, file);
    let data: Box<dyn Read> = match packing {
        Packing::None => Box::new(raw),
        Packing::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(raw)),
        Packing::Xz => Box::new(lzma_rust2::XzReader::new(raw, true)),
        Packing::Zstd => Box::new(zstd::stream::read::Decoder::with_buffer(raw)?),
        Packing::Bzip2 => Box::new(bzip2_rs::DecoderReader::new(raw)),
    };
    Ok(Box::new(Bounded {
        data,
        left: len.saturating_mul(MAX_RATIO).max(1 << 20),
    }))
}

/// Stops a stream that expands like a zip bomb.
struct Bounded {
    data: Box<dyn Read>,
    left: u64,
}

impl Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(buf)?;
        self.left = self.left.checked_sub(n as u64).ok_or_else(|| {
            io::Error::other(format!(
                "it expands to more than {MAX_RATIO} times its size, as zip bombs do"
            ))
        })?;
        Ok(n)
    }
}

/// Writes the files and links of `runs`, which the 7z or tar archive at `path`
/// holds, in one pass through it, each into its folder below `root`, which
/// exist by now. The pass stops once the last is written.
pub(super) fn write_in_order<'a>(
    path: &Path,
    format: Format,
    len: u64,
    runs: &'a [Run],
    root: &'a Below,
    writer: &mut Writer,
) -> Result<(), String> {
    let mut wanted: HashMap<usize, (&[String], &Put)> = HashMap::new();
    for run in runs {
        for put in &run.puts {
            if let Held::InOrder { index } = put.held {
                wanted.insert(index, (&run.dirs, put));
            }
        }
    }
    let shown = path.display();
    let file = File::open(path).map_err(|e| format!("{shown}: {e}"))?;
    let mut folders = Folders { root, open: None };
    let mut put = |dirs: &'a [String], put: &Put, data: &mut dyn Read| -> Result<(), String> {
        writer.write(put, data, None, folders.at(dirs, &put.said)?)
    };
    match format {
        Format::SevenZip => {
            let mut reader = sevenz_rust2::ArchiveReader::new(file, Password::empty())
                .map_err(|e| format!("{shown}: {e}"))?;
            // The reader hands out each entry as a reference into its own
            // list, in the order it decodes them, which isn't the list's.
            let first = reader.archive().files.as_ptr().addr();
            let size = size_of::<sevenz_rust2::ArchiveEntry>();
            let mut failed = None;
            reader
                .for_each_entries_with_decision(|item, data| {
                    let index = (std::ptr::from_ref(item).addr() - first) / size;
                    if let Some((dirs, each)) = wanted.remove(&index)
                        && let Err(why) = put(dirs, each, data)
                    {
                        failed = Some(why);
                        return Ok(EntryDecision::Stop);
                    }
                    Ok(if wanted.is_empty() {
                        EntryDecision::Stop
                    } else {
                        EntryDecision::Continue
                    })
                })
                .map_err(|e| format!("{shown} is damaged: {e}"))?;
            if let Some(why) = failed {
                return Err(why);
            }
        }
        Format::Tar { packing } => {
            let damaged = |e: io::Error| format!("{shown} is damaged: {e}");
            let mut tar = tar::Archive::new(unpacked(file, packing, len).map_err(damaged)?);
            for (index, item) in tar.entries().map_err(damaged)?.enumerate() {
                if wanted.is_empty() {
                    break;
                }
                let mut item = item.map_err(damaged)?;
                let Some((dirs, each)) = wanted.remove(&index) else {
                    continue;
                };
                if each.link {
                    let target = item.link_name_bytes().unwrap_or_default().into_owned();
                    put(dirs, each, &mut target.as_slice())?;
                } else {
                    put(dirs, each, &mut item)?;
                }
            }
        }
        Format::Zip => return Err(format!("{shown} is a ZIP, read entry by entry.")),
    }
    if wanted.is_empty() {
        Ok(())
    } else {
        Err(format!("{shown} changed while it was extracted."))
    }
}

/// The folder below `root` that entries go into, kept open while they come
/// from the same one.
struct Folders<'a> {
    root: &'a Below,
    open: Option<(&'a [String], Dir)>,
}

impl<'a> Folders<'a> {
    fn at(&mut self, dirs: &'a [String], said: &str) -> Result<&Dir, String> {
        let open = match self.open.take() {
            Some((at, dir)) if at == dirs => (at, dir),
            _ => (dirs, self.root.descend(dirs, said)?),
        };
        Ok(&self.open.insert(open).1)
    }
}

#[cfg(all(test, feature = "rules"))]
mod tests {
    use super::super::listing::{Archive, UNIX_MODE};
    use super::*;
    use crate::entries::mode;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    fn extract(archive: &Archive, item: &str, to: &Path) -> Result<(), String> {
        let (cancel, done) = (AtomicBool::new(false), AtomicU64::new(0));
        archive.extract(item, to, false, &cancel, &done)
    }

    fn names(archive: &Archive) -> Vec<&str> {
        archive.names().collect()
    }

    /// A 7z of `pkg` with every file in one solid block, so taking one
    /// from its middle decodes the ones before it.
    fn seven(path: &Path) {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let mut writer = ArchiveWriter::create(path).unwrap();
        writer
            .push_archive_entry::<&[u8]>(ArchiveEntry::new_directory("pkg"), None)
            .unwrap();
        let link = (mode::LINK | 0o777) << 16 | UNIX_MODE;
        let files: [(&str, &[u8], Option<u32>); 4] = [
            ("pkg/a.txt", b"alpha", None),
            ("pkg/b.txt", b"bravo", None),
            ("pkg/sub/c.txt", b"charlie", None),
            ("pkg/link", b"a.txt", Some(link)),
        ];
        let (entries, readers) = files
            .iter()
            .map(|(name, data, attributes)| {
                let mut entry = ArchiveEntry::new_file(name);
                if let Some(attributes) = attributes {
                    entry.has_windows_attributes = true;
                    entry.windows_attributes = *attributes;
                }
                (entry, SourceReader::new(*data))
            })
            .unzip();
        writer.push_archive_entries(entries, readers).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn a_7z_extracts_an_entry_from_the_middle_of_a_solid_block_and_all_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pkg.7z");
        seven(&path);
        let archive = Archive::open(&path).unwrap();
        assert_eq!(archive.format, Format::SevenZip);
        assert_eq!(
            names(&archive),
            [
                "pkg/",
                "pkg/a.txt",
                "pkg/b.txt",
                "pkg/sub/c.txt",
                "pkg/link"
            ]
        );

        extract(&archive, "pkg/b.txt", &dir.path().join("b.txt")).unwrap();
        assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"bravo");

        let out = dir.path().join("out");
        let whole = extract(&archive, "pkg", &out);
        if cfg!(windows) {
            assert_eq!(
                whole,
                Err("pkg/link is a link, which Monodrive doesn't extract on Windows.".into())
            );
            return;
        }
        whole.unwrap();
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(out.join("sub/c.txt")).unwrap(), b"charlie");
        assert_eq!(
            std::fs::read_link(out.join("link")).unwrap(),
            Path::new("a.txt")
        );
    }

    /// A tar of `pkg`: a folder, a file, a link to it and a hard link,
    /// which Monodrive won't make.
    fn tar_bytes() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o755);
        header.set_size(0);
        builder
            .append_data(&mut header, "pkg/", io::empty())
            .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_mtime(1_000_000_000);
        header.set_size(5);
        builder
            .append_data(&mut header, "pkg/a.txt", &b"alpha"[..])
            .unwrap();
        for (name, kind) in [
            ("pkg/link", tar::EntryType::Symlink),
            ("pkg/hard", tar::EntryType::Link),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(0);
            builder.append_link(&mut header, name, "a.txt").unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn every_tar_packing_lists_and_extracts_and_refuses_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let tar = tar_bytes();
        let gzip = {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(&tar).unwrap();
            gz.finish().unwrap()
        };
        let xz = {
            let mut xz =
                lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1))
                    .unwrap();
            xz.write_all(&tar).unwrap();
            xz.finish().unwrap()
        };
        let zstd = zstd::encode_all(&tar[..], 1).unwrap();
        for (name, bytes, packing) in [
            ("a.tar", tar.clone(), Packing::None),
            ("a.tar.gz", gzip, Packing::Gzip),
            ("a.tar.xz", xz, Packing::Xz),
            ("a.tar.zst", zstd, Packing::Zstd),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let archive = Archive::open(&path).unwrap();
            assert_eq!(archive.format, Format::Tar { packing }, "{name}");
            assert_eq!(
                names(&archive),
                ["pkg/", "pkg/a.txt", "pkg/link", "pkg/hard"]
            );
            let refused = archive.plan(&[], None).unwrap_err();
            assert!(
                refused.contains("pkg/hard is a hard link"),
                "{name}: {refused}"
            );

            let out = dir.path().join(format!("{name}-out"));
            std::fs::create_dir(&out).unwrap();
            extract(&archive, "pkg/a.txt", &out.join("a.txt")).unwrap();
            extract(&archive, "pkg/link", &out.join("link")).unwrap_err();
            assert_eq!(
                std::fs::read(out.join("a.txt")).unwrap(),
                b"alpha",
                "{name}"
            );
            let modified = std::fs::metadata(out.join("a.txt"))
                .unwrap()
                .modified()
                .unwrap();
            assert_eq!(
                modified,
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)
            );
        }
    }

    #[test]
    fn a_tar_that_expands_like_a_zip_bomb_is_refused_while_listing() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(8 << 20);
        builder
            .append_data(&mut header, "zeros", io::repeat(0).take(8 << 20))
            .unwrap();
        let mut xz =
            lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
        xz.write_all(&builder.into_inner().unwrap()).unwrap();
        let path = dir.path().join("bomb.tar.xz");
        std::fs::write(&path, xz.finish().unwrap()).unwrap();
        let refused = Archive::open(&path).unwrap_err();
        assert!(refused.contains("as zip bombs do"), "{refused}");
    }
}
