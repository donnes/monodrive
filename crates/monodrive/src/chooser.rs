//! Other apps' Open and Save dialogs. Apps ask xdg-desktop-portal for them,
//! and the portal hands each to the FileChooser backend `portals.conf`
//! names. While Monodrive is the default file browser it's first there, and
//! each dialog is a window with a bar that answers it (`browser/chooser.rs`).
//!
//! The portal reads `portals.conf` and the backends' `.portal` files only
//! when it starts, so switching restarts it. Before 1.20.1 it reads backends
//! from `/usr` alone, as Ubuntu 24.04's does, so the .deb and .rpm install
//! Monodrive's there, and a copy installed from the tarball answers dialogs
//! only where the portal also reads the user's own folder.

use monodrive_core::apps;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use zbus::object_server::ResponseDispatchNotifier;
use zbus::zvariant::{DeserializeDict, OwnedObjectPath, SerializeDict, Type};

/// The bus name the portal reaches the backend by, which Monodrive's
/// `.portal` file gives.
pub const NAME: &str = "org.freedesktop.impl.portal.desktop.monodrive";
/// Where every portal backend serves its interfaces.
pub const PATH: &str = "/org/freedesktop/portal/desktop";
/// How `portals.conf` names this backend: its `.portal` file's name.
const BACKEND: &str = "monodrive";
const INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";

/// The asking app's window, by the identifier the XDG desktop portal passes
/// for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForeignParent {
    /// The handle `zxdg_exporter_v2` gave the other app for its toplevel.
    Wayland(String),
    /// The other window's X11 id.
    X11(u32),
}

/// A dialog an app asked for.
pub struct Ask {
    /// What the app calls the dialog.
    pub title: String,
    pub mode: Mode,
    /// The accept button's label, when the app names it.
    pub accept: Option<String>,
    pub filters: Vec<Filter>,
    /// Which of `filters` applies at first.
    pub filter: usize,
    /// Where it opens.
    pub folder: Option<PathBuf>,
    /// The asking app's window, which the dialog's floats over.
    pub parent: Option<ForeignParent>,
    pub reply: Reply,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Open {
        multiple: bool,
        folders: bool,
    },
    Save {
        name: String,
    },
    /// A folder to save these files in, each a name and nothing more.
    SaveFiles {
        names: Vec<OsString>,
    },
}

/// Which files a dialog offers: files whose names match any of its patterns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub name: String,
    globs: Vec<String>,
}

impl Filter {
    pub fn new(name: impl Into<String>, globs: Vec<String>) -> Self {
        Self {
            name: name.into(),
            globs,
        }
    }

    pub fn globs(&self) -> &[String] {
        &self.globs
    }

    pub fn takes(&self, name: &str) -> bool {
        self.globs.iter().any(|glob| apps::name_matches(glob, name))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// `filter` is the index of the filter in use.
    Chose {
        paths: Vec<PathBuf>,
        filter: usize,
    },
    Cancelled,
    /// The app stopped asking.
    Ended,
}

/// Where a dialog's answer goes. Dropped unanswered, it cancels.
pub struct Reply {
    answer: async_channel::Sender<Answer>,
    /// Closes once the app has its answer, or stopped asking.
    done: async_channel::Receiver<()>,
}

impl Reply {
    /// A reply, where its answer arrives, and what closes it once dropped.
    pub fn new() -> (
        Self,
        async_channel::Receiver<Answer>,
        async_channel::Sender<()>,
    ) {
        let (answer, answered) = async_channel::bounded(1);
        let (alive, done) = async_channel::bounded(1);
        (Self { answer, done }, answered, alive)
    }

    pub fn give(&self, answer: Answer) {
        let _ = self.answer.try_send(answer);
    }

    /// What says once the app has its answer or stopped asking, when the
    /// dialog's window goes.
    pub fn done(&self) -> Done {
        Done(self.done.clone())
    }
}

/// Whether a dialog's answer is on its way to the app.
pub struct Done(async_channel::Receiver<()>);

impl Done {
    pub fn is_done(&self) -> bool {
        self.0.is_closed()
    }

    pub async fn wait(self) {
        let _ = self.0.recv().await;
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.give(Answer::Cancelled);
    }
}

static ASKS: LazyLock<(async_channel::Sender<Ask>, async_channel::Receiver<Ask>)> =
    LazyLock::new(async_channel::unbounded);

/// The dialogs apps ask for, as they arrive.
pub fn asked() -> async_channel::Receiver<Ask> {
    ASKS.1.clone()
}

/// A portal filter as it travels: its name, and patterns (0) or MIME types
/// (1).
type WireFilter = (String, Vec<(u32, String)>);
/// A choice an app offers: its ID, label, options and the default.
type Choice = (String, String, Vec<(String, String)>, String);

#[derive(Default, DeserializeDict, Type)]
#[zvariant(signature = "a{sv}", crate = "zbus::zvariant")]
struct Options {
    accept_label: Option<String>,
    multiple: Option<bool>,
    directory: Option<bool>,
    filters: Option<Vec<WireFilter>>,
    current_filter: Option<WireFilter>,
    choices: Option<Vec<Choice>>,
    current_folder: Option<Vec<u8>>,
    current_name: Option<String>,
    current_file: Option<Vec<u8>>,
    files: Option<Vec<Vec<u8>>>,
}

#[derive(Default, SerializeDict, Type)]
#[zvariant(signature = "a{sv}", crate = "zbus::zvariant")]
struct Results {
    uris: Option<Vec<String>>,
    choices: Option<Vec<(String, String)>>,
    current_filter: Option<WireFilter>,
}

/// The portal's FileChooser backend.
pub struct Portal;

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl Portal {
    async fn open_file(
        &self,
        handle: OwnedObjectPath,
        _app_id: &str,
        parent_window: &str,
        title: String,
        options: Options,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> ResponseDispatchNotifier<(u32, Results)> {
        let mode = Mode::Open {
            multiple: options.multiple.unwrap_or(false),
            folders: options.directory.unwrap_or(false),
        };
        let folder = options.current_folder.as_deref().map(path_of);
        ask(handle, title, parent_window, mode, folder, options, bus).await
    }

    async fn save_file(
        &self,
        handle: OwnedObjectPath,
        _app_id: &str,
        parent_window: &str,
        title: String,
        options: Options,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> ResponseDispatchNotifier<(u32, Results)> {
        let file = options.current_file.as_deref().map(path_of);
        let name = options
            .current_name
            .clone()
            .or_else(|| Some(file.as_ref()?.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let folder = options
            .current_folder
            .as_deref()
            .map(path_of)
            .or_else(|| Some(file?.parent()?.to_path_buf()));
        ask(
            handle,
            title,
            parent_window,
            Mode::Save { name },
            folder,
            options,
            bus,
        )
        .await
    }

    async fn save_files(
        &self,
        handle: OwnedObjectPath,
        _app_id: &str,
        parent_window: &str,
        title: String,
        options: Options,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> ResponseDispatchNotifier<(u32, Results)> {
        let names: Option<Vec<OsString>> = options
            .files
            .iter()
            .flatten()
            .map(|name| file_name(&path_of(name)))
            .collect();
        // A name that's a path would land outside the folder chosen.
        let Some(names) = names else {
            return ended();
        };
        let folder = options.current_folder.as_deref().map(path_of);
        ask(
            handle,
            title,
            parent_window,
            Mode::SaveFiles { names },
            folder,
            options,
            bus,
        )
        .await
    }
}

/// The portal's handle on one dialog, which it closes when the app stops
/// asking.
struct Request {
    answer: async_channel::Sender<Answer>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let _ = self.answer.try_send(Answer::Ended);
    }
}

/// Opens a dialog and answers the portal once it's answered: 0 with what was
/// chosen, 1 when the person cancelled, 2 when the app stopped asking.
async fn ask(
    handle: OwnedObjectPath,
    title: String,
    parent_window: &str,
    mode: Mode,
    folder: Option<PathBuf>,
    options: Options,
    bus: &zbus::Connection,
) -> ResponseDispatchNotifier<(u32, Results)> {
    let server = bus.object_server();
    let (reply, answered, alive) = Reply::new();
    let request = Request {
        answer: reply.answer.clone(),
    };
    // Another request on this handle would take its Close.
    if !server.at(&handle, request).await.unwrap_or(false) {
        return ended();
    }
    let mut wire = options.filters.unwrap_or_default();
    let filter = match options.current_filter {
        Some(current) if wire.is_empty() => {
            wire.push(current);
            0
        }
        Some(current) => wire.iter().position(|f| *f == current).unwrap_or(0),
        None => 0,
    };
    // Reads the MIME database, on zbus's thread.
    let filters = wire.iter().map(decode).collect();
    let ask = Ask {
        title,
        mode,
        accept: options.accept_label.as_deref().map(without_mnemonic),
        parent: parent_of(parent_window),
        filters,
        filter,
        folder,
        reply,
    };
    let answer = match ASKS.0.send(ask).await {
        Ok(()) => answered.recv().await.unwrap_or(Answer::Cancelled),
        Err(_) => Answer::Ended,
    };
    let _ = server.remove::<Request, _>(&handle).await;
    let (code, results) = match answer {
        Answer::Chose { paths, filter } => {
            let uris = paths
                .iter()
                .filter_map(|path| url::Url::from_file_path(path).ok())
                .map(String::from)
                .collect();
            let choices = options
                .choices
                .unwrap_or_default()
                .into_iter()
                .map(|(id, _, _, default)| (id, default))
                .collect();
            let results = Results {
                uris: Some(uris),
                choices: Some(choices),
                current_filter: wire.into_iter().nth(filter),
            };
            (0, results)
        }
        Answer::Cancelled => (1, Results::default()),
        Answer::Ended => (2, Results::default()),
    };
    // The window closes once the reply is on its way: a launch just for the
    // dialog quits with its last window.
    let (reply, sent) = ResponseDispatchNotifier::new((code, results));
    bus.executor()
        .spawn(
            async move {
                sent.await;
                drop(alive);
            },
            "chooser reply",
        )
        .detach();
    reply
}

fn decode((name, rules): &WireFilter) -> Filter {
    let globs = rules
        .iter()
        .flat_map(|(kind, rule)| match kind {
            0 => vec![rule.clone()],
            _ => apps::globs_for(rule),
        })
        .collect();
    Filter::new(name.clone(), globs)
}

/// The asking app's window, from the identifier the portal passes:
/// `wayland:<handle>` or `x11:<hex id>`, or nothing.
fn parent_of(window: &str) -> Option<ForeignParent> {
    match window.split_once(':')? {
        ("wayland", handle) if !handle.is_empty() => Some(ForeignParent::Wayland(handle.into())),
        ("x11", id) => u32::from_str_radix(id, 16).ok().map(ForeignParent::X11),
        _ => None,
    }
}

/// `path` when it's one file name, with no folder or `..` in it.
fn file_name(path: &Path) -> Option<OsString> {
    let mut parts = path.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None) => Some(name.to_owned()),
        _ => None,
    }
}

/// The reply to a request that can't be shown.
fn ended() -> ResponseDispatchNotifier<(u32, Results)> {
    ResponseDispatchNotifier::new((2, Results::default())).0
}

/// A path the portal sends as bytes, which may end in a NUL.
fn path_of(bytes: &[u8]) -> PathBuf {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

/// A GTK label without its mnemonic underscores: `_Open` is Open, and `__`
/// one underscore.
fn without_mnemonic(label: &str) -> String {
    let mut plain = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        match c {
            '_' => plain.extend(chars.next()),
            c => plain.push(c),
        }
    }
    plain
}

/// Brings the portal's dialogs in line with who opens folders, as Monodrive
/// launches: the first time it finds itself the default file browser it
/// takes them, as the switch would; while its entry stays in `portals.conf`
/// it keeps the files that entry names; and once another app opens folders it
/// gives them back. What the user changes in `portals.conf` after that is
/// theirs. The portal reads it all when it next starts.
pub fn reconcile(default: bool, exe: &Path) {
    let done = match (default, Record::read()) {
        (true, None) if reachable() => answer_dialogs(true, exe).map(drop),
        (true, Some(record)) if record.names_monodrive() => install_backend(exe),
        (false, Some(record)) if record.names_monodrive() => answer_dialogs(false, exe).map(drop),
        _ => Ok(()),
    };
    if let Err(why) = done {
        eprintln!("monodrive: couldn't hand apps' dialogs over: {why}");
    }
}

/// Whether apps' dialogs come to Monodrive: its entry leads the FileChooser
/// line of the `portals.conf` the portal reads.
pub fn registered() -> bool {
    config_files()
        .into_iter()
        .find_map(|file| std::fs::read_to_string(file).ok())
        .is_some_and(|conf| leads(&conf))
}

/// Which `portals.conf` Monodrive put its entry in, and, when it made that
/// file, what it held besides the entry, so it can go once it's back to
/// that. Kept in the support folder from the first time Monodrive takes the
/// dialogs; that it's there says it has.
struct Record {
    file: Option<PathBuf>,
    made_as: Option<String>,
}

impl Record {
    fn path() -> Option<PathBuf> {
        Some(monodrive_core::support_dir()?.join("file-chooser-blood"))
    }

    fn read() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path()?).ok()?;
        let (head, made_as) = match text.split_once('\n') {
            Some((head, rest)) => (head, Some(rest.to_owned())),
            None => (text.as_str(), None),
        };
        let file = match head.split_once(' ') {
            Some(("edited", path)) => Some(PathBuf::from(path)),
            Some(("made", path)) => Some(PathBuf::from(path)),
            _ => None,
        };
        let made_as = made_as.filter(|_| head.starts_with("made "));
        Some(Self { file, made_as })
    }

    fn write(&self) -> Result<(), String> {
        let Some(path) = Self::path() else {
            return Ok(());
        };
        let text = match (&self.file, &self.made_as) {
            (Some(file), Some(made_as)) => format!("made {}\n{made_as}", file.display()),
            (Some(file), None) => format!("edited {}", file.display()),
            (None, _) => String::new(),
        };
        write(&path, &text)
    }

    fn names_monodrive(&self) -> bool {
        self.file
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .is_some_and(|conf| leads(&conf))
    }
}

/// Puts Monodrive's backend where the portal finds it, unless a package
/// already did for every user, whose copies outlast none of them.
fn install_backend(exe: &Path) -> Result<(), String> {
    if installed_for_everyone() {
        return Ok(());
    }
    for (file, text) in backend_files(exe)? {
        write(&file, &text)?;
    }
    Ok(())
}

fn backend_files(exe: &Path) -> Result<[(PathBuf, String); 2], String> {
    let data = monodrive_core::data_home().ok_or("HOME isn't set.")?;
    Ok([
        (
            data.join(format!("xdg-desktop-portal/portals/{BACKEND}.portal")),
            format!("[portal]\nDBusName={NAME}\nInterfaces={INTERFACE};\n"),
        ),
        (
            data.join(format!("dbus-1/services/{NAME}.service")),
            service_for(exe),
        ),
    ])
}

/// Makes the portal hand apps' dialogs to Monodrive, or hands them back.
/// Says whether `portals.conf` changed, which takes the portal restarting.
pub fn answer_dialogs(on: bool, exe: &Path) -> Result<bool, String> {
    if on {
        install_backend(exe)?;
        let (file, made_as) = match config_files().into_iter().find(|file| file.exists()) {
            Some(file) => (file, None),
            None => {
                // Before 1.21.1 the portal reads the first `portals.conf` it
                // finds and nothing after it, so one of the user's own starts
                // as the one it read until now.
                let dir = config_dir().ok_or("HOME isn't set.")?;
                let (name, text) = match portal_version().is_some_and(|v| v >= (1, 21, 1)) {
                    true => None,
                    false => system_config(),
                }
                .unwrap_or_else(|| ("portals.conf".into(), EMPTY.into()));
                (dir.join(name), Some(text))
            }
        };
        let before = match &made_as {
            Some(text) => text.clone(),
            None => {
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?
            }
        };
        let after = with_chooser(&before, true);
        let changed = after != before || made_as.is_some();
        if changed {
            write_through(&file, &after)?;
        }
        let record = Record {
            file: Some(file),
            made_as,
        };
        record.write()?;
        return Ok(changed);
    }
    let record = Record::read();
    let files = match record.as_ref().and_then(|record| record.file.clone()) {
        Some(file) => vec![file],
        None => config_files(),
    };
    let mut changed = false;
    for file in files {
        let Ok(before) = std::fs::read_to_string(&file) else {
            continue;
        };
        let after = with_chooser(&before, false);
        if after == before {
            continue;
        }
        changed = true;
        let made_as = record.as_ref().and_then(|record| record.made_as.as_deref());
        let made_here = std::fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file());
        if made_as == Some(after.as_str()) && made_here {
            forget(&file)?;
        } else {
            write_through(&file, &after)?;
        }
    }
    if record.is_some() {
        Record {
            file: None,
            made_as: None,
        }
        .write()?;
    }
    for (file, text) in backend_files(exe)? {
        if std::fs::read_to_string(&file).is_ok_and(|now| now == text) {
            forget(&file)?;
        }
    }
    Ok(changed)
}

/// The `portals.conf` the portal reads when the user has none: the first,
/// in its order, of the system's, by name and what it says.
fn system_config() -> Option<(String, String)> {
    let config_dirs = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    let dirs = config_dirs
        .split(':')
        .map(PathBuf::from)
        .chain([PathBuf::from("/etc")])
        .chain(monodrive_core::data_home())
        .chain(system_data_dirs())
        .map(|dir| dir.join("xdg-desktop-portal"));
    for dir in dirs {
        for name in config_names() {
            if let Ok(text) = std::fs::read_to_string(dir.join(&name)) {
                return Some((name, text));
            }
        }
    }
    None
}

/// Whether the portal can hand apps' dialogs to Monodrive: a package put its
/// backend where every portal looks, or the portal also looks in the user's
/// own folder, as it has since 1.20.1. Runs the portal to ask its version,
/// once: call it off the UI thread.
pub fn reachable() -> bool {
    installed_for_everyone() || portal_version().is_some_and(|version| version >= (1, 20, 1))
}

fn system_data_dirs() -> Vec<PathBuf> {
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.split(':').map(PathBuf::from).collect()
}

/// Whether a package installed Monodrive's backend for every user.
fn installed_for_everyone() -> bool {
    system_data_dirs().iter().any(|dir| {
        dir.join(format!("xdg-desktop-portal/portals/{BACKEND}.portal"))
            .exists()
    })
}

/// The installed portal's version, from the binary its activation file
/// starts, asked once.
fn portal_version() -> Option<(u32, u32, u32)> {
    static VERSION: OnceLock<Option<(u32, u32, u32)>> = OnceLock::new();
    *VERSION.get_or_init(ask_portal_version)
}

fn ask_portal_version() -> Option<(u32, u32, u32)> {
    let exe = system_data_dirs().iter().find_map(|dir| {
        let service = dir.join("dbus-1/services/org.freedesktop.portal.Desktop.service");
        let text = std::fs::read_to_string(service).ok()?;
        let exec = text.lines().find_map(|line| line.strip_prefix("Exec="))?;
        Some(exec.split_whitespace().next()?.to_owned())
    })?;
    let out = std::process::Command::new(exe)
        .arg("--version")
        .output()
        .ok()?;
    version_in(&String::from_utf8_lossy(&out.stdout))
}

/// `1.20.3` in `xdg-desktop-portal 1.20.3`.
fn version_in(said: &str) -> Option<(u32, u32, u32)> {
    let mut parts = said.split_whitespace().last()?.split('.');
    let mut next = || parts.next()?.parse().ok();
    Some((next()?, next()?, next().unwrap_or(0)))
}

/// Starts the portal again, so it reads `portals.conf` and the backends.
/// Dialogs and screen shares open at the time end.
pub fn restart_portal() {
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "try-restart", "xdg-desktop-portal.service"])
        .status();
}

/// The activation file that starts Monodrive for a dialog.
fn service_for(exe: &Path) -> String {
    let exec = exe.to_string_lossy();
    let exec = if exec.contains(' ') {
        format!("\"{exec}\"")
    } else {
        exec.into_owned()
    };
    format!("[D-BUS Service]\nName={NAME}\nExec={exec} --file-chooser\n")
}

fn config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(config.join("xdg-desktop-portal"))
}

/// The user's `portals.conf` files in the order the portal reads them. The
/// first that exists is the one it uses.
fn config_files() -> Vec<PathBuf> {
    let Some(dir) = config_dir() else {
        return Vec::new();
    };
    config_names()
        .into_iter()
        .map(|name| dir.join(name))
        .collect()
}

/// What `portals.conf` goes by in a folder, in the order the portal looks:
/// one per desktop the session names, then the one for every desktop.
fn config_names() -> Vec<String> {
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    desktops
        .split(':')
        .filter(|desktop| !desktop.is_empty())
        .map(|desktop| format!("{}-portals.conf", desktop.to_lowercase()))
        .chain(["portals.conf".to_owned()])
        .collect()
}

/// Writes `text` to the `portals.conf` at `file`, or where it leads when
/// it's a link, as into a dotfiles checkout.
fn write_through(file: &Path, text: &str) -> Result<(), String> {
    let file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    write(&file, text)
}

/// Whether Monodrive leads the FileChooser backends in `conf`.
fn leads(conf: &str) -> bool {
    let line = conf.lines().find_map(|line| {
        let (name, value) = line.trim().split_once('=')?;
        (name.trim() == INTERFACE).then_some(value)
    });
    line.and_then(|value| value.split(';').map(str::trim).find(|b| !b.is_empty())) == Some(BACKEND)
}

const EMPTY: &str = "[preferred]\n";

/// `conf` with Monodrive first among its FileChooser backends, or with it
/// gone from them, and the rest as it was.
fn with_chooser(conf: &str, on: bool) -> String {
    let key = INTERFACE;
    let mut lines: Vec<String> = conf.lines().map(str::to_owned).collect();
    let mut group = None;
    let mut found = None;
    let mut in_preferred = false;
    for (ix, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_preferred = trimmed == "[preferred]";
            if in_preferred {
                group = Some(ix);
            }
        } else if in_preferred
            && let Some((name, value)) = trimmed.split_once('=')
            && name.trim() == key
        {
            found = Some((ix, value.trim().to_owned()));
        }
    }
    match (found, on) {
        (Some((_, value)), false) if !value.split(';').any(|b| b.trim() == BACKEND) => {
            return conf.to_owned();
        }
        (Some(_), true) if leads(conf) => return conf.to_owned(),
        (Some((ix, value)), _) => {
            let mut backends: Vec<&str> = value
                .split(';')
                .map(str::trim)
                .filter(|backend| !backend.is_empty() && *backend != BACKEND)
                .collect();
            if on {
                backends.insert(0, BACKEND);
            }
            if backends.is_empty() {
                lines.remove(ix);
            } else {
                lines[ix] = format!("{key}={}", backends.join(";"));
            }
        }
        (None, true) => {
            let line = format!("{key}={BACKEND}");
            match group {
                Some(ix) => lines.insert(ix + 1, line),
                None => {
                    lines.push("[preferred]".into());
                    lines.push(line);
                }
            }
        }
        (None, false) => return conf.to_owned(),
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn write(file: &Path, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(file).is_ok_and(|now| now == text) {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    monodrive_core::disk::replace_file(file, text.as_bytes())
        .map_err(|e| format!("{}: {e}", file.display()))
}

#[expect(
    clippy::disallowed_methods,
    reason = "a file Monodrive made for the portal and that's as it made it"
)]
fn forget(file: &Path) -> Result<(), String> {
    std::fs::remove_file(file).map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "org.freedesktop.impl.portal.FileChooser";

    #[test]
    fn monodrive_goes_first_and_leaves_the_rest_as_they_were() {
        let conf = format!("[preferred]\n{KEY}=folio;gtk\ndefault=hyprland;gtk\n");
        let on = with_chooser(&conf, true);
        assert_eq!(
            on,
            format!("[preferred]\n{KEY}=monodrive;folio;gtk\ndefault=hyprland;gtk\n")
        );
        assert_eq!(with_chooser(&on, true), on);
        assert_eq!(with_chooser(&on, false), conf);
    }

    #[test]
    fn a_line_monodrive_added_goes_with_it() {
        let conf = "[preferred]\ndefault=gtk\n";
        let on = with_chooser(conf, true);
        assert_eq!(on, format!("[preferred]\n{KEY}=monodrive\ndefault=gtk\n"));
        assert_eq!(with_chooser(&on, false), conf);
        assert_eq!(
            with_chooser("", true),
            format!("[preferred]\n{KEY}=monodrive\n")
        );
        assert_eq!(with_chooser(&with_chooser("", true), false), EMPTY);
    }

    #[test]
    fn only_the_preferred_group_counts() {
        let conf = format!("[other]\n{KEY}=gtk\n");
        assert_eq!(
            with_chooser(&conf, true),
            format!("[other]\n{KEY}=gtk\n[preferred]\n{KEY}=monodrive\n")
        );
    }

    #[test]
    fn versions_read_as_the_portal_says_them() {
        assert_eq!(version_in("xdg-desktop-portal 1.18.4\n"), Some((1, 18, 4)));
        assert!(version_in("xdg-desktop-portal 1.20.1").unwrap() >= (1, 20, 1));
        assert!(version_in("xdg-desktop-portal 1.20.0").unwrap() < (1, 20, 1));
        assert_eq!(version_in("xdg-desktop-portal 1.21"), Some((1, 21, 0)));
        assert_eq!(version_in(""), None);
    }

    #[test]
    fn labels_lose_their_mnemonics() {
        assert_eq!(without_mnemonic("_Open"), "Open");
        assert_eq!(without_mnemonic("Save __As"), "Save _As");
    }

    #[test]
    fn the_asking_window_is_read_as_the_portal_names_it() {
        assert_eq!(
            parent_of("wayland:abc-123"),
            Some(ForeignParent::Wayland("abc-123".into()))
        );
        assert_eq!(
            parent_of("x11:4a0000c"),
            Some(ForeignParent::X11(0x4a0000c))
        );
        assert_eq!(parent_of(""), None);
        assert_eq!(parent_of("x11:not-hex"), None);
        assert_eq!(parent_of("wayland:"), None);
    }

    #[test]
    fn names_to_save_are_names_and_never_paths() {
        assert_eq!(file_name(Path::new("a.txt")), Some(OsString::from("a.txt")));
        assert_eq!(file_name(Path::new("/etc/passwd")), None);
        assert_eq!(file_name(Path::new("../a.txt")), None);
        assert_eq!(file_name(Path::new("sub/a.txt")), None);
        assert_eq!(file_name(Path::new("..")), None);
        assert_eq!(file_name(Path::new("")), None);
    }

    #[test]
    fn handing_dialogs_back_leaves_a_line_without_monodrive_as_it_was() {
        let conf = format!("[preferred]\n{KEY} = gtk;\r\n");
        assert_eq!(with_chooser(&conf, false), conf);
        let first = format!("[preferred]\n{KEY}=monodrive;gtk;\n");
        assert_eq!(with_chooser(&first, true), first);
        assert!(leads(&first));
        assert!(!leads(&format!("[preferred]\n{KEY}=gtk;monodrive\n")));
    }

    #[test]
    fn paths_drop_the_nul_they_travel_with() {
        assert_eq!(path_of(b"/home/me\0"), PathBuf::from("/home/me"));
        assert_eq!(path_of(b"/home/me"), PathBuf::from("/home/me"));
    }
}
