//! Shows the chosen icon in the Dock and the app switcher, and on the bundle in
//! Finder.

use crate::settings::{Settings, app_icon_png};
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage, NSWorkspace, NSWorkspaceIconCreationOptions};
use objc2_foundation::{NSBundle, NSData, NSString};
use std::path::{Path, PathBuf};

/// The icon `settings` choose; none for the one the app was built with.
pub(crate) fn chosen(settings: &Settings) -> Option<String> {
    let bundled = if monodrive_core::VERSION.contains("-blood") {
        Some("blood")
    } else if monodrive_core::DEV {
        None
    } else if monodrive_core::VERSION.contains("-nightly") {
        Some("nightly")
    } else {
        Some("classic")
    };
    settings
        .get::<Option<String>>("app_icon")
        .filter(|icon| Some(icon.as_str()) != bundled)
}

/// Shows `icon`, or the bundle's own. At `launch`, the bundle is written only
/// when an update has replaced it.
pub(crate) fn apply(icon: Option<String>, launch: bool) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let image = icon.as_deref().and_then(image);
        // SAFETY: nil is how AppKit restores the bundle's icon.
        unsafe { NSApplication::sharedApplication(main).setApplicationIconImage(image.as_deref()) };
        let Some(bundle) = bundle() else {
            return;
        };
        if !launch || image.is_some() != has_custom_icon(&bundle) {
            NSWorkspace::sharedWorkspace().setIcon_forFile_options(
                image.as_deref(),
                &NSString::from_str(&bundle.to_string_lossy()),
                NSWorkspaceIconCreationOptions::empty(),
            );
        }
    });
}

fn image(icon: &str) -> Option<Retained<NSImage>> {
    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(app_icon_png(icon)?))
}

/// The `.app` this process runs from; none when run from `target/` bare.
fn bundle() -> Option<PathBuf> {
    let path = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    (path.extension()? == "app").then_some(path)
}

/// Finder keeps a folder's custom icon in an `Icon\r` file inside it.
fn has_custom_icon(bundle: &Path) -> bool {
    bundle.join("Icon\r").exists()
}
