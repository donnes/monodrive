//! Open With from the registry's file associations: the programs registered
//! for a file's extension and its default, through the shell's
//! `AssocQueryString`. A registered app opens files through its ProgID, as
//! Explorer opens them, so packaged apps and commands with arguments work.

use super::App;
use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, S_OK};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::UI::Shell::{
    ASSOCF, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_NOTRUNCATE, ASSOCF_OPEN_BYEXENAME, ASSOCSTR,
    ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME, ASSOCSTR_PROGID, AssocQueryStringW,
    SEE_MASK_CLASSNAME, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// How an app is registered: by a ProgID, or by its program's name under
/// `HKEY_CLASSES_ROOT\Applications`.
#[derive(Clone, PartialEq, Eq)]
enum Registration {
    Class(String),
    Program(String),
}

impl Registration {
    fn id(&self) -> &str {
        match self {
            Self::Class(id) | Self::Program(id) => id,
        }
    }

    fn query(&self, what: ASSOCSTR) -> Option<Vec<u16>> {
        let flags = match self {
            Self::Class(_) => 0,
            Self::Program(_) => ASSOCF_OPEN_BYEXENAME,
        };
        query(flags, what, self.id())
    }

    /// The app, unless the shell can't name it or its program is gone.
    fn app(&self) -> Option<App> {
        let _apartment = Apartment::enter();
        let name = String::from_utf16_lossy(&self.query(ASSOCSTR_FRIENDLYAPPNAME)?);
        let path = match self.query(ASSOCSTR_EXECUTABLE) {
            Some(program) => {
                let program = PathBuf::from(std::ffi::OsString::from_wide(&program));
                program.is_file().then_some(program)?
            }
            // A packaged app, which the shell starts through COM.
            None if matches!(self, Self::Class(_)) => {
                Path::new("HKEY_CLASSES_ROOT").join(self.id())
            }
            None => return None,
        };
        Some(App {
            name,
            bundle_id: Some(self.id().to_string()),
            path,
        })
    }
}

/// The shell names programs and runs handlers through COM, which needs the
/// thread in an apartment.
struct Apartment(bool);

impl Apartment {
    fn enter() -> Self {
        // SAFETY: undone on drop when it succeeded.
        let result = unsafe {
            CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        Self(result >= 0)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the CoInitializeEx in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// What the shell's associations say about `assoc`, a ProgID, an
/// extension or a program's name.
fn query(flags: ASSOCF, what: ASSOCSTR, assoc: &str) -> Option<Vec<u16>> {
    let assoc = wide(assoc.as_ref());
    let flags = flags | ASSOCF_NOTRUNCATE | ASSOCF_INIT_IGNOREUNKNOWN;
    let mut len = 0;
    // SAFETY: `assoc` is NUL-terminated; a null buffer asks for its length.
    unsafe { AssocQueryStringW(flags, what, assoc.as_ptr(), null(), null_mut(), &mut len) };
    if len == 0 {
        return None;
    }
    let mut out = vec![0u16; len as usize];
    // SAFETY: `out` holds `len` characters.
    let result = unsafe {
        AssocQueryStringW(
            flags,
            what,
            assoc.as_ptr(),
            null(),
            out.as_mut_ptr(),
            &mut len,
        )
    };
    out.truncate(out.iter().position(|c| *c == 0).unwrap_or(out.len()));
    (result == S_OK && !out.is_empty()).then_some(out)
}

/// An open registry key.
struct Key(HKEY);

impl Key {
    fn open(root: HKEY, path: &str) -> Option<Self> {
        let path = wide(path.as_ref());
        let mut key = null_mut();
        // SAFETY: `path` is NUL-terminated and `key` receives the handle.
        let status = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) };
        (status == ERROR_SUCCESS).then_some(Self(key))
    }

    /// The names of its values, or of the keys under it.
    fn names(&self, keys: bool) -> Vec<String> {
        let mut names = Vec::new();
        // The longest name a value or key can have, and its NUL.
        let mut name = vec![0u16; 16_384];
        for index in 0.. {
            let mut len = name.len() as u32;
            // SAFETY: `name` holds `len` characters; nothing else is asked for.
            let status = unsafe {
                if keys {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &mut len,
                        null(),
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    )
                } else {
                    RegEnumValueW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &mut len,
                        null(),
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    )
                }
            };
            if status != ERROR_SUCCESS {
                break;
            }
            if len > 0 {
                names.push(String::from_utf16_lossy(&name[..len as usize]));
            }
        }
        names
    }

    /// The text of its value `name`.
    fn text(&self, name: &str) -> Option<String> {
        let name = wide(name.as_ref());
        let mut size = 0u32;
        // SAFETY: `name` is NUL-terminated; a null buffer asks for the size.
        let status = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let mut text = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: `text` holds `size` bytes.
        let status = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                text.as_mut_ptr().cast(),
                &mut size,
            )
        };
        text.truncate(text.iter().position(|c| *c == 0).unwrap_or(text.len()));
        (status == ERROR_SUCCESS && !text.is_empty()).then(|| String::from_utf16_lossy(&text))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is open and closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

/// `file`'s extension as the registry keys it, such as `.txt`.
fn extension(file: &Path) -> Option<String> {
    Some(format!(".{}", file.extension()?.to_str()?))
}

/// The registrations for files with `extension`, its default first: the
/// ProgIDs and programs it lists for Open With, its own and the user's,
/// and the programs listed for its kind of file, such as text.
fn registered(extension: &str) -> Vec<Registration> {
    let user = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{extension}");
    let names = |root, path: &str, keys| {
        Key::open(root, path)
            .map(|key| key.names(keys))
            .unwrap_or_default()
    };
    let mut classes: Vec<String> = default_class(extension).into_iter().collect();
    classes.extend(names(
        HKEY_CLASSES_ROOT,
        &format!(r"{extension}\OpenWithProgids"),
        false,
    ));
    classes.extend(names(
        HKEY_CURRENT_USER,
        &format!(r"{user}\OpenWithProgids"),
        false,
    ));
    let mut programs = names(
        HKEY_CLASSES_ROOT,
        &format!(r"{extension}\OpenWithList"),
        true,
    );
    if let Some(list) = Key::open(HKEY_CURRENT_USER, &format!(r"{user}\OpenWithList")) {
        programs.extend(
            list.names(false)
                .iter()
                .filter(|name| *name != "MRUList")
                .filter_map(|name| list.text(name)),
        );
    }
    if let Some(kind) =
        Key::open(HKEY_CLASSES_ROOT, extension).and_then(|key| key.text("PerceivedType"))
    {
        programs.extend(names(
            HKEY_CLASSES_ROOT,
            &format!(r"SystemFileAssociations\{kind}\OpenWithList"),
            true,
        ));
    }
    let mut all: Vec<Registration> = Vec::new();
    let found = classes
        .into_iter()
        .map(Registration::Class)
        .chain(programs.into_iter().map(Registration::Program));
    for registration in found {
        if !all
            .iter()
            .any(|seen| seen.id().eq_ignore_ascii_case(registration.id()))
        {
            all.push(registration);
        }
    }
    all
}

/// The ProgID that opens files with `extension`, the user's choice first.
fn default_class(extension: &str) -> Option<String> {
    query(0, ASSOCSTR_PROGID, extension).map(|id| String::from_utf16_lossy(&id))
}

/// The apps registered to open `file`, each once.
fn offered(file: &Path) -> Vec<(Registration, App)> {
    let Some(extension) = extension(file) else {
        return Vec::new();
    };
    let mut offered: Vec<(Registration, App)> = Vec::new();
    for registration in registered(&extension) {
        if let Some(app) = registration.app()
            && !offered.iter().any(|(_, seen)| seen.path == app.path)
        {
            offered.push((registration, app));
        }
    }
    offered
}

/// Every app registered to open `file`.
pub fn can_open(file: &Path) -> Vec<App> {
    offered(file).into_iter().map(|(_, app)| app).collect()
}

/// The app that opens `file` when it's double-clicked.
pub fn default_for(file: &Path) -> Option<App> {
    Registration::Class(default_class(&extension(file)?)?).app()
}

/// The app with this ProgID or program name, if it's registered.
pub fn with_bundle_id(id: &str) -> Option<App> {
    if id.is_empty() {
        return None;
    }
    Registration::Class(id.into())
        .app()
        .or_else(|| Registration::Program(id.into()).app())
}

/// Opens `files` in the app at `app`: through its registration for each
/// file's type, as Explorer does, or else by starting its program with
/// them. Waits for the shell, so call it off the UI thread.
pub fn open_with(files: &[PathBuf], app: &Path) -> Result<(), String> {
    let mut by_hand = Vec::new();
    for file in files {
        match offered(file)
            .into_iter()
            .find(|(_, offered)| offered.path == app)
        {
            Some((Registration::Class(class), _)) => shell_open(file, &class)
                .map_err(|e| format!("{}: it couldn't be opened: {e}", file.display()))?,
            _ => by_hand.push(file),
        }
    }
    if by_hand.is_empty() {
        return Ok(());
    }
    std::process::Command::new(app)
        .args(by_hand)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{}: it couldn't be opened: {e}", app.display()))
}

/// Opens `file` with the ProgID `class`'s default verb.
fn shell_open(file: &Path, class: &str) -> std::io::Result<()> {
    let (file, class) = (wide(file.as_os_str()), wide(class.as_ref()));
    // SAFETY: an all-zero SHELLEXECUTEINFOW is valid: no verb is the
    // default one, and null handles are none.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_CLASSNAME | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpFile = file.as_ptr();
    info.lpClass = class.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    let _apartment = Apartment::enter();
    // SAFETY: `info` and the strings it points to outlive the call.
    let opened = unsafe { ShellExecuteExW(&mut info) } != 0;
    let error = std::io::Error::last_os_error();
    if opened { Ok(()) } else { Err(error) }
}

/// Never offered: Windows protects each type's default with a hash only
/// Settings writes.
pub fn make_default(app: &Path, _like: &Path) -> Result<(), String> {
    Err(format!(
        "{}: Windows lets only Settings change the default app.",
        app.display()
    ))
}
