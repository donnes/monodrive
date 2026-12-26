//! Thin macOS Core Graphics, ImageIO, AppKit text, and AVFoundation calls
//! used by Blood's edit bridge. Decisions, validation, geometry, and sequencing
//! live in Blood.

#![allow(deprecated)]

use crate::thumbnails::Bitmap;
use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSAttributedStringNSExtendedStringDrawing as _, NSAttributedStringNSStringDrawing as _,
    NSColor, NSFont, NSGraphicsContext, NSStringDrawingOptions,
};
use objc2_av_foundation::{
    AVAsset, AVAssetExportPresetHighestQuality, AVAssetExportPresetPassthrough,
    AVAssetExportSession, AVAssetExportSessionStatus, AVAssetImageGenerator, AVAssetTrack,
    AVFileTypeMPEG4, AVFileTypeQuickTimeMovie, AVMediaTypeAudio, AVMediaTypeVideo,
    AVMutableComposition, AVMutableVideoComposition, AVMutableVideoCompositionInstruction,
    AVMutableVideoCompositionLayerInstruction, AVURLAsset, AVVideoCompositionInstructionProtocol,
};
use objc2_core_foundation::{
    CFDictionary, CFRetained, CFString, CGAffineTransform, CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, CGLineCap, CGLineJoin,
};
use objc2_core_media::{CMTime, CMTimeRange};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSError, NSMutableDictionary, NSNumber, NSPoint,
    NSRect, NSSize, NSString, NSURL,
};
use objc2_image_io::{
    CGImageDestination, CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyTIFFDictionary,
    kCGImagePropertyTIFFOrientation,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// An upright decoded image and its normalized ImageIO metadata.
pub struct CgCanvas {
    image: CFRetained<CGImage>,
    properties: Option<CFRetained<CFDictionary>>,
}

// SAFETY: CGImage and immutable CFDictionary are thread-safe value objects;
// each CgCanvas is owned exclusively under the bridge table mutex.
unsafe impl Send for CgCanvas {}

impl CgCanvas {
    pub fn size(&self) -> (u32, u32) {
        (
            CGImage::width(Some(&self.image)) as u32,
            CGImage::height(Some(&self.image)) as u32,
        )
    }

    pub fn bitmap(&self) -> Result<Bitmap, String> {
        crate::thumbnails::bitmap(&self.image)
    }
}

#[derive(Clone, Copy, Deserialize)]
pub struct Pt2 {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Deserialize)]
pub struct Color4 {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Affine6 {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

#[derive(Deserialize)]
pub enum CgDraw {
    Crop {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    Rotate {
        turns: u8,
    },
    Flip {
        vertical: bool,
    },
    Stroke {
        points: Vec<Pt2>,
        color: Color4,
        width: f64,
        cx: f64,
        cy: f64,
        rotation: f64,
    },
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: Color4,
        stroke_width: f64,
        cx: f64,
        cy: f64,
        rotation: f64,
    },
    Ellipse {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: Color4,
        stroke_width: f64,
        cx: f64,
        cy: f64,
        rotation: f64,
    },
    FillRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: Color4,
        cx: f64,
        cy: f64,
        rotation: f64,
    },
    Text {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        text: String,
        size: f64,
        color: Color4,
        cx: f64,
        cy: f64,
        rotation: f64,
    },
}

pub fn cg_decode(path: &Path) -> Result<CgCanvas, String> {
    crate::cloud::refuse_placeholder(path)?;
    let cannot = || format!("{} can't be read as a picture.", path.display());
    let url = file_url(path);
    let cf_url: &objc2_core_foundation::CFURL = unsafe { &*Retained::as_ptr(&url).cast() };
    // SAFETY: valid URL; option keys are ImageIO constants.
    unsafe {
        let source = CGImageSource::with_url(cf_url, None).ok_or_else(cannot)?;
        let image = crate::thumbnails::upright(&source, 1 << 16).ok_or_else(cannot)?;
        let properties = source.properties_at_index(0, None).map(|properties| {
            let found: &NSDictionary<NSString, AnyObject> =
                &*CFRetained::as_ptr(&properties).as_ptr().cast();
            let kept = NSMutableDictionary::dictionaryWithDictionary(found);
            let key = |name: &CFString| -> &NSString { &*std::ptr::from_ref(name).cast() };
            let upright = NSNumber::numberWithInt(1);
            kept.insert(key(kCGImagePropertyOrientation), upright.as_ref());
            if let Some(tiff) = kept.objectForKey(key(kCGImagePropertyTIFFDictionary))
                && let Some(tiff) = tiff.downcast_ref::<NSDictionary>()
            {
                let tiff: &NSDictionary<NSString, AnyObject> = &*std::ptr::from_ref(tiff).cast();
                let tiff = NSMutableDictionary::dictionaryWithDictionary(tiff);
                tiff.insert(key(kCGImagePropertyTIFFOrientation), upright.as_ref());
                kept.insert(key(kCGImagePropertyTIFFDictionary), tiff.as_ref());
            }
            let raw = Retained::into_raw(kept.into_super().into_super());
            CFRetained::from_raw(std::ptr::NonNull::new_unchecked(raw.cast::<CFDictionary>()))
        });
        Ok(CgCanvas { image, properties })
    }
}

pub fn cg_encode(
    canvas: &CgCanvas,
    into: &Path,
    uti: &str,
    strip_metadata: bool,
) -> Result<(), String> {
    encode_image(
        &canvas.image,
        into,
        uti,
        if strip_metadata {
            None
        } else {
            canvas.properties.as_deref()
        },
    )
}

fn encode_image(
    image: &CGImage,
    into: &Path,
    uti: &str,
    properties: Option<&CFDictionary>,
) -> Result<(), String> {
    let cannot = || format!("{} can't be written.", into.display());
    let url = file_url(into);
    let kind = CFString::from_str(uti);
    // SAFETY: valid URL, UTI string, and one image for count 1.
    unsafe {
        let cf_url: &objc2_core_foundation::CFURL = &*Retained::as_ptr(&url).cast();
        let destination =
            CGImageDestination::with_url(cf_url, &kind, 1, None).ok_or_else(cannot)?;
        destination.add_image(image, properties);
        if destination.finalize() {
            Ok(())
        } else {
            Err(cannot())
        }
    }
}

fn blank(width: usize, height: usize) -> Result<CFRetained<CGContext>, String> {
    let space = CGColorSpace::new_device_rgb().ok_or("no color space")?;
    let info = CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0;
    // SAFETY: null data asks Core Graphics to manage the bitmap buffer.
    unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            0,
            Some(&space),
            info,
        )
    }
    .ok_or_else(|| "couldn't make a picture that size".into())
}

fn finish(context: &CGContext) -> Result<CFRetained<CGImage>, String> {
    CGBitmapContextCreateImage(Some(context)).ok_or_else(|| "couldn't finish the picture".into())
}

fn set_ink(context: &CGContext, color: [f64; 4], width: f64) {
    let [r, g, b, a] = color;
    CGContext::set_rgb_stroke_color(
        Some(context),
        r as CGFloat,
        g as CGFloat,
        b as CGFloat,
        a as CGFloat,
    );
    CGContext::set_line_width(Some(context), width as CGFloat);
    CGContext::set_line_cap(Some(context), CGLineCap::Round);
    CGContext::set_line_join(Some(context), CGLineJoin::Round);
}

fn styled(text: &str, size: f64, color: [f64; 4]) -> Retained<NSAttributedString> {
    let [r, g, b, a] = color;
    // SAFETY: standard AppKit attribute keys.
    unsafe {
        let font = NSFont::systemFontOfSize(size);
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a);
        let keys: [&NSString; 2] = [
            objc2_app_kit::NSFontAttributeName,
            objc2_app_kit::NSForegroundColorAttributeName,
        ];
        let values: [&AnyObject; 2] = [font.as_ref(), color.as_ref()];
        let attributes = NSDictionary::from_slices(&keys, &values);
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&attributes),
        )
    }
}

/// Returns `(single_line_width, wrapped_width, wrapped_height)` for `text`.
pub fn cg_measure_text(text: &str, size: f64, max_width: f64) -> (f64, f64, f64) {
    let string = styled(text, size, [0., 0., 0., 1.]);
    let single = string.size().width;
    let measured = string.boundingRectWithSize_options_context(
        NSSize::new(max_width.max(1.), f64::MAX),
        NSStringDrawingOptions::UsesLineFragmentOrigin,
        None,
    );
    (
        single,
        measured.size.width.ceil(),
        measured.size.height.ceil(),
    )
}

pub fn cg_apply(canvas: &mut CgCanvas, ops: &[CgDraw]) -> Result<(), String> {
    for op in ops {
        let (width, height) = (
            CGImage::width(Some(&canvas.image)) as f64,
            CGImage::height(Some(&canvas.image)) as f64,
        );
        canvas.image = match op {
            CgDraw::Crop {
                x,
                y,
                width: w,
                height: h,
            } => CGImage::with_image_in_rect(
                Some(&canvas.image),
                CGRect::new(CGPoint::new(*x, *y), CGSize::new(*w, *h)),
            )
            .ok_or("That crop is outside the picture.")?,
            CgDraw::Rotate { turns } => {
                let turns = turns % 4;
                let (new_w, new_h) = if turns % 2 == 1 {
                    (height, width)
                } else {
                    (width, height)
                };
                let ctx = blank(new_w as usize, new_h as usize)?;
                let c = Some(&*ctx);
                CGContext::translate_ctm(c, new_w / 2., new_h / 2.);
                CGContext::rotate_ctm(c, -f64::from(turns) * std::f64::consts::FRAC_PI_2);
                CGContext::draw_image(
                    c,
                    CGRect::new(
                        CGPoint::new(-width / 2., -height / 2.),
                        CGSize::new(width, height),
                    ),
                    Some(&canvas.image),
                );
                finish(&ctx)?
            }
            CgDraw::Flip { vertical } => {
                let ctx = blank(width as usize, height as usize)?;
                let c = Some(&*ctx);
                if *vertical {
                    CGContext::translate_ctm(c, 0., height);
                    CGContext::scale_ctm(c, 1., -1.);
                } else {
                    CGContext::translate_ctm(c, width, 0.);
                    CGContext::scale_ctm(c, -1., 1.);
                }
                CGContext::draw_image(
                    c,
                    CGRect::new(CGPoint::ZERO, CGSize::new(width, height)),
                    Some(&canvas.image),
                );
                finish(&ctx)?
            }
            draw => {
                let ctx = blank(width as usize, height as usize)?;
                let c = Some(&*ctx);
                CGContext::draw_image(
                    c,
                    CGRect::new(CGPoint::ZERO, CGSize::new(width, height)),
                    Some(&canvas.image),
                );
                CGContext::translate_ctm(c, 0., height);
                CGContext::scale_ctm(c, 1., -1.);
                let (cx, cy, rotation) = match draw {
                    CgDraw::Stroke {
                        cx, cy, rotation, ..
                    }
                    | CgDraw::Rect {
                        cx, cy, rotation, ..
                    }
                    | CgDraw::Ellipse {
                        cx, cy, rotation, ..
                    }
                    | CgDraw::FillRect {
                        cx, cy, rotation, ..
                    }
                    | CgDraw::Text {
                        cx, cy, rotation, ..
                    } => (*cx, *cy, *rotation),
                    _ => (0., 0., 0.),
                };
                if rotation != 0. {
                    CGContext::save_g_state(c);
                    CGContext::translate_ctm(c, cx, cy);
                    CGContext::rotate_ctm(c, rotation.to_radians());
                    CGContext::translate_ctm(c, -cx, -cy);
                }
                match draw {
                    CgDraw::Stroke {
                        points,
                        color,
                        width,
                        ..
                    } => {
                        set_ink(&ctx, [color.r, color.g, color.b, color.a], *width);
                        if let Some(first) = points.first() {
                            CGContext::begin_path(c);
                            CGContext::move_to_point(c, first.x, first.y);
                            if points.len() == 1 {
                                CGContext::add_line_to_point(c, first.x, first.y);
                            }
                            for pt in &points[1..] {
                                CGContext::add_line_to_point(c, pt.x, pt.y);
                            }
                            CGContext::stroke_path(c);
                        }
                    }
                    CgDraw::Rect {
                        x,
                        y,
                        width,
                        height,
                        color,
                        stroke_width,
                        ..
                    } => {
                        set_ink(&ctx, [color.r, color.g, color.b, color.a], *stroke_width);
                        CGContext::stroke_rect(
                            c,
                            CGRect::new(CGPoint::new(*x, *y), CGSize::new(*width, *height)),
                        );
                    }
                    CgDraw::Ellipse {
                        x,
                        y,
                        width,
                        height,
                        color,
                        stroke_width,
                        ..
                    } => {
                        set_ink(&ctx, [color.r, color.g, color.b, color.a], *stroke_width);
                        CGContext::stroke_ellipse_in_rect(
                            c,
                            CGRect::new(CGPoint::new(*x, *y), CGSize::new(*width, *height)),
                        );
                    }
                    CgDraw::FillRect {
                        x,
                        y,
                        width,
                        height,
                        color,
                        ..
                    } => {
                        CGContext::set_rgb_fill_color(
                            c,
                            color.r as CGFloat,
                            color.g as CGFloat,
                            color.b as CGFloat,
                            color.a as CGFloat,
                        );
                        CGContext::fill_rect(
                            c,
                            CGRect::new(CGPoint::new(*x, *y), CGSize::new(*width, *height)),
                        );
                    }
                    CgDraw::Text {
                        x,
                        y,
                        width,
                        height,
                        text,
                        size,
                        color,
                        ..
                    } => {
                        let rect = NSRect::new(NSPoint::new(*x, *y), NSSize::new(*width, *height));
                        let graphics =
                            NSGraphicsContext::graphicsContextWithCGContext_flipped(&ctx, true);
                        NSGraphicsContext::saveGraphicsState_class();
                        NSGraphicsContext::setCurrentContext(Some(&graphics));
                        styled(text, *size, [color.r, color.g, color.b, color.a]).drawInRect(rect);
                        NSGraphicsContext::restoreGraphicsState_class();
                    }
                    _ => {}
                }
                if rotation != 0. {
                    CGContext::restore_g_state(c);
                }
                finish(&ctx)?
            }
        };
    }
    Ok(())
}

#[derive(Serialize)]
pub struct AvInfo {
    pub natural_w: f64,
    pub natural_h: f64,
    pub transform: Affine6,
    pub duration: f64,
    pub frame_value: i64,
    pub frame_timescale: i32,
}

fn asset(path: &Path) -> Retained<AVURLAsset> {
    // SAFETY: local file URL.
    unsafe { AVURLAsset::assetWithURL(&file_url(path)) }
}

fn cm_time(seconds: f64) -> CMTime {
    // SAFETY: plain arithmetic.
    unsafe { CMTime::with_seconds(seconds, 600) }
}

fn video_track(asset: &AVAsset) -> Option<Retained<AVAssetTrack>> {
    // SAFETY: synchronous read of local asset tracks.
    unsafe { asset.tracksWithMediaType(AVMediaTypeVideo?).firstObject() }
}

pub fn av_probe(path: &Path) -> Result<AvInfo, String> {
    crate::cloud::refuse_placeholder(path)?;
    let asset = asset(path);
    let track = video_track(&asset)
        .ok_or_else(|| format!("{} has no video macOS can read.", path.display()))?;
    // SAFETY: plain properties of a loaded local track.
    unsafe {
        let size = track.naturalSize();
        let t = track.preferredTransform();
        let duration = asset.duration().seconds();
        let step = track.minFrameDuration();
        Ok(AvInfo {
            natural_w: size.width,
            natural_h: size.height,
            transform: Affine6 {
                a: t.a,
                b: t.b,
                c: t.c,
                d: t.d,
                tx: t.tx,
                ty: t.ty,
            },
            duration: if duration.is_finite() { duration } else { 0.0 },
            frame_value: step.value,
            frame_timescale: step.timescale,
        })
    }
}

#[expect(clippy::too_many_arguments, reason = "one AVAssetExportSession ask")]
pub fn av_export(
    source: &Path,
    into: &Path,
    mov: bool,
    passthrough: bool,
    trim: Option<(f64, f64)>,
    muted: bool,
    transform: Option<Affine6>,
    render_size: (f64, f64),
    frame_step: (i64, i32),
    cancelled: &(impl Fn() -> bool + ?Sized),
) -> Result<(), String> {
    crate::cloud::refuse_placeholder(source)?;
    let asset = asset(source);
    let track = video_track(&asset)
        .ok_or_else(|| format!("{} has no video macOS can read.", source.display()))?;
    // SAFETY: valid AVFoundation objects, on this thread until export takes them.
    unsafe {
        let length = asset.duration();
        let composition = AVMutableComposition::composition();
        let whole = CMTimeRange {
            start: cm_time(0.),
            duration: length,
        };
        let copy = |media, from: &AVAssetTrack| -> Result<(), String> {
            let added = composition
                .addMutableTrackWithMediaType_preferredTrackID(media, 0)
                .ok_or("couldn't build the video")?;
            added
                .insertTimeRange_ofTrack_atTime_error(whole, from, cm_time(0.))
                .map_err(|e: Retained<NSError>| e.localizedDescription().to_string())?;
            added.setPreferredTransform(from.preferredTransform());
            Ok(())
        };
        let video = AVMediaTypeVideo.ok_or("no video type")?;
        copy(video, &track)?;
        if !muted && let Some(audio) = AVMediaTypeAudio {
            for t in asset.tracksWithMediaType(audio).iter() {
                copy(audio, &t)?;
            }
        }
        let preset = if passthrough {
            AVAssetExportPresetPassthrough
        } else {
            AVAssetExportPresetHighestQuality
        };
        let session = AVAssetExportSession::initWithAsset_presetName(
            AVAssetExportSession::alloc(),
            &composition,
            preset,
        )
        .ok_or("macOS can't export this video that way.")?;
        session.setOutputFileType(if mov {
            AVFileTypeQuickTimeMovie
        } else {
            AVFileTypeMPEG4
        });
        session.setOutputURL(Some(&file_url(into)));
        if let Some((start, end)) = trim {
            session.setTimeRange(CMTimeRange {
                start: cm_time(start),
                duration: cm_time(end - start),
            });
        }
        if let Some(t) = transform {
            let tracks = composition.tracksWithMediaType(video);
            let placed = tracks.firstObject().ok_or("couldn't build the video")?;
            let layer = AVMutableVideoCompositionLayerInstruction::videoCompositionLayerInstructionWithAssetTrack(&placed);
            layer.setTransform_atTime(
                CGAffineTransform {
                    a: t.a,
                    b: t.b,
                    c: t.c,
                    d: t.d,
                    tx: t.tx,
                    ty: t.ty,
                },
                cm_time(0.),
            );
            let instruction = AVMutableVideoCompositionInstruction::videoCompositionInstruction();
            instruction.setTimeRange(whole);
            instruction.setLayerInstructions(&NSArray::from_retained_slice(&[
                Retained::into_super(layer),
            ]));
            let framing = AVMutableVideoComposition::videoComposition();
            framing.setRenderSize(CGSize::new(render_size.0, render_size.1));
            framing.setFrameDuration(if frame_step.0 > 0 && frame_step.1 > 0 {
                CMTime::new(frame_step.0, frame_step.1)
            } else {
                CMTime::new(1, 30)
            });
            let steps: Retained<ProtocolObject<dyn AVVideoCompositionInstructionProtocol>> =
                ProtocolObject::from_retained(instruction);
            framing.setInstructions(&NSArray::from_retained_slice(&[steps]));
            session.setVideoComposition(Some(&Retained::into_super(framing)));
        }
        let (send, receive) = mpsc::channel();
        let finished = RcBlock::new(move || {
            let _ = send.send(());
        });
        session.exportAsynchronouslyWithCompletionHandler(&finished);
        loop {
            match receive.recv_timeout(Duration::from_millis(100)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancelled() {
                        session.cancelExport();
                    }
                }
            }
        }
        match session.status() {
            AVAssetExportSessionStatus::Completed => Ok(()),
            AVAssetExportSessionStatus::Cancelled => Err("cancelled".into()),
            _ => Err(session
                .error()
                .map_or("The export failed.".to_string(), |e| {
                    e.localizedDescription().to_string()
                })),
        }
    }
}

fn grab(source: &Path, seconds: f64) -> Result<Retained<CGImage>, String> {
    crate::cloud::refuse_placeholder(source)?;
    let asset = asset(source);
    // SAFETY: local asset image generator on this thread.
    unsafe {
        let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
        generator.setAppliesPreferredTrackTransform(true);
        generator.setRequestedTimeToleranceBefore(cm_time(0.));
        generator.setRequestedTimeToleranceAfter(cm_time(0.));
        generator
            .copyCGImageAtTime_actualTime_error(cm_time(seconds), std::ptr::null_mut())
            .map_err(|e| e.localizedDescription().to_string())
    }
}

pub fn av_frame_to_file(source: &Path, seconds: f64, into: &Path, uti: &str) -> Result<(), String> {
    encode_image(&*grab(source, seconds)?, into, uti, None)
}

pub fn av_frame_bitmap(source: &Path, seconds: f64) -> Result<Bitmap, String> {
    crate::thumbnails::bitmap(&*grab(source, seconds)?)
}

pub fn av_filmstrip(
    source: &Path,
    times: &[f64],
    height: f64,
    tolerance: f64,
) -> Result<Vec<Bitmap>, String> {
    crate::cloud::refuse_placeholder(source)?;
    let asset = asset(source);
    // SAFETY: local asset image generator on this thread.
    unsafe {
        let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
        generator.setAppliesPreferredTrackTransform(true);
        generator.setMaximumSize(CGSize::new(height * 4., height));
        generator.setRequestedTimeToleranceBefore(cm_time(tolerance));
        generator.setRequestedTimeToleranceAfter(cm_time(tolerance));
        times
            .iter()
            .map(|&at| {
                let image = generator
                    .copyCGImageAtTime_actualTime_error(cm_time(at), std::ptr::null_mut())
                    .map_err(|e| e.localizedDescription().to_string())?;
                crate::thumbnails::bitmap(&image)
            })
            .collect()
    }
}
