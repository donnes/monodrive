# Monodrive

Monodrive is a fast file manager for macOS and Linux ([RFC #145](https://github.com/donnes/monodrive/issues/145)), with Windows ([RFC #149](https://github.com/donnes/monodrive/issues/149)) planned, in the spirit of Spacedrive and a replacement for Finder. It is a native Rust app built with GPUI, styled like Monocode, and searches the whole disk through [fsearch](https://github.com/noahdunnagan/fsearch). It also runs as an MCP server, so coding agents get the same index instead of Spotlight or `find`.

## What we never compromise on

1. **Speed.** A name search answers in about a millisecond, and the UI should never be what makes it feel slower. Nothing blocks the UI thread on disk I/O: listing a folder or running a search happens on the background executor. Big folders use `uniform_list`. No continuously repainting animations; they peg the GPU on high-refresh displays.
2. **Agents are users too.** Anything a person can do in the window, an agent should be able to do over MCP. That only works when the behavior lives in a `monodrive-core` service and both the view and the MCP tool call it.
3. **The disk is the user's.** Monodrive reads by default. Anything that moves, renames or deletes files must be explicit, reversible where macOS allows it (move to Trash, not unlink), and visible in the UI.

## A note on taste

We like ambitious ideas, simple systems, and software that feels obvious. Don't keep complexity because it already exists, and don't add machinery because it looks architecturally impressive. Find the real constraint, then build the smallest model that makes the correct behavior unsurprising. Measure twice, cut once, and fight scope creep.

These are good defaults, not hard rules. If one fights the task in front of you, say so and get a sign-off before breaking it.

## Glossary

- **you** means the agent reading this file.
- **user** means the person using Monodrive.
- **agent** means a coding agent that reaches Monodrive over MCP. Depending on context, that may include you.
- **index** means fsearch's whole-disk name and content index.
- **entry** means one file, folder or link, as `monodrive_core::entries::Entry`.

## Ways to hurt yourself

1. **Killing by pattern.** Never `pkill -f`, `killall monodrive`, or kill a PID you found by matching a name or path. The user may be running Monodrive, Monocode or fsearch while you work. Kill only a PID you captured when you started the process.
2. **Damaging the live index.** `~/Library/Application Support/FSearch` on macOS and `~/.local/share/fsearch` on Linux are shared by the installed Monodrive, its `monodrive mcp` and the fsearch CLI. Never delete them, edit their files, or point a test at them. Only builds with `MONODRIVE_VERSION` set open them: `scripts/release`, `scripts/release-linux` and `scripts/install-linux`. Every other build is a dev build and keeps its index in `Monodrive (Dev)/FSearch` (`monodrive-dev/FSearch` on Linux), cloned from the live one on first run. Stop what you started.
3. **Crawling the disk by accident.** Starting the index on a machine without one crawls the whole disk: minutes of CPU and several hundred MB of disk and memory. The app starts it at launch, as Spacedrive does, so every window you open loads or builds it; only onboarding holds it back, on a Mac with no saved index and no Full Disk Access, until the access is granted or onboarding closes. Run the app only when you need it, and stop it by PID. Tests must never call `Index::start`, and the MCP server starts it on its first search, since each agent session runs its own server.
4. **Editing `vendor/`.** `vendor/gpui-pre*` is gpui-pre, a weekly crates.io snapshot of Zed's GPUI, with Monodrive's patches, which began as Monocode's: the Metal renderer's backdrop blur and background compositing, content zoom, the file drag's hand-off and image, the pointing hand for clickable roles, font-weight matching, and no screen capture; on Wayland, fixed size limits for a window that can't be resized, activation with a token another app hands over, and a closed window leaving the accessibility tree; and on X11, files on the clipboard. Patch it only for something Monodrive needs, say so in the file's header, and bump it by merging the next gpui-pre release over the patched copy, with the published crates as the merge base.
5. **Driving the user's copy.** `agent-desktop --app Monodrive` can match the app the user has open. Only target the name `scripts/agent-app start` prints, and never pass `--headed`, or use `focus-window`, `launch --activate` or `close-app`: they take the user's focus or quit their app. Opening a file, Reveal in Finder, Open in Terminal and Open With bring another app forward, so avoid them too. The app's Copy and agent-desktop's clipboard commands change the user's real clipboard.

## Hit every surface

The most common defect is a change that works on the path you tested and is missing everywhere else. Before calling work done, walk this list and say which entries applied:

- **UI and MCP.** A new capability is a `monodrive-core` function. The view and the MCP tool both call it; neither carries the logic. Changing a tool's name, description or schema changes how agents use it, so keep descriptions short and concrete.
- **MCP contract.** A tool's name, profile, schemas and error codes are a promise to agents (`docs/mcp.md`). Add, never rename or remove; `cargo test -p monodrive-core contract` says when a change breaks one, and refreshes `contract/v1.json` when it only adds. Commit the refreshed file.
- **Entry points.** Something reachable by mouse usually needs a keybinding, and later a menu item and the command palette.
- **Reverse states.** If you add a way in, add the way out and a way to see it. Search needs a way to clear it; going into a folder needs Back.
- **macOS and Linux.** Monodrive ships on both; Windows is planned. System calls live in boundary modules with a `macos.rs` and a `linux.rs` sibling (`disk`, `workspace`, `finder` and the rest [RFC #145](https://github.com/donnes/monodrive/issues/145) lists), never in views or MCP tools. A feature one platform lacks is absent there, not stubbed: its command is hidden and its MCP tool isn't offered. Write shortcuts as macOS does (`cmd-z`) and show them through `commands::label`, which writes Ctrl+Z on Linux; say "this Mac" through `monodrive_core::this_computer!()`. Match each platform's conventions: Finder's sizes and sort order, Trash instead of delete, XDG folders on Linux.
- **Permissions.** Without Full Disk Access, fsearch skips consent-gated folders instead of prompting. Features must degrade the same way, never block on a privacy prompt.

## Where code lives

- `crates/monodrive-core` holds the services and has no GPUI. `entries` lists folders, `index` wraps fsearch, `places` and `volumes` are the sidebar's lists and drives, `servers` mounts shares through NetFS, `mcp` is the MCP server (`server` speaks the protocol, `session` holds what a session's tools share, `contract` holds the shapes replies share, and `tools/` has one module per group of tools), `updates` finds releases on GitHub and installs one over the app, `overview` is what the Overview page and its MCP tool read and measure, `worktrees` finds Git worktrees and works out what removing one takes (see `docs/worktrees.md`), `thumbnails`, `naming` and `preview` read files for pictures, suggested names and previews, `disk` holds the system calls under them all (Trash, renames that never replace, cloning copies, file locks and watches), and `ops` changes files through the one owner process the window and every MCP server share (see `docs/operations.md`).
- `crates/monodrive` is the GPUI app; `main.rs` decodes the command line and `lib.rs` opens the window, so benchmarks can build its views, and holds what every window shares: the operation owner's connection, the shared index, the keymap's assembly, and landing Finder's and notifications' requests in the window in front. `commands.rs` declares the window's actions and is the one table of commands that the keymap, menu bar, command palette (`palette.rs`) and Keyboard settings read; add a command there, not a key binding in a view. `system.rs` is `Places`, through which views reach the saved places, the `Drives` and the servers' connections, and `format.rs` words sizes, counts and errors. `browser.rs` is the window, with `browser/sidebar.rs` its sidebar (`sidebar/rows.rs` draws its rows), `browser/title_bar.rs` the tabs' strip, `browser/search_field.rs` the search field, `browser/sheets.rs` and `browser/toasts.rs` what goes over and under it, `browser/drag.rs` the window's end of a drag, and `browser/opening.rs` opening what's selected in the preview, Quick Look or another app, fetching a server's file first. `browser/pane.rs` is one pane, the hub its features call back into; under `browser/pane/`, `view.rs` draws it and answers the keys, `rows.rs` draws a row, `commands.rs` does what its commands say, `drag.rs` holds the window's drag, and the rest are its pages and features: `trash.rs` the Trash's bar and Recents, `overview.rs` the Overview page (the crate's own `overview.rs` reads it off the UI thread, measures what it has due for every window and drives the storage notifications), `duplicates.rs` Find Duplicates, `columns.rs` column view, `worktrees.rs` the Worktrees page and `remove_worktree.rs` the card that asks before one goes, `browser/pane/remote.rs` a saved SFTP server's folder in a pane, `connect.rs` Connect to Server, `session.rs` saves what each window has open to `windows.json` in the support folder, `settings.rs` is the Settings sheet, with one module per page under `settings/`, `agents.rs` adds `monodrive mcp` to coding agents' configs for its Agents page, `preferences.rs` holds what it edits and saves it to `~/Library/Application Support/Monodrive/settings.json`, `text_field.rs` is the single-line input (cut down from Monocode's `input.rs`), `theme.rs` turns preferences into Monocode's appearance tokens and holds the shared controls and scales, `palettes.rs` holds Monocode's color presets and, on Linux, the Omarchy preset, which wears the desktop theme `monodrive-core`'s `omarchy` reads, `background.rs` bakes and paints the background image, `file_icons.rs` draws the icons Finder shows, through `NSWorkspace`, at the size drawn, `thumbnails.rs` decodes image and video thumbnails for the grid, `preview.rs` is the preview that takes over a pane's list, and `preview/tools.rs` its Edit mode, `native_view.rs` hosts a native view above GPUI's layer, `goto.rs` is Go to Folder, `onboarding.rs` is the first-launch window and the gate that holds the first crawl back for it, `updates.rs` is the sidebar's update button and its popover, `jobs.rs` is the title bar's ring of copies, moves, moving to and emptying the Trash, removing worktrees and its Activity popover, `empty_trash.rs` asks before Empty Trash, `review_duplicates.rs` lists the copies Find Duplicates would move before they go, `motion.rs` holds the durations, curve and helpers every animation takes, and the spring the sidebar slides on (ported from Monocode's `pane_motion.rs`), `downloads.rs` keeps the cloud downloads the app asked for, which `browser/pane/commands.rs` starts from the badge, the commands and opening a placeholder, `feedback.rs` taps the trackpad and plays Finder's sounds, `menu.rs` is the context menu (ported from Monocode's `popover.rs`), which shows the commands whose `scopes` match and that would run where it opened, `workspace.rs` hands files to Finder and Terminal through `NSWorkspace`, `finder.rs` takes over other apps' Show in Finder, answers Open in Monodrive in Finder's menu and opens the LocalSend page for the share extension in `share-extension/`, and `finder/guard.rs` is the login item that gives Show in Finder back if the app is deleted (see `docs/finder.md`), `frame.rs` sizes and places the window, `held.rs` asks AppKit which mouse buttons and keys are down while it runs a drag, `traffic_lights.rs` pins the macOS window buttons and draws the window's buttons and frame where a Linux compositor leaves them to the app, as GNOME does, and `profile.rs` is the `profile` feature's launch and frame report.
- `website/` is monodrive.app, an Astro site built with bun. `website/public/install.sh` is the Linux one-line installer it serves: it downloads a release's tarball by the names `scripts/release-linux` gives it, checks it against the `.sha256` beside it and runs the `install` inside. `.github/workflows/website.yml` typechecks it on pull requests and deploys it to Cloudflare from main. Its `WindowDemo` redraws the app's window from `DESIGN.md` over sample files, so a change to the window's layout may need it too.
- `crates/monodrive-bench` compares Monodrive with what people use instead, through `scripts/bench`. It has no GPUI and never starts the index.
- `assets/` holds the app icon, its Icon Composer project and the PNGs `scripts/icons` exports from it, and the installer window's background. See `assets/README.md`.
- `vendor/` is the patched GPUI (see rule 4).

## Design

Read `DESIGN.md` before any UI work. It sets the shapes, sizes, type, colors and states, and lists the shared controls in `theme.rs` that views use.

## Reusing Monocode

The look comes from Monocode's GPUI app, `crates/monocode-gpui` on the `mc/migrate-monocode-to-gpui` branch. Prefer porting its components (`popover.rs`, `modal.rs`, the settings palettes) over writing new ones, strip their Monocode-specific dependencies when you do, and rebuild them on `theme.rs`'s controls. Keep its conventions where `DESIGN.md` doesn't say otherwise: content ink at varying alpha (`theme::content`) instead of fixed greys, 32 pt sidebar rows, 24 pt chrome buttons, and the 40 pt title bar. Monocode's radii don't carry over.

## Running

- `cargo run -p monodrive` opens the window on your home folder; `cargo run -p monodrive -- <folder>` opens another.
- Any build without `MONODRIVE_VERSION` is a dev build, debug or release, and runs beside the installed app. It keeps its settings, session, journal, owner and index in `~/Library/Application Support/Monodrive (Dev)` (`~/.local/share/monodrive-dev` on Linux), and its first run copies the installed app's settings and saved index there. It still changes real files and the real Trash, so point it at a scratch folder. Worktrees share that one folder, so stop one dev build before starting a different one.
- `scripts/dev [folder]` rebuilds the app and relaunches it on the same folder whenever a source file changes, through watchexec. A failed build leaves the last app running, and Ctrl-C stops both. It relaunches into the foreground, so it's for a person at the keyboard, not for agents. `mise.toml` pins the watchexec it needs; run `mise install` in the repo.
- `scripts/bundle` builds `target/debug/Monodrive (Dev).app` with the dev icon, so the Dock and Finder show it. Run `"target/debug/Monodrive (Dev).app/Contents/MacOS/monodrive"` to launch it and keep its PID.
- On Linux one copy of each build runs: a second launch hands its folder to the running one over D-Bus and exits. Stop the running copy by its PID before starting a fresh one.
- `scripts/release <version>` builds the signed disk image `.github/workflows/release.yml` publishes, and `scripts/release-linux <version>` the Linux tarball with `packaging/linux/install`; neither publishes anything. `scripts/install-linux` builds this checkout and installs it in `~/.local` for the user, so only run it when asked. `scripts/release-notes` writes the release's notes, which the updater reads.
- `scripts/agent-app start <folder>` builds the app and runs it for you to drive with agent-desktop, and `scripts/agent-app stop` stops it. See Verifying.
- `cargo run -p monodrive -- mcp` runs the MCP server on stdio. To try it with an agent, build first and register the binary, for example `claude mcp add monodrive-dev -- <repo>/target/debug/monodrive mcp`.
- Opening the window starts the index. See rule 3 before running the app on a machine without one.

## Verifying

- `scripts/check` runs what CI runs: the design check, format, clippy with warnings denied, and tests. Run it before you push.
- While iterating, run `cargo test -p <crate> <name>`.
- Test behavior that can break: MCP protocol handling, argument decoding, path handling, listing and sorting rules, and the logic a bug fix changed. Skip tests for what types already guarantee, layout, copy text and wiring.
- Extend an existing test before adding one. Test at the lowest layer that fails without the change.
- A bug fix's test must fail before the fix, for the reason the bug describes. Purely visual fixes get before and after screenshots instead of tests.
- View behavior gets a `#[gpui::test]` that drives the real `Browser` with keystrokes over a temp folder; `browse` in `browser/tests.rs` sets one up, and the tests sit by subject under `browser/tests/`. Press navigation keys only: a printable key starts a search, and a search starts the index.
- No sleeps, polling loops or wall-clock assertions in tests.
- `clippy.toml` enforces what it can of the rules above: no sleeps, no deleting files, and `Index::start` only where an `#[expect]` says why. CI also runs cargo-deny (`deny.toml`), so a new dependency's license must be on its allowlist.
- Run `deslop-please --allow .deslop-please.allow`, which `mise install` provides and which needs rust-analyzer, for the code's structure: cycles, tangles, fields known outside their type and shallow modules. Fix what it flags from first principles, not by moving code until it stops; add to the allow-list only a deliberate exception.
- Speed has budgets in `docs/performance.md`. Run the benchmarks it lists when a change touches listing, sorting, the browser's rendering or launch, and compare against the last run.
- Visual changes get a look. `cargo run -p monodrive --example snapshot -- [folder]` draws every surface, dark and light, to `target/snapshots/` through GPUI's headless renderer: no window, no index. Run it before and after a change.
- Behavior in the real app gets a run through [agent-desktop](https://agent-browser.dev/desktop), which `mise install` provides. It reads and drives the app through the accessibility tree while the user keeps working. Never use computer use, `scripts/dev` or a plain `cargo run` for this: they take the user's focus and screen.
  - Run `agent-desktop status` and `agent-desktop skills get desktop` first. The first time, the app running you needs Accessibility and Screen Recording, which `agent-desktop permissions --guide` opens for the user, and Full Disk Access, without which `scripts/agent-app` refuses to start.
  - `scripts/agent-app start <folder>` prints the app's name. Use a fixture folder under `.scratch/`, because Move to Trash reaches the real Trash. The window's Trash lists the throwaway home's empty `.Trash`, so the Trash view, Put Back and Empty Trash can't be tested this way. Pass that name as `--app` to `snapshot`, `screenshot <path>`, `press` and `wait`, and pass refs to `click`. `press --window-id` sends nothing to an unfocused window.
  - Leave the window where it opens. GPUI stops drawing a window that's out of sight, and `snapshot` then returns a stale tree with no error. That also happens when the user covers the sliver at the bottom right of their rightmost screen, switches Space or locks the screen, and agent-desktop can't see a window kept above others. If a result looks stale, rerun the check before calling it a bug, and don't trust a check that only asserts nothing changed.
  - Check the result with `snapshot` or `is`. File rows report `selected`, and `screenshot` shows the whole window though most of it sits off screen.
  - Type with `press`, one key at a time: `type` and `set-value` can't reach our text fields. Context menus don't open without `--headed`, so use the command palette (`press cmd+k`) instead.
  - To browse a server in it, start a throwaway `sshd` on a loopback port with its own host key and `authorized_keys`, write an ssh config whose hosts name its port, a key of their own, `IdentityAgent none` and a `UserKnownHostsFile` beside it, and export `MONODRIVE_SSH_CONFIG=<that config>` before `scripts/agent-app start`. A dev build passes it to ssh with `-F`, since ssh reads `~/.ssh` from the account's home whatever `HOME` says. Never point it at a real machine, and stop the sshd by the PID you started it with.
  - Run `scripts/agent-app stop` when you're done. The app takes about 260 MB while it runs, and logs to `target/agent/app.log`.
  - An element without a role and label is invisible to agents and VoiceOver. If you can't reach something, give it a `.role` and `.aria_label`.

## Taste

- Complexity belongs at the boundary. fsearch's quirks stay in `index.rs`, AppKit's in `traffic_lights.rs`; views stay simple.
- MCP tools decode their arguments into a typed enum, call one service, and format a terse text reply. Agents read paths, so print paths, one per line.
- Prefer inferred types. No `any`-style escape hatches: no `serde_json::Value` where a struct fits, no unnecessary casts, no `unwrap` on user or disk input.
- Default to no comment. Write one for a constraint, an external quirk or an invariant the code can't show, in a line or two.
- Errors from fsearch arrive as strings. Pass them through to the user or agent instead of hiding them.

## Pull requests

- Never open a PR unless the person you're working for asks. Outside contributions also follow `CONTRIBUTING.md`.
- Conventional commit titles in plain language: `feat(mcp): add a stat tool`.
- The body states the problem in a sentence or two, then how you fixed it, then how you verified it.
- UI changes need before and after images; motion needs a short video. Upload PR evidence to GitHub; never commit it.
- One request is one PR.

## Documentation

Most changes need no documentation. Agents can read the code. Add a doc only for a decision or constraint that spans components and that the code can't show, and rewrite it when the decision changes instead of appending to it. A proposal that needs discussion goes in a GitHub issue labeled `rfc`. Don't commit research notes or agent scratch files.
