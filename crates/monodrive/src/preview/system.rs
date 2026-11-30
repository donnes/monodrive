//! A file the preview has no reader for, drawn by Quick Look's view.

use crate::native_view::Host;
use gpui::{Bounds, Pixels, Window};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSRect, NSString, NSURL};
use objc2_quick_look_ui::{QLPreviewItem, QLPreviewView};
use std::path::{Path, PathBuf};

pub struct SystemView {
    host: Host<QLPreviewView>,
    shown: PathBuf,
}

impl SystemView {
    /// `None` without a window on the main thread, as in tests.
    pub fn new(window: &Window) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        // SAFETY: the designated initializer, on the main thread.
        let view =
            unsafe { QLPreviewView::initWithFrame(QLPreviewView::alloc(mtm), NSRect::ZERO) }?;
        Some(Self {
            host: Host::new(view, true, window)?,
            shown: PathBuf::new(),
        })
    }

    /// Call it from paint, on the main thread.
    pub fn show(&mut self, path: &Path, folder: bool, bounds: Bounds<Pixels>, window: &Window) {
        // Paint runs often, and setting the item reloads the file.
        if self.shown != path {
            let url = NSURL::fileURLWithPath_isDirectory(
                &NSString::from_str(&path.to_string_lossy()),
                folder,
            );
            let item: Retained<ProtocolObject<dyn QLPreviewItem>> =
                ProtocolObject::from_retained(url);
            // SAFETY: on the main thread, and a URL is a preview item.
            unsafe { self.host.view.setPreviewItem(Some(&item)) };
            self.shown = path.to_path_buf();
        }
        self.host.place(bounds, window);
    }

    pub fn hide(&self) {
        self.host.hide();
    }
}
