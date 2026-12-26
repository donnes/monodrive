//! The coding agents Settings connects to `monodrive mcp`: how to add the
//! server to each one, by hand or for the user, and whether it's there.

#[cfg(feature = "rules")]
use serde_json::{Value, json};
#[cfg(feature = "rules")]
use std::path::{Path, PathBuf};
#[cfg(feature = "rules")]
use std::process::{Command, Output, Stdio};

/// The name agents know the server by.
/// A dev build registers under its own name, so adding or removing it leaves
/// the installed app's entry alone.
#[cfg(feature = "rules")]
const NAME: &str = if crate::DEV {
    "monodrive-dev"
} else {
    "monodrive"
};

#[cfg(feature = "rules")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Harness {
    ClaudeCode,
    Codex,
    Cursor,
    OpenCode,
    Amp,
    Pi,
    Gemini,
    Grok,
    Antigravity,
}

#[cfg(feature = "rules")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Add,
    Remove,
}

/// How a person adds the server by hand.
#[cfg(feature = "rules")]
#[derive(serde::Serialize)]
pub enum Setup {
    /// A command to run in a terminal.
    Command(#[serde(serialize_with = "crate::wire::unnamed")] String),
    /// JSON to merge into a config file.
    Config { file: &'static str, json: String },
}

/// Where a harness keeps its servers, as a path under the home folder.
#[cfg(feature = "rules")]
enum Registry {
    /// An object of servers under `key` in a JSON file. Monodrive edits it
    /// itself, unless `cli` owns the file: Claude Code rewrites
    /// `~/.claude.json` all the time, so only its CLI may change it.
    Json {
        file: &'static str,
        key: &'static str,
        cli: Option<&'static str>,
    },
    /// `[mcp_servers.<name>]` tables in a TOML file, which `cli` edits.
    Toml {
        file: &'static str,
        cli: &'static str,
    },
}

#[cfg(feature = "rules")]
impl Harness {
    pub const ALL: [Harness; 9] = [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Cursor,
        Harness::OpenCode,
        Harness::Amp,
        Harness::Pi,
        Harness::Gemini,
        Harness::Grok,
        Harness::Antigravity,
    ];

    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Cursor => "Cursor",
            Harness::OpenCode => "OpenCode",
            Harness::Amp => "Amp",
            Harness::Pi => "Pi",
            Harness::Gemini => "Gemini CLI",
            Harness::Grok => "Grok",
            Harness::Antigravity => "Antigravity",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "agent-claude",
            Harness::Codex => "agent-codex",
            Harness::Cursor => "agent-cursor",
            Harness::OpenCode => "agent-opencode",
            Harness::Amp => "agent-amp",
            Harness::Pi => "agent-pi",
            Harness::Gemini => "agent-gemini",
            Harness::Grok => "agent-grok",
            Harness::Antigravity => "agent-antigravity",
        }
    }

    /// How to add the server that `exe mcp` runs by hand.
    pub fn setup(self, exe: &str) -> Setup {
        let q = shell_quote(exe);
        // The entry on one line, so the snippet stays short in Settings.
        let snippet = |file, key: &str| Setup::Config {
            file,
            json: format!(
                "{{\n  \"{key}\": {{\n    \"{NAME}\": {}\n  }}\n}}",
                self.entry(exe)
            ),
        };
        match self {
            Harness::ClaudeCode | Harness::Codex | Harness::Grok => {
                let cli = self.cli().unwrap_or_default();
                let line = std::iter::once(cli.to_string())
                    .chain(self.cli_args(Action::Add, exe))
                    .map(|word| shell_quote(&word))
                    .collect::<Vec<_>>()
                    .join(" ");
                Setup::Command(line)
            }
            Harness::Cursor => snippet("~/.cursor/mcp.json", "mcpServers"),
            Harness::OpenCode => {
                Setup::Command(format!("opencode mcp add --global {NAME} -- {q} mcp"))
            }
            Harness::Amp => Setup::Command(format!("amp mcp add {NAME} -- {q} mcp")),
            Harness::Pi => snippet("~/.pi/agent/mcp.json", "mcpServers"),
            Harness::Gemini => {
                Setup::Command(format!("gemini mcp add --scope user {NAME} {q} mcp"))
            }
            Harness::Antigravity => snippet("~/.gemini/config/mcp_config.json", "mcpServers"),
        }
    }

    /// What the Add button does, in a line.
    pub fn adds(self) -> String {
        match self.registry() {
            Registry::Json { cli: Some(cli), .. } | Registry::Toml { cli, .. } => {
                format!("Runs {cli} mcp add for you. Remove takes it out again.")
            }
            Registry::Json { file, .. } => {
                format!("Adds monodrive to ~/{file} for you. Remove takes it out again.")
            }
        }
    }

    /// What to do once the server is added.
    pub fn then(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "Run /mcp in Claude Code to check that monodrive is connected.",
            Harness::Codex => "Start a new Codex session. /mcp lists monodrive and its tools.",
            Harness::Cursor => {
                "Restart Cursor, then check that monodrive is on in its MCP settings."
            }
            Harness::OpenCode => "Run opencode mcp list to check that monodrive connects.",
            Harness::Amp => "Start a new Amp thread to load monodrive.",
            Harness::Pi => "Needs Pi 0.99 or later. Run /reload in Pi to load monodrive.",
            Harness::Gemini => "Run /mcp in Gemini CLI to check that monodrive is connected.",
            Harness::Grok => "Run grok mcp doctor monodrive to check that it connects.",
            Harness::Antigravity => {
                "Check that monodrive is listed under Manage MCP Servers in the agent panel."
            }
        }
    }

    /// Whether the harness looks installed under `home`: its config, or the
    /// folder for it, is there. Reads the disk.
    pub fn present_in(self, home: &Path) -> bool {
        let (Registry::Json { file, .. } | Registry::Toml { file, .. }) = self.registry();
        let config = home.join(file);
        config.exists()
            || config
                .parent()
                .is_some_and(|dir| dir != home && dir.exists())
    }

    fn registry(self) -> Registry {
        let json = |file, key| Registry::Json {
            file,
            key,
            cli: None,
        };
        match self {
            Harness::ClaudeCode => Registry::Json {
                file: ".claude.json",
                key: "mcpServers",
                cli: Some("claude"),
            },
            Harness::Codex => Registry::Toml {
                file: ".codex/config.toml",
                cli: "codex",
            },
            Harness::Cursor => json(".cursor/mcp.json", "mcpServers"),
            Harness::OpenCode => json(".config/opencode/opencode.json", "mcp"),
            Harness::Amp => json(".config/amp/settings.json", "amp.mcpServers"),
            Harness::Pi => json(".pi/agent/mcp.json", "mcpServers"),
            Harness::Gemini => json(".gemini/settings.json", "mcpServers"),
            Harness::Grok => Registry::Toml {
                file: ".grok/config.toml",
                cli: "grok",
            },
            Harness::Antigravity => json(".gemini/config/mcp_config.json", "mcpServers"),
        }
    }

    fn cli(self) -> Option<&'static str> {
        match self.registry() {
            Registry::Json { cli, .. } => cli,
            Registry::Toml { cli, .. } => Some(cli),
        }
    }

    fn cli_args(self, action: Action, exe: &str) -> Vec<String> {
        let scope: &[&str] = match self {
            Harness::ClaudeCode => &["--scope", "user"],
            _ => &[],
        };
        let verb = match action {
            Action::Add => "add",
            Action::Remove => "remove",
        };
        let mut args: Vec<String> = ["mcp", verb]
            .iter()
            .chain(scope)
            .chain(&[NAME])
            .map(|word| word.to_string())
            .collect();
        if action == Action::Add {
            args.extend(["--".into(), exe.into(), "mcp".into()]);
        }
        args
    }

    /// The server's entry in a JSON config.
    fn entry(self, exe: &str) -> Value {
        match self {
            Harness::OpenCode => json!({ "type": "local", "command": [exe, "mcp"] }),
            _ => json!({ "command": exe, "args": ["mcp"] }),
        }
    }

    /// Adds the server that `exe mcp` runs to the harness's user config under
    /// `home`, or removes it. Blocks on the disk and on the harness's CLI.
    pub fn apply(self, action: Action, exe: &str, home: &Path) -> Result<(), String> {
        match self.registry() {
            Registry::Json { cli: Some(cli), .. } | Registry::Toml { cli, .. } => {
                run(cli, &self.cli_args(action, exe))
            }
            Registry::Json { file, key, .. } => edit_json(
                &home.join(file),
                key,
                (action == Action::Add).then(|| self.entry(exe)),
            ),
        }
    }

    /// Whether the harness's user config under `home` has the server. Reads
    /// the disk; a missing or unreadable config counts as not added.
    pub fn added_in(self, home: &Path) -> bool {
        match self.registry() {
            Registry::Json { file, key, .. } => std::fs::read_to_string(home.join(file))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .is_some_and(|config| config.get(key).and_then(|s| s.get(NAME)).is_some()),
            Registry::Toml { file, .. } => std::fs::read_to_string(home.join(file))
                .ok()
                .is_some_and(|text| toml_has(&text, "mcp_servers", NAME)),
        }
    }
}

#[cfg(feature = "rules")]
pub fn run(cli: &str, args: &[String]) -> Result<(), String> {
    let Some(out) = output(cli, args).map_err(|e| format!("Couldn't run {cli}: {e}"))? else {
        return Err(format!(
            "{cli} isn't installed, or isn't on your shell's PATH."
        ));
    };
    if out.status.success() {
        return Ok(());
    }
    let said = [&out.stderr, &out.stdout]
        .into_iter()
        .flat_map(|bytes| {
            String::from_utf8_lossy(bytes)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .last()
        .unwrap_or_else(|| format!("exit status {}", out.status));
    Err(format!("{cli} failed: {said}"))
}

/// Runs a harness's CLI through the user's login shell: an app opened from
/// the Dock gets launchd's PATH, not the one where agent CLIs live. `None`
/// when the shell can't find it.
#[cfg(all(unix, feature = "rules"))]
fn output(cli: &str, args: &[String]) -> std::io::Result<Option<Output>> {
    let line = std::iter::once(cli)
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let out = Command::new(shell)
        .args(["-ilc", &line])
        .stdin(Stdio::null())
        .output()?;
    Ok((out.status.code() != Some(127)).then_some(out))
}

/// Runs a harness's CLI from the PATH, with no console window: an `.exe`,
/// or the `.cmd` npm installs. `None` when there's neither.
#[cfg(all(windows, feature = "rules"))]
fn output(cli: &str, args: &[String]) -> std::io::Result<Option<Output>> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    for program in [cli.to_owned(), format!("{cli}.cmd")] {
        let out = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match out {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            out => return out.map(Some),
        }
    }
    Ok(None)
}

/// Puts `entry` under `key.monodrive` in the JSON config at `path`, or takes
/// it out when there's none, keeping the rest of the file. A file Monodrive
/// can't parse, such as JSON with comments, is left alone.
#[cfg(feature = "rules")]
fn edit_json(path: &Path, key: &str, entry: Option<Value>) -> Result<(), String> {
    let shown = path.display();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("Couldn't read {shown}: {e}")),
    };
    let refuse = || format!("{shown} isn't plain JSON, so Monodrive left it alone.");
    let mut config = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Value>(&text).map_err(|_| refuse())?
    };
    let servers = config
        .as_object_mut()
        .ok_or_else(refuse)?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(refuse)?;
    match entry {
        Some(entry) => {
            servers.insert(NAME.into(), entry);
        }
        None => {
            if servers.shift_remove(NAME).is_none() {
                return Ok(());
            }
        }
    }
    let mut out = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    out.push('\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create {shown}: {e}"))?;
    }
    // Written in place rather than renamed over, so a config that links into
    // a dotfiles repo stays a link.
    std::fs::write(path, out).map_err(|e| format!("Couldn't write {shown}: {e}"))
}

/// The harnesses whose user config has the server. Reads the disk.
#[cfg(feature = "rules")]
pub fn added() -> Vec<Harness> {
    let Some(home) = home() else {
        return Vec::new();
    };
    Harness::ALL
        .into_iter()
        .filter(|harness| harness.added_in(&home))
        .collect()
}

/// The harnesses that look installed. Reads the disk.
#[cfg(feature = "rules")]
pub fn detected() -> Vec<Harness> {
    let Some(home) = home() else {
        return Vec::new();
    };
    Harness::ALL
        .into_iter()
        .filter(|harness| harness.present_in(&home))
        .collect()
}

/// Whether a TOML text has `key` in `table`. One that doesn't read has nothing.
pub fn toml_has(text: &str, table: &str, key: &str) -> bool {
    toml::from_str::<toml::Table>(text)
        .is_ok_and(|config| config.get(table).and_then(|t| t.get(key)).is_some())
}

#[cfg(feature = "rules")]
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// This binary, which serves MCP when run with `mcp`.
#[cfg(feature = "rules")]
pub fn exe() -> String {
    crate::current_exe()
        .map(|exe| exe.display().to_string())
        .unwrap_or_else(|_| NAME.into())
}

#[cfg(feature = "rules")]
pub fn shell_quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+=:@,%".contains(c);
    if text.is_empty() || !text.chars().all(plain) {
        format!("'{}'", text.replace('\'', r"'\''"))
    } else {
        text.into()
    }
}

#[cfg(all(test, feature = "rules"))]
mod tests {
    use super::*;

    fn write(home: &Path, file: &str, text: &str) {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn finds_the_server_in_json_and_toml_configs() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        write(
            home,
            ".claude.json",
            &format!(r#"{{"projects": {{}}, "mcpServers": {{"{NAME}": {{"command": "m"}}}}}}"#),
        );
        write(home, ".cursor/mcp.json", r#"{"mcpServers": {"other": {}}}"#);
        write(
            home,
            ".config/opencode/opencode.json",
            &format!(r#"{{"mcp": {{"{NAME}": {{"type": "local"}}}}}}"#),
        );
        write(
            home,
            ".config/amp/settings.json",
            &format!(r#"{{"amp.mcpServers": {{"{NAME}": {{}}}}}}"#),
        );
        write(
            home,
            ".codex/config.toml",
            &format!("[mcp_servers.{NAME}_old]\n\n  [mcp_servers.{NAME}]\ncommand = \"m\"\n"),
        );
        write(
            home,
            ".grok/config.toml",
            &format!("# [mcp_servers.{NAME}]\n[mcp_servers.\"{NAME}\"] # added\n"),
        );
        write(
            home,
            ".gemini/config/mcp_config.json",
            &format!(r#"{{"mcpServers": {{"{NAME}": {{}}}}}}"#),
        );
        write(home, ".gemini/settings.json", "{ not json");
        let added: Vec<_> = Harness::ALL
            .into_iter()
            .filter(|harness| harness.added_in(home))
            .collect();
        assert_eq!(
            added,
            [
                Harness::ClaudeCode,
                Harness::Codex,
                Harness::OpenCode,
                Harness::Amp,
                Harness::Grok,
                Harness::Antigravity,
            ]
        );
    }

    #[test]
    fn a_harness_is_detected_by_its_config_or_the_folder_for_it() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let detected = || -> Vec<_> {
            Harness::ALL
                .into_iter()
                .filter(|harness| harness.present_in(home))
                .collect()
        };
        // The home folder itself isn't a sign of Claude Code.
        assert_eq!(detected(), []);
        write(home, ".claude.json", "{}");
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        assert_eq!(detected(), [Harness::ClaudeCode, Harness::Cursor]);
    }

    #[test]
    fn add_and_remove_keep_the_rest_of_a_json_config() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        // A dev build's add and remove leave the installed app's entry alone.
        let before =
            r#"{"theme": "dark", "mcpServers": {"monodrive": {"command": "z"}}, "alpha": 1}"#;
        write(home, ".cursor/mcp.json", before);
        let cursor = Harness::Cursor;
        cursor.apply(Action::Add, "/bin/monodrive", home).unwrap();
        assert!(cursor.added_in(home));
        cursor
            .apply(Action::Remove, "/bin/monodrive", home)
            .unwrap();
        assert!(!cursor.added_in(home));
        let after = std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap();
        let expected = "{\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \"monodrive\": {\n      \"command\": \"z\"\n    }\n  },\n  \"alpha\": 1\n}\n";
        assert_eq!(after, expected);

        Harness::Pi
            .apply(Action::Add, "/bin/monodrive", home)
            .unwrap();
        assert!(Harness::Pi.added_in(home));

        Harness::OpenCode
            .apply(Action::Add, "/bin/monodrive", home)
            .unwrap();
        assert!(Harness::OpenCode.added_in(home));
        let opencode =
            std::fs::read_to_string(home.join(".config/opencode/opencode.json")).unwrap();
        assert_eq!(
            opencode,
            format!(
                "{{\n  \"mcp\": {{\n    \"{NAME}\": {{\n      \"type\": \"local\",\n      \"command\": [\n        \"/bin/monodrive\",\n        \"mcp\"\n      ]\n    }}\n  }}\n}}\n"
            )
        );
    }

    #[test]
    fn leaves_a_json_config_with_comments_or_bad_shape_alone() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let text = "{\n  // mine\n  \"mcpServers\": {}\n}\n";
        write(home, ".gemini/settings.json", text);
        let error = Harness::Gemini
            .apply(Action::Add, "/bin/monodrive", home)
            .unwrap_err();
        assert!(error.contains("isn't plain JSON"), "{error}");
        let after = std::fs::read_to_string(home.join(".gemini/settings.json")).unwrap();
        assert_eq!(after, text);

        let bad_table = "{\"mcpServers\": []}\n";
        write(home, ".cursor/mcp.json", bad_table);
        assert!(
            Harness::Cursor
                .apply(Action::Add, "/bin/monodrive", home)
                .is_err()
        );
        assert!(
            Harness::Cursor
                .apply(Action::Remove, "/bin/monodrive", home)
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(),
            bad_table
        );
    }

    #[test]
    fn remove_leaves_missing_and_unrelated_json_configs_alone() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();

        Harness::Cursor
            .apply(Action::Remove, "/bin/monodrive", home)
            .unwrap();
        assert!(!home.join(".cursor/mcp.json").exists());
        assert!(!Harness::Cursor.present_in(home));

        let untouched = "{\"theme\":\"dark\"}\n";
        write(home, ".pi/agent/mcp.json", untouched);
        Harness::Pi
            .apply(Action::Remove, "/bin/monodrive", home)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".pi/agent/mcp.json")).unwrap(),
            untouched
        );

        let other = "{\"mcpServers\":{\"other\":{\"command\":\"x\"}}}\n";
        write(home, ".gemini/settings.json", other);
        Harness::Gemini
            .apply(Action::Remove, "/bin/monodrive", home)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".gemini/settings.json")).unwrap(),
            other
        );
    }

    #[test]
    fn setup_preserves_entry_key_order_and_quotes_paths() {
        let Setup::Config { file, json } = Harness::Cursor.setup("/bin/monodrive") else {
            panic!("expected config setup for Cursor");
        };
        assert_eq!(file, "~/.cursor/mcp.json");
        assert_eq!(
            json,
            format!(
                "{{\n  \"mcpServers\": {{\n    \"{NAME}\": {{\"command\":\"/bin/monodrive\",\"args\":[\"mcp\"]}}\n  }}\n}}"
            )
        );

        let Setup::Command(cmd) = Harness::ClaudeCode.setup("/Applications/Monodrive Dev/bin")
        else {
            panic!("expected command setup for Claude Code");
        };
        assert_eq!(
            cmd,
            format!("claude mcp add --scope user {NAME} -- '/Applications/Monodrive Dev/bin' mcp")
        );
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("it's here"), r"'it'\''s here'");
    }

    #[cfg(unix)]
    #[test]
    fn edit_json_keeps_symlinks_intact() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dotfiles-mcp.json");
        std::fs::write(&target, "{\"z\": true, \"a\": 2}\n").unwrap();
        let link = dir.path().join(".cursor/mcp.json");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        Harness::Cursor
            .apply(Action::Add, "/bin/monodrive", dir.path())
            .unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(Harness::Cursor.added_in(dir.path()));
    }
}
