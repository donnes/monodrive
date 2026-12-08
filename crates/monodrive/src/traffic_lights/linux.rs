//! Linux's window frame. Compositors that draw it, such as KDE's and
//! Hyprland, also draw the buttons and blur what's behind the window. GNOME
//! leaves the frame to the app and blurs nothing, so there Monodrive draws
//! the buttons GNOME's button layout names, a shadow, rounded corners and
//! edges that resize the window, and paints itself opaque.

use crate::theme::{self, content};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, BoxShadow, Corners, CursorStyle, Decorations, Div, MouseButton, Pixels,
    ResizeEdge, Tiling, Window, WindowButton, WindowButtonLayout, div, hsla, point, px,
};

/// Nothing sits at the title bar's left on its own: buttons GNOME puts there
/// are part of the title bar's row.
pub const REACH: f32 = 0.;

pub fn pin(_window: &Window, _title_bar_height: f32) {}

/// How far the shadow reaches past the window's edge, which is also where a
/// press resizes it.
const SHADOW: f32 = 12.;
const BUTTON: f32 = 24.;
const GLYPH: f32 = 10.;

/// The frame is the app's to draw.
fn drawn_here(window: &Window) -> Option<Tiling> {
    match window.window_decorations() {
        Decorations::Client { tiling } => Some(tiling),
        Decorations::Server => None,
    }
}

/// Whether the compositor blurs what shows through the window.
pub fn blurs(window: &Window) -> bool {
    drawn_here(window).is_none()
}

/// The radii of the window's corners where the app draws its frame and the
/// window isn't tiled against an edge. A fill that reaches a corner rounds to
/// match, since GPUI clips children to rectangles.
pub fn corners(window: &Window) -> Corners<Pixels> {
    let Some(tiling) = drawn_here(window) else {
        return Corners::default();
    };
    let round = |a: bool, b: bool| px(if a || b { 0. } else { theme::RADIUS_CARD });
    Corners {
        top_left: round(tiling.top, tiling.left),
        top_right: round(tiling.top, tiling.right),
        bottom_left: round(tiling.bottom, tiling.left),
        bottom_right: round(tiling.bottom, tiling.right),
    }
}

/// The window's root, given the frame when the app draws it: rounded, with a
/// hairline and a shadow, and edges outside it that resize the window.
pub fn frame(root: Div, window: &mut Window) -> AnyElement {
    let Some(tiling) = drawn_here(window) else {
        return root.into_any_element();
    };
    window.set_client_inset(px(SHADOW));
    let radii = corners(window);
    window.set_client_corner_radii(radii);
    let reach = px(SHADOW);
    let edge = |id: &'static str, edge: ResizeEdge, cursor: CursorStyle| {
        div().id(id).absolute().cursor(cursor).on_mouse_down(
            MouseButton::Left,
            move |_, window, cx| {
                cx.stop_propagation();
                window.start_window_resize(edge);
            },
        )
    };
    let sides = [
        (
            !tiling.top,
            edge("resize-top", ResizeEdge::Top, CursorStyle::ResizeUpDown)
                .top_0()
                .left(reach)
                .right(reach)
                .h(reach),
        ),
        (
            !tiling.bottom,
            edge(
                "resize-bottom",
                ResizeEdge::Bottom,
                CursorStyle::ResizeUpDown,
            )
            .bottom_0()
            .left(reach)
            .right(reach)
            .h(reach),
        ),
        (
            !tiling.left,
            edge(
                "resize-left",
                ResizeEdge::Left,
                CursorStyle::ResizeLeftRight,
            )
            .left_0()
            .top(reach)
            .bottom(reach)
            .w(reach),
        ),
        (
            !tiling.right,
            edge(
                "resize-right",
                ResizeEdge::Right,
                CursorStyle::ResizeLeftRight,
            )
            .right_0()
            .top(reach)
            .bottom(reach)
            .w(reach),
        ),
        (
            !tiling.top && !tiling.left,
            edge(
                "resize-top-left",
                ResizeEdge::TopLeft,
                CursorStyle::ResizeUpLeftDownRight,
            )
            .top_0()
            .left_0()
            .size(reach),
        ),
        (
            !tiling.top && !tiling.right,
            edge(
                "resize-top-right",
                ResizeEdge::TopRight,
                CursorStyle::ResizeUpRightDownLeft,
            )
            .top_0()
            .right_0()
            .size(reach),
        ),
        (
            !tiling.bottom && !tiling.left,
            edge(
                "resize-bottom-left",
                ResizeEdge::BottomLeft,
                CursorStyle::ResizeUpRightDownLeft,
            )
            .bottom_0()
            .left_0()
            .size(reach),
        ),
        (
            !tiling.bottom && !tiling.right,
            edge(
                "resize-bottom-right",
                ResizeEdge::BottomRight,
                CursorStyle::ResizeUpLeftDownRight,
            )
            .bottom_0()
            .right_0()
            .size(reach),
        ),
    ];
    div()
        .relative()
        .size_full()
        .when(!tiling.top, |d| d.pt(reach))
        .when(!tiling.bottom, |d| d.pb(reach))
        .when(!tiling.left, |d| d.pl(reach))
        .when(!tiling.right, |d| d.pr(reach))
        .child(
            root.size_full()
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right)
                .border_1()
                .border_color(content(0.12))
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 0.35),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(SHADOW - 2.),
                    spread_radius: px(0.),
                    inset: false,
                }]),
        )
        .children(
            sides
                .into_iter()
                .filter_map(|(open, side)| open.then_some(side)),
        )
        .into_any_element()
}

/// Where the title bar puts the window's buttons.
#[derive(Clone, Copy)]
pub enum Side {
    Left,
    Right,
}

/// The buttons GNOME's layout puts on `side`, when the app draws them.
pub fn buttons(side: Side, window: &Window, cx: &App) -> Option<Div> {
    drawn_here(window)?;
    let layout = cx
        .button_layout()
        .unwrap_or_else(WindowButtonLayout::linux_default);
    let controls = window.window_controls();
    let maximized = window.is_maximized();
    let row = match side {
        Side::Left => layout.left,
        Side::Right => layout.right,
    };
    let buttons: Vec<_> = row
        .into_iter()
        .flatten()
        .filter(|button| match button {
            WindowButton::Minimize => controls.minimize,
            WindowButton::Maximize => controls.maximize,
            WindowButton::Close => true,
        })
        .map(|button| window_button(button, maximized))
        .collect();
    (!buttons.is_empty()).then(|| {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .children(buttons)
    })
}

fn window_button(button: WindowButton, maximized: bool) -> impl IntoElement {
    let label = match button {
        WindowButton::Minimize => "Minimize",
        WindowButton::Maximize if maximized => "Restore",
        WindowButton::Maximize => "Maximize",
        WindowButton::Close => "Close",
    };
    let ink = content(0.8);
    let glyph = match button {
        WindowButton::Minimize => div()
            .mt(px(GLYPH - 2.))
            .w(px(GLYPH))
            .h(px(1.5))
            .bg(ink)
            .into_any_element(),
        WindowButton::Maximize if maximized => div()
            .relative()
            .size(px(GLYPH))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .size(px(GLYPH - 3.))
                    .border(px(1.5))
                    .border_color(ink)
                    .rounded(px(1.5)),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .size(px(GLYPH - 3.))
                    .border(px(1.5))
                    .border_color(ink)
                    .rounded(px(1.5))
                    .bg(theme::shell_fill()),
            )
            .into_any_element(),
        WindowButton::Maximize => div()
            .size(px(GLYPH))
            .border(px(1.5))
            .border_color(ink)
            .rounded(px(1.5))
            .into_any_element(),
        WindowButton::Close => theme::icon("cancel-01", 12.)
            .text_color(ink)
            .into_any_element(),
    };
    theme::circle_button(button.id(), label, BUTTON)
        .debug_selector(move || format!("window-{}", button.id()))
        .cursor_pointer()
        .bg(content(0.08))
        .hover(|s| s.bg(content(0.14)))
        .active(|s| s.bg(content(0.2)))
        // A press here mustn't drag the window from the title bar under it.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, _| match button {
            WindowButton::Minimize => window.minimize_window(),
            WindowButton::Maximize => window.zoom_window(),
            WindowButton::Close => window.remove_window(),
        })
        .child(glyph)
}
