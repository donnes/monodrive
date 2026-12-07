//! Icons from the desktop's icon theme, as the freedesktop.org Icon Theme
//! specification lays it out: the theme the desktop chose, the themes it
//! inherits, then Adwaita and hicolor. SVGs draw through resvg.

use super::Art;
use gpui::RenderImage;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(super) fn draw_art(art: &Art, pixels: u32) -> Option<RenderImage> {
    let names = match art {
        Art::Type(extension) => {
            let name = format!("file.{extension}");
            monodrive_core::apps::icon_names(Path::new(&name))
        }
        Art::Folder => vec!["folder".to_owned()],
        Art::Path(path) => path_icon_names(path),
    };
    let file = names.iter().find_map(|name| themes().find(name))?;
    draw_file(&file, pixels)
}

/// A folder's own icon where it's one the desktop names, as Home and
/// Downloads are, else a folder's; a link's is what it leads to.
fn path_icon_names(path: &Path) -> Vec<String> {
    let Ok(meta) = std::fs::metadata(path) else {
        return vec!["text-x-generic".to_owned()];
    };
    if !meta.is_dir() {
        return monodrive_core::apps::icon_names(path);
    }
    let special = special_folders()
        .iter()
        .find(|(folder, _)| folder == path)
        .map(|(_, name)| (*name).to_owned());
    special.into_iter().chain(["folder".to_owned()]).collect()
}

/// The home folder and the XDG user folders, with their icons' names.
fn special_folders() -> &'static [(PathBuf, &'static str)] {
    static FOLDERS: OnceLock<Vec<(PathBuf, &'static str)>> = OnceLock::new();
    FOLDERS.get_or_init(|| {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        let dirs = user_dirs(&home);
        let named = |key: &str, fallback: &str| {
            dirs.get(key)
                .cloned()
                .unwrap_or_else(|| home.join(fallback))
        };
        vec![
            (home.clone(), "user-home"),
            (named("DESKTOP", "Desktop"), "user-desktop"),
            (named("DOCUMENTS", "Documents"), "folder-documents"),
            (named("DOWNLOAD", "Downloads"), "folder-download"),
            (named("MUSIC", "Music"), "folder-music"),
            (named("PICTURES", "Pictures"), "folder-pictures"),
            (named("VIDEOS", "Videos"), "folder-videos"),
            (named("TEMPLATES", "Templates"), "folder-templates"),
            (named("PUBLICSHARE", "Public"), "folder-publicshare"),
        ]
    })
}

/// `~/.config/user-dirs.dirs`, as `xdg-user-dirs` writes it.
fn user_dirs(home: &Path) -> HashMap<String, PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let Ok(text) = std::fs::read_to_string(config.join("user-dirs.dirs")) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim().strip_prefix("XDG_")?.strip_suffix("_DIR")?;
            let value = value.trim().trim_matches('"');
            let path = match value.strip_prefix("$HOME") {
                Some(rest) => home.join(rest.trim_start_matches('/')),
                None => PathBuf::from(value),
            };
            Some((key.to_owned(), path))
        })
        .collect()
}

/// Every icon in the themes searched, by name, the first theme's winning.
struct Themes(HashMap<String, PathBuf>);

impl Themes {
    fn find(&self, name: &str) -> Option<PathBuf> {
        self.0.get(name).cloned()
    }
}

fn themes() -> &'static Themes {
    static THEMES: OnceLock<Themes> = OnceLock::new();
    THEMES.get_or_init(|| {
        let bases = icon_bases();
        let mut order = Vec::new();
        let mut queue = vec![chosen_theme()];
        while let Some(theme) = queue.pop() {
            if order.contains(&theme) {
                continue;
            }
            let inherits = bases
                .iter()
                .find_map(|base| {
                    std::fs::read_to_string(base.join(&theme).join("index.theme")).ok()
                })
                .and_then(|index| {
                    index.lines().find_map(|line| {
                        line.strip_prefix("Inherits=").map(|list| {
                            list.split(',')
                                .map(|t| t.trim().to_owned())
                                .collect::<Vec<_>>()
                        })
                    })
                })
                .unwrap_or_default();
            order.push(theme);
            queue.extend(inherits.into_iter().rev());
        }
        for fallback in ["Adwaita", "hicolor"] {
            if !order.iter().any(|theme| theme == fallback) {
                order.push(fallback.to_owned());
            }
        }
        let mut icons = HashMap::new();
        for theme in &order {
            let mut found = HashMap::new();
            for base in &bases {
                index_theme(&base.join(theme), &mut found);
            }
            for (name, (_, path)) in found {
                icons.entry(name).or_insert(path);
            }
        }
        Themes(icons)
    })
}

/// Each icon in `theme`'s folders, keeping the best of each name: an SVG,
/// else the largest PNG. Symbolic icons are left out; they're one color.
fn index_theme(theme: &Path, found: &mut HashMap<String, (u32, PathBuf)>) {
    let mut folders = vec![(theme.to_path_buf(), 0u8)];
    while let Some((folder, depth)) = folders.pop() {
        let Ok(items) = std::fs::read_dir(&folder) else {
            continue;
        };
        for item in items.filter_map(Result::ok) {
            let path = item.path();
            if item.file_type().is_ok_and(|kind| kind.is_dir()) {
                if depth < 3 && !path.ends_with("symbolic") {
                    folders.push((path, depth + 1));
                }
                continue;
            }
            let (Some(stem), Some(extension)) = (
                path.file_stem().and_then(|stem| stem.to_str()),
                path.extension().and_then(|ext| ext.to_str()),
            ) else {
                continue;
            };
            if stem.ends_with("-symbolic") {
                continue;
            }
            let rank = match extension {
                "svg" => u32::MAX,
                "png" => folder_size(&path),
                _ => continue,
            };
            let better = found.get(stem).is_none_or(|(kept, _)| rank > *kept);
            if better {
                found.insert(stem.to_owned(), (rank, path));
            }
        }
    }
}

/// The pixel size a theme folder such as `48x48/mimetypes` or
/// `mimetypes/48` is for.
fn folder_size(icon: &Path) -> u32 {
    icon.ancestors()
        .skip(1)
        .take(2)
        .filter_map(|dir| dir.file_name()?.to_str())
        .find_map(|name| name.split(['x', '@']).next()?.parse().ok())
        .unwrap_or(1)
}

fn icon_bases() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.map(|home| home.join(".icons"))
        .into_iter()
        .chain(data_home.map(|dir| dir.join("icons")))
        .chain(data_dirs.split(':').map(|dir| Path::new(dir).join("icons")))
        .collect()
}

/// The icon theme the desktop chose, as GNOME's settings or GTK's own
/// file says.
fn chosen_theme() -> String {
    let from_gsettings = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\'')
                .to_owned()
        });
    let from_gtk = || {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let ini = std::fs::read_to_string(home.join(".config/gtk-3.0/settings.ini")).ok()?;
        ini.lines().find_map(|line| {
            let value = line.strip_prefix("gtk-icon-theme-name")?.trim_start();
            Some(value.strip_prefix('=')?.trim().to_owned())
        })
    };
    from_gsettings
        .filter(|theme| !theme.is_empty())
        .or_else(from_gtk)
        .unwrap_or_else(|| "Adwaita".into())
}

/// `file` drawn `pixels` square, centered, as premultiplied BGRA.
fn draw_file(file: &Path, pixels: u32) -> Option<RenderImage> {
    let mut buffer = if file.extension().is_some_and(|ext| ext == "svg") {
        let data = std::fs::read(file).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
        let size = tree.size();
        let scale = pixels as f32 / size.width().max(size.height());
        let dx = (pixels as f32 - size.width() * scale) / 2.;
        let dy = (pixels as f32 - size.height() * scale) / 2.;
        let transform = resvg::tiny_skia::Transform::from_row(scale, 0., 0., scale, dx, dy);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        image::RgbaImage::from_raw(pixels, pixels, pixmap.take())?
    } else {
        let picture = image::open(file).ok()?;
        let shrunk = picture.resize(pixels, pixels, image::imageops::FilterType::Lanczos3);
        let mut buffer = image::RgbaImage::new(pixels, pixels);
        let x = i64::from((pixels - shrunk.width()) / 2);
        let y = i64::from((pixels - shrunk.height()) / 2);
        image::imageops::overlay(&mut buffer, &shrunk.into_rgba8(), x, y);
        for pixel in buffer.pixels_mut() {
            let alpha = u16::from(pixel.0[3]);
            for channel in &mut pixel.0[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        buffer
    };
    for pixel in buffer.pixels_mut() {
        gpui::swap_rgba_pa_to_bgra(&mut pixel.0);
    }
    Some(RenderImage::new(vec![image::Frame::new(buffer)]))
}
