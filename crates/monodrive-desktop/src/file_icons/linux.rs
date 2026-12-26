//! Rasterizes an icon file (SVG via resvg, raster via `image`) to straight-alpha
//! sRGB RGBA8. Icon theme selection, inheritance and lookup live in Blood
//! (`app/core_linux_icons.blood`).

use super::unpremultiply_rgba;
use crate::details::Picture;
use std::path::Path;

/// `file` drawn `pixels` square, centered, as straight-alpha sRGB RGBA8.
pub(super) fn draw_file(file: &Path, pixels: u32) -> Option<Picture> {
    let rgba = if file
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
    {
        let data = std::fs::read(file).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
        let size = tree.size();
        let scale = pixels as f32 / size.width().max(size.height());
        let dx = (pixels as f32 - size.width() * scale) / 2.;
        let dy = (pixels as f32 - size.height() * scale) / 2.;
        let transform = resvg::tiny_skia::Transform::from_row(scale, 0., 0., scale, dx, dy);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        let mut bytes = pixmap.take();
        unpremultiply_rgba(&mut bytes);
        bytes
    } else {
        let picture = image::open(file).ok()?;
        let shrunk = picture.resize(pixels, pixels, image::imageops::FilterType::Lanczos3);
        let mut buffer = image::RgbaImage::new(pixels, pixels);
        let x = i64::from((pixels - shrunk.width()) / 2);
        let y = i64::from((pixels - shrunk.height()) / 2);
        image::imageops::overlay(&mut buffer, &shrunk.into_rgba8(), x, y);
        buffer.into_raw()
    };
    Some(Picture {
        width: pixels,
        height: pixels,
        rgba,
    })
}
