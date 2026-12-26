//! Small edits as typed recipes, so the window and agents make the same file.
//! This only writes a prepared file under a hidden name beside where it's going.
//! `ops` then checks the original didn't change, and moves the file into place
//! as one operation that Undo reverses, so a long export never holds the owner.

#[cfg(all(target_os = "macos", feature = "rules"))]
mod marks;
#[cfg(target_os = "macos")]
pub mod native;
#[cfg(all(target_os = "macos", feature = "rules"))]
mod render;
#[cfg(all(target_os = "macos", feature = "rules"))]
mod video;

#[cfg(all(target_os = "macos", feature = "rules"))]
pub use marks::{Frame, Handle, render_mark};
#[cfg(all(target_os = "macos", feature = "rules"))]
use render::{canvas, draw_mark, encode, finished, text_frame, url};
#[cfg(all(target_os = "macos", feature = "rules"))]
pub use render::{flatten, render};
#[cfg(all(target_os = "macos", feature = "rules"))]
pub use video::{export, filmstrip, frame, frame_bitmap, framing, size as video_size};

#[cfg(feature = "rules")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "rules")]
use std::path::{Path, PathBuf};

#[cfg(feature = "rules")]
/// Red, an arrow's default, in 0 to 1 channels with alpha.
fn red() -> [f64; 4] {
    [0.9, 0.2, 0.15, 1.]
}

#[cfg(feature = "rules")]
fn yellow() -> [f64; 4] {
    [1., 0.85, 0.1, 0.4]
}

#[cfg(feature = "rules")]
fn line() -> f64 {
    6.
}

#[cfg(feature = "rules")]
/// In pixels of the picture as earlier steps left it, from its top left.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg(feature = "rules")]
/// One edit, applied to what the ones before it left.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Step {
    Crop {
        rect: Rect,
    },
    /// Clockwise.
    Rotate {
        quarter_turns: i32,
    },
    Flip {
        #[serde(default)]
        vertical: bool,
    },
    Pen {
        points: Vec<[f64; 2]>,
        #[serde(default = "red")]
        color: [f64; 4],
        #[serde(default = "line")]
        width: f64,
        /// Degrees clockwise about its center.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f64,
    },
    Highlighter {
        points: Vec<[f64; 2]>,
        #[serde(default = "yellow")]
        color: [f64; 4],
        #[serde(default = "highlight_width")]
        width: f64,
        /// Degrees clockwise about its center.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f64,
    },
    Arrow {
        from: [f64; 2],
        to: [f64; 2],
        #[serde(default = "red")]
        color: [f64; 4],
        #[serde(default = "line")]
        width: f64,
    },
    Rectangle {
        rect: Rect,
        #[serde(default = "red")]
        color: [f64; 4],
        #[serde(default = "line")]
        width: f64,
        /// Degrees clockwise about its center.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f64,
    },
    Ellipse {
        rect: Rect,
        #[serde(default = "red")]
        color: [f64; 4],
        #[serde(default = "line")]
        width: f64,
        /// Degrees clockwise about its center.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f64,
    },
    Text {
        at: [f64; 2],
        text: String,
        #[serde(default = "text_size")]
        size: f64,
        #[serde(default = "red")]
        color: [f64; 4],
        /// Where lines wrap, in pixels. Without it they wrap at the picture's
        /// right edge.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrap: Option<f64>,
        /// Degrees clockwise about its center.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f64,
    },
    /// Solid black, since a blur can be reversed. Saving then strips the
    /// metadata, as an embedded thumbnail can show what's hidden.
    Redact {
        rect: Rect,
        /// Degrees clockwise about its center.
        #[serde(default, skip_serializing_if = "is_zero")]
        rotation: f64,
    },
}

#[cfg(feature = "rules")]
fn is_zero(value: &f64) -> bool {
    *value == 0.
}

#[cfg(feature = "rules")]
fn highlight_width() -> f64 {
    24.
}

#[cfg(feature = "rules")]
fn text_size() -> f64 {
    36.
}

#[cfg(feature = "rules")]
/// The extension an edited picture gets: its own when macOS can write that, or
/// else PNG, as a one-frame GIF or a WebP can't be written back as itself.
pub fn picture_extension(source: &Path) -> String {
    match source.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if picture_type(ext).is_some() => ext.to_string(),
        _ => "png".to_string(),
    }
}

#[cfg(feature = "rules")]
/// What ImageIO calls a format it can write.
fn picture_type(extension: &str) -> Option<&'static str> {
    Some(match extension.to_lowercase().as_str() {
        "jpg" | "jpeg" => "public.jpeg",
        "heic" | "heif" => "public.heic",
        "tif" | "tiff" => "public.tiff",
        "bmp" => "com.microsoft.bmp",
        "png" => "public.png",
        _ => return None,
    })
}

#[cfg(feature = "rules")]
/// A hidden name in `folder` for a file on its way to `extension`.
pub fn prepared_path(folder: &Path, extension: &str) -> PathBuf {
    use std::hash::{BuildHasher, RandomState};
    let unique = RandomState::new().hash_one(std::process::id());
    folder.join(format!("{PREPARED_PREFIX}{unique:016x}.{extension}"))
}

#[cfg(feature = "rules")]
/// What a prepared file's name starts with. The owner moves only these.
pub const PREPARED_PREFIX: &str = ".monodrive-edit-";

#[cfg(feature = "rules")]
/// Removes a prepared file that won't be used.
#[expect(
    clippy::disallowed_methods,
    reason = "only ever a hidden file this module just wrote, never one of the user's"
)]
pub fn discard(prepared: &Path) {
    if prepared
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(PREPARED_PREFIX))
    {
        let _ = std::fs::remove_file(prepared);
    }
}

#[cfg(feature = "rules")]
/// One edit. Crop and rotate apply in order, in the video's picture as it plays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Clip {
    /// Seconds from the start.
    Trim {
        start: f64,
        end: f64,
    },
    Crop {
        rect: Rect,
    },
    /// Clockwise.
    Rotate {
        quarter_turns: i32,
    },
    Mute,
}

#[cfg(feature = "rules")]
pub type VideoRecipe = Vec<Clip>;

#[cfg(feature = "rules")]
/// The extension an edited video gets: its own when an export can write it.
pub fn video_extension(source: &Path) -> String {
    match source.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ["mov", "mp4", "m4v"].contains(&ext.to_lowercase().as_str()) => {
            ext.to_string()
        }
        _ => "mp4".to_string(),
    }
}

#[cfg(all(test, target_os = "macos", feature = "rules"))]
mod tests {
    use super::*;

    fn picture(dir: &Path, name: &str, width: u32, height: u32, rgb: [u8; 3]) -> PathBuf {
        let path = dir.join(name);
        image::RgbImage::from_pixel(width, height, image::Rgb(rgb))
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        path
    }

    fn pixels(path: &Path) -> image::RgbaImage {
        image::ImageReader::open(path)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
            .into_rgba8()
    }

    #[test]
    fn crop_rotate_and_flip_give_the_expected_shape_and_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let source = picture(dir.path(), "a.png", 40, 20, [0, 0, 255]);
        let out = dir.path().join("out.png");
        let size = flatten(
            &source,
            &[
                Step::Redact {
                    rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 10.,
                        height: 20.,
                    },
                    rotation: 0.,
                },
                Step::Rotate { quarter_turns: 1 },
            ],
            &out,
        )
        .unwrap();
        assert_eq!(size, (20, 40));
        // Black was on the left; a clockwise turn puts it on top.
        let drawn = pixels(&out);
        assert_eq!(drawn.dimensions(), (20, 40));
        assert_eq!(drawn.get_pixel(10, 2).0[..3], [0, 0, 0]);
        let bottom = drawn.get_pixel(10, 38).0;
        assert!(bottom[2] > 200 && bottom[0] < 40, "{bottom:?}");

        flatten(
            &source,
            &[Step::Crop {
                rect: Rect {
                    x: 5.,
                    y: 5.,
                    width: 10.,
                    height: 8.,
                },
            }],
            &out,
        )
        .unwrap();
        assert_eq!(pixels(&out).dimensions(), (10, 8));

        flatten(
            &source,
            &[
                Step::Redact {
                    rect: Rect {
                        x: 0.,
                        y: 0.,
                        width: 10.,
                        height: 20.,
                    },
                    rotation: 0.,
                },
                Step::Flip { vertical: false },
            ],
            &out,
        )
        .unwrap();
        assert_eq!(pixels(&out).get_pixel(38, 10).0[..3], [0, 0, 0]);
    }

    #[test]
    fn marks_land_where_the_recipe_says_from_the_top_left() {
        let dir = tempfile::tempdir().unwrap();
        let source = picture(dir.path(), "a.png", 100, 100, [255, 255, 255]);
        let out = dir.path().join("out.png");
        flatten(
            &source,
            &[
                Step::Pen {
                    points: vec![[10., 10.], [30., 10.]],
                    color: [1., 0., 0., 1.],
                    width: 4.,
                    rotation: 0.,
                },
                Step::Rectangle {
                    rect: Rect {
                        x: 50.,
                        y: 70.,
                        width: 40.,
                        height: 20.,
                    },
                    color: [0., 0., 1., 1.],
                    width: 2.,
                    rotation: 0.,
                },
                Step::Text {
                    at: [10., 40.],
                    text: "Hi".into(),
                    size: 20.,
                    color: [0., 0., 0., 1.],
                    wrap: None,
                    rotation: 0.,
                },
            ],
            &out,
        )
        .unwrap();
        let drawn = pixels(&out);
        let at = |x, y| drawn.get_pixel(x, y).0;
        assert!(
            at(20, 10)[0] > 200 && at(20, 10)[1] < 80,
            "{:?}",
            at(20, 10)
        );
        assert!(at(20, 90)[1] > 200, "the pen didn't land at the bottom");
        assert!(
            at(70, 70)[2] > 200 && at(70, 70)[0] < 80,
            "{:?}",
            at(70, 70)
        );
        let inked = (10..40).any(|x| (40..65).any(|y| at(x, y)[0] < 100));
        assert!(inked, "the text drew nothing near where it was asked");
    }

    /// A long note clicked near the right edge stays on the picture, and one
    /// clicked in the last sliver doesn't become a column of letters.
    #[test]
    fn long_text_wraps_inside_the_picture() {
        let dir = tempfile::tempdir().unwrap();
        let source = picture(dir.path(), "white.png", 400, 200, [255, 255, 255]);
        let note = "Sidebar icons need a hover state and a pressed state";
        let draw = |x: f64, name: &str| {
            let out = dir.path().join(name);
            flatten(
                &source,
                &[Step::Text {
                    at: [x, 10.],
                    text: note.into(),
                    size: 20.,
                    color: [0., 0., 0., 1.],
                    wrap: None,
                    rotation: 0.,
                }],
                &out,
            )
            .unwrap();
            pixels(&out)
        };
        let inked =
            |image: &image::RgbaImage, xs: std::ops::Range<u32>, ys: std::ops::Range<u32>| {
                xs.clone()
                    .any(|x| ys.clone().any(|y| image.get_pixel(x, y).0[0] < 128))
            };
        let wrapped = draw(200., "wrapped.png");
        assert!(inked(&wrapped, 200..400, 10..35), "the first line");
        assert!(inked(&wrapped, 200..400, 35..60), "the second line");
        assert!(
            !inked(&wrapped, 0..195, 0..200),
            "nothing left of the click"
        );
        let sliver = draw(390., "sliver.png");
        assert!(inked(&sliver, 300..390, 10..35), "it moved left to fit");
    }

    /// A JPEG whose EXIF description says `SECRET-PLACE`.
    fn jpeg_with_exif(path: &Path) {
        let mut body = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(30, 30, image::Rgb([10, 200, 10]))
            .write_to(&mut body, image::ImageFormat::Jpeg)
            .unwrap();
        let body = body.into_inner();
        // A big-endian TIFF with one entry: ImageDescription, 13 ASCII bytes,
        // stored right after the directory.
        let mut tiff: Vec<u8> =
            b"MM\0\x2a\0\0\0\x08\0\x01\x01\x0e\0\x02\0\0\0\x0d\0\0\0\x1a\0\0\0\0".to_vec();
        tiff.extend_from_slice(b"SECRET-PLACE\0");
        let mut segment = b"Exif\0\0".to_vec();
        segment.extend_from_slice(&tiff);
        let mut out = body[..2].to_vec();
        out.extend_from_slice(&[0xff, 0xe1]);
        out.extend_from_slice(&((segment.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&segment);
        out.extend_from_slice(&body[2..]);
        std::fs::write(path, out).unwrap();
    }

    fn says_secret(path: &Path) -> bool {
        let bytes = std::fs::read(path).unwrap();
        bytes.windows(12).any(|window| window == b"SECRET-PLACE")
    }

    #[test]
    fn metadata_stays_unless_a_redact_means_it_could_leak() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.jpg");
        jpeg_with_exif(&source);
        assert!(says_secret(&source));
        let kept = dir.path().join("kept.jpg");
        flatten(&source, &[Step::Flip { vertical: false }], &kept).unwrap();
        assert!(says_secret(&kept), "an ordinary edit keeps metadata");

        let rect = Rect {
            x: 0.,
            y: 0.,
            width: 30.,
            height: 30.,
        };
        let redacted = dir.path().join("redacted.jpg");
        flatten(&source, &[Step::Redact { rect, rotation: 0. }], &redacted).unwrap();
        assert!(!says_secret(&redacted));
        let drawn = pixels(&redacted);
        assert!(
            drawn
                .pixels()
                .all(|pixel| pixel.0[..3].iter().all(|c| *c < 16))
        );
    }

    /// A phone photo is often stored on its side with an EXIF tag saying to
    /// turn it. The saved pixels are upright, so the tag can't come along, or
    /// every viewer would turn them again.
    #[test]
    fn a_turned_photo_saves_upright_without_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("turned.jpg");
        image::RgbImage::new(64, 36).save(&source).unwrap();
        // EXIF orientation 6: shown a quarter turn clockwise, 36 by 64.
        let mut exif = vec![0xff, 0xe1, 0, 34];
        exif.extend_from_slice(
            b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0",
        );
        let mut bytes = std::fs::read(&source).unwrap();
        bytes.splice(2..2, exif);
        std::fs::write(&source, bytes).unwrap();
        let shown = |path: &Path| {
            let bitmap = crate::thumbnails::picture(path, 128).unwrap();
            (bitmap.width, bitmap.height)
        };
        assert_eq!(shown(&source), (36, 64));
        let turned = dir.path().join("saved.jpg");
        flatten(&source, &[Step::Rotate { quarter_turns: 1 }], &turned).unwrap();
        assert_eq!(shown(&turned), (64, 36), "one more quarter, and no more");
    }

    #[test]
    fn a_recipe_reads_from_json_with_defaults() {
        let steps: Vec<Step> = serde_json::from_str(
            r#"[{"type":"rotate","quarter_turns":1},{"type":"arrow","from":[0,0],"to":[1,1]}]"#,
        )
        .unwrap();
        assert_eq!(steps[0], Step::Rotate { quarter_turns: 1 });
        assert!(matches!(&steps[1], Step::Arrow { width, .. } if *width == 6.));
        // Recipes saved before marks could turn or wrap still read.
        let steps: Vec<Step> = serde_json::from_str(
            r#"[{"type":"text","at":[1,2],"text":"Hi"},
                {"type":"redact","rect":{"x":0,"y":0,"width":1,"height":1}}]"#,
        )
        .unwrap();
        assert!(matches!(
            steps[0],
            Step::Text {
                wrap: None,
                rotation: 0.,
                ..
            }
        ));
        assert!(matches!(steps[1], Step::Redact { rotation: 0., .. }));
    }

    #[test]
    fn a_picture_keeps_a_format_macos_can_write_and_never_lies_about_one() {
        assert_eq!(picture_extension(Path::new("a.JPG")), "JPG");
        assert_eq!(picture_extension(Path::new("a.heic")), "heic");
        assert_eq!(picture_extension(Path::new("a.webp")), "png");
        assert_eq!(picture_extension(Path::new("a.gif")), "png");
        let dir = tempfile::tempdir().unwrap();
        let source = picture(dir.path(), "a.png", 4, 4, [0, 0, 0]);
        assert!(flatten(&source, &[], &dir.path().join("out.webp")).is_err());
    }

    #[test]
    fn only_a_prepared_file_can_be_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let mine = prepared_path(dir.path(), "png");
        std::fs::write(&mine, "x").unwrap();
        let theirs = dir.path().join("photo.png");
        std::fs::write(&theirs, "x").unwrap();
        discard(&mine);
        discard(&theirs);
        assert!(!mine.exists());
        assert!(theirs.exists());
    }
}
