use super::Preview;

/// Only macOS has a system panel, so none is ever made here.
pub enum Panel {}

impl Panel {
    pub fn new(_window: &gpui::Window) -> Option<Self> {
        None
    }

    pub fn show(&self, _preview: &Preview, _cx: &gpui::App) {
        match *self {}
    }

    pub fn is_open(&self) -> bool {
        match *self {}
    }

    pub fn close(&self) {
        match *self {}
    }
}
