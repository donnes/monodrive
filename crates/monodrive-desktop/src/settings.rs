//! settings.json shared with GPUI, plus sidebar art, agent icons, app icons and
//! background image rendering.

use crate::details::Picture;
use image::{ImageReader, RgbaImage, imageops};
use monodrive_core::support_dir;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Cursor},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct Settings(pub(crate) serde_json::Map<String, serde_json::Value>);

#[derive(Deserialize)]
pub(crate) enum PictureTask {
    SidebarArt {
        icon: String,
        light: bool,
        width: u32,
        height: u32,
    },
    BackgroundImage {
        path: PathBuf,
        effect: String,
        width: u32,
        height: u32,
        opacity: u32,
        empty: bool,
    },
    AgentIcon {
        icon: String,
        rgb: u32,
        size: u32,
    },
    AppIconPreview {
        icon: String,
        size: u32,
    },
}

pub(crate) fn run_picture(task: PictureTask) -> crate::service::Event {
    use crate::service::Event;
    match task {
        PictureTask::SidebarArt {
            icon,
            light,
            width,
            height,
        } => Event::Picture(render_sidebar_art(&icon, light, width, height)),
        PictureTask::BackgroundImage {
            path,
            effect,
            width,
            height,
            opacity,
            empty,
        } => Event::Picture(render_background(
            &path, &effect, width, height, opacity, empty,
        )),
        PictureTask::AgentIcon { icon, rgb, size } => {
            Event::Picture(render_agent_icon(&icon, rgb, size))
        }
        PictureTask::AppIconPreview { icon, size } => Event::Picture(render_app_icon(&icon, size)),
    }
}

impl Settings {
    pub(crate) fn get<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        self.0
            .get(name)
            .and_then(|value| T::deserialize(value).ok())
            .unwrap_or_default()
    }
}

pub(crate) const NO_SUPPORT: &str = "Couldn’t locate the Monodrive support folder.";

fn file(name: &str) -> Result<PathBuf, String> {
    Ok(support_dir().ok_or(NO_SUPPORT)?.join(name))
}

pub(crate) fn read(path: &Path) -> Result<Settings, String> {
    match fs::read(path) {
        Ok(json) => {
            serde_json::from_slice(&json).map_err(|err| format!("{}: {err}", path.display()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn load() -> Result<Settings, String> {
    read(&file("settings.json")?)
}

pub(crate) fn session() -> Option<String> {
    fs::read_to_string(file("blood-windows.json").ok()?).ok()
}

// --- SVG & Sidebar Art rendering ---

pub(crate) fn render_svg(svg: &[u8], width: u32, height: u32) -> Option<Picture> {
    let width = width.clamp(1, 2048);
    let height = height.clamp(1, 2048);
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg, &opt).ok()?;
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    let sx = width as f32 / size.width();
    let sy = height as f32 / size.height();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(sx, sy),
        &mut pixmap.as_mut(),
    );
    let mut rgba = pixmap.take();
    // tiny-skia outputs premultiplied RGBA; Blood uploads straight-alpha RGBA.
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
    Some(Picture {
        width,
        height,
        rgba,
    })
}

fn sidebar_svg(icon: &str, light: bool) -> Option<&'static [u8]> {
    Some(match (icon, light) {
        ("blood", false) => include_bytes!("../../../assets/sidebars/blood-dark.svg"),
        ("blood", true) => include_bytes!("../../../assets/sidebars/blood-light.svg"),
        ("nightly", false) => include_bytes!("../../../assets/sidebars/nightly-dark.svg"),
        ("nightly", true) => include_bytes!("../../../assets/sidebars/nightly-light.svg"),
        ("daylight", false) => include_bytes!("../../../assets/sidebars/daylight-dark.svg"),
        ("daylight", true) => include_bytes!("../../../assets/sidebars/daylight-light.svg"),
        ("aurora", false) => include_bytes!("../../../assets/sidebars/aurora-dark.svg"),
        ("aurora", true) => include_bytes!("../../../assets/sidebars/aurora-light.svg"),
        ("liftoff", false) => include_bytes!("../../../assets/sidebars/liftoff-dark.svg"),
        ("liftoff", true) => include_bytes!("../../../assets/sidebars/liftoff-light.svg"),
        _ => return None,
    })
}

fn agent_icon_svg(name: &str) -> Option<&'static str> {
    Some(match name {
        "agent-claude" => include_str!("../../monodrive/assets/icons/agent-claude.svg"),
        "agent-codex" => include_str!("../../monodrive/assets/icons/agent-codex.svg"),
        "agent-cursor" => include_str!("../../monodrive/assets/icons/agent-cursor.svg"),
        "agent-opencode" => include_str!("../../monodrive/assets/icons/agent-opencode.svg"),
        "agent-amp" => include_str!("../../monodrive/assets/icons/agent-amp.svg"),
        "agent-pi" => include_str!("../../monodrive/assets/icons/agent-pi.svg"),
        "agent-gemini" => include_str!("../../monodrive/assets/icons/agent-gemini.svg"),
        "agent-grok" => include_str!("../../monodrive/assets/icons/agent-grok.svg"),
        "agent-antigravity" => include_str!("../../monodrive/assets/icons/agent-antigravity.svg"),
        _ => return None,
    })
}

fn render_agent_icon(name: &str, rgb: u32, size: u32) -> Option<Picture> {
    let size = size.clamp(1, 256);
    let color = format!("#{:06x}", rgb & 0x00ff_ffff);
    let svg = agent_icon_svg(name)?.replace("currentColor", &color);
    render_svg(svg.as_bytes(), size, size)
}

pub(crate) fn render_sidebar_art(
    icon: &str,
    light: bool,
    width: u32,
    height: u32,
) -> Option<Picture> {
    let svg = sidebar_svg(icon, light)?;
    render_svg(svg, width, height)
}

pub(crate) fn app_icon_png(icon: &str) -> Option<&'static [u8]> {
    Some(match icon {
        "classic" => include_bytes!("../../../assets/app-icons/classic.png"),
        "blood" => include_bytes!("../../../assets/app-icons/blood.png"),
        "nightly" => include_bytes!("../../../assets/app-icons/nightly.png"),
        "daylight" => include_bytes!("../../../assets/app-icons/daylight.png"),
        "aurora" => include_bytes!("../../../assets/app-icons/aurora.png"),
        "liftoff" => include_bytes!("../../../assets/app-icons/liftoff.png"),
        _ => return None,
    })
}

pub(crate) fn render_app_icon(icon: &str, size: u32) -> Option<Picture> {
    let size = size.clamp(1, 512);
    let png = app_icon_png(icon)?;
    let decoded = image::load_from_memory(png).ok()?.into_rgba8();
    let resized = imageops::resize(&decoded, size, size, imageops::FilterType::Triangle);
    Some(Picture {
        width: resized.width(),
        height: resized.height(),
        rgba: resized.into_raw(),
    })
}

// --- Background image import, effects & faded rendering (ported from GPUI background.rs) ---

struct CachedBackground {
    path: PathBuf,
    effect: String,
    pixels: RgbaImage,
}

static BG_CACHE: LazyLock<Mutex<Option<CachedBackground>>> = LazyLock::new(|| Mutex::new(None));

fn read_image(path: &Path) -> Result<RgbaImage, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("Can't read the image: {e}"))?;
    if metadata.len() > 30 * 1024 * 1024 {
        return Err("Choose an image smaller than 30 MB.".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| "Choose a PNG, JPEG, GIF, WebP or BMP image.".to_owned())?;
    Ok(if image.width() > 2048 || image.height() > 2048 {
        image.thumbnail(2048, 2048)
    } else {
        image
    }
    .into_rgba8())
}

pub(crate) fn import_image(source: &Path, directory: &Path) -> Result<PathBuf, String> {
    let image = read_image(source)?;
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let mut hash = DefaultHasher::new();
    image.dimensions().hash(&mut hash);
    image.as_raw().hash(&mut hash);
    let path = directory.join(format!("background-{:016x}.png", hash.finish()));
    if !path.exists() {
        image
            .save(&path)
            .map_err(|e| format!("Can't save the image: {e}"))?;
    }
    Ok(path)
}

fn apply_effect(source: RgbaImage, effect: &str) -> RgbaImage {
    if !matches!(effect, "dither" | "ascii" | "halftone" | "scanlines") {
        return source;
    }
    const BAYER: [[f32; 4]; 4] = [
        [0., 8., 2., 10.],
        [12., 4., 14., 6.],
        [3., 11., 1., 9.],
        [15., 7., 13., 5.],
    ];
    const GLYPHS: [[u8; 7]; 10] = [
        [0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 4, 0],
        [0, 4, 0, 0, 4, 0, 0],
        [0, 0, 0, 14, 0, 0, 0],
        [0, 0, 14, 0, 14, 0, 0],
        [0, 4, 4, 31, 4, 4, 0],
        [0, 21, 14, 31, 14, 21, 0],
        [10, 10, 31, 10, 31, 10, 10],
        [17, 2, 4, 4, 8, 16, 17],
        [14, 17, 23, 21, 23, 16, 14],
    ];
    let (width, height) = source.dimensions();
    if width == 0 || height == 0 {
        return source;
    }
    let mut output = source.clone();
    let sample = |x: u32, y: u32| source.get_pixel(x.min(width - 1), y.min(height - 1));
    let luma = |p: &image::Rgba<u8>| {
        (p[0] as f32 * 0.2126 + p[1] as f32 * 0.7152 + p[2] as f32 * 0.0722).round()
    };
    for (x, y, pixel) in output.enumerate_pixels_mut() {
        match effect {
            "dither" => {
                let p = sample(x / 2 * 2 + 1, y / 2 * 2 + 1);
                let peak = p[0].max(p[1]).max(p[2]) as f32;
                let gain = if peak / 255.
                    > (BAYER[(y / 2 % 4) as usize][(x / 2 % 4) as usize] + 0.5) / 16.
                {
                    255. / peak.max(1.)
                } else {
                    0.08
                };
                for c in 0..3 {
                    pixel[c] = (p[c] as f32 * gain).round() as u8;
                }
                pixel[3] = p[3];
            }
            "ascii" => {
                let p = sample(x / 6 * 6 + 3, y / 8 * 8 + 4);
                let glyph = &GLYPHS[((luma(p) / 255.).sqrt() * 9.) as usize];
                let ink =
                    x % 6 < 5 && y % 8 < 7 && (glyph[(y % 8) as usize] & (1 << (4 - x % 6))) != 0;
                for c in 0..3 {
                    pixel[c] = (pixel[c] as f32 * 0.6 + if ink { p[c] as f32 * 0.4 } else { 0. })
                        .round() as u8;
                }
            }
            "halftone" => {
                let radius = 2. * (0.3 + 0.7 * (luma(sample(x / 4 * 4, y / 4 * 4)) / 255.).sqrt());
                let p = sample(x / 4 * 4 + 2, y / 4 * 4 + 2);
                let distance = (x as f32 % 4. - 1.5).hypot(y as f32 % 4. - 1.5);
                let coverage = (radius + 0.5 - distance).clamp(0., 1.) * p[3] as f32 / 255.;
                for c in 0..3 {
                    pixel[c] = (pixel[c] as f32 * 0.6 + p[c] as f32 * coverage * 0.4).round() as u8;
                }
            }
            "scanlines" if y % 3 == 0 => {
                for c in 0..3 {
                    pixel[c] = (pixel[c] as f32 * 0.52).round() as u8;
                }
            }
            _ => {}
        }
    }
    output
}

/// Monocode's vertical fade curve, matching GPUI `background::fade`.
fn fade(y: f32, empty: bool) -> f32 {
    let stops: &[(f32, f32)] = if empty {
        &[
            (0.19, 1.),
            (0.30, 0.79),
            (0.42, 0.50),
            (0.54, 0.20),
            (0.64, 0.05),
            (0.72, 0.),
        ]
    } else {
        &[
            (0.18, 1.),
            (0.32, 0.61),
            (0.47, 0.32),
            (0.62, 0.11),
            (0.72, 0.),
        ]
    };
    let mut above = (0., 1.);
    for &(at, shown) in stops {
        if y <= at {
            let t = (y - above.0) / (at - above.0);
            return above.1 + (shown - above.1) * t.clamp(0., 1.);
        }
        above = (at, shown);
    }
    0.
}

pub(crate) fn render_background(
    path: &Path,
    effect: &str,
    width: u32,
    height: u32,
    opacity: u32,
    empty: bool,
) -> Option<Picture> {
    if width == 0 || height == 0 || opacity == 0 {
        return None;
    }
    // Bound output resolution while keeping aspect ratio so resizing stays snappy.
    let (out_w, out_h) = if width > 1600 || height > 1600 {
        let scale = (1600.0 / width as f32).min(1600.0 / height as f32);
        (
            ((width as f32 * scale).round() as u32).max(1),
            ((height as f32 * scale).round() as u32).max(1),
        )
    } else {
        (width, height)
    };

    let source = {
        let mut cache = BG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let hit = cache
            .as_ref()
            .filter(|entry| entry.path == path && entry.effect == effect)
            .map(|entry| entry.pixels.clone());
        match hit {
            Some(pixels) => pixels,
            None => {
                let decoded = read_image(path).ok()?;
                let pixels = apply_effect(decoded, effect);
                *cache = Some(CachedBackground {
                    path: path.to_path_buf(),
                    effect: effect.to_string(),
                    pixels: pixels.clone(),
                });
                pixels
            }
        }
    };

    // Cover-crop `source` into `(out_w, out_h)`.
    let (sw, sh) = source.dimensions();
    if sw == 0 || sh == 0 {
        return None;
    }
    let scale = (out_w as f32 / sw as f32).max(out_h as f32 / sh as f32);
    let crop_w = ((out_w as f32 / scale).round() as u32).clamp(1, sw);
    let crop_h = ((out_h as f32 / scale).round() as u32).clamp(1, sh);
    let crop_x = (sw - crop_w) / 2;
    let crop_y = (sh - crop_h) / 2;
    let cropped = imageops::crop_imm(&source, crop_x, crop_y, crop_w, crop_h).to_image();
    let mut fitted = imageops::resize(&cropped, out_w, out_h, imageops::FilterType::Triangle);

    let strength = opacity.min(100) as f32 / 100.0;
    let inv_h = 1.0 / out_h as f32;
    for y in 0..out_h {
        let row_alpha = fade((y as f32 + 0.5) * inv_h, empty) * strength;
        for x in 0..out_w {
            let p = fitted.get_pixel_mut(x, y);
            p[3] = (p[3] as f32 * row_alpha).round().clamp(0.0, 255.0) as u8;
        }
    }

    Some(Picture {
        width: out_w,
        height: out_h,
        rgba: fitted.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_art_renders_all_five_svgs_in_dark_and_light() {
        for icon in ["blood", "nightly", "daylight", "aurora", "liftoff"] {
            for light in [false, true] {
                let pic = render_sidebar_art(icon, light, 200, 75).expect(icon);
                assert_eq!((pic.width, pic.height), (200, 75));
                assert_eq!(pic.rgba.len(), 200 * 75 * 4);
                assert!(pic.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
            }
        }
        assert!(render_sidebar_art("classic", false, 200, 75).is_none());
    }

    #[test]
    fn background_import_effects_and_vertical_fade() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("photo.png");
        let img = RgbaImage::from_fn(48, 32, |x, y| {
            image::Rgba([(x * 5) as u8, (y * 7) as u8, 120, 255])
        });
        img.save(&src).unwrap();

        let imported = import_image(&src, &dir.path().join("backgrounds")).unwrap();
        assert!(imported.exists());

        let base = render_background(&imported, "none", 40, 40, 50, true).unwrap();
        assert_eq!((base.width, base.height), (40, 40));
        // Top row has full opacity (50% of 255 ≈ 128); bottom row fades to 0.
        assert!((base.rgba[3] as i32 - 128).abs() <= 2);
        assert_eq!(base.rgba[(39 * 40) * 4 + 3], 0);

        for effect in ["dither", "ascii", "halftone", "scanlines"] {
            let styled = render_background(&imported, effect, 40, 40, 100, true).unwrap();
            assert_ne!(styled.rgba, base.rgba, "{effect}");
        }

        let bad = dir.path().join("bad.png");
        fs::write(&bad, b"not an image").unwrap();
        assert!(import_image(&bad, &dir.path().join("backgrounds")).is_err());
    }

    #[test]
    fn renders_all_agent_icons_as_straight_rgba() {
        for icon in [
            "agent-claude",
            "agent-codex",
            "agent-cursor",
            "agent-opencode",
            "agent-amp",
            "agent-pi",
            "agent-gemini",
            "agent-grok",
            "agent-antigravity",
        ] {
            let pic = render_agent_icon(icon, 0xffffff, 28).unwrap_or_else(|| panic!("{icon}"));
            assert_eq!((pic.width, pic.height), (28, 28));
            assert_eq!(pic.rgba.len(), 28 * 28 * 4);
            assert!(pic.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
        }
        assert!(render_agent_icon("unknown", 0xffffff, 28).is_none());
    }
}
