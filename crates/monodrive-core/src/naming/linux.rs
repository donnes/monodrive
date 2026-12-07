//! A PDF's title and first page, through Poppler's `pdfinfo` and
//! `pdftotext`, which most Linux desktops have.

use std::path::Path;
use std::process::{Command, Stdio};

pub(super) fn pdf_title_and_first_page(
    path: &Path,
) -> Result<(Option<String>, Option<String>), String> {
    let run = |command: &mut Command| -> Result<String, String> {
        let out = command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| {
                "It can't be read as a PDF: Poppler's tools aren't installed.".to_string()
            })?;
        if !out.status.success() {
            return Err("It can't be read as a PDF.".into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let info = run(Command::new("pdfinfo").arg("--").arg(path))?;
    let title = info
        .lines()
        .find_map(|line| line.strip_prefix("Title:"))
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty());
    let text = run(Command::new("pdftotext")
        .args(["-f", "1", "-l", "1", "-enc", "UTF-8"])
        .arg(path)
        .arg("-"))
    .ok()
    .filter(|text| !text.trim().is_empty());
    Ok((title, text))
}
