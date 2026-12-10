//! A file the preview has no reader for draws in Quick Look's view on
//! macOS. Linux and Windows have no such view, so none is ever made.

use gpui::{Bounds, Pixels, Window};
use std::path::Path;

/// No view is ever made.
pub enum SystemView {}

impl SystemView {
    pub fn new(_window: &Window) -> Option<Self> {
        None
    }

    pub fn show(&mut self, _path: &Path, _folder: bool, _bounds: Bounds<Pixels>, _window: &Window) {
        match *self {}
    }

    pub fn hide(&self) {
        match *self {}
    }
}
