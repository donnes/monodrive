//! 7z and tar archives, whose data is read in the archive's order: a tar
//! has no index, so listing one reads it through, and a 7z packs files
//! into solid blocks, where each depends on the ones before it. Listing
//! makes the same `Entry` a ZIP's does, so plans, levels and the checks
//! before writing are the same; extraction writes each entry as the pass
//! reaches it.

use super::{
    Archive, CHUNK, ENCRYPTED, Entry, Format, Held, MAX_ENTRIES, MAX_RATIO, Packing, Put, Run,
    Writer, descend, unsupported,
};
use crate::entries::{Kind, mode};
use sevenz_rust2::{EncoderMethod, EntryDecision, Password};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How much of a file `sniff` looks at: enough for tar's magic at 257.
pub(super) const SNIFFED: usize = 264;

/// The format the first bytes of a file say it's in, unless it's a ZIP,
/// whose directory is at its end.
pub(super) fn sniff(head: &[u8]) -> Option<Format> {
    let packing = if head.starts_with(&[0x1F, 0x8B]) {
        Packing::Gzip
    } else if head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
        Packing::Xz
    } else if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Packing::Zstd
    } else if head.starts_with(b"BZh") {
        Packing::Bzip2
    } else if head.get(257..262) == Some(b"ustar") {
        Packing::None
    } else if head.starts_with(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]) {
        return Some(Format::SevenZip);
    } else {
        return None;
    };
    Some(Format::Tar(packing))
}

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

/// Windows' attribute bit that says the top half holds a Unix mode, as
/// p7zip and 7-Zip on Unix write it.
const UNIX_MODE: u32 = 0x8000;

/// Lists a 7z archive from its header, which may itself be compressed but
/// is never more than the archive.
pub(super) fn seven(path: &Path, mut file: File, len: u64) -> Result<Archive, String> {
    let at = |why: String| format!("{}: {why}", path.display());
    let read = sevenz_rust2::Archive::read(&mut file, &Password::empty()).map_err(|e| {
        at(match e {
            sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
                "is encrypted, and Monodrive doesn't open encrypted archives.".into()
            }
            e => format!("isn't a whole 7z archive: {e}"),
        })
    })?;
    let mut entries = Vec::with_capacity(read.files.len().min(MAX_ENTRIES));
    for (index, item) in read.files.iter().enumerate().take(MAX_ENTRIES) {
        // 7-Zip on Windows separates folders with backslashes.
        let mut name = item.name.replace('\\', "/");
        let mode = (item.has_windows_attributes && item.windows_attributes & UNIX_MODE != 0)
            .then_some(item.windows_attributes >> 16)
            .filter(|mode| *mode != 0);
        let kind = if item.is_directory {
            if !name.ends_with('/') {
                name.push('/');
            }
            Kind::Dir
        } else if mode.is_some_and(|mode| mode & mode::TYPE == mode::LINK) {
            Kind::Link
        } else {
            Kind::File
        };
        let problem = if item.is_anti_item {
            Some("a deletion marker, which Monodrive doesn't extract".into())
        } else if item.has_stream && read.is_file_encrypted(index) {
            Some(ENCRYPTED.into())
        } else if item.has_stream {
            coder_problem(&read, index)
        } else {
            None
        };
        entries.push(Entry {
            name,
            kind,
            size: item.size,
            modified: item
                .has_last_modified_date
                .then(|| SystemTime::from(item.last_modified_date)),
            mode,
            held: Held::InOrder { index, problem },
        });
    }
    Ok(Archive {
        path: path.to_path_buf(),
        format: Format::SevenZip,
        entries,
        total: read.files.len() as u64,
        len,
    })
}

/// Why the coders of the block that holds file `index` can't be decoded.
fn coder_problem(read: &sevenz_rust2::Archive, index: usize) -> Option<String> {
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
            let method = EncoderMethod::by_id(id).map_or_else(
                || format!("method {id:02x?}"),
                |method| method.name().to_string(),
            );
            unsupported(&method)
        })
}

/// Lists a tar archive by reading it through, which for a compressed one
/// means decompressing all of it.
pub(super) fn tar(path: &Path, file: File, len: u64, packing: Packing) -> Result<Archive, String> {
    let at = |why: String| format!("{}: {why}", path.display());
    let damaged = |e: io::Error| at(format!("isn't a whole tar archive: {e}"));
    let mut tar = tar::Archive::new(unpacked(file, packing, len).map_err(damaged)?);
    let mut entries = Vec::new();
    let mut total = 0u64;
    for (index, item) in tar.entries().map_err(damaged)?.enumerate() {
        let item = item.map_err(damaged)?;
        if let Some(entry) = tar_entry(index, &item) {
            total += 1;
            if entries.len() < MAX_ENTRIES {
                entries.push(entry);
            }
        }
    }
    Ok(Archive {
        path: path.to_path_buf(),
        format: Format::Tar(packing),
        entries,
        total,
        len,
    })
}

/// The entry a tar member makes, or none for the headers that only
/// describe others.
fn tar_entry<R: Read>(index: usize, item: &tar::Entry<R>) -> Option<Entry> {
    let header = item.header();
    let kind = header.entry_type();
    if kind.is_pax_global_extensions() || kind.is_pax_local_extensions() {
        return None;
    }
    let mut name = String::from_utf8_lossy(&item.path_bytes()).into_owned();
    let target = item.link_name_bytes();
    let (kind, size, problem) = if kind.is_dir() {
        if !name.ends_with('/') {
            name.push('/');
        }
        (Kind::Dir, 0, None)
    } else if kind.is_symlink() {
        (
            Kind::Link,
            target.map_or(0, |target| target.len() as u64),
            None,
        )
    } else if kind.is_file() || kind.is_contiguous() {
        (Kind::File, item.size(), None)
    } else {
        let what = if kind.is_hard_link() {
            "a hard link"
        } else if kind.is_gnu_sparse() {
            "a sparse file"
        } else {
            "a device or a pipe"
        };
        (
            Kind::File,
            0,
            Some(format!("{what}, which Monodrive doesn't extract")),
        )
    };
    Some(Entry {
        name,
        kind,
        size,
        modified: header
            .mtime()
            .ok()
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
        mode: header.mode().ok(),
        held: Held::InOrder { index, problem },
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
        Packing::Zstd => {
            Box::new(ruzstd::decoding::StreamingDecoder::new(raw).map_err(io::Error::other)?)
        }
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

/// Writes the files and links of `runs`, which a 7z or tar `archive`
/// holds, in one pass through it, each into its folder below `root`, which
/// exist by now. The pass stops once the last is written.
pub(super) fn write_in_order<'a>(
    archive: &Archive,
    runs: &'a [Run<'a>],
    root: &'a OwnedFd,
    writer: &mut Writer,
) -> Result<(), String> {
    let mut wanted: HashMap<usize, (&[&str], &Put)> = HashMap::new();
    for run in runs {
        for put in &run.entries {
            if let Held::InOrder { index, .. } = put.entry.held {
                wanted.insert(index, (run.dirs, put));
            }
        }
    }
    let shown = archive.path.display();
    let file = File::open(&archive.path).map_err(|e| format!("{shown}: {e}"))?;
    let mut folders = Folders { root, open: None };
    let mut put = |dirs: &'a [&'a str], put: &Put, data: &mut dyn Read| -> Result<(), String> {
        let dir = folders.at(dirs, &put.entry.name)?;
        let name = CString::new(put.name).map_err(|e| e.to_string())?;
        writer.write(put.entry, data, None, dir, &name, put.at)
    };
    match archive.format {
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
        Format::Tar(packing) => {
            let damaged = |e: io::Error| format!("{shown} is damaged: {e}");
            let mut tar = tar::Archive::new(unpacked(file, packing, archive.len).map_err(damaged)?);
            for (index, item) in tar.entries().map_err(damaged)?.enumerate() {
                if wanted.is_empty() {
                    break;
                }
                let mut item = item.map_err(damaged)?;
                let Some((dirs, each)) = wanted.remove(&index) else {
                    continue;
                };
                if each.entry.kind == Kind::Link {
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
    root: &'a OwnedFd,
    open: Option<(&'a [&'a str], OwnedFd)>,
}

impl<'a> Folders<'a> {
    fn at(&mut self, dirs: &'a [&'a str], entry: &str) -> Result<BorrowedFd<'_>, String> {
        let open = match self.open.take() {
            Some((at, dir)) if at == dirs => (at, dir),
            _ => (dirs, descend(self.root, dirs, entry)?),
        };
        Ok(self.open.insert(open).1.as_fd())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        extract(&archive, "pkg", &out).unwrap();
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
        let zstd = ruzstd::encoding::compress_to_vec(
            &tar[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        for (name, bytes, packing) in [
            ("a.tar", tar.clone(), Packing::None),
            ("a.tar.gz", gzip, Packing::Gzip),
            ("a.tar.xz", xz, Packing::Xz),
            ("a.tar.zst", zstd, Packing::Zstd),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let archive = Archive::open(&path).unwrap();
            assert_eq!(archive.format, Format::Tar(packing), "{name}");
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
            assert_eq!(modified, UNIX_EPOCH + Duration::from_secs(1_000_000_000));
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
