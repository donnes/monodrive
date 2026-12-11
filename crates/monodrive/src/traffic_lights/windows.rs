//! Windows' window frame. With the title bar hidden, Windows still resizes
//! the window from its edges, rounds its corners and runs its buttons, but
//! the app draws them: each sits on a control area that Windows hit-tests
//! as its own Minimize, Maximize and Close.

use crate::theme::{self, content};
use gpui::prelude::*;
use gpui::{AnyElement, App, CursorStyle, Div, Role, Window, WindowControlArea, div, px};

/// Nothing sits at the title bar's left: the buttons are at its right.
pub const REACH: f32 = 0.;

/// The buttons meet the window's right edge, as Windows' own do.
pub const TRAILING: f32 = 0.;

pub fn pin(_window: &Window, _title_bar_height: f32) {}

/// Windows 11's caption buttons: as wide as this, and as tall as the bar.
const BUTTON_WIDTH: f32 = 46.;
const GLYPH: f32 = 10.;
/// Windows 11's caption glyphs, and Windows 10's where it lacks them.
fn glyph_font() -> &'static str {
    static FONT: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let fonts = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
        )
        .join("Fonts");
        if fonts.join("SegoeIcons.ttf").is_file() {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        }
    })
}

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

/// Minimize, Maximize and Close, flush with the title bar's top right
/// corner, drawn as Windows draws its own.
pub fn buttons(side: Side, window: &Window, _cx: &App) -> Option<Div> {
    if matches!(side, Side::Left) {
        return None;
    }
    let maximized = window.is_maximized();
    let resizable = window.is_resizable();
    let active = window.is_window_active();
    let buttons = [
        Some(("minimize", "Minimize", WindowControlArea::Min, "\u{E921}")),
        resizable.then_some(if maximized {
            (
                "maximize",
                "Restore Down",
                WindowControlArea::Max,
                "\u{E923}",
            )
        } else {
            ("maximize", "Maximize", WindowControlArea::Max, "\u{E922}")
        }),
        Some(("close", "Close", WindowControlArea::Close, "\u{E8BB}")),
    ];
    Some(
        div()
            .flex()
            .flex_shrink_0()
            .self_start()
            .h(px(theme::TITLE_BAR_HEIGHT))
            .children(
                buttons
                    .into_iter()
                    .flatten()
                    .map(|button| window_button(button, active)),
            ),
    )
}

fn window_button(
    (id, label, area, glyph): (&'static str, &'static str, WindowControlArea, &'static str),
    active: bool,
) -> impl IntoElement {
    let close = matches!(area, WindowControlArea::Close);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .debug_selector(move || format!("window-{id}"))
        .window_control_area(area)
        .cursor(CursorStyle::Arrow)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .w(px(BUTTON_WIDTH))
        .h_full()
        .font_family(glyph_font())
        .text_size(px(GLYPH))
        .text_color(content(if active { 1. } else { 0.55 }))
        .map(|d| {
            if close {
                d.hover(|s| s.bg(theme::danger_fill()).text_color(theme::on_danger()))
                    .active(|s| s.bg(theme::danger_fill()).text_color(theme::on_danger()))
            } else {
                d.hover(|s| s.bg(content(0.08)))
                    .active(|s| s.bg(content(0.14)))
            }
        })
        .child(glyph)
}
