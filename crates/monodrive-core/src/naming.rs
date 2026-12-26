//! Names read from what text-based files say. No model: every source here is
//! under 2 ms a file, and the fastest local model measured took over 600 ms.
//! A name goes through the same checks as
//! any rename, and nothing treats a file's text as an instruction. `read` is
//! what a file says; the name made of it is `suggest`'s, and Blood's own for
//! its desktop (`app/core_naming.blood`).

#[cfg(feature = "rules")]
mod suggest;

#[cfg(feature = "rules")]
pub use suggest::{Style, suggest};

use crate::cloud;
use crate::sizes::needs_consent;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

#[cfg_attr(target_os = "macos", path = "naming/macos.rs")]
#[cfg_attr(target_os = "linux", path = "naming/linux.rs")]
#[cfg_attr(windows, path = "naming/windows.rs")]
mod platform;

/// How much of a file is read, which is enough for a title or a first sentence.
const READ: u64 = 4096;
/// How to read what a file says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Source {
    /// Its first text.
    Text,
    /// Its title and its first page.
    Pdf,
}

/// What a file says that a name could be made of.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Said {
    pub title: Option<String>,
    pub text: Option<String>,
}

/// What the file at `path` says, or why it can't be read. Never downloads a
/// placeholder or opens what could show a privacy prompt. Without a `source`,
/// only whether it could be read.
pub fn read(path: &Path, source: Option<Source>) -> Result<Said, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Only files get suggestions.".into());
    }
    if needs_consent(path) {
        return Err("Needs Full Disk Access to read.".into());
    }
    cloud::refuse_placeholder(path)?;
    cloud::without_downloads(|| match source {
        None => Ok(Said::default()),
        Some(Source::Text) => Ok(Said {
            title: None,
            text: Some(start_of(path)?),
        }),
        Some(Source::Pdf) => {
            let (title, text) = platform::pdf_title_and_first_page(path)?;
            Ok(Said { title, text })
        }
    })
}

fn start_of(path: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(READ).read_to_end(&mut bytes))
        .map_err(|e| cloud::read_error(path, &e))?;
    if bytes.contains(&0) {
        return Err("It isn't text.".into());
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        // The read may have stopped inside a character.
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            if e.as_bytes().len() - valid > 3 {
                return Err("It isn't text.".into());
            }
            Ok(String::from_utf8_lossy(&e.as_bytes()[..valid]).into_owned())
        }
    }
}

/// Whether Spotlight's attribute marks `path` a screenshot. Reading an
/// attribute opens nothing and downloads nothing.
pub fn is_screenshot(path: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(crate::os_ext::OsStrExt::as_bytes(path.as_os_str()))
    else {
        return false;
    };
    crate::disk::xattr(&path, c"com.apple.metadata:kMDItemIsScreenCapture", 64)
        .is_some_and(|value| !value.is_empty())
}
