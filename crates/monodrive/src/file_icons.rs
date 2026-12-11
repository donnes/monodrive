//! The icons the system's file manager shows, each rasterized at the pixels
//! it covers, off the UI thread: Finder's from `NSWorkspace` on macOS, the
//! desktop's icon theme on Linux, and Explorer's from the shell on Windows.
//! The Omarchy preset draws flat icons instead, as Omarchy's own apps do.
//!
//! Files share one icon per extension. Folders and links are drawn one by
//! one, since special folders, apps, packages and custom icons depend on the
//! path, and so are Windows' programs, shortcuts and icon files.

use crate::palettes::Syntax;
use crate::theme;
use gpui::{
    AnyElement, App, Asset, FontWeight, Global, Hsla, RenderImage, SharedString, Window, div, img,
    prelude::*, px,
};
use monodrive_core::entries::{Entry, Kind};

#[cfg_attr(target_os = "macos", path = "file_icons/macos.rs")]
#[cfg_attr(target_os = "linux", path = "file_icons/linux.rs")]
#[cfg_attr(windows, path = "file_icons/windows.rs")]
mod platform;
#[cfg(target_os = "macos")]
pub(crate) use platform::draw;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What an icon is drawn from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Art {
    /// Every file with this lowercase extension; empty for none.
    Type(String),
    /// This folder or link.
    Path(PathBuf),
    /// Any folder.
    Folder,
}

/// One icon at one size in device pixels.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Raster {
    art: Art,
    pixels: u32,
}

impl Asset for Raster {
    type Source = Raster;
    type Output = Option<Arc<RenderImage>>;

    // An `async fn` would hold the `&mut App` borrow; the asset cache needs
    // a future that outlives it.
    #[allow(clippy::manual_async_fn)]
    fn load(
        raster: Raster,
        _: &mut App,
    ) -> impl std::future::Future<Output = Self::Output> + Send + 'static {
        async move { platform::draw_art(&raster.art, raster.pixels).map(Arc::new) }
    }
}

/// The sizes drawn lately, newest first, and the icons drawn at each. The
/// list's size, the grid's and the inspector's, on a Retina and a plain
/// screen, fit in six;
/// dragging the grid size slider gives back the sizes it leaves behind.
#[derive(Default)]
struct Rasters {
    sizes: VecDeque<u32>,
    /// At each size, each icon and when it was last drawn.
    icons: HashMap<u32, HashMap<Art, u64>>,
    draws: u64,
}

impl Global for Rasters {}

const SIZES_KEPT: usize = 6;

/// Bytes of icons kept at each size, since every folder is its own icon:
/// about 21,000 list rows, or 160 of the grid's largest cells, more than a
/// screen shows.
const BYTES_KEPT: u64 = 64 * 1024 * 1024;

impl Rasters {
    /// The sizes `art` is kept at, most recent first.
    fn sizes_of(&self, art: &Art) -> Vec<u32> {
        self.sizes
            .iter()
            .copied()
            .filter(|pixels| {
                self.icons
                    .get(pixels)
                    .is_some_and(|icons| icons.contains_key(art))
            })
            .collect()
    }

    /// Notes a raster as drawn and returns the ones it pushed out: the
    /// least recently drawn past this size's budget, and every icon at the
    /// sizes no longer kept.
    fn draw(&mut self, raster: Raster) -> Vec<Raster> {
        let pixels = raster.pixels;
        if self.sizes.front() != Some(&pixels) {
            self.sizes.retain(|&kept| kept != pixels);
            self.sizes.push_front(pixels);
        }
        self.draws += 1;
        let icons = self.icons.entry(pixels).or_default();
        icons.insert(raster.art, self.draws);
        let fits = (BYTES_KEPT / (u64::from(pixels).pow(2) * 4).max(1)).max(1);
        let mut gone = Vec::new();
        while icons.len() as u64 > fits {
            let Some(oldest) = icons
                .iter()
                .min_by_key(|(_, drawn)| **drawn)
                .map(|(art, _)| art.clone())
            else {
                break;
            };
            icons.remove(&oldest);
            gone.push(Raster {
                art: oldest,
                pixels,
            });
        }
        let kept = SIZES_KEPT.min(self.sizes.len());
        for pixels in self.sizes.split_off(kept) {
            let icons = self.icons.remove(&pixels).unwrap_or_default();
            gone.extend(icons.into_keys().map(|art| Raster { art, pixels }));
        }
        gone
    }
}

/// The icon at `side` points, or an empty space of that size until it's
/// rasterized; the view draws again when it lands.
fn raster(
    art: Art,
    generic: Option<Art>,
    side: f32,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match shown(art, generic, side, window, cx) {
        Some(image) => img(image).size(px(side)).flex_shrink_0().into_any_element(),
        None => div().size(px(side)).flex_shrink_0().into_any_element(),
    }
}

/// What draws for `art` now: it, a kept size of it, or `generic` while it's
/// on its way, so a folder never seen before doesn't flash blank.
fn shown(
    art: Art,
    generic: Option<Art>,
    side: f32,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let raster = keep(art, side, window, cx);
    window
        .use_asset::<Raster>(&raster, cx)
        .flatten()
        .or_else(|| stand_in(&raster, cx))
        .or_else(|| {
            let generic = keep(generic?, side, window, cx);
            window.use_asset::<Raster>(&generic, cx).flatten()
        })
}

/// Notes the icon at `side` points as drawn, letting go of what that pushes
/// out, and returns it.
fn keep(art: Art, side: f32, window: &mut Window, cx: &mut App) -> Raster {
    let raster = Raster {
        art,
        pixels: (side * window.scale_factor()).ceil() as u32,
    };
    let gone = cx.default_global::<Rasters>().draw(raster.clone());
    for old in gone {
        let image = cx.fetch_asset::<Raster>(&old).flatten();
        cx.remove_asset::<Raster>(&old);
        if let Some(image) = image {
            cx.drop_image(image, Some(window));
        }
    }
    raster
}

/// Until a size lands, a kept size of the same icon stands in, so dragging
/// the size slider doesn't blank the icons.
fn stand_in(raster: &Raster, cx: &mut App) -> Option<Arc<RenderImage>> {
    let kept = cx.global::<Rasters>().sizes_of(&raster.art);
    kept.into_iter().find_map(|pixels| {
        let art = raster.art.clone();
        cx.fetch_asset::<Raster>(&Raster { art, pixels }).flatten()
    })
}

/// The icon `icon` draws, as it is now, for what can't wait for it, like a
/// drag's image: at `side` points, a kept size until that lands, or none.
/// Asking starts it rasterizing, so ask early.
pub fn image(
    entry: &Entry,
    side: f32,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let raster = keep(entry_art(entry), side, window, cx);
    cx.fetch_asset::<Raster>(&raster)
        .flatten()
        .or_else(|| stand_in(&raster, cx))
}

/// The icon Finder shows for an entry.
pub fn icon(entry: &Entry, side: f32, window: &mut Window, cx: &mut App) -> AnyElement {
    if theme::omarchy() && !is_app(entry) {
        return flat(entry.kind, &entry.path, side);
    }
    raster(entry_art(entry), generic_art(entry), side, window, cx)
}

/// An app keeps its own icon in every look: it's how people tell apps apart.
fn is_app(entry: &Entry) -> bool {
    crate::workspace::is_package(&entry.path)
        || entry
            .path
            .extension()
            .is_some_and(|extension| extension == "desktop")
}

/// What a folder, package or program looks like before its own icon is
/// drawn: most folders look like any folder, and an app like any app.
fn generic_art(entry: &Entry) -> Option<Art> {
    match entry.kind {
        Kind::Dir if !crate::workspace::is_package(&entry.path) => Some(Art::Folder),
        Kind::Dir => Some(by_extension(&entry.path)),
        _ if own_icon(&entry.path) => Some(by_extension(&entry.path)),
        _ => None,
    }
}

fn entry_art(entry: &Entry) -> Art {
    match entry.kind {
        Kind::Dir | Kind::Link => Art::Path(entry.path.clone()),
        Kind::File | Kind::Other if own_icon(&entry.path) => Art::Path(entry.path.clone()),
        Kind::File | Kind::Other => by_extension(&entry.path),
    }
}

/// Explorer draws each program, shortcut and icon file with its own picture.
fn own_icon(path: &Path) -> bool {
    cfg!(windows)
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                ["exe", "lnk", "ico", "url"]
                    .iter()
                    .any(|own| extension.eq_ignore_ascii_case(own))
            })
}

/// The icon for what an item is, without looking on the disk: for an
/// archive's entries or a server's, which aren't there.
pub fn kind_icon(
    kind: Kind,
    path: &Path,
    side: f32,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if theme::omarchy() {
        return flat(kind, path, side);
    }
    let art = match kind {
        Kind::Dir => Art::Folder,
        Kind::File | Kind::Link | Kind::Other => by_extension(path),
    };
    raster(art, None, side, window, cx)
}

/// A flat icon `side` across, as Omarchy's apps draw files: a folder's
/// shape, or a page with its type on a badge in the palette's color for it.
fn flat(kind: Kind, path: &Path, side: f32) -> AnyElement {
    let frame = div()
        .size(px(side))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center();
    if kind == Kind::Dir {
        return frame
            .child(
                div()
                    .w(px(side * 0.4))
                    .h(px(side * 0.1))
                    .self_start()
                    .ml(px(side * 0.06))
                    // design: the thumbnail radius, on the folder's tab.
                    .rounded_t(px(theme::radius_thumb()))
                    .bg(theme::content(0.2)),
            )
            .child(
                div()
                    .w(px(side * 0.88))
                    .h(px(side * 0.62))
                    .rounded(px(theme::radius_thumb()))
                    .bg(theme::content(0.2)),
            )
            .into_any_element();
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_lowercase();
    // Under 24 pt a badge's letters can't be read, so it's only its color.
    let worded = side >= 24.;
    let badge = badge_color(&extension).map(|color| {
        div()
            .absolute()
            .left(px(-side * 0.08))
            .bottom(px(side * 0.12))
            .h(px(side * if worded { 0.2 } else { 0.24 }))
            .min_w(px(side * 0.4))
            .px(px(side * 0.04))
            .rounded(px(theme::radius_thumb()))
            .bg(color)
            .flex()
            .items_center()
            .justify_center()
            // design: a badge's letters scale with its icon.
            .text_size(px(side * 0.13))
            .font_weight(FontWeight::BOLD)
            .text_color(theme::pane_fill())
            .when(worded, |d| {
                d.child(SharedString::from(
                    extension.chars().take(4).collect::<String>().to_uppercase(),
                ))
            })
    });
    frame
        .child(
            div()
                .relative()
                .w(px(side * 0.72))
                .h(px(side * 0.9))
                .rounded(px(theme::radius_thumb()))
                .bg(theme::content(0.08))
                .border_1()
                .border_color(theme::content(0.12))
                .children(badge),
        )
        .into_any_element()
}

/// The palette's color for a kind of file, or None for a plain page.
fn badge_color(extension: &str) -> Option<Hsla> {
    let kind = match extension {
        "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "7z" | "rar" => Syntax::Meta,
        "pdf" => Syntax::Tag,
        "xlsx" | "xls" | "csv" | "ods" | "numbers" => Syntax::String,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "avif" | "svg" | "bmp" | "tiff"
        | "ico" => Syntax::Type,
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "mp3" | "wav" | "flac" | "ogg" | "m4a" => {
            Syntax::Keyword
        }
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "h" | "cpp" | "swift" | "kt"
        | "java" | "rb" | "sh" | "lua" | "zig" | "html" | "css" | "json" | "toml" | "yaml"
        | "yml" | "xml" => Syntax::Number,
        "md" | "txt" | "doc" | "docx" | "odt" | "rtf" | "pages" | "key" | "pptx" => {
            Syntax::Callable
        }
        _ => return None,
    };
    Some(theme::syntax(kind))
}

fn by_extension(path: &Path) -> Art {
    Art::Type(
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_lowercase(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(extension: &str, pixels: u32) -> Raster {
        Raster {
            art: Art::Type(extension.into()),
            pixels,
        }
    }

    #[test]
    fn sliding_the_size_gives_back_the_sizes_left_behind() {
        let mut rasters = Rasters::default();
        assert!(rasters.draw(at("rs", 32)).is_empty());
        assert!(rasters.draw(at("", 32)).is_empty());
        for pixels in [100, 102, 104, 106, 108] {
            assert!(rasters.draw(at("rs", pixels)).is_empty());
        }
        // Drawing the list's size again keeps it from being the oldest.
        assert!(rasters.draw(at("rs", 32)).is_empty());
        assert_eq!(rasters.draw(at("rs", 110)), vec![at("rs", 100)]);
        let mut gone = rasters.draw(at("rs", 112));
        gone.extend(rasters.draw(at("rs", 114)));
        assert_eq!(gone, vec![at("rs", 102), at("rs", 104)]);
        assert_eq!(rasters.sizes, [114, 112, 110, 32, 108, 106]);
        assert_eq!(rasters.icons[&32].len(), 2);
    }

    #[test]
    fn a_size_past_its_budget_gives_back_the_least_recently_drawn() {
        let mut rasters = Rasters::default();
        // Four icons of 16 MB fill the budget.
        for extension in ["a", "b", "c", "d"] {
            assert!(rasters.draw(at(extension, 2048)).is_empty());
        }
        assert!(rasters.draw(at("a", 2048)).is_empty());
        assert_eq!(rasters.draw(at("e", 2048)), vec![at("b", 2048)]);
        assert_eq!(rasters.icons[&2048].len(), 4);
    }

    /// Draws `art` and notes whether a picture showed.
    struct Probe {
        art: Art,
        showed: Option<bool>,
    }

    impl Render for Probe {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let image = shown(self.art.clone(), Some(Art::Folder), 32., window, cx);
            self.showed = Some(image.is_some());
            div()
        }
    }

    #[gpui::test]
    fn a_folder_draws_as_any_folder_until_its_own_icon_lands(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (seen, new) = (dir.path().join("seen"), dir.path().join("new"));
        std::fs::create_dir(&seen).unwrap();
        std::fs::create_dir(&new).unwrap();
        let (probe, cx) = cx.add_window_view(|_, _| Probe {
            art: Art::Path(seen),
            showed: None,
        });
        cx.run_until_parked();
        // The next frame draws a folder whose own icon hasn't been drawn yet.
        probe.update(cx, |probe, cx| {
            probe.art = Art::Path(new);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(probe.read_with(cx, |probe, _| probe.showed), Some(true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn finder_icons_draw_off_the_main_thread() {
        use super::platform::{draw, path_icon, type_icon};
        let app = path_icon(Path::new("/System/Applications/Calculator.app")).unwrap();
        for icon in [app, type_icon("pdf"), type_icon("")] {
            let image = draw(&icon, 64).unwrap();
            assert_eq!(image.size(0).width.0, 64);
            assert_eq!(image.size(0).height.0, 64);
            let middle = (32 * 64 + 32) * 4;
            assert_eq!(image.as_bytes(0).unwrap()[middle + 3], 255, "opaque");
        }
    }

    #[cfg(windows)]
    #[test]
    fn explorer_icons_draw_off_the_main_thread() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        for art in [
            Art::Path(windows.join("explorer.exe")),
            Art::Path(windows.clone()),
            Art::Type("txt".into()),
            Art::Type(String::new()),
            Art::Folder,
        ] {
            for pixels in [16, 32, 64, 128] {
                let image = super::platform::draw_art(&art, pixels).unwrap();
                assert_eq!(image.size(0).width.0, pixels as i32);
                assert_eq!(image.size(0).height.0, pixels as i32);
                let bytes = image.as_bytes(0).unwrap();
                let opaque = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[3] == 255);
                assert!(
                    opaque.count() > (pixels * pixels / 8) as usize,
                    "{art:?} at {pixels}"
                );
            }
        }
    }
}
