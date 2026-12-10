# Design

## Scope

Every pixel Monodrive draws itself: the window, the sidebar, the file list and grid, menus, popovers, sheets and Settings. It doesn't cover the app icon (`assets/README.md`) or file icons, which macOS draws. Scales and controls live in `crates/monodrive/src/theme.rs`; views use them instead of inventing their own.

## Who it's for

Someone moving through files fast, mostly from the keyboard, who chose this over Finder because it answers at once. Speed comes first: no decoration may cost a frame (`docs/performance.md`). Where a choice is open, do what Finder and macOS do.

## Decisions

### Shape

| What | Radius | In code |
|---|---|---|
| Text buttons, text fields, segmented controls, dropdown triggers | Fully rounded | `rounded_full` |
| Icon buttons and icon tiles | Circles | `rounded_full` |
| Toggles, badges, dots, chips, progress bars | Fully rounded | `rounded_full`, or `rounded_l_full` and `rounded_r_full` on the ends of a bar of touching parts, such as the Overview's disk bar |
| List, menu and sidebar rows; every highlight behind content, including the grid's icon and name | 8 pt | `radius_row()` |
| Cards, sheets, popovers, toasts, the content pane, Settings plates, code boxes | 14 pt | `radius_card()` |
| Thumbnails and color swatches, which are pictures and not controls | 4 pt | `radius_thumb()` |
| Checkboxes' boxes, which sit inside a text button | 4 pt | `radius_thumb()` |
| The marquee, which matches Finder's | Square | none |

On Linux, the Omarchy preset styles the window as Omarchy's own apps are, and only styles it: nothing moves and nothing behaves differently. The window rounds as Hyprland rounds windows, and everything in it, cards, menus, rows and pills (`theme::pill`) alike, up to 4 pt, so a desktop with square corners gets square ones; true circles stay round. Text is in the desktop's font. The window is one opaque surface. A selection fills with the theme's selection color instead of the accent, outlined where the keys are; the sidebar marks its place with the accent along the row's edge. Section labels are capitals in the theme's blue, and file icons are flat, with the type on a badge in the palette's color for it.

Shapes inside shapes are concentric: an inner radius is the outer one less the gap between them. Rows in a card sit `CARD_INSET`, 6 pt, inside its edge on every side, so their 8 pt corners run parallel to its 14 pt ones. That holds for every rounded surface with rows: menus, popovers, the palette and quick sheets, Settings' page list, and the pane's list and columns. Inside a 1 pt border that's `CARD_PADDING`, and `inset_rows` counts the last `row_slot`'s gap toward the bottom. Text in a card that isn't in a row, such as its header, footer or a section title, starts where its rows' text does, 14 pt in, with `CARD_TEXT_PADDING`. In a menu or list where some rows have an icon or a check, every row keeps that column, so every title starts on one line.

The header of a sheet with a query (palette, Go to Folder, Connect) is a bare field with no outline, as in Spotlight: there is no shape to round. Any field with a visible outline is a pill.

### Size

- Every text button is 24 pt high, with 12 pt side padding, or 8 pt with no fill.
- Every icon button is a 24 pt circle with a 14 pt icon. Inside a row it's a 20 pt circle with a 12 pt icon.
- Every outlined text field is 28 pt high. The exception is rename, which fits inside the row it edits.
- Rows in menus, pickers and popovers are 28 pt, or 40 pt with a muted subtitle on a second line. Sidebar rows are 32 pt, or 40 pt for a drive with its capacity bar and a cloud folder with its free space. File rows follow the Row size setting: 24, 28 or 34 pt. The Overview's rows hold a subtitle in the same 40 pt, `TALL_ROW_HEIGHT`, its two lines at 16 pt each with the icon centered on both. A list keeps a button's room on every row only when one of its rows has a button, as with an icon or check column.
- Rows in a stacked list of highlightable rows have a 2 pt gap (`ROW_GAP`), so highlights never touch. The gap belongs to the row above it: `row_slot` holds the role and the handlers, the row inside holds the highlight, so a hover, click or drop in the gap lands on that row. Two lists differ. The file list is virtualized, its rows touch as in Finder, and a change to its row height touches `uniform_list`, marquee math and the scrolling budget. Column view's rows are the exception and keep the gap, as the sidebar's do, with each row's gap and handlers in its slot; `row_pitch` is the height its math steps by. Settings' page list keeps a plain gap, because each page is a Tab stop whose focus ring has to fit the row.
- The top bar, a sheet's header, the Trash and Recents bars and the sidebar's foot are 40 pt. The path bar and the column titles are 28 pt. A toast is 36 pt. A Settings row is at least 44 pt.

### Pane bars

Every bar at a pane's top or bottom (the Trash header, the column titles, the path bar) comes from `pane_bar`: its text and controls sit `PANE_INSET`, 16 pt, from the pane's edges and are vertically centered. The left text edge of each bar lines up with the others and with the list's rows. A crumb's own padding counts toward the inset, so its text sits on the line and not its hover pill. The 14 pt corners never reach text at that inset. The grid's cells center in their columns, so only their first column comes near the line.

### Sheets with pages

A row that opens a page in the same sheet ends in a 12 pt chevron. → or ↩ opens the page, and the query starts empty with its own filter. The page's name is a button in the header, with a chevron pointing back. Esc goes back, and so does ← with nothing typed, to what was typed before and the row that opened it. A secondary action on a page's row has a row icon button and a key, and the footer names the key.

A sheet with keys of its own has a 32 pt footer under a hairline, with its text 16 pt from the edges: each key in a fully rounded 16 pt cap at 0.08, then what it does, in `TEXT_CAPTION` at 0.65. It lists the arrows, ↩, Esc and what's special to this page, nothing else. Show what would run and dim what wouldn't: the keys skip a dimmed row, and it says why in its subtitle when that isn't obvious.

### Top bar and path bar

The top bar has one job: where am I, among which tabs. It holds Back and Forward, the current folder's name in semibold, and, at the right, Finder's Share button and the jobs ring. Share opens macOS's share menu under it on the selection, and is dimmed while nothing on this Mac is selected. Nothing else goes there, except the search field while the sidebar is closed. The sidebar's button sits after the traffic lights, over the sidebar while it's open. The name is the first tab, so it doesn't move when tabs arrive.

With two or more tabs, each is a 24 pt pill named for its folder, 180 pt wide: 0.14 fill and semibold ink for the active one, none and 0.65 ink for the rest, with the usual hover. A press selects it, a drag reorders it, and hovering shows a 20 pt ✕ over the name's end, which moves nothing. A + follows the last pill. Too many to fit, they shrink to 96 pt, truncating their names, and then the strip scrolls sideways; the active one scrolls into view. The bar always leaves 24 pt to drag the window by.

The path bar is 28 pt, under the files, and part of the pane, so each pane gets its own. ⌥⌘P or Settings hides it, and it's on by default. On the left, in a folder, are the path crumbs. On the right is the status: `1 of 7 selected, 6 bytes · 49.6 GB free`, or `2 items` for search results and Recents. Toasts sit above it.

A crumb has 4 pt of side padding, and its 12 pt chevron has 1 pt on each side. Path crumbs show the current folder and as many ancestors as fit, at full width, counted from the right. Everything else collapses into one "…", which is only a marker: Go to Folder reaches the hidden levels. No ancestor is shown cut short. The current folder's name doesn't truncate until the status text beside it has given way.

⌘L (Edit Path) turns the bar into the folder's path as text, selected, in `TEXT_SMALL` on the crumbs' line, and shows the bar while it's hidden. The status steps aside. It works as Go to Folder does: completions from the disk in a 420 pt `Popover` above the bar, their text on the field's line, Tab to take one, ↩ to go, and a path that isn't there says so in `danger()` in the same popover and goes nowhere. A click on the bar past the last crumb, with an I-beam over it, opens it too; a crumb still goes to its folder. Esc and going give the crumbs back and the keys to the list; a click away gives the crumbs back too. Where there are no crumbs, as on a page, a server or search results, ⌘L opens Go to Folder and a click on the bar does nothing.

A name that can't be used turns the rename field's outline red and shows one short line right under it, over the row below. No row moves, and the line stays in the window.

### Closing the sidebar

⌃⌘S or the icon button closes the sidebar, and it stays closed from then on. The button sits right after the traffic lights, open or closed, so it holds still under the pointer. Back and Forward sit at the sidebar's edge and follow it, stopping short of the button. The sidebar slides on a critically damped spring, as Monocode's does: it looks done in about 130 ms, settles by 280 ms and never overshoots. Pressing again partway reverses it from where it is, at its speed. The sidebar keeps its width while its edge moves over it, its contents fade with it, and the panes lay out to the edge each frame. With Reduce Motion, read at launch, it opens and closes at once. The search field lives in the sidebar, so while it's closed the field shows at the right of the top bar, only while it has the keys or a search is on screen.

### Sidebar sections

Favorites and Locations each fold under their heading. The heading's name and a 12 pt chevron after it, pointing down while open and right while folded, are one button. Each section folds on its own, and the app remembers which are folded across windows and restarts. A folded section's rows are gone for the keys too, and folding moves the keys to the place that's open. Each section's Edit hides while it's folded, and folding ends its Edit session. Folders still pin on a drop on its heading, and ⌘1 to ⌘0 still open favorites.

### Editing Locations

Locations has its own Edit, like Favorites'. While it's on, each row leads with a drag handle, ⌥↑ and ⌥↓ move the row the keys are on, and a click on a row opens nothing. Drives and cloud folders end in an eye instead of Eject: an open eye hides the row, and a hidden row stays in its place with its ink at 0.3 and a crossed-out eye that shows it again. Done or Esc ends the session, and the hidden rows go. The order holds across windows and restarts; a drive Locations hasn't placed yet follows the rest, in the default order. Hide from Sidebar in a row's menu, and Settings, still hide and show drives.

### Favorites' keys

⌘1 to ⌘9 and ⌘0 open the first ten favorites, in the order the sidebar lists them. Recents sits above the Favorites section and isn't one. While ⌘ alone is held, each of those rows shows its shortcut at the end in a `key_cap`, at once and with no fade, and no row moves. An Edit session, a sheet or a menu hides them. A favorite that's unavailable says why in a toast, as a click does.

### Sidebar art

Each app icon but Classic has art behind the top of the sidebar, `assets/sidebars/<icon>-<dark|light>.svg`: one still picture per theme whose right and bottom edges fade through a soft rounded corner, pinned to the sidebar's right edge, so dragging the sidebar wider only uncovers more. The art follows the app icon until Settings › Appearance › App Sidebar picks another, so a nightly shows its night sky and a stable build a plain sidebar. On Linux, which has no icon picker, App Sidebar is the only choice, and it follows the icon the build came with. A nightly's name and icon change in the Dock, unless Settings › Appearance picks another icon.

### Search

The field's leading icon button opens its menu (⇧⌘S), a 360 pt `Popover` under the field. From the top: what a search looks at (Search Names, Search File Contents ⌥⌘F), Search Only and the folder, then Filter's Kind, Size and Date Modified, which type that key into the field (widening the kinds there, or in place of a size or date), then Saved, each 40 pt with its query as the subtitle and row icon buttons to rename (R) and remove (⌫), then Save Search… while something's typed, then Recent and Clear Recent Searches. A name is typed in place of the row. Saving never runs anything, and removing asks nothing, because a saved search is only words. The ✕ at the field's end or Esc leaves a search, and leaving goes back to names and everywhere; with nothing typed, the first Esc does that alone. The icon turns to primary ink while the mode isn't plain, and to a file while it looks at contents, and the prompt says the mode.

A filter typed and finished, with a space after it, becomes a token before the words, as in Finder: a 20 pt pill at 0.14 in `TEXT_SMALL` saying what it means (`Documents`, `Last 30 days`, `Over 1 GB`, `In Work`), and the field's text keeps only the words. Tokens and words are one text, canonical, which a saved search keeps and `find_files` takes, and a kept search comes back as tokens. The words keep 56 pt; past that the tokens scroll sideways. ← or ⌫ at the start of the words steps onto the last token, which takes the accent: ← and → move between tokens, → past the last goes back to the words, ⌫ removes one, Esc goes back to the words, and typing types after them. ↩, Space, ↓ or a press opens a token's 240 pt `Popover` under it: a size's or date's values, or each kind with a check that turns it on or off and leaves the menu open, then Edit as Text, which puts the token back as text ahead of the words, and Remove Filter (⌫). A filter that can't be a token stays text: its key and colon show at 0.65, and one that doesn't parse gets a wavy `danger()` underline once you type past it, while the list says why.

Once a known key and its colon are typed (`kind:`, `size:`, `modified:`), its values show under the field in a 280 pt `Popover`: each a 28 pt row with the token in Menlo `TEXT_SMALL` and what it means at the right in `TEXT_CAPTION`. ↑ and ↓ move, Tab or ↩ takes one, which becomes a token, a press takes it too, and Esc closes the list before it leaves the search. Nothing is offered for a plain word, so typing a name never opens a list.

A content search's matching lines are rows under their file, up to 5 a file. A line's row is the height of every file row, so `uniform_list` still measures one row, and the row stands for its file: a press selects, opens or drags the file, and the keys step from file to file. A selection or stripe covers the file and its lines as one block, with the row radius only at its ends. Selected files next to each other join into one block the same way, as in Finder. The line number is `TEXT_CAPTION` at 0.65, right-aligned in a 40 pt column, and the line is Menlo `TEXT_SMALL` at 0.65 with each match bold in primary ink, without its indent and cut at the start when the first match is far along. Lines only fit the list, so a grid pane shows these results as a list. `, more not shown` in the status says a limit or the time budget left matches out.

### Batch rename

Rename with several selected puts a bar across the pane, above the column titles, and a grid pane shows its rows as a list until it closes. The first line is the rule: Replace or Number as 24 pt pills, its fields, and its options as pills (0.14 fill and semibold when on, as a tab is). Find and Replace With change the name before its extension, or all of it with Include Extension. Number has Name and Start At, whose typed width pads the count, so 001 counts 001, 002. The line wraps in a narrow pane. The second line is what the rule comes to, then Cancel and Apply.

Each selected row shows its new name, medium, with the old one after it at 0.65. A name that can't be used is `danger()` with the reason after it. Selected rows stay at the 0.14 fill wherever the keys are, so that red reads, and they don't open or drag. Sorting or changing the selection counts again in the new order. With a problem on screen, ↩ in a field does nothing and the button says `Skip 2 and Apply`. Esc and Cancel change nothing, and going to another folder or search closes the bar. While Apply waits on the owner the bar says `Renaming…`, its controls are disabled, and the pane takes no keys or presses, so what was sent is what shows. Going elsewhere meanwhile closes the bar, and the toast still says how it went.

### Updates

A signed release checks GitHub 15 seconds after launch, every 4 minutes after that, and when Settings' update track changes. While a newer release is out, a download icon with an accent dot sits left of Settings at the sidebar's foot and opens a 360 pt `Popover` above it. The popover lists what's new, newest first, with Download at the end. Download closes the popover, and the icon becomes a ring that fills as the download arrives. Once the update is in place, a pill reads "Restart in 5s" and counts down to the restart, with Later to put it off. After Later, a restart icon with the dot stays, and its popover has Restart. Check for Updates… reaches the same popover while the sidebar is closed. A debug or ad hoc build says it can't update itself and never reaches the network.


### Anonymous usage

Sharing anonymous usage is off until the user turns it on, from onboarding's checklist or Settings › General › Privacy. While it's on, each launch sends PostHog one `app_opened` event with a random ID, the app's version and macOS's, and nothing about the user's files; turning it off forgets the ID. Only release builds send, and only when the release workflow set `MONODRIVE_POSTHOG_KEY`.

### Notifications

Settings › Notifications, last in its page list, has Allow notifications and Banners and sounds, which opens macOS's own Notifications settings, then a switch for each kind: LocalSend's offers, LocalSend's sends and receives that end, the startup disk running low, and clean worktrees taking more than an amount picked from 5 to 100 GB, 20 by default. All are on by default, and a kind's switch dims while Allow notifications is off. Nothing posts while Monodrive is in front, since its window says the same, nor while an agent runs it. The offers' switch covers AirDrop's chime too. The storage kinds are looked at 10 seconds after launch and every 3 hours, asking Git and measuring only for a switch that's on; each says so once, then keeps quiet for a week, and `notified.json` in the support folder remembers when. Clicking one opens the Overview or the Worktrees page.
### Activity

The jobs ring opens a 320 pt `Popover` under it on a press or ⌥⌘J, and shows the same card while the pointer rests on the ring or the card, after the wait the update card takes. Each job is its title with Cancel or Dismiss, a caption, a bar while it runs, a failure in `danger()`, and its buttons. A job of several items ends its caption with the name of the one it's on, in primary ink, and has a Show Items row under it, with a chevron, that turns to Hide Items. The list is six 28 pt rows at most and scrolls past that: a 12 pt column for a check once an item is done, an accent dot on the one in progress and a ✕ in `danger()` on one that failed, then the name, medium for the one in progress and 0.65 once done, then how it's going at the right in `TEXT_CAPTION`. A skipped or failed item says why in that place, after its name. The rows don't highlight, since they do nothing.

### Inspector

⌘I, or Get Info in a menu, opens a 260 pt panel to the right of the panes, under the top bar, and it stays open from then on; ⌘I again, Hide Inspector or its ✕ closes it. It takes its width from the panes and moves nothing else, and it stays out when the list would keep under 200 pt. It's a card beside the pane's in Rounded, with the 8 pt gap, and a region with a hairline in Boxy.

It's about the pane commands act on: the selection, or with none its folder. From the top: a 96 pt icon or picture, the name in `TEXT_TITLE` medium, centered, the kind at 0.65, then sections. A section is a 14 pt icon at 0.55 and a `TEXT_SMALL` medium label at 0.65, 16 pt below the last, in sentence case, with no color of its own. Under it are 24 pt rows: an 84 pt label at 0.65, and the value at the right in primary ink. What's unknown has no row, not a dash; only what the disk can answer late says so, as `Calculating…`. A press in the panel leaves the keys where they were.

When the selection moves to one item, the panel stays on the last until the new item's read and picture are ready, then swaps them in one frame, with no fade. The disk is read 100 ms after the selection rests, and a read or a folder's total for what's no longer selected is dropped. Past 250 ms the new item shows what the listing knows and fills in as the rest lands. Several items, nothing selected, and opening the panel show at once. Behind a privacy prompt it reads nothing and says so.

### Submenus

A row with a submenu ends in a 12 pt chevron, in place of a shortcut. Hovering opens it at once with its first row level with its parent, overlapping by 2 pt, to the left where the window runs out. It closes 200 ms after the pointer settles on another row, so the way across doesn't close it. → and ↩ take the keys in, ← brings them out, and Esc closes the whole menu. A row that's waiting on the disk, such as `Loading…`, is at 0.65 and the keys skip it.

### Column view

⌥⌘3 shows a folder as Finder's columns. The column with the keys is the pane's folder, so the top bar, the path bar and every command act on it as they do in the list. Every column is 220 pt, with a 0.06 hairline between, and has no title. Its rows stand apart with `ROW_GAP` between them, each with its own corners, so a selection of several doesn't join into one block. A folder's row ends in a 12 pt chevron at 0.55. The columns before the keys' are the folders it was reached through, each showing the one it leads to at 0.14, as a selection whose keys are elsewhere. The last column takes the rest of the pane, at least 280 pt, and hides below 120 pt. Once the chain is wider than the pane it scrolls sideways to keep the last columns in view.

↑ and ↓ move in the keys' column. → goes into the selected folder and selects its first item; ← goes back a column with the folder just left selected, and past the first column the chain starts at the parent. Holding ← stops at the first column. A click in another column moves the keys there, onto what it hit. The chain starts at whatever was opened by other means, such as the sidebar, Go to Folder or a crumb.

The last column lists the selected folder 100 ms after the selection rests, says `Empty folder` at 0.65 when there's nothing, and offers Open for a folder behind a privacy prompt instead of reading it. For a file it's the inspector's header at 128 pt, with Size and Modified; for several items, their count, kinds and size. Search results, Recents, the Trash and batch rename show as the list.

### Groups

Group by Name, Date Modified, Size or Kind puts a folder's files under headings, as Finder's Group By does; choosing the checked one again ungroups. Groups run in Finder's order, newest, largest and A first with folders before files, and the sort orders each group. Dates go Today, Yesterday, Previous 7 Days, Previous 30 Days, then this year's months, then years. A heading's title is semibold, with its count at 0.65 after it.

In the list a heading is a row's height on a 0.06 band with the row radius. The grid has the same band, 28 pt tall with 8 pt above it, over its group's cells. The band leads with a 12 pt chevron at 0.55; a press collapses the group to its heading and shows it again, until the folder or the grouping changes. Headings take no selection or keys: ↑ and ↓ in the grid go to the same column in the row across a heading, or as near it as that row goes. Column view, search results, Recents and a server's folders aren't grouped. The grid draws its lines between two spacers, since `uniform_list` takes rows of one height.

### Two panes

Split View (⌥⌘S) puts two panes side by side, equal to begin with, each with its own column titles, files and path bar. In Rounded each is its own card with an 8 pt gap, and that gap is the divider; in Boxy they touch. Each pane has a 1 pt border: `accent()` on the one commands act on, 0.06 on the other, so turning it on moves nothing else. The divider drags, stops 240 pt from either side, and a double-click makes them equal again. A narrow list drops columns rather than the name, which keeps 160 pt: Kind goes first, then Date Modified, then Size.

### Dragging files

Pressing an item's icon or name starts a drag once the pointer moves; on a selected list row, any part of the row does. Anywhere else a press starts the marquee. An item outside the selection becomes the selection first, as a click would; ⌘ or ⇧ add to it as they do on a click. macOS runs a drag of files from its start, as Finder's, so it carries on through ⌘-Tab into another app and draws the image under the pointer. A server folder's drag stays the window's own, a 32 pt icon with a count badge when there's more than one.

What a drop would land on gets `drop_outline`, 2 pt of accent inside its edge: a folder's row or cell, a crumb, a tab, a sidebar row, or the whole pane for the folder it shows. Between favorites, the gap gets `insertion_line`. A 28 pt pill sits by the pointer, on a `Popover` surface, and says what will happen: `Move report.pdf to Inbox`, `Copy 3 items to Projects`, `Pin docs to Favorites`. It changes with ⌥ and ⌘ while the pointer rests, says Copy until the target's volume has been read, and flips to the pointer's other side at the window's edge. A drop that would do nothing has no outline and its pill says why, at 0.65: `Already in Inbox`. To or from a server it always copies, whatever's held, and names the server: `Copy 3 items to srv on box`. Over what takes nothing, there's no pill. 

Resting on a folder, a tab, a favorite or a drive for 1 second opens it, in the pane under the pointer, or in the pane commands act on from the sidebar; in a server folder's drag Space opens it at once, and "Open folders while dragging" in Settings turns this off. Moving off cancels. What would refuse the drop, packages and unavailable places don't open. Just before opening, the outline pulses once, for 150 ms. Esc cancels the drag and returns the tab, the folder, the selection and Back history to where the drag began, as does a drag of files that ends anywhere but a drop in the window. A drop stays in what opened, and those folders stay in Back history.

### A location that can't open

A restored tab whose drive or folder is gone, or that would raise a privacy prompt, shows what's wrong in the middle of the pane: its name in `TEXT_TITLE`, one line of why, then Back and Go to Folder, and Open when a person has to ask. No file shows and nothing can land there, and the path bar hides, so nothing reaches for a path another drive may have taken. It opens by itself when its drive comes back.

### Overview

A page in the pane from ⌥⌘O. Across the top, the free space and the disk's bar. Under a hairline, two columns split by another. The left takes 30% of the pane, at least 220 pt, and lists 32 pt rows: the startup disk's parts, each with its dot and size (what can be freed first, then the kinds, largest first, then Other), then the other locations, each with its mark and free space, then what agents changed. The picked row is at 0.14, as the sidebar's place is, and the right lists what it holds under a title: its dot or mark, its name in `TEXT_TITLE` semibold, what it is at 0.65, and at the end its size over its share of the used space, or a location's Scan or Connect…. ↑ and ↓ move the pick, and a press on a part of the bar picks it, while the bar's other parts fade to 0.4. With no pick, it leads with what can be freed on a disk under 20% free, or else the largest kind. A pane narrower than 640 pt puts the list under the picks, in one scroll.

### Worktrees

A page in the pane, like the Overview, from ⌥⌘G, Go and the palette. It gets a sidebar row after Recents only once Settings' Sidebar section turns on Show Worktrees, which is off by default. A 40 pt bar says how many worktrees in how many repositories, with Scan Again and Add Repository…. Each repository is a card in `card_fill()`, opaque so its text reads over any background image, with an 8 pt space between cards. Its title keeps its rows' columns: a 16 pt folder in its tint over their icons, its name in semibold over their titles, then its main folder and, at the end, how many worktrees it has at 0.65, ending where the rows' buttons do. A repository added with Add Repository… gets Remove from List, an X shown on hover before the count. The title and the worktrees are 34 pt rows, the worktrees of two 16 pt lines, `CARD_INSET` inside the card's edges with 2 pt between them, and the cards line up with the bar's title and buttons. The list is a `list`, one line a row, so it keeps the selected row in view, keeps its scroll when a scan replaces the rows, and draws each card in slices, with the card's top inset in its title's line and its bottom inset in its last row's. A row leads with a branch icon in the repository's tint, or a commit for a detached HEAD, then the branch, then the folder's name and where it is. The selected row's second line says its changes instead of where it is, read when it's selected and never for the others. Badges at the end say Main and Locked at 0.65, and Missing, Stale, Replaced or Unreadable in `danger()`, ending where the count does. Copy Path and Move to Trash show before the badges on hover and on the selected row, and take no room otherwise, so the badges never move. Copy Path says so in a toast. The main worktree has no Move to Trash; ⌘↓ or a double-click opens the folder, with Back to return, and ⌘⌫ asks.

Removing asks in the Empty Trash card. A worktree with nothing only it holds gets one line and Move to Trash, primary. Uncommitted changes, or commits no other branch, tag or remote has, list in code boxes, up to 10 each, and the button is Move to Trash Anyway in `Caution`: it's reversible, so never `Destructive`. A worktree whose folder is gone offers Forget, or Forget Anyway in `Caution` when its HEAD holds commits nothing else does. The main worktree, a locked one, a link, one holding another worktree, one with submodules and a replaced folder get the reason and OK. ↩ does what the last button says.

### Servers

Until its Edit reorders them, Locations lists the startup disk first, then the cloud folders, the other drives and the saved SFTP servers, then AirDrop, which Edit doesn't move. AirDrop opens its page, which ⇧⌘R opens too, and sends what's dropped on it. Once Settings › General turns LocalSend on, it follows AirDrop, and Edit doesn't move it either; Share… lists it after macOS's services, in place of the LocalSend app's own entry. Its row shows LocalSend's own logo, traced as a glyph and tinted as the other rows' icons are. It opens its page (⇧⌘L), and a drop on it opens the page holding what was dropped, laid out as Finder's AirDrop page: this Mac's name, the devices nearby as 120 pt tiles of a 64 pt circle in a tint per device with their kind's icon, then their name and model, and a footer with Receive files. A drop on a device sends what's dropped. A click opens a 280 pt `Popover` under it: Choose Files…, then Send Clipboard (⌘V), 40 pt with what the clipboard holds as its subtitle, dimmed when it holds nothing a device takes; ↑, ↓ and ↩ work in it, and Esc or a press outside closes it. A clock after Scan Again opens Received Text, a 320 pt `Popover` under it: the text devices sent, newest first, as 40 pt rows of its first line over who sent it and when, where a press copies one again and a ✕ forgets it, then Clear History. Esc or a press outside closes it. An offer from a device asks in the palette's card, ↩ accepting and Esc declining; a message shows its text there, and Copy to Clipboard puts it on the clipboard and in Received Text instead of in a file. An offer chimes as AirDrop does and brings the app forward, and while another app is in front it posts a notification with Decline and Accept, or Copy to Clipboard, which answer it; how a send or receive ended goes to a notification too while another app is in front. A send or receive under way shows in the download's 36 pt card. A drive, cloud folder or server can go by a name of its own in the sidebar, which follows a drive wherever it mounts and leaves the volume's own name and the server's id alone: Rename Location, in its menu, types the name in place of the row's, and an empty name gives back its own. Only iCloud Drive says what's left in its account, and never its total, so no cloud folder has a capacity bar. Its row is 40 pt, like a drive's, and says under its name, in caption at 0.65 and where a drive's bar sits, how much is free, or Couldn't read free space when the lookup fails; the line stays empty until iCloud answers, so no row moves. Every other cloud folder is a 32 pt row. A server is a 32 pt row, named by its id unless it was given a name, with the server icon. While it's connected it ends in a row icon button that ejects, named Disconnect; while it connects, a 12 pt ring at 0.55 sits there instead. A server that couldn't connect grows to 40 pt, with a short reason under its name in `danger()`; the pane says the whole reason. A server's folder is the usual list, always a list. Its path crumbs start with the server's name after a 12 pt server icon, and its status ends `· on box`. A file opened from a server comes down first, in a 36 pt card where a toast shows: the name, a 90 pt progress bar, how much has come, and Cancel.

### Onboarding

A fixed 640 by 520 pt window of its own, not a sheet, because no main window is behind it on first launch. Welcome is centered: the icon, one line of why and the keys to know. The checklist is a card of rows, Full Disk Access first, then the default file browser, anonymous usage and the coding agents, each with a button that turns into a green check as it finishes, and the row stays draggable into System Settings' list until the access is on. ↩ does what the button in the accent color does, Esc goes back a step and never closes it, and ⌘W closes it for now, so it comes back next launch. Open Monodrive is always available, since neither the access nor an agent is required.

### Type

The system font. Menlo only for code, paths in code boxes, tool names and a file's matching lines.

| Size | Constant | For |
|---|---|---|
| 11 | `TEXT_CAPTION` | Shortcuts, descriptions under a label, captions |
| 12 | `TEXT_SMALL` | Buttons, section labels, column titles, messages |
| 13 | `TEXT_BODY` | Rows, body copy, Settings labels |
| 14 | `TEXT_TITLE` | Sidebar rows, a card's title, typed fields |

The Overview's free space is `TEXT_DISPLAY`, 22 pt semibold, the one figure in the app that's larger than a title.

Weights: regular by default, medium for section labels, sidebar rows, primary buttons and what's selected, semibold for the current folder and group titles. The Row size and Label size settings choose from 12, 13 and 14.

### Color

Ink is the theme's content color at a fixed alpha, through `content()`. Nothing else makes a grey.

| Alpha | For |
|---|---|
| 1 | Primary text, a hovered or selected icon |
| 0.65 | Muted text, the lowest alpha text may use: about 4.5:1 on white and on the dark pane |
| 0.55 | Icons at rest and meter fills, 3:1 on both |
| 0.3 | Disabled text and icons only |
| 0.2 | A pressed fill, a switch that's off |
| 0.14 | A hovered button, a selected row, a progress track |
| 0.12 | Outlines of fields and floating surfaces, separators |
| 0.08 | A button at rest, a hovered row |
| 0.06 | Hairlines between regions and Settings rows |
| 0.03 | List stripes and Settings plates |

- On the Overview, each kind of thing has a fixed tint that its part of the disk's bar, its icons and its rows' bars share: `tint_blue()` for Documents, Desktop, Downloads and the other folders in Home, `tint_pink()` for projects, `tint_orange()` for Pictures, `tint_purple()` for Movies and Music, `tint_cyan()` for cloud folders, `tint_indigo()` for apps and their data, `tint_yellow()` for developer tools and hidden folders, and content ink at 0.55 for macOS and the system's folders. `tint_green()` is what the suggestions and the Trash could free, in the disk's bar, "Free up"'s icons and the end of a row's bar that holds a suggestion. Other drives' rows and the locations' marks are content ink, at 0.3 when away. That page alone, except that the Worktrees page gives each repository one of the same tints, minus green, in turn down the list.
- `accent()` with `on_accent()` is for the selection, the row under the keys, primary buttons, switches and focus. Text on the accent stays opaque, secondary text included: at 0.8 it falls to 3.7:1 on some presets.
- `danger()` is for what failed or can't be undone, and only that. `success()` is for what's done.
- A command that trashes or erases files is marked `destructive` in `commands.rs`: today Move to Trash and Empty Trash, and not Remove from Sidebar, which only forgets a bookmark. In the context menu and the palette its title and shortcut are `danger()`. Under the keys, its row fills with `danger_fill()` and all its text is `on_danger()`, at 4.5:1 or better in both themes. The native menu bar stays native.
- Over the background image, content keeps the same ink because the image is dimmed under the list. Check `background.png` in the snapshots, where the image runs from bright to dark, when changing either.
- No raw color in a view. A swatch that shows a color being offered is the one honest exception.

### States

| State | Looks like |
|---|---|
| Hover | A filled button goes from 0.08 to 0.14, or to 0.9 opacity if it's accent or red. A bare control gains the 0.08 fill. Rows gain 0.08. |
| Pressed | Buttons only: 0.2 fill, or 0.8 opacity. |
| Keyboard focus | `focus_ring`, 2.5 pt of accent outside the shape. Fields show it as an accent outline. Every Tab stop shows one. |
| Selected, where the keys are | Accent fill, `on_accent` ink. |
| Selected, keys elsewhere | 0.14 fill, primary ink, as Finder greys its selection. |
| You are here (sidebar, Settings pages) | 0.14 fill, primary ink. |
| Disabled | `ButtonLook::Disabled`: 0.3 ink, no hover, no pointer. It still says what it would do. |
| Destructive | `Destructive` (filled red) only for the final confirmation of what can't be undone. `Caution` (tinted red) for the button that leads there, and for retrying a failure. Moving to the Trash isn't destructive. |

### Spacing

2, 4, 6, 8, 12, 16 and 24 pt. Text in a card lines up with the card's title at 16 pt.

### Elevation

Two levels, both from `floating`: `Popover` for menus, popovers, toasts and the drag's pill, and `Sheet` for sheets over `scrim`. Nothing else casts a shadow, except a control's knob or raised segment. Floating surfaces are frosted in dark themes and opaque in light ones.

### Motion

Nothing moves continuously: it pegs the GPU on high-refresh displays. Everything else is decided in this order, with values from `motion.rs`. `scripts/check-design` rejects a duration or curve written anywhere else.

1. **Should it move?** Frequency decides, not whether a key or the pointer started it. What a person does many times an hour stays still: hover, press, selection, navigation, a listing changing, menus and the command palette. What happens now and then may move: a sheet, a toast, the sidebar.
2. **Why does it move?** To show where something came from or went: the sidebar slides from its edge, and a toast rises from the bottom and sinks back. Or to say a state is about to change: a drag's outline dips once before its folder opens. Never for decoration.
3. **How long, on which curve?**

| Name | Value | For |
|---|---|---|
| `ENTER`, `entrance()` | 200 ms, `ease_out` | A sheet or a toast appearing |
| `EXIT`, `exit()` | 150 ms, `ease_out` | Leaving, faster than appearing |
| `PULSE`, `pulse()` | 150 ms, linear | The drag outline's dip |
| `RISE` | 8 pt | How far something rises as it appears |
| `Slide` | A critically damped spring | The sidebar, and anything a person can reverse partway |

`ease_out` is the quintic ease-out, cubic-bezier(0.22, 1, 0.36, 1). It moves on the first frame, where the eye is, and settles slowly. Nothing eases in, because a slow start reads as lag. Movement across the screen uses `Slide`, which keeps its speed when it reverses, so there's no ease-in-out curve.

4. **What changes?** Opacity, and the offset of a `relative()` element, which lays nothing else out again. `rise_in` fades an element in as it rises `RISE` into place, and `sink_out` fades it out as it sinks back half as far. Width, height and padding don't animate, except at the sidebar's edge, where the panes lay out each frame. GPUI can't scale a div, so nothing grows from a point.
5. **What if it's interrupted?** A one-shot plays once per appearance: a new toast takes the words of the one on screen without moving. A slide turns around from where it is, at its speed.
6. **Reduce Motion**, read at launch, ends every one-shot and slide at once, so nothing moves or fades.

### Haptics and sounds

`feedback.rs` taps the trackpad and plays Finder's sounds. A Force Touch trackpad taps only under a finger, so haptics go with the pointer: a folder opening under a drag and ⌥ or ⌘ flipping a drop between move and copy are a level change, the insertion line finding a slot in Favorites is an alignment, and a drop landing is generic. Nothing taps outside a drag: a shortcut is pressed with no finger on the trackpad. An offer from a LocalSend device plays AirDrop's invite chime. Moving to the Trash and emptying it play Finder's sounds as interface sounds, which macOS silences with "Play user interface sound effects" off. An agent's changes stay silent.

### Copy

- Sentences, descriptions, section labels and errors are in sentence case and end with a period when they're full sentences. Commands keep macOS title case, as Finder does: Empty Trash, Keep Both.
- A toast says what happened, in past tense: `Renamed to "Notes"`. It offers Undo if it can.
- An error says what's wrong in one line, without apology: `"Brief.pdf" is already taken.`. Errors from fsearch pass through as they are.
- Use a file's name where the name is enough. A full path appears only where the path is the point: search results, Recents, Go to Folder, Copy Path.

### Icons

The SVGs in `crates/monodrive/assets/icons`, one stroke weight, tinted with `.text_color`. Sizes are 12 pt inside small controls, 14 pt in chrome and fields, and 16 pt in rows.

A button that shows only an icon names itself while the pointer rests on it, as the Trash and Settings buttons do. Wrap every `icon_button`, `row_icon_button`, `circle_button` and hand-built icon control in `tip`, which puts the name above, or `tip_below` in the top bar, where there's no room above, and under anything the name mustn't cover, such as a video. The name is the button's label in title case, and may add its key: `Close (Esc)`. Only a button whose hover already opens a card that names it, such as an available update, goes without. `scripts/check-design` flags an icon button with no tip.

### macOS conventions

⌘ shortcuts shown with their symbols, Finder's sizes and sort order, Trash instead of delete, ↩ for what a sheet's primary button does, Esc to leave it, and the traffic lights in the 40 pt top bar. Buttons sit at the end of a card, with the primary one last.

## Primitives

All in `theme.rs`, except motion, which `motion.rs` holds and Motion describes. Each returns an element the caller extends.

- `radius_row()`, `radius_card()`, `radius_thumb()`; `TEXT_CAPTION`, `TEXT_SMALL`, `TEXT_BODY`, `TEXT_TITLE`; `TITLE_BAR_HEIGHT`, `PATH_BAR_HEIGHT`, `PANE_INSET`, `CARD_INSET`, `CARD_PADDING`, `CARD_TEXT_PADDING`, `ROW_HEIGHT`, `TALL_ROW_HEIGHT`, `SIDEBAR_ROW_HEIGHT`, `ROW_GAP`, `BUTTON_HEIGHT`, `FIELD_HEIGHT`.
- `content`, `accent`, `on_accent`, `danger`, `danger_fill`, `on_danger`, `success`, `scrim`, `well`, `knob`, `raised`, `card_fill`: colors. `knob_shadow`, `raised_shadow`: shadows; `knob_depth(knob, dimmed)` puts the knob's on it. `focus_ring(control, focus)` rings a Tab stop.
- `text_button(id, label, look)`: the usual button. `button(id, look)` is its frame, for a label with an icon or one that changes. `ButtonLook` is `Secondary`, `Primary`, `Destructive`, `Caution`, `Ghost` or `Disabled`.
- `icon_button(id, label, path, enabled)` in chrome, `row_icon_button(id, label, path, ink)` inside a row, `circle_button(id, label, side)` for a circle with other contents, such as the jobs ring.
- `pane_bar(height)`: a bar at a pane's top or bottom.
- `field(border)`: a text field's outline.
- `switch(on, enabled)`: a switch's look, without its role or handlers. A disabled one is dimmed.
- `checkbox(on)`: a checkbox's 14 pt box, without its role, label or handlers. It goes inside a ghost `button` whose label follows it, as the preview's Prettify does.
- `row_slot(id)`: where a stacked row's role and handlers go, gap included. `row(active)`: the row inside it, in a menu, picker or popover. `row_muted(active)` is its secondary ink. `destructive_row(active)` and `destructive_ink(active)` are the same for a command marked `destructive`.
- `drop_outline()`: what a drop would land on, over it; the caller gives it the shape's radius. `insertion_line()`: where a drop would land between stacked rows, in the gap under the row above.
- `floating(elevation)`: a floating surface. Its contents need `relative()`.
- `tip(button, label)`, `tip_below(button, label)`: a button's name in a small card, above or below it while the pointer rests on it. Every icon button takes one.
- `progress_track()`, `progress_fill(fraction)`: a 4 pt bar.
- `key_cap(key)`: a shortcut in a 16 pt cap, in a sheet's footer or a row.
- `icon(path, side)`, `section_label(label)`.

Add a primitive once two views need it. Until then, build from the scales.

## Mistakes to avoid

- **A hand-built button.** `div().role(Role::Button).h(px(22.))` drifts within a release. Use `text_button` or `button`, and chain what's special.
- **A radius picked by eye.** 5, 6, 7 and 10 pt all look fine alone and wrong together. There are three radii and `rounded_full`.
- **A one-off text size.** 12.5 pt came from matching a mockup. Pick from the scale.
- **Faint text.** `content(0.35)` looks refined on the author's display and fails on a light theme. Text stops at 0.65; only disabled text goes lower.
- **An error in the accent.** Go to Folder and the shortcut recorder used to do this. Failure is `danger()`.
- **A local red or green.** Settings had its own for errors and for Added. Use the tokens, which are tuned for both themes.
- **Touching highlights.** A hovered row against a selected one reads as one block. Stack rows in `row_slot`, so the gap is there and still answers.
- **A crowded top bar.** A status, an error or a button added there squeezes the name that says where you are. Put it in the path bar, or next to what it's about.
- **A hint for what a disabled control already shows.** A grey Put Back says there's nothing to put back; "Select items to put back." beside it says the same thing twice. Keep text for a real refusal, such as selected items with no known origin.
- **A second shadow.** Each surface once had its own. Use `floating`.
- **Control heights that vary by screen.** A button in a card is the same height as one in Settings.
- **Label mismatch.** A button whose visible label changes still needs an `aria_label` that says what it does.

## How to verify

- `scripts/check-design`, part of `scripts/check`, fails on a raw radius, color, shadow, text size, icon size or ink alpha in a view, on any line layout, and on an import of a raw color. A justified exception is a `// design: <reason>` comment on the line or the line above. It reads text and isn't a Rust parser, and `scripts/check-design-fixtures` holds the cases it must catch and leave alone. Add a fixture when something slips past it.
- `cargo run -p monodrive --example snapshot` draws every surface to `target/snapshots`, dark, and to `target/snapshots/light`. Run it before and after a visual change, and look at both.
