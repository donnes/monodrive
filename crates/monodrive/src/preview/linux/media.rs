//! Video and audio play through AVPlayer on macOS. Linux and Windows have no
//! player to host yet, so none is ever made.

use gpui::{Bounds, Pixels, Window};
use monodrive_core::edits::Clip;
use std::path::Path;

/// No player is ever made.
pub enum Player {}

impl Player {
    pub fn new(_path: &Path, _video: bool, _window: &Window) -> Option<Self> {
        None
    }

    pub fn place(&self, _bounds: Bounds<Pixels>, _window: &Window) {
        match *self {}
    }

    pub fn reframe(&self, _clips: &[Clip]) {
        match *self {}
    }

    pub fn hide(&self) {
        match *self {}
    }

    pub fn frame_ready(&self) -> bool {
        match *self {}
    }

    pub fn is_video(&self) -> bool {
        match *self {}
    }

    pub fn playing(&self) -> bool {
        match *self {}
    }

    pub fn toggle(&self, _range: Option<(f64, f64)>) {
        match *self {}
    }

    pub fn position(&self) -> f64 {
        match *self {}
    }

    pub fn duration(&self) -> Option<f64> {
        match *self {}
    }

    pub fn seek(&self, _seconds: f64) {
        match *self {}
    }

    pub fn muted(&self) -> bool {
        match *self {}
    }

    pub fn toggle_muted(&self) {
        match *self {}
    }

    pub fn silence(&self, _silenced: bool) {
        match *self {}
    }
}
