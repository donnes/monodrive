use super::Terminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Whether there's a picker for any app, for Open With's Other…. Linux
/// has none.
pub const PICKS_APPS: bool = false;

/// Linux has no app picker, so Open With offers no Other….
pub fn choose_app(done: Box<dyn FnOnce(Option<PathBuf>)>) {
    done(None);
}

/// Opens a window of `terminal` at each of `folders`.
pub fn open_in_terminal(folders: &[PathBuf], terminal: &Terminal) -> Result<(), String> {
    for folder in folders {
        let at = folder.as_os_str();
        let mut command = match terminal {
            Terminal::System => Command::new("xdg-terminal-exec"),
            Terminal::Ghostty => {
                let mut command = Command::new("ghostty");
                command.arg(format!("--working-directory={}", folder.display()));
                command
            }
            Terminal::Alacritty => {
                let mut command = Command::new("alacritty");
                command.arg("--working-directory").arg(at);
                command
            }
            Terminal::Kitty => {
                let mut command = Command::new("kitty");
                command.arg("--directory").arg(at);
                command
            }
            Terminal::Foot => {
                let mut command = Command::new("foot");
                command.arg(format!("--working-directory={}", folder.display()));
                command
            }
            Terminal::Wezterm => {
                let mut command = Command::new("wezterm");
                command.args(["start", "--cwd"]).arg(at);
                command
            }
            Terminal::Apple | Terminal::Iterm | Terminal::Warp => {
                return Err(format!("{} runs only on macOS.", terminal.name()));
            }
        };
        let mut child = command
            .current_dir(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{} couldn't start: {e}", terminal.name()))?;
        // Reaped when it exits, so it never lingers as a zombie.
        std::thread::spawn(move || child.wait());
    }
    Ok(())
}

/// Linux has no packages: a folder is always a folder.
pub fn is_package(_path: &Path) -> bool {
    false
}
