use gpui::{Pixels, Point, Window};

/// GPUI reports no pinch on Linux, so none is ever heard.
pub(in crate::preview) enum Pinch {}

impl Pinch {
    pub(in crate::preview) fn events(&self) -> async_channel::Receiver<(f32, Point<Pixels>)> {
        match *self {}
    }
}

pub(in crate::preview) fn pinch(_window: &Window) -> Option<Pinch> {
    None
}
