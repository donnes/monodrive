//! Pictures decoded by the `image` crate, on Linux and Windows.

use super::Bitmap;
use std::path::Path;

/// `path` decoded, `side` pixels on its longer edge at most, the right way
/// up, never enlarged. Blocks, so call it off the UI thread.
pub fn picture(path: &Path, side: u32) -> Result<Bitmap, String> {
    use image::ImageDecoder as _;
    let cannot =
        |e: image::ImageError| format!("{} can't be read as a picture: {e}", path.display());
    let mut decoder = image::ImageReader::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .into_decoder()
        .map_err(cannot)?;
    let orientation = decoder.orientation().map_err(cannot)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(cannot)?;
    image.apply_orientation(orientation);
    Ok(bgra(&image, side))
}

/// The picture shrunk to `side` on its longer edge, as premultiplied BGRA.
fn bgra(image: &image::DynamicImage, side: u32) -> Bitmap {
    let image = if image.width().max(image.height()) > side {
        image.thumbnail(side, side)
    } else {
        image.clone()
    };
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let bytes = rgba
        .into_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[red, green, blue, alpha]| {
            let times = |c: u8| ((u16::from(c) * u16::from(alpha) + 127) / 255) as u8;
            [times(blue), times(green), times(red), alpha]
        })
        .collect();
    Bitmap {
        width,
        height,
        bytes,
    }
}
