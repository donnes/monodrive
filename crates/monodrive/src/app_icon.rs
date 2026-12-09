//! The looks Settings offers for Monodrive: each is an icon for the Dock,
//! the app switcher and Finder, picked from `assets/app-icons` on macOS, and
//! art behind the top of the sidebar, picked from `assets/sidebars` on both.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{Picture, apply};

use gpui::{Div, ImageSource, ObjectFit, Resource, div, img, prelude::*, px};
use monodrive_core::updates::Channel;
use serde::{Deserialize, Serialize};

/// The sidebar art's size, as its SVGs draw it: as wide as the sidebar gets.
const SIDEBAR_ART_WIDTH: f32 = 400.;
const SIDEBAR_ART_HEIGHT: f32 = 150.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppIcon {
    Classic,
    Nightly,
    Daylight,
    Aurora,
    Liftoff,
}

impl AppIcon {
    pub const ALL: [AppIcon; 5] = [
        AppIcon::Classic,
        AppIcon::Nightly,
        AppIcon::Daylight,
        AppIcon::Aurora,
        AppIcon::Liftoff,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AppIcon::Classic => "Classic",
            AppIcon::Nightly => "Nightly",
            AppIcon::Daylight => "Daylight",
            AppIcon::Aurora => "Aurora",
            AppIcon::Liftoff => "Liftoff",
        }
    }

    /// The icon this build was bundled with, or none for a dev build's
    /// blueprint.
    pub fn bundled() -> Option<Self> {
        if monodrive_core::DEV {
            None
        } else if Channel::default() == Channel::Nightly {
            Some(AppIcon::Nightly)
        } else {
            Some(AppIcon::Classic)
        }
    }

    /// Its art across the sidebar's top, at `scale` for a smaller sidebar,
    /// for a `relative` parent; Classic keeps the sidebar plain. The art is
    /// pinned to the right, where its own edge fades out, and as wide as the
    /// sidebar gets, so dragging only uncovers more.
    pub fn sidebar_art(self, light: bool, scale: f32) -> Option<Div> {
        let art = self.sidebar_art_path(light)?;
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(SIDEBAR_ART_HEIGHT * scale))
                .overflow_hidden()
                .child(
                    img(ImageSource::Resource(Resource::Embedded(art.into())))
                        .absolute()
                        .top_0()
                        .right_0()
                        .w(px(SIDEBAR_ART_WIDTH * scale))
                        .h(px(SIDEBAR_ART_HEIGHT * scale))
                        .object_fit(ObjectFit::Fill),
                ),
        )
    }

    /// Its art as a `crate::assets` path.
    fn sidebar_art_path(self, light: bool) -> Option<&'static str> {
        Some(match (self, light) {
            (AppIcon::Classic, _) => return None,
            (AppIcon::Nightly, false) => "sidebars/nightly-dark.svg",
            (AppIcon::Nightly, true) => "sidebars/nightly-light.svg",
            (AppIcon::Daylight, false) => "sidebars/daylight-dark.svg",
            (AppIcon::Daylight, true) => "sidebars/daylight-light.svg",
            (AppIcon::Aurora, false) => "sidebars/aurora-dark.svg",
            (AppIcon::Aurora, true) => "sidebars/aurora-light.svg",
            (AppIcon::Liftoff, false) => "sidebars/liftoff-dark.svg",
            (AppIcon::Liftoff, true) => "sidebars/liftoff-light.svg",
        })
    }
}
