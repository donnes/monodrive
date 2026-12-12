//! Files on the clipboard as the system's file manager puts them there, so
//! other apps paste what Monodrive copies, and the other way round. GPUI's
//! clipboard reads paths but can't write them. On macOS that's one file URL
//! an item on the pasteboard; on Linux a `text/uri-list` on the Wayland
//! clipboard, through wl-clipboard; on Windows a `CF_HDROP`, as Explorer
//! puts them there.

use gpui::{Image, ImageFormat};

#[cfg_attr(target_os = "macos", path = "pasteboard/macos.rs")]
#[cfg_attr(target_os = "linux", path = "pasteboard/linux.rs")]
#[cfg_attr(windows, path = "pasteboard/windows.rs")]
mod platform;
pub use platform::*;

#[cfg(not(target_os = "macos"))]
fn png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?;
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// A copied picture as a phone's gallery takes it, with its extension:
/// TIFF and BMP, which macOS's apps copy, become PNG.
pub fn shareable(image: Image) -> (&'static str, Vec<u8>) {
    match image.format {
        ImageFormat::Tiff | ImageFormat::Bmp => match png(&image.bytes) {
            Some(png) => ("png", png),
            None => (image.format.extension(), image.bytes),
        },
        format => (format.extension(), image.bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copied_tiff_goes_as_png() {
        let tiff = vec![
            73, 73, 42, 0, 8, 0, 0, 0, 9, 0, 0, 1, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 1, 3, 0, 1, 0,
            0, 0, 1, 0, 0, 0, 2, 1, 3, 0, 1, 0, 0, 0, 8, 0, 0, 0, 3, 1, 3, 0, 1, 0, 0, 0, 1, 0, 0,
            0, 6, 1, 3, 0, 1, 0, 0, 0, 2, 0, 0, 0, 17, 1, 4, 0, 1, 0, 0, 0, 122, 0, 0, 0, 21, 1, 3,
            0, 1, 0, 0, 0, 3, 0, 0, 0, 22, 1, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0, 23, 1, 4, 0, 1, 0, 0,
            0, 3, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0,
        ];
        let image = |format, bytes| Image {
            format,
            bytes,
            id: 0,
        };

        let (extension, bytes) = shareable(image(ImageFormat::Tiff, tiff));
        assert_eq!(extension, "png");
        assert!(bytes.starts_with(b"\x89PNG"));
        assert_eq!(
            shareable(image(ImageFormat::Jpeg, b"jpeg".to_vec())),
            ("jpg", b"jpeg".to_vec())
        );
    }
}
