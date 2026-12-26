//! Picture and PDF decoding for thumbnails and previews. Preview decisions,
//! text reading, env redaction and formatting live in `app/details_data.blood`.

use monodrive_core::{
    cloud::Availability,
    preview::{self, Kind},
    sizes::{self, FolderSize},
    thumbnails::{self, Bitmap},
};
use serde::Serialize;
use std::path::Path;

/// Upper bound for fit preview and thumbnails; zoomed full-res requests can ask up to `FULL_EDGE`.
const MAX_EDGE: u32 = 2_048;
const FULL_EDGE: u32 = 4_096;
/// Matches Blood `ui.Window.upload_image` (`MAX_IMAGE_DIM`).
const MAX_TEXTURE_EDGE: u32 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct FolderSizeDto {
    pub(crate) bytes: u64,
    pub(crate) files: u64,
    pub(crate) folders: u64,
    pub(crate) unreadable: u64,
}

impl From<FolderSize> for FolderSizeDto {
    fn from(s: FolderSize) -> Self {
        Self {
            bytes: s.bytes,
            files: s.files,
            folders: s.folders,
            unreadable: s.unreadable,
        }
    }
}

/// Straight-alpha sRGB RGBA8 pixels for Blood `ui.Window.upload_image`.
/// Intentionally non-`Serialize`: image data must never enter JSON transport.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

fn is_pdf(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Decodes a grid thumbnail or preview image for `path`, sized to at most
/// `edge.min(FULL_EDGE)` pixels on its longer side, as straight-alpha sRGB RGBA8.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn image(path: &Path, edge: u32) -> Option<Picture> {
    if edge == 0 || sizes::needs_consent(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || !Availability::of(&meta).is_local() {
        return None;
    }
    let limit = if edge > MAX_EDGE { FULL_EDGE } else { MAX_EDGE };
    let edge = edge.min(limit);
    if is_pdf(path)
        && let Some(pic) = pdf_page(path, 1, edge)
    {
        return Some(pic);
    }
    let bitmap = match preview::classify(path) {
        Kind::Picture | Kind::Animated => {
            monodrive_core::cloud::without_downloads(|| thumbnails::picture(path, edge).ok())?
        }
        Kind::Video | Kind::System | Kind::Unplayable => {
            #[cfg(target_os = "macos")]
            {
                monodrive_core::cloud::without_downloads(|| {
                    thumbnails::generate(path, edge, &|| false).ok()
                })?
            }
            #[cfg(not(target_os = "macos"))]
            {
                thumbnails::picture(path, edge).ok()?
            }
        }
        Kind::Markdown
        | Kind::Html
        | Kind::Text
        | Kind::Env
        | Kind::Archive
        | Kind::Audio
        | Kind::NotDownloaded
        | Kind::NeedsAccess => return None,
    };
    from_bitmap(bitmap)
}

/// Linux direct picture attempt: returns `Ok(pic)` if decoded directly (or
/// skipped for non-pictured kinds), or `Err(clamped_edge)` if Blood should run
/// a freedesktop.org `.thumbnailer`.
#[cfg(target_os = "linux")]
pub(crate) fn try_window_picture(path: &Path, edge: u32) -> Result<Option<Picture>, u32> {
    if edge == 0 || sizes::needs_consent(path) {
        return Ok(None);
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() == 0 || !Availability::of(&meta).is_local() {
        return Ok(None);
    }
    let limit = if edge > MAX_EDGE { FULL_EDGE } else { MAX_EDGE };
    let edge = edge.min(limit);
    if is_pdf(path)
        && let Some(pic) = pdf_page(path, 1, edge)
    {
        return Ok(Some(pic));
    }
    match preview::classify(path) {
        Kind::Picture | Kind::Animated | Kind::Video | Kind::System | Kind::Unplayable => {
            if let Ok(bitmap) = thumbnails::picture(path, edge)
                && let Some(pic) = from_bitmap(bitmap)
            {
                return Ok(Some(pic));
            }
            Err(edge)
        }
        Kind::Markdown
        | Kind::Html
        | Kind::Text
        | Kind::Env
        | Kind::Archive
        | Kind::Audio
        | Kind::NotDownloaded
        | Kind::NeedsAccess => Ok(None),
    }
}

/// Number of pages in a PDF file.
pub(crate) fn pdf_page_count(path: &Path) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        use objc2::AnyThread;
        use objc2_foundation::{NSString, NSURL};
        use objc2_pdf_kit::PDFDocument;
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: a document only this call holds, read on one thread.
        let count = unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &url)?.pageCount() };
        (count > 0).then_some(count as u32)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let out = std::process::Command::new("pdfinfo")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Pages:") {
                return rest.trim().parse::<u32>().ok().filter(|&n| n > 0);
            }
        }
        None
    }
}

/// Renders 1-indexed `page` of a PDF file to RGBA8, bounded to `edge` px on its longer side.
pub(crate) fn pdf_page(path: &Path, page: u32, edge: u32) -> Option<Picture> {
    if page == 0 || edge == 0 || sizes::needs_consent(path) {
        return None;
    }
    let edge = edge.min(MAX_EDGE);
    #[cfg(target_os = "macos")]
    {
        use objc2::AnyThread;
        use objc2_foundation::{NSSize, NSString, NSURL};
        use objc2_pdf_kit::{PDFDisplayBox, PDFDocument};
        objc2::rc::autoreleasepool(|_| {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            // SAFETY: a document only this call holds, drawn on one thread.
            let tiff = unsafe {
                let document = PDFDocument::initWithURL(PDFDocument::alloc(), &url)?;
                let page = document.pageAtIndex(page as usize - 1)?;
                let side = f64::from(edge);
                page.thumbnailOfSize_forBox(NSSize::new(side, side), PDFDisplayBox::CropBox)
                    .TIFFRepresentation()?
            };
            let drawn = image::load_from_memory(&tiff.to_vec()).ok()?.into_rgba8();
            let (width, height) = drawn.dimensions();
            Some(Picture {
                width,
                height,
                rgba: drawn.into_raw(),
            })
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let out = std::process::Command::new("pdftoppm")
            .args([
                "-png",
                "-f",
                &page.to_string(),
                "-l",
                &page.to_string(),
                "-scale-to",
                &edge.to_string(),
                "-singlefile",
            ])
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() || out.stdout.is_empty() {
            return None;
        }
        let decoded =
            image::load_from_memory_with_format(&out.stdout, image::ImageFormat::Png).ok()?;
        let rgba = decoded.into_rgba8();
        let (width, height) = rgba.dimensions();
        Some(Picture {
            width,
            height,
            rgba: rgba.into_raw(),
        })
    }
}

/// Converts core's premultiplied BGRA8 bitmap into straight-alpha sRGB RGBA8.
pub(crate) fn from_bitmap(bitmap: Bitmap) -> Option<Picture> {
    if bitmap.width == 0
        || bitmap.height == 0
        || bitmap.width > MAX_TEXTURE_EDGE
        || bitmap.height > MAX_TEXTURE_EDGE
    {
        return None;
    }
    let expected = (bitmap.width as usize)
        .checked_mul(bitmap.height as usize)?
        .checked_mul(4)?;
    if bitmap.bytes.len() != expected {
        return None;
    }
    let mut rgba = bitmap.bytes;
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let [b, g, r, a] = *pixel;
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
    Some(Picture {
        width: bitmap.width,
        height: bitmap.height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut buffer = Vec::new();
        let mut encoder = png::Encoder::new(&mut buffer, width, height);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&rgba.repeat((width * height) as usize))
            .unwrap();
        writer.finish().unwrap();
        buffer
    }

    #[test]
    fn from_bitmap_converts_premultiplied_bgra_to_straight_rgba_and_rejects_invalid_buffers() {
        let bitmap = Bitmap {
            width: 4,
            height: 1,
            bytes: vec![
                30, 20, 10, 255, 20, 50, 100, 128, 99, 88, 77, 0, 255, 10, 200, 64,
            ],
        };
        let picture = from_bitmap(bitmap).unwrap();
        assert_eq!((picture.width, picture.height), (4, 1));
        assert_eq!(&picture.rgba[0..4], &[10, 20, 30, 255]);
        assert_eq!(picture.rgba[7], 128);
        assert!(
            from_bitmap(Bitmap {
                width: 0,
                height: 4,
                bytes: Vec::new(),
            })
            .is_none()
        );
        assert!(
            from_bitmap(Bitmap {
                width: MAX_TEXTURE_EDGE + 1,
                height: 1,
                bytes: vec![0; ((MAX_TEXTURE_EDGE + 1) * 4) as usize],
            })
            .is_none()
        );
    }

    #[test]
    fn image_decodes_straight_rgba_bounds_edges_and_skips_non_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let opaque = dir.path().join("wide.png");
        std::fs::write(&opaque, solid_png(40, 20, [10, 20, 30, 255])).unwrap();
        let shrunk = image(&opaque, 20).unwrap();
        assert_eq!((shrunk.width, shrunk.height), (20, 10));
        assert_eq!(&shrunk.rgba[..4], &[10, 20, 30, 255]);
        assert!(image(&opaque, 0).is_none());

        let env = dir.path().join(".env");
        std::fs::write(&env, "SECRET=do-not-render\n").unwrap();
        assert!(image(&env, 128).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pdf_page_draws_the_page_asked_for() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("two.pdf");
        std::fs::write(
            &path,
            "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
             2 0 obj<</Type/Pages/Count 2/Kids[3 0 R 4 0 R]>>endobj\n\
             3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 400]>>endobj\n\
             4 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 400 200]>>endobj\n\
             trailer<</Size 5/Root 1 0 R>>\n%%EOF\n",
        )
        .unwrap();
        let first = pdf_page(&path, 1, 100).unwrap();
        let second = pdf_page(&path, 2, 100).unwrap();
        assert!(first.height > first.width);
        assert!(second.width > second.height);
        assert!(pdf_page(&path, 3, 100).is_none());
    }
}
