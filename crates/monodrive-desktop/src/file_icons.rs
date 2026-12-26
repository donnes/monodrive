//! System file icons rasterized off the UI thread as straight-alpha sRGB RGBA8:
//! Finder's from `NSWorkspace` on macOS, the desktop's icon theme on Linux.

use crate::details::Picture;
#[cfg(target_os = "macos")]
use serde::Deserialize;
use std::path::PathBuf;

#[cfg_attr(target_os = "macos", path = "file_icons/macos.rs")]
#[cfg_attr(target_os = "linux", path = "file_icons/linux.rs")]
mod platform;

/// Largest rasterized icon side in device pixels (160 pt at 3x is 480 px).
const MAX_ICON_EDGE: u32 = 1_024;

#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
pub(crate) enum Art {
    /// Every file with this lowercase extension; empty for none.
    Type { ext: String },
    /// This folder, link, or `.desktop` entry.
    Path { path: PathBuf },
    /// Any folder.
    Folder,
}

#[cfg(target_os = "macos")]
pub(crate) fn render(art: &Art, pixels: u32) -> Option<Picture> {
    let pixels = pixels.clamp(1, MAX_ICON_EDGE);
    platform::draw_art(art, pixels)
}

#[cfg(target_os = "linux")]
pub(crate) fn draw_files(paths: &[PathBuf], pixels: u32) -> Option<Picture> {
    let pixels = pixels.clamp(1, MAX_ICON_EDGE);
    paths
        .iter()
        .find_map(|file| platform::draw_file(file, pixels))
}

/// Converts premultiplied RGBA8 pixels in place into straight-alpha sRGB RGBA8
/// for Blood `ui.WindowHost.image`.
pub(super) fn unpremultiply_rgba(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let [r, g, b, a] = *pixel;
        *pixel = match a {
            0 => [0, 0, 0, 0],
            255 => [r, g, b, 255],
            a => {
                let alpha = u16::from(a);
                let straight = |c: u8| {
                    u8::try_from((u16::from(c) * 255 + alpha / 2) / alpha).unwrap_or(u8::MAX)
                };
                [straight(r), straight(g), straight(b), a]
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpremultiply_rgba_restores_straight_channels() {
        let mut rgba = vec![
            10, 20, 30, 255, 100, 50, 20, 128, 99, 88, 77, 0, 200, 10, 255, 64,
        ];
        unpremultiply_rgba(&mut rgba);
        assert_eq!(&rgba[0..4], &[10, 20, 30, 255]);
        assert_eq!(rgba[7], 128);
        for (got, want) in rgba[4..7].iter().zip([200u8, 100, 40]) {
            assert!(got.abs_diff(want) <= 1, "{:?}", &rgba[4..8]);
        }
        assert_eq!(&rgba[8..12], &[0, 0, 0, 0]);
        assert_eq!(&rgba[12..16], &[255, 40, 255, 64]);
    }
}
