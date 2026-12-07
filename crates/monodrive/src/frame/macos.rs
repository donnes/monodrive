use gpui::{App, Bounds, Pixels, Size, Window, point, px};
use objc2_foundation::{NSPoint, NSRect, NSSize};

/// Whether the app is the one in front, so a person sees its windows.
pub fn in_front() -> bool {
    objc2::MainThreadMarker::new()
        .is_some_and(|main| objc2_app_kit::NSApplication::sharedApplication(main).isActive())
}

pub(super) fn resize(part: Size<f32>, in_place: bool, window: &mut Window, cx: &App) {
    let Some(ns_window) = crate::traffic_lights::ns_window(window) else {
        return;
    };
    let Some(screen) = ns_window.screen() else {
        return;
    };
    // AppKit's y axis points up, but centering and keeping inside the screen
    // work the same either way.
    let at = in_place.then(|| bounds(ns_window.frame()));
    let fit = super::placed(bounds(screen.visibleFrame()), part, at);
    let rect = NSRect::new(
        NSPoint::new(fit.origin.x.as_f32().into(), fit.origin.y.as_f32().into()),
        NSSize::new(
            fit.size.width.as_f32().into(),
            fit.size.height.as_f32().into(),
        ),
    );
    // AppKit tells GPUI about the resize at once, which GPUI drops while
    // it's busy with this update, so the resize waits until it's done.
    cx.foreground_executor()
        .spawn(async move { ns_window.setFrame_display_animate(rect, true, false) })
        .detach();
}

fn bounds(rect: NSRect) -> Bounds<Pixels> {
    Bounds::new(
        point(px(rect.origin.x as f32), px(rect.origin.y as f32)),
        gpui::size(px(rect.size.width as f32), px(rect.size.height as f32)),
    )
}
