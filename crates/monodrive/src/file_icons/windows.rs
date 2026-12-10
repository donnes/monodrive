use super::Art;
use gpui::RenderImage;

/// Never asked: `SYSTEM_ICONS` keeps every look flat on Windows.
pub(super) fn draw_art(_art: &Art, _pixels: u32) -> Option<RenderImage> {
    None
}
