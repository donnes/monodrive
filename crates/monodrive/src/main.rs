#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use monodrive_core::mcp::Profile;

fn main() {
    #[cfg(windows)]
    if std::env::var_os("HOME").is_none()
        && let Some(profile) = std::env::var_os("USERPROFILE")
    {
        // SAFETY: nothing else runs yet, so no other thread reads the environment.
        unsafe { std::env::set_var("HOME", profile) };
    }
    monodrive_core::seed_dev_support();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("mcp") => {
            let profile = match args.get(1..).unwrap_or_default() {
                [] => None,
                [flag, name] if flag == "--profile" => match Profile::parse(name) {
                    Some(profile) => Some(profile),
                    None => usage(),
                },
                _ => usage(),
            };
            if let Err(e) = monodrive_core::mcp::serve_stdio(profile) {
                eprintln!("monodrive mcp: {e}");
                std::process::exit(1);
            }
        }
        // The operation owner, started by the window or `mcp` when needed.
        Some("ops") => std::process::exit(monodrive_core::ops::run_owner()),
        Some("--version" | "-V") => println!("Monodrive {}", monodrive_core::VERSION),
        Some(other) if other.starts_with('-') => usage(),
        // Relative to where it was started, and without `..`: the window
        // and the owner only take absolute paths, and the path bar shows it.
        folder => {
            monodrive_core::log_to_file();
            monodrive::run(folder.map(|folder| {
                let folder = monodrive_core::expand_home(folder);
                resolve(&folder).unwrap_or(folder)
            }))
        }
    }
}

#[cfg(unix)]
fn resolve(folder: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::canonicalize(folder).or_else(|_| std::path::absolute(folder))
}

/// `canonicalize` gives `\\?\C:\…` on Windows, which the path bar would show.
#[cfg(windows)]
fn resolve(folder: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::path::absolute(folder)
}

fn usage() -> ! {
    eprintln!(
        "usage: monodrive [folder] | monodrive mcp [--profile core|all] | monodrive --version"
    );
    std::process::exit(2);
}
