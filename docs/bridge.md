# Between Blood and core

What Monodrive decides is Blood: every page, the operation owner, the MCP server,
Git and worktrees, places, saved commands, SFTP, LocalSend, archives, folder
scans, edits, previews, and Linux's desktop integration. Rust makes the calls
Blood can't: the system's, fsearch's, codecs, TLS, image and video frames, and
AppKit. It answers one call at a time and decides nothing.

GPUI's app, and so Windows, still runs the Rust that Blood took over, which
core's `rules` feature holds. `monodrive-desktop` builds core without it, and
`scripts/check blood` fails when anything turns it on.
`scripts/blood-tools/share` says how much of the Blood app's own code is Blood.

A request goes from the window to a lane, a Blood task of its own, through
`Lanes.send`. The lane runs `answer`, plain code that may block, and posts
finished view types the window only has to show. What every window follows,
such as a server's link, goes to all of them (`Event.for_all`). So nothing on the window's
thread waits, decodes or shapes what grows with the user's files.

- **Asking core.** Page logic calls typed functions such as
  `core.worktree_status(path)`, which need the `Core` service. Each is one
  `Ask` that `bridge/<area>.rs` answers with one core call and core's own type.
  Moving a piece of core to Blood replaces such a function's body, not its
  callers.
- **Stopping.** The window's `Dismiss` cancels a request's run. A call underway
  stops where core looks at its `Progress`, and it and every later one fail
  with `Cancelled`, which ends the lane's work on it, except those that give
  something back, such as stopping a program (`Ask::releases`). Logic never polls. A scan
  whose findings so far are worth showing takes `Run::scan`'s progress instead:
  `core.Calls.stop` ends it early, and its answer still arrives.
- **Changing files.** An ask that leads to a change holds the finished
  `owner.Request` under the request's id (`core.hold`) and answers with what to
  show. `Confirm` carries out that copy, which the window never gets to send back.
- **Running a program.** `core_proc.blood` starts, reads, signals and reaps one.
  Git, SSH and saved commands go through it, and Blood decides what they mean.
- **Linux.** `core.native` asks `core_linux.blood` first, which answers what
  Linux needs from files, D-Bus and Wayland; Rust there only makes those calls.
- **State lanes share.** What outlives one request, such as open SFTP
  connections, sits in `LaneMemory`. LocalSend's is an actor on a lane of its own.
- **What crosses.** JSON, or a frame of bytes where a reply is large. A folder
  crosses as `Listing`'s packed rows, sorted and grouped by core, and Blood
  words a row's kind and date only when it draws it. A pair is
  a `core.Pair`. In core, give a variant with an unnamed value `wire::unnamed`,
  and a path that may not be UTF-8 `wire::path`; Blood leaves out what
  `core.whole` says it can't act on.
- **Reading the disk for a rule.** `core_disk.blood` answers for many paths at a
  time, so a rule asks a few times however much it looks at. A file several
  processes change goes through `change_shared`: core holds the file's lock only
  while one write replaces the one it was made from, and `change` runs again on
  what another process wrote first. Nothing in Blood holds a lock.
- **Searching.** `search_terms.blood` turns what's typed into a `core.Wanted`,
  whose ages, days and bounds are already numbers, and the index is asked once.
  Rust only maps it onto fsearch's fields, so nothing in Blood runs per entry.
- **Changing files by a rule.** The rule's check and its request are in one
  function, `core.clean`'s way, with nothing read earlier passed in.
- **Testing.** Logic that only shapes takes core's types and is tested without
  the bridge. Anything with steps runs `answer` over core itself with a layer
  that makes up the home folder, as `ScratchCore` does. Never point one at the
  user's: `XDG_DATA_HOME` wins over `HOME`.

To move a page: add its asks to `core_<area>.blood` and `bridge/<area>.rs`,
write its logic beside its view, route its tasks in `lane.blood`, and delete
the Rust. A new lane is another channel and `fork` in `run_window`, and one
more in `THREADS`: a call into core keeps its thread from Blood's pool.

## MCP

`monodrive mcp` runs `serve_mcp` over a desk with no window. Blood speaks the
protocol and answers every tool, and `McpSession` keeps what they share:
connections, the plans of dry runs and who the agent is. `core.local_paths` says
which paths a tool may take. Rust keeps the session's index, which its first
search starts, and the folder `list_dir` last read, so paging lists it once.

A dry run keeps its change in the session's plans under a token, and
`OwnTool.confirm` carries it out once.

To add a tool: write its arguments and reply as structs that derive `Shaped`,
which gives their schemas and says what's wrong with an argument in serde's
words; add a variant to `OwnTool`, which the compiler then wants an entry and a
`run` for. While GPUI's app has the same tool in Rust, `mcp_parity_tests.blood` sends the
same requests to the Rust server, over the same made-up home, and compares what
the two say and save: add the tool's requests there. One that changes files
goes through a whole session with an operation owner of its own, as those in
`mcp_changes_parity_tests.blood` do. Its contract test holds `tools/list` to
`contract/v1.json`. An index can't start in a test, so
`search_parity_tests.blood` compares what the two would ask one for.
