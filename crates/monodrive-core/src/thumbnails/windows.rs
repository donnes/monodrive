//! Pictures decoded by the `image` crate. Windows' own thumbnails of other
//! files aren't read yet.

use super::Bitmap;
pub use super::decoded::picture;
use std::path::Path;

/// A picture of `path`, `side` pixels on its longer edge at most, when it's
/// a picture. Blocks, so call it off the UI thread.
pub fn generate(
    path: &Path,
    side: u32,
    _cancelled: &(impl Fn() -> bool + ?Sized),
) -> Result<Bitmap, String> {
    picture(path, side)
}
