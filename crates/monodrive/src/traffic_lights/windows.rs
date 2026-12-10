//! Windows' window frame. With the title bar hidden, Windows still resizes
//! the window from its edges, rounds its corners and runs its buttons, but
//! the app draws them: each sits on a control area that Windows hit-tests
//! as its own Minimize, Maximize and Close.

use crate::theme::{self, content};
use gpui::prelude::*;
use gpui::{AnyElement, App, Div, Window, WindowControlArea, div, px};

/// Nothing sits at the title bar's left: the buttons are at its right.
pub const REACH: f32 = 0.;

pub fn pin(_window: &Window, _title_bar_height: f32) {}

const BUTTON: f32 = 24.;
const GLYPH: f32 = 10.;
/// Windows' own caption glyphs, on Windows 10 and 11.
const GLYPH_FONT: &str = "Segoe MDL2 Assets";

/// Windows blurs what shows through, as the window asks.
pub fn blurs(_window: &Window) -> bool {
    true
}

/// Windows rounds the window itself.
pub fn rounds(_window: &Window) -> bool {
    false
}

pub fn frame(root: Div, _window: &mut Window) -> AnyElement {
    root.into_any_element()
}

/// Where the title bar puts the window's buttons.
#[derive(Clone, Copy)]
pub enum Side {
    Left,
    Right,
}

/// Minimize, Maximize and Close, at the title bar's right.
pub fn buttons(side: Side, window: &Window, _cx: &App) -> Option<Div> {
    if matches!(side, Side::Left) {
        return None;
    }
    let maximized = window.is_maximized();
    let resizable = window.is_resizable();
    let buttons = [
        Some(("minimize", "Minimize", WindowControlArea::Min, "\u{E921}")),
        resizable.then(|| {
            if maximized {
                ("maximize", "Restore", WindowControlArea::Max, "\u{E923}")
            } else {
                ("maximize", "Maximize", WindowControlArea::Max, "\u{E922}")
            }
        }),
        Some(("close", "Close", WindowControlArea::Close, "\u{E8BB}")),
    ];
    Some(
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .children(buttons.into_iter().flatten().map(window_button)),
    )
}

fn window_button(
    (id, label, area, glyph): (&'static str, &'static str, WindowControlArea, &'static str),
) -> impl IntoElement {
    theme::tip_below(theme::circle_button(id, label, BUTTON), label)
        .debug_selector(move || format!("window-{id}"))
        .window_control_area(area)
        .bg(content(0.08))
        .hover(|s| s.bg(content(0.14)))
        .active(|s| s.bg(content(0.2)))
        .font_family(GLYPH_FONT)
        .text_size(px(GLYPH))
        .text_color(content(0.65))
        .child(glyph)
}
