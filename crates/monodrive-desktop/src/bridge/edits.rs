//! Small pixel, codec, and process asks for Blood's picture and video editing.
//! Validation, geometry, mark layout, ffmpeg/AVFoundation planning, naming, and
//! error wording live in Blood.

use super::{Answer, Run, json, lock};
use image::{ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

const PREPARED_PREFIX: &str = ".monodrive-edit-";

enum Canvas {
    Rgba(RgbaImage),
    #[cfg(target_os = "macos")]
    Cg(monodrive_core::edits::native::CgCanvas),
}

impl Canvas {
    fn into_rgba(self) -> Result<RgbaImage, String> {
        match self {
            Self::Rgba(img) => Ok(img),
            #[cfg(target_os = "macos")]
            Self::Cg(cg) => {
                let bmp = cg.bitmap()?;
                let pic = crate::details::from_bitmap(bmp).ok_or("Couldn't draw the picture.")?;
                RgbaImage::from_raw(pic.width, pic.height, pic.rgba)
                    .ok_or_else(|| "Couldn't draw the picture.".into())
            }
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    next: AtomicU64,
    canvases: Mutex<HashMap<u64, Canvas>>,
}

impl State {
    fn insert(&self, canvas: Canvas) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        lock(&self.canvases).insert(id, canvas);
        id
    }
}

#[derive(Clone, Copy, Deserialize)]
pub(super) struct Pt2 {
    x: f64,
    y: f64,
}

#[derive(Clone, Copy, Deserialize)]
pub(super) struct Seg4 {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

#[derive(Clone, Copy, Deserialize)]
pub(super) struct Rect4 {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Clone, Copy, Deserialize)]
pub(super) struct Rgba8 {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl Rgba8 {
    fn arr(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

#[derive(Deserialize)]
pub(super) enum Ask {
    ImageDimensions {
        path: PathBuf,
    },
    Token,
    DiscardPrepared {
        path: PathBuf,
    },
    RunProcess {
        program: String,
        args: Vec<String>,
    },
    RunProcessStdout {
        program: String,
        args: Vec<String>,
    },
    DecodeImage {
        path: PathBuf,
    },
    DecodePng,
    ApplyRaster {
        canvas: u64,
        ops: Vec<RasterOp>,
    },
    EncodeImage {
        canvas: u64,
        path: PathBuf,
        format: String,
        strip_metadata: bool,
    },
    ReadCanvas {
        canvas: u64,
        max_edge: u32,
    },
    StitchCanvases {
        canvases: Vec<u64>,
        height: u32,
    },
    DropCanvases {
        ids: Vec<u64>,
    },
    #[cfg(target_os = "macos")]
    CgMeasureText {
        text: String,
        size: f64,
        max_width: f64,
    },
    #[cfg(target_os = "macos")]
    CgApply {
        canvas: u64,
        ops: Vec<monodrive_core::edits::native::CgDraw>,
    },
    #[cfg(target_os = "macos")]
    AvProbe {
        path: PathBuf,
    },
    #[cfg(target_os = "macos")]
    AvExport {
        source: PathBuf,
        into: PathBuf,
        mov: bool,
        passthrough: bool,
        trim: Option<(f64, f64)>,
        muted: bool,
        transform: Option<monodrive_core::edits::native::Affine6>,
        render_w: f64,
        render_h: f64,
        frame_value: i64,
        frame_timescale: i32,
    },
    #[cfg(target_os = "macos")]
    AvFrameToFile {
        source: PathBuf,
        seconds: f64,
        into: PathBuf,
        uti: String,
    },
    #[cfg(target_os = "macos")]
    AvFrameCanvas {
        source: PathBuf,
        seconds: f64,
    },
    #[cfg(target_os = "macos")]
    AvFilmstrip {
        source: PathBuf,
        times: Vec<f64>,
        height: f64,
        tolerance: f64,
    },
}

#[derive(Deserialize)]
pub(super) enum RasterOp {
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Rotate {
        turns: u8,
    },
    Flip {
        vertical: bool,
    },
    Segments {
        segments: Vec<Seg4>,
        width: f64,
        color: Rgba8,
    },
    PolylineMask {
        points: Vec<Pt2>,
        width: f64,
        color: Rgba8,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    },
    FillRotatedRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        cx: f64,
        cy: f64,
        rotation: f64,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: Rgba8,
    },
    FillRects {
        rects: Vec<Rect4>,
        color: Rgba8,
    },
}

#[derive(Serialize)]
struct CanvasInfo {
    id: u64,
    width: u32,
    height: u32,
}

#[derive(Serialize)]
struct ProcessResult {
    found: bool,
    ok: bool,
    stderr: String,
}

#[cfg(target_os = "macos")]
#[derive(Serialize)]
struct TextMeasure {
    single: f64,
    width: f64,
    height: f64,
}

/// Picture or video dimensions for `details.rs`.
pub(crate) fn dimensions(path: &Path) -> Option<(u32, u32)> {
    if let Ok((w, h)) = image::image_dimensions(path)
        && w > 0
        && h > 0
    {
        return Some((w, h));
    }
    #[cfg(target_os = "macos")]
    {
        let info = monodrive_core::edits::native::av_probe(path).ok()?;
        let t = info.transform;
        let corners = [
            (0., 0.),
            (info.natural_w, 0.),
            (0., info.natural_h),
            (info.natural_w, info.natural_h),
        ]
        .map(|(x, y)| (x * t.a + y * t.c + t.tx, x * t.b + y * t.d + t.ty));
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in corners {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        let (w, h) = ((x1 - x0).round() as u32, (y1 - y0).round() as u32);
        (w > 0 && h > 0).then_some((w, h))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height",
                "-of",
                "csv=s=x:p=0",
            ])
            .arg(path)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let (w, h) = text.trim().split_once('x')?;
        let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
        (w > 0 && h > 0).then_some((w, h))
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "only removes a hidden .monodrive-edit-* prepared file"
)]
fn discard_prepared(path: &Path) {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(PREPARED_PREFIX))
    {
        let _ = std::fs::remove_file(path);
    }
}

fn pack_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + rgba.len());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&rgba);
    out
}

fn shrink_rgba(img: RgbaImage, max_edge: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = img.dimensions();
    if max_edge > 0 && w.max(h) > max_edge {
        let resized = image::DynamicImage::ImageRgba8(img)
            .thumbnail(max_edge, max_edge)
            .into_rgba8();
        let (rw, rh) = resized.dimensions();
        (rw, rh, resized.into_raw())
    } else {
        (w, h, img.into_raw())
    }
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        let state = &run.desk.edits;
        match self {
            Self::ImageDimensions { path } => {
                let dims = image::image_dimensions(&path)
                    .ok()
                    .filter(|&(w, h)| w > 0 && h > 0);
                json(&dims)
            }
            Self::Token => {
                let unique = RandomState::new().hash_one(std::process::id());
                json(&format!("{unique:016x}"))
            }
            Self::DiscardPrepared { path } => {
                discard_prepared(&path);
                json(&())
            }
            Self::RunProcess { program, args } => {
                let mut child = match Command::new(&program)
                    .args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                {
                    Ok(child) => child,
                    Err(_) => {
                        return json(&ProcessResult {
                            found: false,
                            ok: false,
                            stderr: String::new(),
                        });
                    }
                };
                let (_tx, tick) = mpsc::channel::<()>();
                loop {
                    if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                        if status.success() {
                            return json(&ProcessResult {
                                found: true,
                                ok: true,
                                stderr: String::new(),
                            });
                        }
                        let mut stderr = String::new();
                        if let Some(mut pipe) = child.stderr.take() {
                            let _ = pipe.read_to_string(&mut stderr);
                        }
                        return json(&ProcessResult {
                            found: true,
                            ok: false,
                            stderr,
                        });
                    }
                    if run.progress.is_cancelled() {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("cancelled".into());
                    }
                    let _ = tick.recv_timeout(Duration::from_millis(50));
                }
            }
            Self::RunProcessStdout { program, args } => {
                let out = Command::new(&program)
                    .args(&args)
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                    .map_err(|_| "missing".to_string())?;
                if !out.status.success() {
                    return Err("failed".into());
                }
                Ok(out.stdout)
            }
            Self::DecodeImage { path } => {
                #[cfg(target_os = "macos")]
                {
                    let cg = monodrive_core::edits::native::cg_decode(&path)?;
                    let (width, height) = cg.size();
                    let id = state.insert(Canvas::Cg(cg));
                    json(&CanvasInfo { id, width, height })
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let img = image::ImageReader::open(&path)
                        .map_err(|e| format!("{}: {e}", path.display()))?
                        .with_guessed_format()
                        .map_err(|e| format!("{}: {e}", path.display()))?
                        .decode()
                        .map_err(|_| format!("{} can't be read as a picture.", path.display()))?
                        .into_rgba8();
                    let (width, height) = img.dimensions();
                    let id = state.insert(Canvas::Rgba(img));
                    json(&CanvasInfo { id, width, height })
                }
            }
            Self::DecodePng => {
                let img = image::load_from_memory_with_format(run.bytes, ImageFormat::Png)
                    .map_err(|e| e.to_string())?
                    .into_rgba8();
                let (width, height) = img.dimensions();
                let id = state.insert(Canvas::Rgba(img));
                json(&CanvasInfo { id, width, height })
            }
            Self::ApplyRaster { canvas, ops } => {
                let mut map = lock(&state.canvases);
                let Some(Canvas::Rgba(img)) = map.get_mut(&canvas) else {
                    return Err("Missing edit canvas.".into());
                };
                for op in ops {
                    apply_raster(img, op);
                }
                let (width, height) = img.dimensions();
                json(&CanvasInfo {
                    id: canvas,
                    width,
                    height,
                })
            }
            Self::EncodeImage {
                canvas,
                path,
                format,
                strip_metadata,
            } => {
                let map = lock(&state.canvases);
                let entry = map.get(&canvas).ok_or("Missing edit canvas.")?;
                match entry {
                    #[cfg(target_os = "macos")]
                    Canvas::Cg(cg) => {
                        monodrive_core::edits::native::cg_encode(cg, &path, &format, strip_metadata)
                            .and_then(|()| json(&()))
                    }
                    Canvas::Rgba(img) => {
                        let _ = strip_metadata;
                        let fmt = match format.as_str() {
                            "jpeg" => ImageFormat::Jpeg,
                            "bmp" => ImageFormat::Bmp,
                            "tiff" => ImageFormat::Tiff,
                            "webp" => ImageFormat::WebP,
                            "png" => ImageFormat::Png,
                            _ => {
                                return Err(format!(
                                    "Pictures can't be saved as {}.",
                                    path.display()
                                ));
                            }
                        };
                        let res = if fmt == ImageFormat::Jpeg {
                            image::DynamicImage::ImageRgba8(img.clone())
                                .into_rgb8()
                                .save_with_format(&path, fmt)
                        } else {
                            img.save_with_format(&path, fmt)
                        };
                        res.map_err(|_| format!("{} can't be written.", path.display()))?;
                        json(&())
                    }
                }
            }
            Self::ReadCanvas { canvas, max_edge } => {
                let mut map = lock(&state.canvases);
                let entry = map.remove(&canvas).ok_or("Missing edit canvas.")?;
                let img = entry.into_rgba()?;
                let (w, h, rgba) = shrink_rgba(img, max_edge);
                Ok(pack_rgba(w, h, rgba))
            }
            Self::StitchCanvases { canvases, height } => {
                let mut map = lock(&state.canvases);
                let mut imgs = Vec::with_capacity(canvases.len());
                for id in canvases {
                    if let Some(Canvas::Rgba(im)) = map.remove(&id) {
                        imgs.push(im);
                    }
                }
                let total_w: u32 = imgs.iter().map(RgbaImage::width).sum();
                if imgs.is_empty() || total_w == 0 || height == 0 {
                    return Err("Couldn't build the filmstrip.".into());
                }
                let mut strip = RgbaImage::new(total_w, height);
                let mut x_off = 0u32;
                for im in &imgs {
                    let copy_h = im.height().min(height);
                    for y in 0..copy_h {
                        for x in 0..im.width() {
                            strip.put_pixel(x_off + x, y, *im.get_pixel(x, y));
                        }
                    }
                    x_off += im.width();
                }
                Ok(pack_rgba(total_w, height, strip.into_raw()))
            }
            Self::DropCanvases { ids } => {
                let mut map = lock(&state.canvases);
                for id in ids {
                    map.remove(&id);
                }
                json(&())
            }
            #[cfg(target_os = "macos")]
            Self::CgMeasureText {
                text,
                size,
                max_width,
            } => {
                let (single, width, height) =
                    monodrive_core::edits::native::cg_measure_text(&text, size, max_width);
                json(&TextMeasure {
                    single,
                    width,
                    height,
                })
            }
            #[cfg(target_os = "macos")]
            Self::CgApply { canvas, ops } => {
                let mut map = lock(&state.canvases);
                let Some(Canvas::Cg(cg)) = map.get_mut(&canvas) else {
                    return Err("Missing edit canvas.".into());
                };
                monodrive_core::edits::native::cg_apply(cg, &ops)?;
                let (width, height) = cg.size();
                json(&CanvasInfo {
                    id: canvas,
                    width,
                    height,
                })
            }
            #[cfg(target_os = "macos")]
            Self::AvProbe { path } => json(&monodrive_core::edits::native::av_probe(&path)?),
            #[cfg(target_os = "macos")]
            Self::AvExport {
                source,
                into,
                mov,
                passthrough,
                trim,
                muted,
                transform,
                render_w,
                render_h,
                frame_value,
                frame_timescale,
            } => {
                monodrive_core::edits::native::av_export(
                    &source,
                    &into,
                    mov,
                    passthrough,
                    trim,
                    muted,
                    transform,
                    (render_w, render_h),
                    (frame_value, frame_timescale),
                    &|| run.progress.is_cancelled(),
                )?;
                json(&())
            }
            #[cfg(target_os = "macos")]
            Self::AvFrameToFile {
                source,
                seconds,
                into,
                uti,
            } => {
                monodrive_core::edits::native::av_frame_to_file(&source, seconds, &into, &uti)?;
                json(&())
            }
            #[cfg(target_os = "macos")]
            Self::AvFrameCanvas { source, seconds } => {
                let bmp = monodrive_core::edits::native::av_frame_bitmap(&source, seconds)?;
                let pic = crate::details::from_bitmap(bmp).ok_or("Couldn't decode the frame.")?;
                let img = RgbaImage::from_raw(pic.width, pic.height, pic.rgba)
                    .ok_or("Couldn't decode the frame.")?;
                let (width, height) = img.dimensions();
                let id = state.insert(Canvas::Rgba(img));
                json(&CanvasInfo { id, width, height })
            }
            #[cfg(target_os = "macos")]
            Self::AvFilmstrip {
                source,
                times,
                height,
                tolerance,
            } => {
                let bitmaps = monodrive_core::edits::native::av_filmstrip(
                    &source, &times, height, tolerance,
                )?;
                let mut ids = Vec::with_capacity(bitmaps.len());
                for bmp in bitmaps {
                    if let Some(pic) = crate::details::from_bitmap(bmp)
                        && let Some(im) = RgbaImage::from_raw(pic.width, pic.height, pic.rgba)
                    {
                        ids.push(state.insert(Canvas::Rgba(im)));
                    }
                }
                json(&ids)
            }
        }
    }
}

fn apply_raster(img: &mut RgbaImage, op: RasterOp) {
    match op {
        RasterOp::Crop {
            x,
            y,
            width,
            height,
        } => {
            *img = image::imageops::crop_imm(img, x, y, width, height).to_image();
        }
        RasterOp::Rotate { turns } => {
            *img = match turns % 4 {
                1 => image::imageops::rotate90(img),
                2 => image::imageops::rotate180(img),
                3 => image::imageops::rotate270(img),
                _ => return,
            };
        }
        RasterOp::Flip { vertical } => {
            *img = if vertical {
                image::imageops::flip_vertical(img)
            } else {
                image::imageops::flip_horizontal(img)
            };
        }
        RasterOp::Segments {
            segments,
            width,
            color,
        } => {
            let rgba = color.arr();
            for s in segments {
                draw_segment(img, [s.x0, s.y0], [s.x1, s.y1], width, rgba);
            }
        }
        RasterOp::PolylineMask {
            points,
            width,
            color,
            x0,
            y0,
            x1,
            y1,
        } => {
            let rgba = color.arr();
            let r = (width * 0.5).max(0.5);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let px = f64::from(x) + 0.5;
                    let py = f64::from(y) + 0.5;
                    let mut best = f64::MAX;
                    if points.len() == 1 {
                        best = (px - points[0].x).hypot(py - points[0].y);
                    } else {
                        for seg in points.windows(2) {
                            best = best.min(dist_to_segment(
                                px,
                                py,
                                [seg[0].x, seg[0].y],
                                [seg[1].x, seg[1].y],
                            ));
                        }
                    }
                    if best <= r + 0.75 {
                        let cov = (r + 0.5 - best).clamp(0.0, 1.0);
                        blend_pixel(img, x, y, rgba, cov);
                    }
                }
            }
        }
        RasterOp::FillRotatedRect {
            x,
            y,
            width,
            height,
            cx,
            cy,
            rotation,
            x0,
            y0,
            x1,
            y1,
            color,
        } => {
            fill_rotated(
                img,
                [x, y, width, height],
                [cx, cy],
                rotation,
                [x0, y0, x1, y1],
                color.arr(),
            );
        }
        RasterOp::FillRects { rects, color } => {
            let rgba = color.arr();
            let (max_x, max_y) = (img.width() as i32 - 1, img.height() as i32 - 1);
            for r in rects {
                let x0 = (r.x.floor() as i32).max(0);
                let y0 = (r.y.floor() as i32).max(0);
                let x1 = ((r.x + r.w).ceil() as i32).min(max_x);
                let y1 = ((r.y + r.h).ceil() as i32).min(max_y);
                fill_rotated(
                    img,
                    [r.x, r.y, r.w, r.h],
                    [0.0, 0.0],
                    0.0,
                    [x0, y0, x1, y1],
                    rgba,
                );
            }
        }
    }
}

fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, src: [u8; 4], coverage: f64) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let a = (f64::from(src[3]) / 255.0) * coverage.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    if a >= 0.999 {
        *p = Rgba([src[0], src[1], src[2], 255]);
        return;
    }
    let inv = 1.0 - a;
    p.0[0] = (f64::from(src[0]) * a + f64::from(p.0[0]) * inv).round() as u8;
    p.0[1] = (f64::from(src[1]) * a + f64::from(p.0[1]) * inv).round() as u8;
    p.0[2] = (f64::from(src[2]) * a + f64::from(p.0[2]) * inv).round() as u8;
    p.0[3] = (255.0 * (a + (f64::from(p.0[3]) / 255.0) * inv)).round() as u8;
}

fn turned(at: [f64; 2], about: [f64; 2], degrees: f64) -> [f64; 2] {
    if degrees == 0.0 {
        return at;
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (x, y) = (at[0] - about[0], at[1] - about[1]);
    [about[0] + x * cos - y * sin, about[1] + x * sin + y * cos]
}

fn dist_to_segment(px: f64, py: f64, a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq == 0.0 {
        0.0
    } else {
        (((px - a[0]) * dx + (py - a[1]) * dy) / len_sq).clamp(0.0, 1.0)
    };
    (px - a[0] - t * dx).hypot(py - a[1] - t * dy)
}

fn draw_segment(img: &mut RgbaImage, a: [f64; 2], b: [f64; 2], width: f64, color: [u8; 4]) {
    let r = (width * 0.5).max(0.5);
    let pad = (r + 1.5).ceil() as i32;
    let x0 = (a[0].min(b[0]).floor() as i32 - pad).max(0);
    let y0 = (a[1].min(b[1]).floor() as i32 - pad).max(0);
    let x1 = (a[0].max(b[0]).ceil() as i32 + pad).min(img.width() as i32 - 1);
    let y1 = (a[1].max(b[1]).ceil() as i32 + pad).min(img.height() as i32 - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let d = dist_to_segment(f64::from(x) + 0.5, f64::from(y) + 0.5, a, b);
            if d <= r + 0.75 {
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                blend_pixel(img, x, y, color, cov);
            }
        }
    }
}

fn fill_rotated(
    img: &mut RgbaImage,
    rect: [f64; 4],
    center: [f64; 2],
    rotation: f64,
    bbox: [i32; 4],
    color: [u8; 4],
) {
    let [rx, ry, rw, rh] = rect;
    let [x0, y0, x1, y1] = bbox;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let local = turned([f64::from(x) + 0.5, f64::from(y) + 0.5], center, -rotation);
            if local[0] >= rx && local[0] <= rx + rw && local[1] >= ry && local[1] <= ry + rh {
                blend_pixel(img, x, y, color, 1.0);
            }
        }
    }
}
