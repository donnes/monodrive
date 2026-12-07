use super::{AirDrop, Discoverable};
use gpui::{Pixels, Point, Window};
use std::path::PathBuf;

impl AirDrop {
    pub fn read() -> Self {
        Self {
            me: String::new(),
            discoverable: None::<Discoverable>,
            live: false,
        }
    }
}

pub fn open_settings() {}

pub fn share(
    _paths: &[PathBuf],
    _window: &Window,
    _at: Point<Pixels>,
    _localsend: Option<Box<dyn Fn()>>,
) {
}

pub fn send(_paths: &[PathBuf]) -> Result<(), String> {
    Err("AirDrop is only on macOS.".into())
}
