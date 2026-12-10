use super::Preview;

/// Windows has no system panel, so none is ever made.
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
