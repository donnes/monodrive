//! An HTML file's page draws in WebKit on macOS. Linux and Windows have no
//! web view to host, so none is ever made.

use gpui::{Bounds, Pixels, Window};
use std::path::Path;

/// No page is ever made.
pub enum Page {}

impl Page {
    pub fn new(_path: &Path, _window: &Window) -> Option<Self> {
        None
    }

    pub fn hide(&self) {
        match *self {}
    }

    pub fn place(&self, _bounds: Bounds<Pixels>, _window: &Window) {
        match *self {}
    }
}
