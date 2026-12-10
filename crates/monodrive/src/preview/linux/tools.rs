//! Edit mode draws its marks with Core Graphics and exports video through
//! AVFoundation, so Linux and Windows have no tools: the preview never
//! enters it.

use super::{PreviewView, Zoom};
use gpui::{AnyElement, Bounds, Context, EventEmitter, IntoElement, Pixels, RenderImage, Window};
use monodrive_core::edits::Clip;
use monodrive_core::ops::{Outcome, Request};

/// Whether this platform has Edit mode.
pub const AVAILABLE: bool = false;

/// How a saved edit came out, for the window's toast and its Undo.
pub struct Saved(pub Result<(Request, Outcome), String>);

impl EventEmitter<Saved> for PreviewView {}

/// No edit is ever made.
pub(super) enum Edit {}

impl Edit {
    pub(super) fn sound_removed(&self) -> bool {
        match *self {}
    }

    pub(super) fn framing(&self) -> Vec<Clip> {
        match *self {}
    }
}

pub(super) fn image_size(image: &RenderImage) -> (f32, f32) {
    let size = image.size(0);
    (size.width.0 as f32, size.height.0 as f32)
}

pub(super) fn drop_images(edit: Edit, _cx: &mut gpui::App) {
    match edit {}
}

impl PreviewView {
    pub fn toggle_edit(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    pub fn escape(&mut self, _cx: &mut Context<Self>) -> bool {
        false
    }

    pub fn typing(&self) -> bool {
        false
    }

    pub fn editing(&self) -> bool {
        false
    }

    pub(super) fn saving(&self) -> bool {
        false
    }

    pub fn holding(&self) -> bool {
        false
    }

    pub fn delete_mark(&mut self, _window: &Window, _cx: &mut Context<Self>) -> bool {
        false
    }

    pub(super) fn editing_image(&self) -> bool {
        false
    }

    pub(super) fn edit_surface(&mut self, _window: &Window, _cx: &mut Context<Self>) -> AnyElement {
        gpui::Empty.into_any_element()
    }

    pub(super) fn edit_zoom(&mut self) -> Option<(Bounds<Pixels>, &mut Zoom)> {
        None
    }

    pub(super) fn edit_size(&self) -> Option<(f32, f32)> {
        None
    }

    pub(in crate::preview) fn edit_row(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    pub(in crate::preview) fn edit_error(&self) -> Option<gpui::Empty> {
        None
    }

    pub(in crate::preview) fn menu_open(&self) -> bool {
        false
    }

    pub(in crate::preview) fn trimmed(&self, _length: Option<f64>) -> Option<(f64, f64)> {
        None
    }

    pub fn trimming(&self) -> bool {
        false
    }

    pub fn apply_trim(&mut self, _cx: &mut Context<Self>) {}

    pub(in crate::preview) fn trim_bar(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    pub fn cropping(&self) -> bool {
        false
    }

    pub fn apply_crop(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
}
