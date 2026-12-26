//! What Compress puts in an archive, for GPUI's app: the entries under the
//! items, and a ZIP's headers. Blood's app has its own in
//! `app/core_zip.blood`.

use super::listing::{CENTRAL, END, END64, LOCATOR, TIMESTAMP, ZIP64};
use super::pack::{Body, Item};
use super::write::LOCAL;
use super::zip::{self, Part, Source};
use crate::os_ext::MetadataExt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// From this size a file's local header holds ZIP64 sizes. Deflate can grow
/// incompressible data by a few bytes per 16 KiB, so this leaves room for
/// that under 4 GiB.
const LARGE: u64 = 0xFF00_0000;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;

/// Formats that are compressed already, so deflating them spends time for
/// nothing.
const COMPRESSED: &[&str] = &[
    "7z", "aac", "apk", "avi", "avif", "br", "bz2", "dmg", "docx", "epub", "flac", "gif", "gz",
    "heic", "heif", "ipa", "jar", "jpeg", "jpg", "key", "m4a", "m4v", "mkv", "mov", "mp3", "mp4",
    "numbers", "odp", "ods", "odt", "ogg", "opus", "pages", "png", "pptx", "rar", "tgz", "webm",
    "webp", "woff", "woff2", "xlsx", "xz", "zip", "zst",
];

fn compressed_already(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            COMPRESSED
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// What an entry's headers say.
struct Written<'a> {
    name: &'a str,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
    mode: u32,
    mtime: i64,
    large: bool,
}

/// Writes `items` into a new ZIP archive at `to`.
pub(super) fn zip(
    items: &[Item],
    to: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> Result<(), String> {
    let mut entries: Vec<Written> = items
        .iter()
        .map(|item| {
            let (size, compressed, crc) = match &item.body {
                Body::Dir => (0, 0, 0),
                Body::Link { target } => {
                    let len = target.len() as u64;
                    (len, len, crc32fast::hash(target.as_bytes()))
                }
                Body::File { len, .. } => (*len, 0, 0),
            };
            Written {
                name: &item.name,
                method: STORED,
                crc,
                compressed,
                size,
                offset: 0,
                mode: item.mode,
                mtime: item.mtime,
                large: size >= LARGE,
            }
        })
        .collect();
    let target = |item: &Item| match &item.body {
        Body::Link { target } => target.clone(),
        _ => String::new(),
    };
    let parts: Vec<Part> = items
        .iter()
        .zip(&entries)
        .map(|(item, entry)| Part {
            gap: (local(entry).len() + target(item).len()) as u64,
            file: match item.body {
                Body::File { len, deflate } => Some(Source {
                    path: item.path.clone(),
                    len,
                    deflate,
                }),
                _ => None,
            },
        })
        .collect();
    let mut packed = zip::pack(&parts, to, cancel, done)?.into_iter();
    let (mut at, mut places, mut bytes) = (0, Vec::new(), Vec::new());
    for ((item, entry), part) in items.iter().zip(&mut entries).zip(&parts) {
        entry.offset = at;
        at += part.gap;
        if part.file.is_some()
            && let Some(packed) = packed.next()
        {
            if !entry.large && packed.size > u64::from(u32::MAX) {
                return Err(format!(
                    "{}: grew past 4 GiB while it was compressed.",
                    item.path.display()
                ));
            }
            entry.crc = packed.crc;
            entry.compressed = packed.size;
            entry.method = if packed.deflated { DEFLATED } else { STORED };
            at += packed.size;
        }
        bytes.extend(local(entry));
        bytes.extend(target(item).into_bytes());
        places.push((entry.offset, part.gap as usize));
    }
    let end = central(&entries, at);
    places.push((at, end.len()));
    bytes.extend(end);
    zip::write_at(to, &places, &bytes)
}

/// Every entry under `items`, each folder before what it holds, in name
/// order.
pub(super) fn walk(items: &[PathBuf], cancel: &AtomicBool) -> Result<Vec<Item>, String> {
    let mut walked = Vec::new();
    for item in items {
        let name = item
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("{}: can't be named in an archive.", item.display()))?;
        let mut pending = vec![(item.clone(), name.to_string())];
        while let Some((path, name)) = pending.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
            let meta = std::fs::symlink_metadata(&path).map_err(|e| fail(&e))?;
            let kind = meta.file_type();
            let body = if kind.is_dir() {
                let mut inside = std::fs::read_dir(&path)
                    .and_then(|items| {
                        items
                            .map(|item| item.map(|item| item.file_name()))
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .map_err(|e| fail(&e))?;
                // Popped in name order, each folder before what it holds.
                inside.sort_unstable_by(|a, b| b.cmp(a));
                for child in inside {
                    let label = child
                        .to_str()
                        .ok_or_else(|| fail(&"a name inside can't be stored"))?;
                    pending.push((path.join(&child), format!("{name}/{label}")));
                }
                Body::Dir
            } else if kind.is_symlink() {
                let target = std::fs::read_link(&path).map_err(|e| fail(&e))?;
                let target = target
                    .to_str()
                    .ok_or_else(|| fail(&"its target can't be stored"))?;
                Body::Link {
                    target: target.into(),
                }
            } else if kind.is_file() {
                Body::File {
                    len: meta.len(),
                    deflate: !compressed_already(&path),
                }
            } else {
                continue;
            };
            let name = match body {
                Body::Dir => format!("{name}/"),
                _ => name,
            };
            if name.len() > usize::from(u16::MAX) {
                return Err(fail(&"its name is too long for a ZIP archive"));
            }
            walked.push(Item {
                name,
                path,
                mode: meta.mode() & 0o170_777,
                mtime: meta.mtime(),
                body,
            });
        }
    }
    Ok(walked)
}

/// The header before an entry's data.
fn local(entry: &Written) -> Vec<u8> {
    let (time, date) = to_dos(entry.mtime);
    let mut extra = timestamp(entry.mtime);
    let (compressed, size) = if entry.large {
        extra.extend(field(ZIP64, &[entry.size, entry.compressed]));
        (u32::MAX, u32::MAX)
    } else {
        (entry.compressed as u32, entry.size as u32)
    };
    let mut header = Vec::with_capacity(30 + entry.name.len() + extra.len());
    header.extend_from_slice(LOCAL);
    header.extend(u16::to_le_bytes(needs(entry.large)));
    header.extend(u16::to_le_bytes(flags(entry.name)));
    header.extend(u16::to_le_bytes(entry.method));
    header.extend(u16::to_le_bytes(time));
    header.extend(u16::to_le_bytes(date));
    header.extend(u32::to_le_bytes(entry.crc));
    header.extend(u32::to_le_bytes(compressed));
    header.extend(u32::to_le_bytes(size));
    header.extend(u16::to_le_bytes(entry.name.len() as u16));
    header.extend(u16::to_le_bytes(extra.len() as u16));
    header.extend_from_slice(entry.name.as_bytes());
    header.extend(extra);
    header
}

/// The directory after the last entry, which starts at `start`.
fn central(entries: &[Written], start: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        let (time, date) = to_dos(entry.mtime);
        let mut extra = timestamp(entry.mtime);
        let mut wide = Vec::new();
        let mut narrow = |value: u64, wide_too: bool| {
            if wide_too || value >= u64::from(u32::MAX) {
                wide.push(value);
                u32::MAX
            } else {
                value as u32
            }
        };
        let size = narrow(entry.size, entry.large);
        let compressed = narrow(entry.compressed, entry.large);
        let offset = narrow(entry.offset, false);
        if !wide.is_empty() {
            extra.extend(field(ZIP64, &wide));
        }
        let external = entry.mode << 16 | u32::from(entry.name.ends_with('/')) << 4;
        let mut header = Vec::with_capacity(46 + entry.name.len() + extra.len());
        header.extend_from_slice(CENTRAL);
        // Made on Unix, so readers take the mode from the top half.
        header.extend(u16::to_le_bytes(3 << 8 | needs(true)));
        header.extend(u16::to_le_bytes(needs(!wide.is_empty())));
        header.extend(u16::to_le_bytes(flags(entry.name)));
        header.extend(u16::to_le_bytes(entry.method));
        header.extend(u16::to_le_bytes(time));
        header.extend(u16::to_le_bytes(date));
        header.extend(u32::to_le_bytes(entry.crc));
        header.extend(u32::to_le_bytes(compressed));
        header.extend(u32::to_le_bytes(size));
        header.extend(u16::to_le_bytes(entry.name.len() as u16));
        header.extend(u16::to_le_bytes(extra.len() as u16));
        // Comment length, disk, internal attributes.
        header.extend([0; 6]);
        header.extend(u32::to_le_bytes(external));
        header.extend(u32::to_le_bytes(offset));
        header.extend_from_slice(entry.name.as_bytes());
        header.extend(extra);
        out.extend(header);
    }
    let (count, size) = (entries.len() as u64, out.len() as u64);
    let wide = count >= 0xFFFF || size >= u64::from(u32::MAX) || start >= u64::from(u32::MAX);
    if wide {
        let record = start + size;
        let mut end = END64.to_vec();
        end.extend(44u64.to_le_bytes());
        end.extend(u16::to_le_bytes(3 << 8 | needs(true)));
        end.extend(u16::to_le_bytes(needs(true)));
        end.extend([0; 8]);
        for value in [count, count, size, start] {
            end.extend(value.to_le_bytes());
        }
        end.extend_from_slice(LOCATOR);
        end.extend(0u32.to_le_bytes());
        end.extend(record.to_le_bytes());
        end.extend(1u32.to_le_bytes());
        out.extend(end);
    }
    let clamp = |value: u64, max: u64| if wide { max } else { value };
    let mut end = END.to_vec();
    end.extend([0; 4]);
    let entries = clamp(count, 0xFFFF) as u16;
    end.extend(entries.to_le_bytes());
    end.extend(entries.to_le_bytes());
    end.extend((clamp(size, u64::from(u32::MAX)) as u32).to_le_bytes());
    end.extend((clamp(start, u64::from(u32::MAX)) as u32).to_le_bytes());
    end.extend([0; 2]);
    out.extend(end);
    out
}

/// The ZIP version a reader needs: 4.5 for ZIP64, 2.0 for deflate and
/// folders.
fn needs(zip64: bool) -> u16 {
    if zip64 { 45 } else { 20 }
}

/// Marks a name that isn't ASCII as UTF-8, which every name here is.
fn flags(name: &str) -> u16 {
    if name.is_ascii() { 0 } else { 1 << 11 }
}

/// An extra field with `values` as 8-byte numbers.
fn field(id: u16, values: &[u64]) -> Vec<u8> {
    let mut bytes = id.to_le_bytes().to_vec();
    bytes.extend(((values.len() * 8) as u16).to_le_bytes());
    for value in values {
        bytes.extend(value.to_le_bytes());
    }
    bytes
}

/// The modification time to the second, where it fits.
fn timestamp(mtime: i64) -> Vec<u8> {
    match i32::try_from(mtime) {
        Ok(seconds) => {
            let mut bytes = TIMESTAMP.to_le_bytes().to_vec();
            bytes.extend(5u16.to_le_bytes());
            bytes.push(1);
            bytes.extend(seconds.to_le_bytes());
            bytes
        }
        Err(_) => Vec::new(),
    }
}

/// `seconds` as a DOS time and date in local time, which ZIP keeps; 1980
/// for what it can't hold.
fn to_dos(seconds: i64) -> (u16, u16) {
    use chrono::{Datelike, Local, Timelike};
    let Some(t) = chrono::DateTime::from_timestamp(seconds, 0)
        .map(|t| t.with_timezone(&Local))
        .filter(|t| (1980..=2107).contains(&t.year()))
    else {
        return (0, 1 << 5 | 1);
    };
    let time = (t.hour() << 11) | (t.minute() << 5) | (t.second().min(59) / 2);
    let date = ((t.year() as u32 - 1980) << 9) | (t.month() << 5) | t.day();
    (time as u16, date as u16)
}
