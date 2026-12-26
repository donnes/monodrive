//! Pictures of files from the system's generator: Quick Look's on macOS,
//! which Finder also uses, and the freedesktop.org thumbnailers on Linux.
//! Pictures themselves decode through ImageIO on macOS and the `image`
//! crate on Linux.

#[cfg(all(unix, any(not(target_os = "linux"), feature = "rules")))]
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
mod decoded;
#[cfg(target_os = "macos")]
#[path = "thumbnails/macos.rs"]
mod platform;
#[cfg(all(target_os = "linux", feature = "rules"))]
#[path = "thumbnails/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "thumbnails/windows.rs"]
mod platform;
#[cfg(all(target_os = "linux", not(feature = "rules")))]
pub use decoded::picture;
#[cfg(target_os = "macos")]
pub(crate) use platform::{bitmap, upright};
#[cfg(any(not(target_os = "linux"), feature = "rules"))]
pub use platform::{generate, picture};

/// A share can stall without ever failing, and a stuck caller holds a thread.
#[cfg(all(unix, any(not(target_os = "linux"), feature = "rules")))]
const PATIENCE: Duration = Duration::from_secs(20);
/// How often a wait looks at `cancelled`.
#[cfg(all(unix, any(not(target_os = "linux"), feature = "rules")))]
const CHECK: Duration = Duration::from_millis(100);

/// BGRA, top row first, with the alpha already applied to the colors.
#[derive(Debug)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// A bitmap as JPEG, which keeps an agent's reply small.
pub fn jpeg(bitmap: &Bitmap) -> Result<Vec<u8>, String> {
    let rgb: Vec<u8> = bitmap
        .bytes
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[blue, green, red, _]| [red, green, blue])
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode(
            &rgb,
            bitmap.width,
            bitmap.height,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use std::path::Path;

    #[cfg(target_os = "macos")]
    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rotated_video_comes_back_the_right_way_up() {
        // Stored 64 by 36, flagged to play turned a quarter.
        let bitmap = generate(&fixture("rotated.mp4"), 128, &|| false).unwrap();
        assert!(bitmap.height > bitmap.width, "{bitmap:?}");
        assert_eq!(
            bitmap.bytes.len(),
            (bitmap.width * bitmap.height * 4) as usize
        );
        assert!(jpeg(&bitmap).unwrap().starts_with(&[0xff, 0xd8]));
    }

    #[test]
    fn a_big_picture_comes_at_any_size_asked_and_never_larger_than_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.png");
        image::RgbImage::new(3000, 2000).save(&path).unwrap();
        for (side, width, height) in [(1500, 1500, 1000), (2800, 2800, 1867), (8192, 3000, 2000)] {
            let bitmap = picture(&path, side).unwrap();
            assert_eq!((bitmap.width, bitmap.height), (width, height), "at {side}");
        }
    }
}
