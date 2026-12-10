<p align="center">
  <img src="assets/prod/monodrive-universal-1024.png" alt="Monodrive" width="88" />
</p>

<h1 align="center">Monodrive</h1>

<p align="center">
  <strong>A Rust + GPUI file manager for you and your agents.</strong>
</p>

<p align="center">
  <img width="1680" alt="Monodrive's Overview on macOS, measuring the disk and suggesting what can be freed" src="public/monodrive-macos-overview.webp" />
</p>

A fast file manager for macOS and Linux heavily inspired by [Monocode](https://github.com/hardbeat920/monocode), built with [GPUI](https://www.gpui.rs) and searching the whole disk through [fsearch](https://github.com/noahdunnagan/fsearch). It also runs as an MCP server, so coding agents search your files through the same index instead of Spotlight or `find`. Windows support is planned in [RFC #149](https://github.com/donnes/monodrive/issues/149).

Focused fixes are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR, and report vulnerabilities through [SECURITY.md](SECURITY.md).

## Platforms

| Platform        | Versions                       | Architectures  | Package                                      |
| --------------- | ------------------------------ | -------------- | -------------------------------------------- |
| macOS           | 14 or later                    | Apple silicon  | `.dmg`                                       |
| Ubuntu & Debian | Ubuntu 24.04+, Debian 13+      | x86_64, ARM64  | `.deb`                                       |
| Fedora          | 40 or later                    | x86_64, ARM64  | `.rpm`                                       |
| Arch            | Rolling                        | x86_64         | [`monodrive-bin`](packaging/aur/PKGBUILD) on the AUR |
| Other distros   | —                              | x86_64, ARM64  | `.tar.gz`                                    |

Every package is on the [download page](https://monodrive.app/download) and the [releases](https://github.com/donnes/monodrive/releases). Linux builds run under Wayland or X11. The app updates itself on macOS and when installed in `~/.local`; the `.deb`, `.rpm` and AUR packages update through the package manager.

<table>
  <tr>
    <td colspan="2"><img alt="Monodrive on macOS in column view" src="public/monodrive-macos-columns.webp" /></td>
  </tr>
  <tr>
    <td colspan="2" align="center">macOS</td>
  </tr>
  <tr>
    <td><img alt="Monodrive on Omarchy with the Tokyo Night theme" src="public/monodrive-omarchy-tokyo-night-columns.webp" /></td>
    <td><img alt="Monodrive on Omarchy with the Catppuccin Latte theme" src="public/monodrive-omarchy-catppuccin-latte-columns.webp" /></td>
  </tr>
  <tr>
    <td align="center">Omarchy, Tokyo Night</td>
    <td align="center">Omarchy, Catppuccin Latte</td>
  </tr>
  <tr>
    <td><img alt="Monodrive on Omarchy with the Gruvbox theme" src="public/monodrive-omarchy-gruvbox-columns.webp" /></td>
    <td><img alt="Monodrive on Omarchy with the Europa theme" src="public/monodrive-omarchy-europa-columns.webp" /></td>
  </tr>
  <tr>
    <td align="center">Omarchy, Gruvbox</td>
    <td align="center">Omarchy, Europa</td>
  </tr>
</table>

## Install

### macOS

Download the disk image from [monodrive.app/download](https://monodrive.app/download) and drag Monodrive to Applications. Grant it Full Disk Access to index protected folders; without it, the index skips them instead of asking.

### Linux

This installs the newest release in `~/.local` without sudo, or on Fedora installs its `.rpm` with dnf. Running it again updates it:

```sh
curl -fsSL https://monodrive.app/install.sh | sh
```

Add `-s -- --nightly` after `sh` for the newest nightly, `-s -- --version <version>` for one release, or `-s -- --uninstall` to remove it. It checks the release's checksum before installing. On Fedora it uses sudo for the `.rpm`, unless a copy is already in `~/.local`.

To use a package instead, install the `.deb` on Ubuntu and Debian, the `.rpm` on Fedora, or `monodrive-bin` from the AUR on Arch. On any other distro, extract the `.tar.gz` and run the `install` inside it.

On GNOME, which leaves window buttons to apps, Monodrive draws its own. On Omarchy, the Omarchy color preset in Settings › Appearance wears the desktop theme and follows it when you switch. Settings › General › Make default file browser has Monodrive open folders and answer other apps' Show in Folder.

## Use

The search field has focus when the window opens, and ⌘F returns to it. ↑ and ↓ move the selection, Enter opens it, Escape clears the search, and ⌘[ / ⌘] / ⌘↑ go back, forward and up. On Linux, Ctrl takes the place of ⌘.

The first time it opens on a computer without an fsearch index, Monodrive crawls the whole disk in the background, which takes a few minutes. The index is shared with the fsearch CLI and lives in `~/Library/Application Support/FSearch` on macOS and `~/.local/share/fsearch` on Linux.

### With coding agents

Settings › Agents adds Monodrive's MCP server to Claude Code, Codex, Cursor and other coding agents. To add it by hand, run the app's binary with `mcp`:

```sh
# macOS
claude mcp add monodrive -- /Applications/Monodrive.app/Contents/MacOS/monodrive mcp
# Linux
claude mcp add monodrive -- monodrive mcp
```

The server starts the index on its first search. See [docs/mcp.md](docs/mcp.md) for its tools.

## Develop

```sh
cargo run -p monodrive              # the window, on your home folder
cargo run -p monodrive -- ~/Work    # another folder
cargo run -p monodrive -- mcp       # the MCP server on stdio
```

A build from a checkout is a dev build: it runs beside the installed app and keeps its own settings and index. On Linux, `scripts/install-linux` builds a release and installs it in `~/.local` with its desktop entry and icon, and `scripts/install-linux --uninstall` removes it.

`scripts/check` runs the same checks as CI. See [AGENTS.md](AGENTS.md) for how we work and [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR.

Monodrive is MIT licensed; see [LICENSE](LICENSE). Credits for the code and assets it builds on are in [NOTICE](NOTICE).
