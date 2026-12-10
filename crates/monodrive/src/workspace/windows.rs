use super::Terminal;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Windows has no app picker here, so Open With offers no Other….
pub const PICKS_APPS: bool = false;

pub fn choose_app(done: Box<dyn FnOnce(Option<PathBuf>)>) {
    done(None);
}

/// Runs the `cmd` that starts the terminal without a console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Opens a console at each of `folders`, in the terminal Windows hosts
/// consoles in.
pub fn open_in_terminal(folders: &[PathBuf], terminal: &Terminal) -> Result<(), String> {
    if *terminal != Terminal::System {
        return Err(format!("{} isn't offered on Windows.", terminal.name()));
    }
    for folder in folders {
        let mut child = Command::new("cmd.exe")
            .args(["/c", "start", "", "/d"])
            .arg(folder)
            .arg("cmd.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{} couldn't start: {e}", terminal.name()))?;
        std::thread::spawn(move || child.wait());
    }
    Ok(())
}

/// Windows has no packages: a folder is always a folder.
pub fn is_package(_path: &Path) -> bool {
    false
}
