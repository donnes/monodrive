# Between Blood and core

Page logic is Blood: view shapes, wording, sorting, grouping and the order of
steps. `monodrive-core` reads the disk, runs Git and changes files. Listing,
search, the sidebar, servers, Overview, Worktrees, Find Duplicates, Organize
Folder, Batch Rename, Empty Trash, archives, Settings, onboarding, updates, file
changes, Activity, sharing and Markdown work this way, and so do the operation
owner and every MCP tool; the rest of `crates/monodrive-desktop` moves over one
file at a time.

Core's own logic moves behind the same calls, one area at a time. The Overview,
the MCP server and its tools, the search language, the operation owner, and the
rules for duplicates, organizing, worktrees and suggested names are
Blood; GPUI's app, and so Windows, still runs their Rust, which core's `rules`
feature holds. `monodrive-desktop` builds core without it.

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
  with `Cancelled`, which ends the lane's work on it. Logic never polls. A scan
  whose findings so far are worth showing takes `Run::scan`'s progress instead:
  `core.Calls.stop` ends it early, and its answer still arrives.
- **Changing files.** An ask that leads to a change holds the finished
  `ops::Request` in Rust under the request's id and answers with what to show.
  `Confirm` carries out that copy, which the window never gets to send back. Where Blood
  decides what the request does, core still holds what it goes by: a cleanup or
  Organize names files by their places in the scan or list core read, and core
  adds their stamps as they were then.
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
protocol and answers every tool. `Session` in core keeps what they share: the
index, connections, the client of the operation owner and the plans of dry runs.
Blood asks it for what a tool needs of that, as the Overview asks which servers
are open.

A dry run in Blood holds its change as a window's review does, then
`core.keep_plan` moves it to the session's plans and gives its token, and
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
