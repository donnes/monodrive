use gpui::{Pixels, Point, Window};

/// How the preview says to zoom, and to move a picture too.
pub(in crate::preview) const ZOOM: &str = "Ctrl+scroll to zoom";
pub(in crate::preview) const MOVE_OR_ZOOM: &str = "Drag to move · Ctrl+scroll to zoom";

/// Pinches aren't heard on Windows yet: Ctrl+scroll zooms.
pub(in crate::preview) enum Pinch {}

impl Pinch {
    pub(in crate::preview) fn events(&self) -> async_channel::Receiver<(f32, Point<Pixels>)> {
        match *self {}
    }
}

pub(in crate::preview) fn pinch(_window: &Window) -> Option<Pinch> {
    None
}
