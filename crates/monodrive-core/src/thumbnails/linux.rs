//! Pictures decoded by the `image` crate, and thumbnails of everything else
//! from the freedesktop.org thumbnailers installed in `share/thumbnailers`,
//! such as ffmpegthumbnailer's for video.

use super::{Bitmap, CHECK, PATIENCE};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `path` decoded, `side` pixels on its longer edge at most, the right way
/// up, never enlarged. Blocks, so call it off the UI thread.
pub fn picture(path: &Path, side: u32) -> Result<Bitmap, String> {
    use image::ImageDecoder as _;
    let cannot =
        |e: image::ImageError| format!("{} can't be read as a picture: {e}", path.display());
    let mut decoder = image::ImageReader::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .into_decoder()
        .map_err(cannot)?;
    let orientation = decoder.orientation().map_err(cannot)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(cannot)?;
    image.apply_orientation(orientation);
    Ok(bgra(&image, side))
}

/// The picture shrunk to `side` on its longer edge, as premultiplied BGRA.
fn bgra(image: &image::DynamicImage, side: u32) -> Bitmap {
    let image = if image.width().max(image.height()) > side {
        image.thumbnail(side, side)
    } else {
        image.clone()
    };
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let bytes = rgba
        .into_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[red, green, blue, alpha]| {
            let times = |c: u8| ((u16::from(c) * u16::from(alpha) + 127) / 255) as u8;
            [times(blue), times(green), times(red), alpha]
        })
        .collect();
    Bitmap {
        width,
        height,
        bytes,
    }
}

/// How big a thumbnailer draws: past this a PDF page takes seconds.
const THUMBNAILER_SIDE: u32 = 2048;

/// A picture of `path`, `side` pixels on its longer edge at most: decoded
/// directly when it's a picture, and otherwise from the thumbnailer that
/// says it handles the file's type, up to `THUMBNAILER_SIDE`. Blocks until it's ready, `cancelled`
/// returns true, or `PATIENCE` runs out, so call it off the UI thread.
pub fn generate(
    path: &Path,
    side: u32,
    cancelled: &(impl Fn() -> bool + ?Sized),
) -> Result<Bitmap, String> {
    if let Ok(bitmap) = picture(path, side) {
        return Ok(bitmap);
    }
    let side = side.min(THUMBNAILER_SIDE);
    let mime = crate::apps::mime_by_name(path)
        .ok_or_else(|| format!("no thumbnail of {}: its type isn't known", path.display()))?;
    let exec = thumbnailer(&mime)
        .ok_or_else(|| format!("no thumbnailer for {} ({mime})", path.display()))?;
    let out = private_dir()?.join(format!("thumbnail-{}-{}.png", std::process::id(), next()));
    let absolute = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let uri = format!(
        "file://{}",
        crate::disk::percent_encode(absolute.as_os_str().as_encoded_bytes())
    );
    let mut words = exec.split_whitespace().map(|word| match word {
        "%i" => absolute.to_string_lossy().into_owned(),
        "%u" => uri.clone(),
        "%o" => out.to_string_lossy().into_owned(),
        "%s" => side.to_string(),
        word => word.to_owned(),
    });
    let program = words.next().ok_or("an empty thumbnailer command")?;
    let mut child = std::process::Command::new(&program)
        .args(words)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't run {program}: {e}"))?;
    let (send, exited) = std::sync::mpsc::channel();
    let pid = child.id();
    std::thread::spawn(move || {
        crate::disk::exited(pid);
        let _ = send.send(());
    });
    let began = Instant::now();
    let status = loop {
        if exited.recv_timeout(CHECK).is_ok() {
            break child.wait().map_err(|e| e.to_string())?;
        }
        let stopped = cancelled();
        if stopped || began.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            forget(&out);
            return Err(if stopped {
                "cancelled".into()
            } else {
                format!("no thumbnail of {} after 20 seconds", path.display())
            });
        }
    };
    let made = if status.success() {
        picture(&out, side)
    } else {
        Err(format!("{program} made no thumbnail of {}", path.display()))
    };
    forget(&out);
    made
}

#[expect(
    clippy::disallowed_methods,
    reason = "the thumbnailer's own output file, never the user's"
)]
fn forget(out: &Path) {
    let _ = std::fs::remove_file(out);
}

/// A folder only this user can reach, for thumbnailers to write into: the
/// runtime folder's own, or one in the temp folder made private here.
fn private_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let dir = base.join(format!("monodrive-thumbnails-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if meta.is_dir() && meta.uid() == uid && meta.permissions().mode() & 0o077 == 0 {
        Ok(dir)
    } else {
        Err(format!(
            "{}: isn't a private folder of yours",
            dir.display()
        ))
    }
}

fn next() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The `Exec` line of the first thumbnailer whose program is installed and
/// that lists `mime`.
fn thumbnailer(mime: &str) -> Option<String> {
    thumbnailer_dirs()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter(|item| {
            item.path()
                .extension()
                .is_some_and(|ext| ext == "thumbnailer")
        })
        .filter_map(|item| std::fs::read_to_string(item.path()).ok())
        .find_map(|text| {
            let value = |key: &str| {
                text.lines()
                    .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                    .map(str::trim)
            };
            let handles = value("MimeType")?.split(';').any(|listed| listed == mime);
            let installed = value("TryExec").is_none_or(installed);
            (handles && installed).then(|| value("Exec").map(str::to_owned))?
        })
}

fn thumbnailer_dirs() -> impl Iterator<Item = PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(system.split(':').map(PathBuf::from).collect::<Vec<_>>())
        .map(|dir| dir.join("thumbnailers"))
}

fn installed(program: &str) -> bool {
    if program.contains('/') {
        return crate::disk::executable(Path::new(program));
    }
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| crate::disk::executable(&dir.join(program)))
    })
}
