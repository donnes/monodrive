use block2::RcBlock;
use gpui::{Pixels, Point, Window, point, px};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask};
use std::ptr::NonNull;

/// How the preview says to zoom, and to move a picture too.
pub(in crate::preview) const ZOOM: &str = "⌘ scroll or pinch to zoom";
pub(in crate::preview) const MOVE_OR_ZOOM: &str = "Drag to move · ⌘ scroll or pinch to zoom";

/// A trackpad pinch over the window, which GPUI doesn't report on macOS: each
/// one's magnification and where it happened. Dropping it stops listening.
pub(in crate::preview) struct Pinch {
    monitor: Retained<AnyObject>,
    events: async_channel::Receiver<(f32, Point<Pixels>)>,
}

impl Pinch {
    /// Each pinch's magnification and where it happened.
    pub(in crate::preview) fn events(&self) -> async_channel::Receiver<(f32, Point<Pixels>)> {
        self.events.clone()
    }
}

impl Drop for Pinch {
    fn drop(&mut self) {
        // SAFETY: this is the object `addLocalMonitor` returned.
        unsafe { NSEvent::removeMonitor(&self.monitor) };
    }
}

/// `None` without a window on the main thread, as in tests.
pub(in crate::preview) fn pinch(window: &Window) -> Option<Pinch> {
    MainThreadMarker::new()?;
    let view = crate::native_view::content_view(window)?;
    let (sender, events) = async_channel::unbounded();
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event, and runs this on the main thread.
        let found = unsafe { event.as_ref() };
        if let Some(mtm) = MainThreadMarker::new()
            && found
                .window(mtm)
                .is_some_and(|from| Some(from) == view.window())
        {
            let inside = view.convertPoint_fromView(found.locationInWindow(), None);
            let height = view.bounds().size.height;
            let y = if view.isFlipped() {
                inside.y
            } else {
                height - inside.y
            };
            let at = point(px(inside.x as f32), px(y as f32));
            let _ = sender.try_send((found.magnification() as f32, at));
        }
        event.as_ptr()
    });
    // SAFETY: the block copies itself, and `Drop` removes the monitor.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::Magnify, &handler)
    }?;
    Some(Pinch { monitor, events })
}
