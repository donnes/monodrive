//! Small OS-boundary asks for Blood's Linux desktop rules (and macOS's
//! LaunchServices asks where Blood runs cross-platform handler logic).
//! No parsing, choosing, sorting, wording or state machines live here.

use super::{Answer, Run, json};
#[cfg(target_os = "linux")]
use crate::{chooser, details, file_icons, platform, service::Event};
use monodrive_core::{
    cloud,
    disk::{self, Stamp},
    thumbnails,
    volumes::Volume,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

#[derive(Clone, Copy, Deserialize)]
pub(super) enum RunHow {
    Read,
    /// Waits for it to end, without its output.
    Quiet,
    Detached,
}

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Values of environment variables, in the same order.
    Env {
        keys: Vec<String>,
    },
    /// Walks each root directory for files whose extension is in `exts` (or all
    /// files when `exts` is empty), up to `max_depth` nested directories,
    /// skipping directories whose file name is in `skip_dirs`.
    WalkFiles {
        roots: Vec<PathBuf>,
        #[serde(default)]
        exts: Vec<String>,
        max_depth: Option<u8>,
        #[serde(default)]
        skip_dirs: Vec<String>,
        #[serde(default)]
        follow_dir_links: bool,
    },
    /// Direct entry names in each directory, or `None` if it couldn't be read.
    ReadEntries {
        dirs: Vec<PathBuf>,
    },
    /// Direct entry names in one directory, preserving the OS error.
    ReadEntriesTry {
        dir: PathBuf,
    },
    /// `stat` metadata (following links) for each path, or its OS error.
    Stat {
        paths: Vec<PathBuf>,
    },
    /// `lstat` metadata (not following links) for each path, or its OS error.
    Lstat {
        paths: Vec<PathBuf>,
    },
    /// `lstat` for one path, distinguishing `NotFound` from other errors.
    LstatOne {
        path: PathBuf,
    },
    /// Local wall-clock time as `[year, month, day, hour, minute, second]`.
    LocalTime,
    /// Exclusively creates `path` (`O_CREAT | O_EXCL`) and writes `content`.
    CreateNewWrite {
        path: PathBuf,
        content: String,
    },
    /// Renames `from` to `to` without replacing, updating `stamp`.
    RenameStamp {
        from: PathBuf,
        to: PathBuf,
        stamp: Stamp,
    },
    /// `std::path::absolute` for each path, or its OS error.
    Absolute {
        paths: Vec<PathBuf>,
    },
    /// Refuses any cloud placeholder among `paths`.
    RefusePlaceholders {
        paths: Vec<PathBuf>,
    },
    /// Runs `program` with `args`.
    Run {
        program: String,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        how: RunHow,
    },
    /// Reads a file's raw bytes as lossy UTF-8 (e.g. `/proc/self/mountinfo`).
    ReadLossy {
        path: PathBuf,
    },
    /// `(total, free)` bytes from `statvfs` for each path.
    StatVfs {
        paths: Vec<PathBuf>,
    },
    /// Decodes the first valid icon file in `paths` at `pixels` square and
    /// posts `Event::Picture` for this run.
    RenderIconFiles {
        paths: Vec<PathBuf>,
        pixels: u32,
    },
    /// Current process ID.
    Pid,
    /// Current user ID (`getuid`).
    Uid,
    /// System temp directory (`std::env::temp_dir`).
    TempDir,
    /// Process-unique monotonic counter (for thumbnail temp files).
    NextSeq,
    /// Whether each path is an executable file (`disk::executable`).
    Executable {
        paths: Vec<PathBuf>,
    },
    /// Whether `path` is writable by the current process (`access(W_OK)`).
    Writable {
        path: PathBuf,
    },
    /// Creates a directory (optionally recursive and with mode); returns
    /// `Ok(true)` if created, `Ok(false)` if it already existed, or `Err(msg)`.
    MkdirMode {
        path: PathBuf,
        #[serde(default)]
        recursive: bool,
        mode: Option<u32>,
    },
    /// Removes a Monodrive-managed temp/work directory if it exists.
    ClearDir {
        path: PathBuf,
    },
    /// Copies a Monodrive-managed binary/file to a staged path.
    CopyFile {
        from: PathBuf,
        to: PathBuf,
    },
    /// Atomically renames a staged update binary over `to`.
    RenameReplace {
        from: PathBuf,
        to: PathBuf,
    },
    /// Decodes `path` directly as a picture and encodes JPEG bytes.
    DecodeJpeg {
        path: PathBuf,
        side: u32,
    },
    /// Linux window picture direct path (PDF or decoded image); posts
    /// `Event::Picture` and returns `None` when done/skipped, or `Some(edge)`
    /// when Blood should run a freedesktop.org `.thumbnailer`.
    TryWindowPicture {
        path: PathBuf,
        edge: u32,
    },
    /// Posts `Event::Picture(None)` for this run.
    PostEmptyPicture,
    /// Runs a freedesktop.org thumbnailer with 20s timeout / cancellation,
    /// decodes `out_path`, cleans it up, and either returns raw JPEG bytes
    /// (`jpeg == true`) or posts `Event::Picture` (`jpeg == false`).
    RunThumbnailer {
        program: String,
        args: Vec<String>,
        out_path: PathBuf,
        side: u32,
        jpeg: bool,
        source: String,
    },
    /// Raw `std::env::current_exe()`.
    RawCurrentExe,
    /// Calls `org.freedesktop.FileManager1.ShowItems` on the session D-Bus.
    DbusShowItems {
        uris: Vec<String>,
        token: String,
    },
    /// Calls `org.freedesktop.portal.FileChooser.OpenFile` on the session D-Bus
    /// and returns chosen `file://` URIs, or `None` if cancelled.
    DbusPortalOpenFile {
        directory: bool,
        multiple: bool,
        prompt: String,
        title: String,
    },
    /// Atomically replaces `path` with `text`, creating parent directories.
    ReplaceFile {
        path: PathBuf,
        text: String,
    },
    /// Removes a Monodrive-managed config/service/record file.
    RemoveFile {
        path: PathBuf,
    },
    /// Renames `from` to `to` without replacing.
    RenameNew {
        from: PathBuf,
        to: PathBuf,
    },
    /// Claims or releases `org.freedesktop.FileManager1` and the portal bus name.
    DbusSyncFileBrowser {
        on: bool,
    },
    /// Delivers Blood's answer to a pending D-Bus FileChooser portal request.
    PortalReply {
        id: u64,
        code: u32,
        uris: Vec<String>,
        choices: Vec<(String, String)>,
        current_filter: Option<PortalFilterWire>,
    },
    /// Sends one message to a Hyprland IPC Unix socket with a 1s read timeout.
    HyprSocket {
        path: PathBuf,
        message: String,
    },
    /// macOS LaunchServices asks (used by cross-platform Blood handler logic).
    MacCanOpen {
        path: PathBuf,
    },
    MacDefaultFor {
        path: PathBuf,
    },
    MacOpenWith {
        files: Vec<PathBuf>,
        app: PathBuf,
    },
    MacMakeDefault {
        app: PathBuf,
        like: PathBuf,
    },
    MacWithBundleId {
        id: String,
    },
    /// macOS DiskArbitration asks (used by cross-platform Blood volume/eject logic).
    MacVolumes {
        hidden: bool,
    },
    MacUnmount {
        volume: Volume,
    },
}

#[derive(Deserialize)]
pub(super) struct PortalFilterWire {
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    name: String,
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    rules: Vec<(u32, String)>,
}

#[derive(Serialize)]
struct FileMeta {
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
    is_dir: bool,
    is_file: bool,
    is_symlink: bool,
    size: u64,
    mtime: i64,
}

impl From<std::fs::Metadata> for FileMeta {
    fn from(meta: std::fs::Metadata) -> Self {
        let kind = meta.file_type();
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            uid: meta.uid(),
            mode: meta.mode(),
            is_dir: kind.is_dir(),
            is_file: kind.is_file(),
            is_symlink: kind.is_symlink(),
            size: meta.len(),
            mtime: meta.mtime(),
        }
    }
}

#[derive(Serialize)]
enum LstatOut {
    Found { meta: FileMeta },
    NotFound,
    Err { error: String },
}

#[derive(Serialize)]
enum CreateWriteOut {
    Ok,
    Exists,
    OpenErr { error: String },
    WriteErr { error: String },
}

#[derive(Serialize)]
enum RenameStampOut {
    Ok { stamp: Stamp },
    Exists,
    Err { error: String },
}

#[derive(Serialize)]
struct RunOut {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
    not_found: bool,
    error: Option<String>,
}

#[cfg(target_os = "macos")]
#[derive(Serialize)]
struct MacApp {
    name: String,
    bundle_id: Option<String>,
    path: String,
}

#[cfg(target_os = "macos")]
impl From<monodrive_core::apps::App> for MacApp {
    fn from(app: monodrive_core::apps::App) -> Self {
        Self {
            name: app.name,
            bundle_id: app.bundle_id,
            path: app.path.to_string_lossy().into_owned(),
        }
    }
}

fn walk_one(
    root: &Path,
    exts: &[String],
    max_depth: Option<u8>,
    skip_dirs: &[String],
    follow_dir_links: bool,
) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![(root.to_path_buf(), 0u8)];
    while let Some((folder, depth)) = folders.pop() {
        let Ok(items) = std::fs::read_dir(&folder) else {
            continue;
        };
        for item in items.filter_map(Result::ok) {
            let path = item.path();
            let is_dir = item.file_type().is_ok_and(|kind| {
                kind.is_dir() || (follow_dir_links && kind.is_symlink() && path.is_dir())
            });
            if is_dir {
                let under_limit = max_depth.is_none_or(|limit| depth < limit);
                let skipped = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| skip_dirs.iter().any(|s| s == name));
                if under_limit && !skipped {
                    folders.push((path, depth + 1));
                }
                continue;
            }
            if !exts.is_empty() {
                let matches = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| exts.iter().any(|wanted| wanted == ext));
                if !matches {
                    continue;
                }
            }
            found.push(path.to_string_lossy().into_owned());
        }
    }
    found
}

fn read_entries(dir: &Path) -> Option<Vec<String>> {
    let items = std::fs::read_dir(dir).ok()?;
    Some(
        items
            .filter_map(Result::ok)
            .map(|item| item.file_name().to_string_lossy().into_owned())
            .collect(),
    )
}

fn run_command(program: &str, args: &[String], cwd: Option<&Path>, how: RunHow) -> RunOut {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if !matches!(how, RunHow::Read) {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    if matches!(how, RunHow::Detached) {
        return match cmd.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                RunOut {
                    ok: true,
                    code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    not_found: false,
                    error: None,
                }
            }
            Err(e) => RunOut {
                ok: false,
                code: None,
                stdout: String::new(),
                stderr: String::new(),
                not_found: e.kind() == io::ErrorKind::NotFound,
                error: Some(e.to_string()),
            },
        };
    }
    match cmd.output() {
        Ok(out) => RunOut {
            ok: out.status.success(),
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            not_found: false,
            error: None,
        },
        Err(e) => RunOut {
            ok: false,
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            not_found: e.kind() == io::ErrorKind::NotFound,
            error: Some(e.to_string()),
        },
    }
}

#[cfg(target_os = "linux")]
fn run_thumbnailer(
    program: &str,
    args: &[String],
    out_path: &Path,
    side: u32,
    source: &str,
    cancelled: &(impl Fn() -> bool + ?Sized),
) -> Result<thumbnails::Bitmap, String> {
    const PATIENCE: Duration = Duration::from_secs(20);
    const CHECK: Duration = Duration::from_millis(100);
    #[expect(
        clippy::disallowed_methods,
        reason = "the thumbnailer's own output file, never the user's"
    )]
    let forget = |p: &Path| {
        let _ = std::fs::remove_file(p);
    };
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't run {program}: {e}"))?;
    let (send, exited) = std::sync::mpsc::channel();
    let pid = child.id();
    std::thread::spawn(move || {
        disk::exited(pid);
        let _ = send.send(());
    });
    let began = std::time::Instant::now();
    let status = loop {
        if exited.recv_timeout(CHECK).is_ok() {
            break child.wait().map_err(|e| e.to_string())?;
        }
        let stopped = cancelled();
        if stopped || began.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            forget(out_path);
            return Err(if stopped {
                "cancelled".into()
            } else {
                format!("no thumbnail of {source} after 20 seconds")
            });
        }
    };
    let made = if status.success() {
        thumbnails::picture(out_path, side)
    } else {
        Err(format!("{program} made no thumbnail of {source}"))
    };
    forget(out_path);
    made
}

#[cfg(target_os = "linux")]
fn dbus_show_items(uris: &[String], token: &str) -> Result<(), String> {
    let bus = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    bus.call_method(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        Some("org.freedesktop.FileManager1"),
        "ShowItems",
        &(uris, token),
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn dbus_portal_open_file(
    directory: bool,
    multiple: bool,
    prompt: &str,
    title: &str,
) -> Result<Option<Vec<String>>, String> {
    use std::collections::HashMap;
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
    let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )
    .map_err(|e| e.to_string())?;
    let token = format!(
        "monodrive_pick_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let sender = conn
        .unique_name()
        .ok_or("No D-Bus unique name.")?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let request_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request_obj = ObjectPath::try_from(request_path.as_str()).map_err(|e| e.to_string())?;
    let req_proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        request_obj,
        "org.freedesktop.portal.Request",
    )
    .map_err(|e| e.to_string())?;
    let mut responses = req_proxy
        .receive_signal("Response")
        .map_err(|e| e.to_string())?;
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("directory", Value::from(directory));
    options.insert("multiple", Value::from(multiple));
    options.insert("accept_label", Value::from(prompt));
    let _: OwnedObjectPath = proxy
        .call("OpenFile", &("", title, options))
        .map_err(|e| e.to_string())?;
    let Some(signal) = responses.next() else {
        return Ok(None);
    };
    let (code, results): (u32, HashMap<String, OwnedValue>) =
        signal.body().deserialize().map_err(|e| e.to_string())?;
    if code != 0 {
        return Ok(None);
    }
    let uris: Vec<String> = results
        .get("uris")
        .and_then(|v| <Vec<String>>::try_from(v.clone()).ok())
        .unwrap_or_default();
    Ok(Some(uris))
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Env { keys } => json(
                &keys
                    .iter()
                    .map(|k| std::env::var(k).ok())
                    .collect::<Vec<_>>(),
            ),
            Self::WalkFiles {
                roots,
                exts,
                max_depth,
                skip_dirs,
                follow_dir_links,
            } => json(
                &roots
                    .iter()
                    .map(|root| walk_one(root, &exts, max_depth, &skip_dirs, follow_dir_links))
                    .collect::<Vec<_>>(),
            ),
            Self::ReadEntries { dirs } => {
                json(&dirs.iter().map(|dir| read_entries(dir)).collect::<Vec<_>>())
            }
            Self::ReadEntriesTry { dir } => {
                let res: Result<Vec<String>, String> = std::fs::read_dir(&dir)
                    .map(|items| {
                        items
                            .filter_map(Result::ok)
                            .map(|item| item.file_name().to_string_lossy().into_owned())
                            .collect()
                    })
                    .map_err(|e| e.to_string());
                json(&res)
            }
            Self::Stat { paths } => json(
                &paths
                    .iter()
                    .map(|p| {
                        std::fs::metadata(p)
                            .map(FileMeta::from)
                            .map_err(|e| e.to_string())
                    })
                    .collect::<Vec<_>>(),
            ),
            Self::Lstat { paths } => json(
                &paths
                    .iter()
                    .map(|p| {
                        std::fs::symlink_metadata(p)
                            .map(FileMeta::from)
                            .map_err(|e| e.to_string())
                    })
                    .collect::<Vec<_>>(),
            ),
            Self::LstatOne { path } => {
                let out = match std::fs::symlink_metadata(&path) {
                    Ok(meta) => LstatOut::Found {
                        meta: FileMeta::from(meta),
                    },
                    Err(e) if e.kind() == io::ErrorKind::NotFound => LstatOut::NotFound,
                    Err(e) => LstatOut::Err {
                        error: e.to_string(),
                    },
                };
                json(&out)
            }
            Self::LocalTime => {
                let (y, mo, d, h, mi, s) = disk::local_time();
                json(&[y as i64, mo as i64, d as i64, h as i64, mi as i64, s as i64])
            }
            Self::CreateNewWrite { path, content } => {
                let out = match File::options().write(true).create_new(true).open(&path) {
                    Ok(mut file) => match file.write_all(content.as_bytes()) {
                        Ok(()) => CreateWriteOut::Ok,
                        Err(e) => CreateWriteOut::WriteErr {
                            error: e.to_string(),
                        },
                    },
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => CreateWriteOut::Exists,
                    Err(e) => CreateWriteOut::OpenErr {
                        error: format!("{}: {e}", path.display()),
                    },
                };
                json(&out)
            }
            Self::RenameStamp { from, to, stamp } => {
                let out = match disk::shift_rename(&from, &to, stamp) {
                    Ok(now) => RenameStampOut::Ok { stamp: now },
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => RenameStampOut::Exists,
                    Err(e) => RenameStampOut::Err {
                        error: e.to_string(),
                    },
                };
                json(&out)
            }
            Self::Absolute { paths } => json(
                &paths
                    .iter()
                    .map(|p| {
                        if p.as_os_str().is_empty() {
                            Err("path is empty".into())
                        } else {
                            std::path::absolute(p)
                                .map(|a| a.to_string_lossy().into_owned())
                                .map_err(|e| format!("{}: {e}", p.display()))
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
            Self::RefusePlaceholders { paths } => {
                for path in &paths {
                    cloud::refuse_placeholder(path)?;
                }
                json(&())
            }
            Self::Run {
                program,
                args,
                cwd,
                how,
            } => json(&run_command(&program, &args, cwd.as_deref(), how)),
            Self::ReadLossy { path } => json(
                &std::fs::read(&path)
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            ),
            Self::StatVfs { paths } => {
                json(&paths.iter().map(|p| disk::capacity(p)).collect::<Vec<_>>())
            }
            Self::RenderIconFiles { paths, pixels } => {
                #[cfg(target_os = "linux")]
                {
                    let pic = file_icons::draw_files(&paths, pixels);
                    run.desk.replies.post(run.id, Event::Picture(pic));
                }
                #[cfg(not(target_os = "linux"))]
                let _ = (paths, pixels, run);
                json(&())
            }
            Self::Pid => json(&(std::process::id() as u64)),
            Self::Uid => json(&(disk::uid() as u64)),
            Self::TempDir => json(&std::env::temp_dir().to_string_lossy().into_owned()),
            Self::NextSeq => {
                static N: AtomicU64 = AtomicU64::new(0);
                json(&N.fetch_add(1, Ordering::Relaxed))
            }
            Self::Executable { paths } => json(
                &paths
                    .iter()
                    .map(|p| disk::executable(p))
                    .collect::<Vec<_>>(),
            ),
            Self::Writable { path } => json(&disk::writable(&path)),
            Self::MkdirMode {
                path,
                recursive,
                mode,
            } => {
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(recursive);
                if let Some(m) = mode {
                    builder.mode(m);
                }
                let res: Result<bool, String> = match builder.create(&path) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                    Err(e) => Err(e.to_string()),
                };
                json(&res)
            }
            Self::ClearDir { path } => {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "Only the updater's own downloads come here, never the user's files."
                )]
                let res = std::fs::remove_dir_all(&path);
                match res {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        Err(format!("{}: {e}", path.display()))
                    }
                    _ => json(&()),
                }
            }
            Self::CopyFile { from, to } => {
                std::fs::copy(&from, &to).map_err(|e| format!("{}: {e}", to.display()))?;
                json(&())
            }
            Self::RenameReplace { from, to } => {
                std::fs::rename(&from, &to).map_err(|e| format!("{}: {e}", to.display()))?;
                json(&())
            }
            Self::DecodeJpeg { path, side } => {
                let bitmap = thumbnails::picture(&path, side)?;
                thumbnails::jpeg(&bitmap)
            }
            Self::TryWindowPicture { path, edge } => {
                #[cfg(target_os = "linux")]
                {
                    match details::try_window_picture(&path, edge) {
                        Ok(pic) => {
                            run.desk.replies.post(run.id, Event::Picture(pic));
                            json(&None::<u32>)
                        }
                        Err(clamped) => json(&Some(clamped)),
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (path, edge, run);
                    json(&None::<u32>)
                }
            }
            Self::PostEmptyPicture => {
                #[cfg(target_os = "linux")]
                run.desk.replies.post(run.id, Event::Picture(None));
                #[cfg(not(target_os = "linux"))]
                let _ = run;
                json(&())
            }
            Self::RunThumbnailer {
                program,
                args,
                out_path,
                side,
                jpeg,
                source,
            } => {
                #[cfg(target_os = "linux")]
                {
                    let progress = &run.progress;
                    let bitmap =
                        run_thumbnailer(&program, &args, &out_path, side, &source, &|| {
                            progress.is_cancelled()
                        })?;
                    if jpeg {
                        thumbnails::jpeg(&bitmap)
                    } else {
                        run.desk
                            .replies
                            .post(run.id, Event::Picture(details::from_bitmap(bitmap)));
                        json(&())
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (program, args, out_path, side, jpeg, source, run);
                    Err("Linux only".into())
                }
            }
            Self::RawCurrentExe => json(
                &std::env::current_exe()
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| e.to_string()),
            ),
            Self::DbusShowItems { uris, token } => {
                #[cfg(target_os = "linux")]
                {
                    json(&dbus_show_items(&uris, &token).is_ok())
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (uris, token);
                    json(&false)
                }
            }
            Self::DbusPortalOpenFile {
                directory,
                multiple,
                prompt,
                title,
            } => {
                #[cfg(target_os = "linux")]
                {
                    json(&dbus_portal_open_file(directory, multiple, &prompt, &title))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (directory, multiple, prompt, title);
                    json(&Err::<Option<Vec<String>>, String>("Linux only".into()))
                }
            }
            Self::ReplaceFile { path, text } => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                }
                disk::replace_file(&path, text.as_bytes())
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                json(&())
            }
            Self::RemoveFile { path } => {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "a config, activation, record or staged file Monodrive manages, never the user's"
                )]
                std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                json(&())
            }
            Self::RenameNew { from, to } => {
                disk::rename_new(&from, &to).map_err(|e| format!("{}: {e}", from.display()))?;
                json(&())
            }
            Self::DbusSyncFileBrowser { on } => {
                #[cfg(target_os = "linux")]
                platform::sync_file_browser_bus(on);
                #[cfg(not(target_os = "linux"))]
                let _ = on;
                json(&())
            }
            Self::PortalReply {
                id,
                code,
                uris,
                choices,
                current_filter,
            } => {
                #[cfg(target_os = "linux")]
                chooser::reply(
                    id,
                    code,
                    uris,
                    choices,
                    current_filter.map(|f| chooser::RawFilter {
                        name: f.name,
                        rules: f.rules,
                    }),
                );
                #[cfg(not(target_os = "linux"))]
                let _ = (id, code, uris, choices, current_filter);
                json(&())
            }
            Self::HyprSocket { path, message } => {
                use std::io::{Read as _, Write as _};
                use std::os::unix::net::UnixStream;
                let reply = (|| -> Result<String, String> {
                    let mut sock = UnixStream::connect(&path).map_err(|e| e.to_string())?;
                    sock.set_read_timeout(Some(Duration::from_secs(1)))
                        .map_err(|e| e.to_string())?;
                    sock.write_all(message.as_bytes())
                        .map_err(|e| e.to_string())?;
                    let mut out = String::new();
                    sock.read_to_string(&mut out).map_err(|e| e.to_string())?;
                    Ok(out)
                })();
                json(&reply)
            }
            Self::MacCanOpen { path } => {
                #[cfg(target_os = "macos")]
                {
                    let apps: Vec<MacApp> = monodrive_core::apps::can_open(&path)
                        .into_iter()
                        .map(MacApp::from)
                        .collect();
                    json(&apps)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = path;
                    json(&Vec::<()>::new())
                }
            }
            Self::MacDefaultFor { path } => {
                #[cfg(target_os = "macos")]
                {
                    json(&monodrive_core::apps::default_for(&path).map(MacApp::from))
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = path;
                    json(&None::<()>)
                }
            }
            Self::MacOpenWith { files, app } => {
                #[cfg(target_os = "macos")]
                {
                    monodrive_core::apps::open_with(&files, &app)?;
                    json(&())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = (files, app);
                    Err("macOS only".into())
                }
            }
            Self::MacMakeDefault { app, like } => {
                #[cfg(target_os = "macos")]
                {
                    monodrive_core::apps::make_default(&app, &like)?;
                    json(&())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = (app, like);
                    Err("macOS only".into())
                }
            }
            Self::MacWithBundleId { id } => {
                #[cfg(target_os = "macos")]
                {
                    json(&monodrive_core::apps::with_bundle_id(&id).map(MacApp::from))
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = id;
                    json(&None::<()>)
                }
            }
            Self::MacVolumes { hidden } => {
                #[cfg(target_os = "macos")]
                {
                    let vols = if hidden {
                        monodrive_core::volumes::all()
                    } else {
                        monodrive_core::volumes::list()
                    };
                    json(&vols)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = hidden;
                    json(&Vec::<Volume>::new())
                }
            }
            Self::MacUnmount { volume } => {
                #[cfg(target_os = "macos")]
                {
                    monodrive_core::volumes::unmount(&volume)?;
                    json(&())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = volume;
                    Err("macOS only".into())
                }
            }
        }
    }
}
