//! Draws edits with Core Graphics and AppKit's text, and reads and writes
//! pictures through ImageIO.

use super::*;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAttributedStringNSExtendedStringDrawing as _, NSAttributedStringNSStringDrawing as _,
    NSColor, NSFont, NSGraphicsContext, NSStringDrawingOptions,
};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, CGLineCap, CGLineJoin,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableDictionary, NSNumber, NSPoint, NSRect, NSSize,
    NSString, NSURL,
};
use objc2_image_io::{
    CGImageDestination, CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyTIFFDictionary,
    kCGImagePropertyTIFFOrientation,
};

pub(super) fn url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// Applies `steps` to the picture at `source`, writing `into`, whose extension
/// picks the format. Returns the result's size in pixels.
pub fn flatten(source: &Path, steps: &[Step], into: &Path) -> Result<(usize, usize), String> {
    crate::cloud::refuse_placeholder(source)?;
    let (mut image, properties) = decode(source)?;
    for step in steps {
        image = apply(&image, step)?;
    }
    let redacted = steps.iter().any(|step| matches!(step, Step::Redact { .. }));
    encode(&image, into, properties.filter(|_| !redacted))?;
    Ok((CGImage::width(Some(&image)), CGImage::height(Some(&image))))
}

/// What `flatten` would write, in memory: for the window to show as it edits.
pub fn render(source: &Path, steps: &[Step]) -> Result<crate::thumbnails::Bitmap, String> {
    crate::cloud::refuse_placeholder(source)?;
    let (mut image, _) = decode(source)?;
    for step in steps {
        image = apply(&image, step)?;
    }
    crate::thumbnails::bitmap(&image)
}

/// The picture the right way up, at full size, and its metadata saying so.
fn decode(path: &Path) -> Result<(CFRetained<CGImage>, Option<CFRetained<CFDictionary>>), String> {
    let cannot = || format!("{} can't be read as a picture.", path.display());
    let url = url(path);
    let cf_url: &objc2_core_foundation::CFURL = unsafe { &*Retained::as_ptr(&url).cast() };
    // SAFETY: a valid URL and no options. The option keys are the framework's
    // constants, and NSDictionary and CFDictionary are the same object.
    unsafe {
        let source = CGImageSource::with_url(cf_url, None).ok_or_else(cannot)?;
        let image = crate::thumbnails::upright(&source, 1 << 16).ok_or_else(cannot)?;
        let properties = source.properties_at_index(0, None).map(|properties| {
            // The pixels are upright now, so nothing may turn them again. The
            // turn is also in the TIFF block, which ImageIO writes back as the
            // EXIF tag, so both say upright.
            let found: &NSDictionary<NSString, AnyObject> =
                &*CFRetained::as_ptr(&properties).as_ptr().cast();
            let kept = NSMutableDictionary::dictionaryWithDictionary(found);
            let key = |name: &CFString| -> &NSString { &*std::ptr::from_ref(name).cast() };
            let upright = NSNumber::numberWithInt(1);
            kept.insert(key(kCGImagePropertyOrientation), upright.as_ref());
            if let Some(tiff) = kept.objectForKey(key(kCGImagePropertyTIFFDictionary))
                && let Some(tiff) = tiff.downcast_ref::<NSDictionary>()
            {
                // Its keys are strings, as ImageIO's property keys all are.
                let tiff: &NSDictionary<NSString, AnyObject> = &*std::ptr::from_ref(tiff).cast();
                let tiff = NSMutableDictionary::dictionaryWithDictionary(tiff);
                tiff.insert(key(kCGImagePropertyTIFFOrientation), upright.as_ref());
                kept.insert(key(kCGImagePropertyTIFFDictionary), tiff.as_ref());
            }
            let raw = Retained::into_raw(kept.into_super().into_super());
            CFRetained::from_raw(std::ptr::NonNull::new_unchecked(raw.cast::<CFDictionary>()))
        });
        Ok((image, properties))
    }
}

pub(super) fn encode(
    image: &CGImage,
    into: &Path,
    properties: Option<CFRetained<CFDictionary>>,
) -> Result<(), String> {
    let kind = into
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(picture_type)
        .ok_or_else(|| format!("Pictures can't be saved as {}.", into.display()))?;
    let cannot = || format!("{} can't be written.", into.display());
    let url = url(into);
    let kind = CFString::from_str(kind);
    // SAFETY: valid objects, and one image for the one the destination expects.
    unsafe {
        let cf_url: &objc2_core_foundation::CFURL = &*Retained::as_ptr(&url).cast();
        let destination =
            CGImageDestination::with_url(cf_url, &kind, 1, None).ok_or_else(cannot)?;
        destination.add_image(image, properties.as_deref());
        if destination.finalize() {
            Ok(())
        } else {
            Err(cannot())
        }
    }
}

/// A drawing context on a blank picture, in top-left coordinates.
pub(super) fn canvas(width: usize, height: usize) -> Result<CFRetained<CGContext>, String> {
    let space = CGColorSpace::new_device_rgb().ok_or("no color space")?;
    let info = CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0;
    // SAFETY: a null buffer asks Core Graphics to own the pixels.
    let context = unsafe {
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
    .ok_or("couldn't make a picture that size")?;
    Ok(context)
}

fn whole(width: f64, height: f64) -> CGRect {
    CGRect::new(CGPoint::ZERO, CGSize::new(width, height))
}

pub(super) fn finished(context: &CGContext) -> Result<CFRetained<CGImage>, String> {
    CGBitmapContextCreateImage(Some(context)).ok_or("couldn't finish the picture".to_string())
}

/// `image` drawn again, with the context turned upside down so the marks use
/// the picture's top-left coordinates.
fn drawn_on(
    image: &CGImage,
    marks: impl FnOnce(&CGContext, f64),
) -> Result<CFRetained<CGImage>, String> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let context = canvas(width, height)?;
    let (w, h) = (width as f64, height as f64);
    CGContext::draw_image(Some(&context), whole(w, h), Some(image));
    CGContext::translate_ctm(Some(&context), 0., h);
    CGContext::scale_ctm(Some(&context), 1., -1.);
    marks(&context, h);
    finished(&context)
}

fn ink(context: &CGContext, color: [f64; 4], width: f64) {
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

fn stroke(context: &CGContext, points: &[[f64; 2]]) {
    let Some(first) = points.first() else {
        return;
    };
    CGContext::begin_path(Some(context));
    CGContext::move_to_point(Some(context), first[0], first[1]);
    // A single press still leaves a dot.
    if points.len() == 1 {
        CGContext::add_line_to_point(Some(context), first[0], first[1]);
    }
    for point in &points[1..] {
        CGContext::add_line_to_point(Some(context), point[0], point[1]);
    }
    CGContext::stroke_path(Some(context));
}

fn cg_rect(rect: Rect) -> CGRect {
    CGRect::new(
        CGPoint::new(rect.x, rect.y),
        CGSize::new(rect.width, rect.height),
    )
}

fn apply(image: &CGImage, step: &Step) -> Result<CFRetained<CGImage>, String> {
    let (width, height) = (
        CGImage::width(Some(image)) as f64,
        CGImage::height(Some(image)) as f64,
    );
    match step {
        Step::Crop { rect } => {
            let area = cg_rect(*rect);
            if rect.width < 1. || rect.height < 1. {
                return Err("A crop needs some width and height.".into());
            }
            CGImage::with_image_in_rect(Some(image), area)
                .ok_or("That crop is outside the picture.".to_string())
        }
        Step::Rotate { quarter_turns } => {
            let turns = quarter_turns.rem_euclid(4);
            let (new_w, new_h) = if turns % 2 == 1 {
                (height, width)
            } else {
                (width, height)
            };
            let context = canvas(new_w as usize, new_h as usize)?;
            let c = Some(&*context);
            CGContext::translate_ctm(c, new_w / 2., new_h / 2.);
            // Core Graphics' positive angle is counterclockwise here.
            CGContext::rotate_ctm(c, -f64::from(turns) * std::f64::consts::FRAC_PI_2);
            CGContext::draw_image(
                c,
                CGRect::new(
                    CGPoint::new(-width / 2., -height / 2.),
                    CGSize::new(width, height),
                ),
                Some(image),
            );
            finished(&context)
        }
        Step::Flip { vertical } => {
            let context = canvas(width as usize, height as usize)?;
            let c = Some(&*context);
            if *vertical {
                CGContext::translate_ctm(c, 0., height);
                CGContext::scale_ctm(c, 1., -1.);
            } else {
                CGContext::translate_ctm(c, width, 0.);
                CGContext::scale_ctm(c, -1., 1.);
            }
            CGContext::draw_image(c, whole(width, height), Some(image));
            finished(&context)
        }
        mark => drawn_on(image, |c, _| draw_mark(c, mark, (width, height))),
    }
}

/// Draws a mark on a context in the picture's top-left coordinates.
pub(super) fn draw_mark(c: &CGContext, step: &Step, picture: (f64, f64)) {
    let Some(frame) = step.frame(picture) else {
        return;
    };
    let turned = frame.rotation != 0.;
    if turned {
        // With y running down, a positive angle turns clockwise.
        let center = frame.center();
        CGContext::save_g_state(Some(c));
        CGContext::translate_ctm(Some(c), center[0], center[1]);
        CGContext::rotate_ctm(Some(c), frame.rotation.to_radians());
        CGContext::translate_ctm(Some(c), -center[0], -center[1]);
    }
    match step {
        Step::Crop { .. } | Step::Rotate { .. } | Step::Flip { .. } => {}
        Step::Pen {
            points,
            color,
            width,
            ..
        }
        | Step::Highlighter {
            points,
            color,
            width,
            ..
        } => {
            ink(c, *color, *width);
            stroke(c, points);
        }
        Step::Arrow {
            from,
            to,
            color,
            width,
            ..
        } => {
            ink(c, *color, *width);
            stroke(c, &[*from, *to]);
            let angle = (to[1] - from[1]).atan2(to[0] - from[0]);
            let barb = width * 4.;
            for side in [-0.5, 0.5_f64] {
                let wing = [
                    to[0] - barb * (angle + side).cos(),
                    to[1] - barb * (angle + side).sin(),
                ];
                stroke(c, &[wing, *to]);
            }
        }
        Step::Rectangle {
            rect, color, width, ..
        } => {
            ink(c, *color, *width);
            CGContext::stroke_rect(Some(c), cg_rect(*rect));
        }
        Step::Ellipse {
            rect, color, width, ..
        } => {
            ink(c, *color, *width);
            CGContext::stroke_ellipse_in_rect(Some(c), cg_rect(*rect));
        }
        Step::Redact { rect, .. } => {
            CGContext::set_rgb_fill_color(Some(c), 0., 0., 0., 1.);
            CGContext::fill_rect(Some(c), cg_rect(*rect));
        }
        Step::Text {
            text, size, color, ..
        } => {
            let rect = NSRect::new(
                NSPoint::new(frame.rect.x, frame.rect.y),
                NSSize::new(frame.rect.width + 1., frame.rect.height + 1.),
            );
            draw_text(c, rect, text, *size, *color);
        }
    }
    if turned {
        CGContext::restore_g_state(Some(c));
    }
}

fn styled(text: &str, size: f64, color: [f64; 4]) -> Retained<NSAttributedString> {
    let [r, g, b, a] = color;
    // SAFETY: the keys are the framework's own.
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

/// Where text falls, unturned. Without a `wrap` it wraps at the picture's right
/// edge, as a note is often longer than the room beside it. With hardly any room
/// there, it starts further left, so a long note isn't a column of letters.
pub(super) fn text_frame(
    at: [f64; 2],
    text: &str,
    size: f64,
    wrap: Option<f64>,
    picture: (f64, f64),
) -> Rect {
    let string = styled(text, size, [0., 0., 0., 1.]);
    let (x, room) = match wrap {
        Some(wrap) => (at[0], wrap),
        None => {
            let room = picture.0 - at[0];
            let x = if string.size().width > room && room < picture.0 / 4. {
                (picture.0 - string.size().width).max(picture.0 * 3. / 4.)
            } else {
                at[0]
            };
            (x, picture.0 - x)
        }
    };
    let measured = string.boundingRectWithSize_options_context(
        NSSize::new(room.max(1.), f64::MAX),
        NSStringDrawingOptions::UsesLineFragmentOrigin,
        None,
    );
    Rect {
        x,
        y: at[1],
        width: measured.size.width.ceil(),
        height: measured.size.height.ceil(),
    }
}

fn draw_text(context: &CGContext, rect: NSRect, text: &str, size: f64, color: [f64; 4]) {
    // The context outlives this, and is current only on this thread for the draw.
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(context, true);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    styled(text, size, color).drawInRect(rect);
    NSGraphicsContext::restoreGraphicsState_class();
}
