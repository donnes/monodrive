//! Windows has no PDF reader to ask for a title or text.

use std::path::Path;

pub(super) fn pdf_title_and_first_page(
    _path: &Path,
) -> Result<(Option<String>, Option<String>), String> {
    Err("It can't be read as a PDF on Windows yet.".into())
}
