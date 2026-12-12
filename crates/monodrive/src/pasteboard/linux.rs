use gpui::{App, ClipboardEntry, ClipboardItem, ExternalPaths, Global};
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

/// The clipboard Copy and Paste use. `run` sets the desktop's; without it,
/// as in benchmarks, they do nothing. One of its own, as in tests, keeps
/// what's copied in this process.
pub struct Pasteboard {
    desktop: Desktop,
    copied: Mutex<Vec<PathBuf>>,
}
impl Global for Pasteboard {}

/// Where files on the clipboard go between apps.
enum Desktop {
    /// Through wl-clipboard, as GPUI's Wayland clipboard carries only text
    /// and pictures.
    Wayland,
    /// Through GPUI's X11 clipboard.
    X11,
    /// Nowhere: only this process sees them.
    None,
}

impl Pasteboard {
    pub fn general() -> Self {
        let desktop = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Desktop::Wayland
        } else if std::env::var_os("DISPLAY").is_some() {
            Desktop::X11
        } else {
            Desktop::None
        };
        Self {
            desktop,
            copied: Mutex::default(),
        }
    }

    /// A clipboard of its own, which nothing else reads.
    #[cfg(test)]
    pub fn unique() -> Self {
        Self {
            desktop: Desktop::None,
            copied: Mutex::default(),
        }
    }

    /// Replaces what's on the clipboard with these files.
    pub fn write_files(&self, paths: &[PathBuf], cx: &App) {
        match self.desktop {
            Desktop::Wayland if !wl_copy(paths) => {
                cx.write_to_clipboard(ClipboardItem::new_string(uri_list(paths)));
            }
            Desktop::Wayland => {}
            Desktop::X11 => cx.write_to_clipboard(ClipboardItem::from(
                ClipboardEntry::ExternalPaths(ExternalPaths(paths.iter().cloned().collect())),
            )),
            Desktop::None => {
                *self.copied.lock().unwrap_or_else(PoisonError::into_inner) = paths.to_vec();
            }
        }
    }

    /// The files on the clipboard, whichever app put them there. Without
    /// wl-clipboard installed, the ones copied here, until anything else is.
    pub fn files(&self, cx: &App) -> Vec<PathBuf> {
        match self.desktop {
            Desktop::Wayland => wl_paste().unwrap_or_else(|| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .map(|text| paths_in(&text))
                    .unwrap_or_default()
            }),
            Desktop::X11 => cx
                .read_from_clipboard()
                .into_iter()
                .flat_map(|item| item.into_entries())
                .filter_map(|entry| match entry {
                    ClipboardEntry::ExternalPaths(paths) => Some(paths.0.into_vec()),
                    _ => None,
                })
                .flatten()
                .collect(),
            Desktop::None => self
                .copied
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}

/// Whether wl-copy could run.
fn wl_copy(paths: &[PathBuf]) -> bool {
    let copy = Command::new("wl-copy")
        .args(["--type", "text/uri-list"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = copy else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(uri_list(paths).as_bytes());
    }
    // wl-copy forks to serve the clipboard and its first process exits.
    std::thread::spawn(move || child.wait());
    true
}

/// The files wl-paste reads, or `None` when it can't run.
fn wl_paste() -> Option<Vec<PathBuf>> {
    let out = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text/uri-list"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return Some(Vec::new());
    }
    Some(paths_in(&String::from_utf8_lossy(&out.stdout)))
}

fn uri_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| format!("file://{}\r\n", encode(path)))
        .collect()
}

/// The paths a `text/uri-list` names.
fn paths_in(list: &str) -> Vec<PathBuf> {
    list.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(path_of)
        .collect()
}

/// The path a `file://` URI names.
fn path_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

fn encode(path: &std::path::Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(super) fn png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?;
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_list_reads_back_as_the_paths_written() {
        let path = PathBuf::from("/home/me/a b/ç%.txt");
        assert_eq!(path_of(&format!("file://{}", encode(&path))), Some(path));
        assert_eq!(path_of("https://example.com"), None);
    }
}
