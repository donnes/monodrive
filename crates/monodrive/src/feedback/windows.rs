use super::{Haptic, Sound};
use gpui::{App, Global};

#[derive(Default)]
pub struct Feedback {}

impl Global for Feedback {}

pub fn haptic(_haptic: Haptic, _cx: &App) {}

pub fn sound(_sound: Sound, _cx: &App) {}
