use gpui::{App, Global};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSBitmapImageRepPropertyKey, NSPasteboard,
    NSPasteboardTypeFileURL, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, NSURL};
use std::path::PathBuf;

/// The pasteboard Copy and Paste use. `run` sets the general one; without
/// it, as in benchmarks, they do nothing.
pub struct Pasteboard(pub Retained<NSPasteboard>);
impl Global for Pasteboard {}

impl Pasteboard {
    pub fn general() -> Self {
        Self(NSPasteboard::generalPasteboard())
    }

    /// A pasteboard of its own, which nothing else reads.
    #[cfg(test)]
    pub fn unique() -> Self {
        Self(NSPasteboard::pasteboardWithUniqueName())
    }

    /// Replaces what's on the pasteboard with these files.
    pub fn write_files(&self, paths: &[PathBuf], _cx: &App) {
        let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
            .iter()
            .map(|path| {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                ProtocolObject::from_retained(url)
            })
            .collect();
        self.0.clearContents();
        self.0.writeObjects(&NSArray::from_retained_slice(&urls));
    }

    /// The files on the pasteboard, whichever app put them there.
    pub fn files(&self, _cx: &App) -> Vec<PathBuf> {
        files_on(&self.0)
    }
}

/// The files on `pasteboard`, as Copy or a service request carries them.
/// Finder's file reference URLs resolve to paths.
pub fn files_on(pasteboard: &NSPasteboard) -> Vec<PathBuf> {
    let Some(items) = pasteboard.pasteboardItems() else {
        return Vec::new();
    };
    // SAFETY: AppKit's constant, read once AppKit is loaded.
    let file_url = unsafe { NSPasteboardTypeFileURL };
    items
        .iter()
        .filter_map(|item| path_of(&*item.stringForType(file_url)?))
        .collect()
}

/// The path a `file://` URL's text names, resolving a file reference URL.
pub fn path_of(url: &NSString) -> Option<PathBuf> {
    let url = NSURL::URLWithString(url)?;
    Some(PathBuf::from(url.filePathURL()?.path()?.to_string()))
}

pub(super) fn png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(bytes))?;
    let options = NSDictionary::<NSBitmapImageRepPropertyKey, AnyObject>::new();
    // SAFETY: the properties are the dictionary type AppKit declares.
    let png =
        unsafe { image.representationUsingType_properties(NSBitmapImageFileType::PNG, &options) }?;
    Some(png.to_vec())
}
