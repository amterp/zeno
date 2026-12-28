## Lua API reference

Lua API 0.13. Oldest supported version 0.3.

The 0.1 API was used during development. The first release ships 0.2.

### Functions and live values

| Name | Since | Meaning |
|---|---|---|
| `ui.overlay(key, spec)` | 0.8 | Publish or replace an overlay from a handler. Returns its generation and private response handle, or nil, a reason and, since 0.12, a sentence saying what is wrong, which the plugin's log has too. |
| `ui.remove_overlay(key)` | 0.8 | Withdraw this load's overlay under key, if present. |
| `ui.respond(handle, generation, button)` | 0.8 | Press a button from a workstation handler using a publisher's response handle. Returns true, or nil, a reason and, since 0.12, a sentence saying what is wrong. |
| `zeno.api_version` | 0.1 | Version of the Lua API. |
| `zeno.plugin` | 0.1 | This plugin's name, version and source. |
| `zeno.config` | 0.1 | Settings resolved for this plugin. |
| `zeno.person` | 0.1 | Whether the person is in reach. |
| `zeno.machine` | 0.2 | This daemon's identity, name, version and home. |
| `zeno.machines()` | 0.2 | Known daemons and the state of their links. |
| `zeno.on(kind, [opts], fn)` | 0.2 | Register an event handler. Pass a name, a list of names or a prefix ending in .*. |
| `zeno.every(duration, fn)` | 0.1 | Run a handler at an interval. Returns a cancellable timer. |
| `zeno.exec(argv, [opts])` | 0.5 | Run a command on this daemon. Pass `on_exit` for a callback, or omit it in an action or command to await the result. An optional `match` byte regex checks stdout lines and sets `matched` in the result. |
| `zeno.spawn(argv, [opts])` | 0.5 | Start a subprocess on this daemon. Deliver output to `on_lines` and the exit to `on_exit`. Returns a handle with `:stop()`, or nil and an error. Pass `await = true` in an action or command to wait for the child to launch. |
| `zeno.proc` | 0.5 | Watch a process on the daemon running this plugin. |
| `zeno.proc.watch_pid(pid, opts)` | 0.5 | Watch a PID until it exits. Pass `on_exit` and an optional `expected_start_time_ns`. Returns a handle and the process identity, or nil and an error. |
| `zeno.fs` | 0.5 | Read, write and inspect local files on the daemon running this plugin. |
| `zeno.fs.read(path, [opts])` | 0.5 | Read a regular file, up to 4 MiB. Returns a result with bytes and content. |
| `zeno.fs.write(path, content, [opts])` | 0.5 | Write up to 4 MiB, atomically by default. Options are atomic, append and create_parents. |
| `zeno.fs.stat(path)` | 0.5 | Read existence, kind, size in bytes and modification time in Unix milliseconds. |
| `zeno.json` | 0.9 | Turn Lua values into JSON text and back, by the rules that carry records and events. |
| `zeno.json.encode(value)` | 0.9 | Return JSON text for a value. A table with only a sequence is an array, `zeno.array({})` an empty one, and any other table an object with string keys; an empty table is `{}`. `nil` and `zeno.null` are `null`, and object keys come out sorted. Raises for a function, a table nested more than 32 deep or holding itself, a table mixing a sequence with named keys, NaN or infinity, text that is not UTF-8, or more than 100000 values or 4 MiB of text. |
| `zeno.json.decode(text)` | 0.9 | Parse JSON text. Returns the value, or nil and a reason naming the line and column; text nested more than 128 deep is refused that way too. Arrays come back marked with `zeno.array`. A number written without a fraction or exponent and within the signed 64-bit range comes back an integer, and any other a float. It decodes `null` in an array as `zeno.null` and in an object as an absent key, and a document that is only `null` as `zeno.null`. Raises when text is not a string, or when what it holds passes the plugin's memory limit. |
| `zeno.after(duration, fn)` | 0.1 | Run once after a duration. Returns a cancellable timer. |
| `zeno.at(at_ms, fn)` | 0.2 | Run once at a Unix timestamp in milliseconds. Returns a cancellable timer. |
| `zeno.watch_panes(kinds, filter, fn)` | 0.2 | Run fn(pane) for each matching pane whose record or dependencies changed. Returns a watch. |
| `zeno.watch(kinds, fn)` | 0.2 | Run fn() when an event or a requested dependency changes. Returns a watch. |
| `zeno.again(opts)` | 0.2 | From a watch, request one more run at a time (at_ms or after), when pane changes, or when panes matching a filter change. |
| `zeno.action(name, spec, fn)` | 0.1 | Register an action for the omni bar and CLI. |
| `zeno.link_rule({ id, pattern, [priority], [preview], url or action })` | 0.5 | Register a custom terminal link rule at workstation plugin load. A lower priority matches earlier (default 100). Pass a URL template or an action registered by this plugin. |
| `zeno.link_rule({ ..., preview = fn or { load = fn, [cache_ms], [pin], [overlay] } })` | 0.11 | Load a rule's card when the pointer rests on a match. `fn(ctx)` gets `ctx.args.match`, `ctx.args.captures`, `ctx.pane`, `ctx.daemon` and `ctx.caller == "hover"`, may wait on `zeno.exec`, and returns a card (`title`, `body`, `tone`, `status`, `shortcut`) or nil. `overlay` shows until it returns. A card is kept for `cache_ms` (default 60000, at most 3600000). The match is untrusted terminal text, and the function runs with no click. |
| `zeno.command(name, spec)` | 0.1 | Register a CLI command. |
| `zeno.group_defaults({ default, named })` | 0.2 | Declare a default policy and policies for named groups, applied when a group is made. |
| `zeno.panes([filter])` | 0.2 | Read local and linked panes. `filter` is a pane filter, or since 0.12 a list of them, any of which may match. |
| `zeno.pane(ref)` | 0.1 | Read one pane by ID, callsign or name. Returns nil when absent. |
| `zeno.pane.focused()` | 0.5 | Read the pane with the workstation keyboard, or nil. |
| `zeno.windows()` | 0.5 | Read the workstation's saved windows, including closed ones. Each has an id, open flag, optional title, active_tab, frame, display, full_screen flag, sidebar flag, sidebar_width_points, and floating list. |
| `zeno.window.focused()` | 0.5 | Read the focused workstation window, or nil. |
| `zeno.window.new(opts)` | 0.5 | Open a window with a new terminal on opts.machine or move opts.tab into it. Requires operation. The result carries the window ID. |
| `zeno.window.close(window_id, [opts])` | 0.5 | Close the window and keep its tabs. The last open window and a window held open by a sheet are refused. |
| `zeno.window.forget(window_id, [opts])` | 0.12 | Remove a closed window and close its idle shells. Refuses if a pane holds an agent or a running command. |
| `zeno.window.focus(window_id, [opts])` | 0.5 | Bring a window forward, reopening it if closed. |
| `zeno.window.set_frame(window_id, {x, y, w, h}, [opts])` | 0.5 | Move and resize a window in logical points. Set opts.display to name a display. Requires a platform that positions windows. |
| `zeno.window.set_sidebar(window_id, shown, [opts])` | 0.8 | Show or hide a window's sidebar. Set opts.width_points to resize it as well; a width outside 140 to 480 points is held to the nearer limit. |
| `zeno.window.screenshot(window_id)` | 0.11 | Take a PNG of a whole window as the Zeno app draws it: its chrome, terminals, canvases, and the panels and sheets over it, at the display's scale. Returns `{ png, width_px, height_px, width_points, height_points }`, where `png` is the file's bytes as a string, or nil and a reason: `no_window` for a window that does not exist or is closed, `needs_window` when no Zeno app attached to this daemon can take it, `cannot` when the window is minimized or the picture is more than the plugin's memory holds, or `no_answer` when the app did not answer within 10 seconds. The call waits for the app, so take one from a handler rather than on every event. Raises in a link rule's preview. See `zeno docs window`. |
| `zeno.tabs([window_id])` | 0.5 | Read a window's tabs in order. Each has an id and its window's id. Omit window_id to use the focused window. |
| `zeno.tab.active([window_id])` | 0.5 | Read the tab a window shows, or nil. Omit window_id to use the focused window. |
| `zeno.tab.new(opts)` | 0.5 | Make a tab and its first terminal in opts.window or the focused window. Takes pane, machine, directory, run, name and focus. Requires operation. The result carries tab, pane and callsign. |
| `zeno.tab.focus(tab_id, [opts])` | 0.5 | Show the tab and focus its window, reopening it if closed. |
| `zeno.tab.reorder(tab_id, [placement], [opts])` | 0.5 | Place the tab in placement.window or its current window. Specify before, after, or the one-based final index. Omit all three to append. |
| `zeno.tab.rename(tab_id, name, [opts])` | 0.5 | Name a tab. Pass nil to clear the name. |
| `zeno.tab.color(tab_id, color, [opts])` | 0.5 | Color a tab. Pass nil to clear the color. |
| `zeno.tab.close(tab_id, [opts])` | 0.5 | Close the tab and all its panes. |
| `zeno.tab.hide(tab_id, [opts])` | 0.10 | Take the tab out of its window with its panes still running, as core.hide_tab does. Every machine holding part of the tab hides its part. A tab already hidden ends `done` with `already`. `zeno.pane.show` brings back the part on that pane's machine. |
| `zeno.tab.zoom(tab_id, pane_ids, [opts])` | 0.5 | Show an ordered selection of the tab's tiles. The tab record's zoomed field holds those IDs. |
| `zeno.tab.unzoom(tab_id, [opts])` | 0.5 | Show all the tab's tiles. |
| `zeno.pane.focus(pane, [opts])` | 0.5 | Focus the pane, its tab and its window. Restores and raises a floating pane. |
| `zeno.pane.move(pane, opts)` | 0.5 | Move or float a pane within the workspace on the daemon that runs it. Target opts.tab or the active tab of opts.window, split beside the target tab's selected pane, or set floating, scope ("tab" or "window"), rect ({x, y, w, h}) and minimized. |
| `zeno.pane.move(pane, opts)` | 0.10 | `onto` names a tiled pane, by record, ID or callsign, to put this one beside: on the `split` side of it, or with no `split` trading places with it when one tab holds both, and landing to the right of it in its tab otherwise. `new_tab = true` moves the pane into a tab of its own, in the window that shows it and without showing the tab; `name` names that tab, and the intent that ended `done` has the new tab's `tab`. Each is a destination of its own: `onto` takes only `split`, and `new_tab` only `name`. |
| `zeno.pane.resize(pane, { direction, [by] } | { equalize })` | 0.10 | Move a divider of a tiled pane's tab, as `zeno pane resize` does. `direction` ("left", "right", "up" or "down") moves the pane's edge on that side that way, or the edge on the far side where the pane has no divider there. `by` is the share of the split's length the divider moves, between 0 and 1; without it the divider moves the step a keyboard resize takes. `equalize` evens out splits instead: `true` or "tab" for every split of the tab, "row" for the panes side by side with this one, "column" for the panes stacked with it. Ends `done` with `already` when no divider moved, and is refused `invalid` for a floating pane. |
| `zeno.pane.set_rect(pane, {x, y, w, h}, [opts])` | 0.5 | Move and resize a floating pane in fractional coordinates of its tab or window. |
| `zeno.workspace.batch(changes, [opts])` | 0.8 | Apply several workspace changes as one intent. Each change is a verb, a target and the options that verb takes as its own call, named in the same table: `{ "tab.zoom", tab_id, panes = { pane_id } }` or `{ "window.set_sidebar", window_id, shown = false }`. The verbs are window.focus, window.set_frame, window.set_sidebar, tab.focus, tab.reorder, tab.rename, tab.color, tab.zoom, tab.unzoom, pane.focus, pane.move and pane.set_rect, up to 64 changes. Zeno checks every change before any takes effect, so one bad change refuses the whole batch and the refusal names it. A zoom or pane.set_rect after a pane.move is judged when it runs, and a change that fails after an earlier one took effect ends the batch `unknown`. The changes run in order, and consecutive changes to frames, sidebars, focus and tab order are written in one commit, which the window lays out once. A guard is about the pane the first change is about. |
| `zeno.workspace.batch(changes, [opts])` | 0.9 | A change may also hold its options as a table in third place: `{ "pane.move", pane_id, { tab = tab_id, split = "right" } }`. An option set both by name and in that table, a third element that is not a table, or an element past the third raises an error naming the change. |
| `zeno.workspace.batch(changes, [opts])` | 0.10 | A batch also takes pane.resize (judged as it runs when it follows a pane.move), tab.hide (a later change naming the tab it hides, or a pane in it, refuses the whole batch), and pane.set_font_size (whose option is `size`). A pane.move with `new_tab` makes a tab, so it stays a call of its own. |
| `zeno.displays()` | 0.5 | Read the last displays the workstation saw. Each has id, name, frame, visible_frame, scale and primary. Rectangles use x, y, w and h in logical points from the primary display's top left. A daemon without a workspace returns empty lists and nil single records. |
| `zeno.pane.lifecycle(id)` | 0.5 | Read a local or linked pane by ID. Returns `open`, `closed` while it can be reopened, or `unknown`. Linked panes reflect the last known state while the link is down. |
| `zeno.pane.font_size(pane)` | 0.10 | Read how far a pane's text is from the configured size, in whole points: 0 for a pane nobody sized. Returns nil for a pane this daemon does not see, and on a daemon that keeps no workspace, such as an SSH machine's. |
| `zeno.pane.set_font_size(pane, size, [opts])` | 0.10 | Size a pane's text. `size` is a whole number of points from the configured size, held to 64 either way, or `larger`, `smaller` or `reset`. |
| `zeno.pane.rename(pane, name, [opts])` | 0.5 | Name a pane, or take its name away with nil. `pane` is a pane, its ID or its callsign. Returns an intent, as every function under `zeno.pane` that acts on a pane does. |
| `zeno.pane.color(pane, color, [opts])` | 0.5 | Color a pane with a terminal hue or #rrggbb, or take its color away with nil. |
| `zeno.pane.quiet(pane, quiet, [opts])` | 0.5 | Make a pane quiet, so that nothing about it interrupts the person, or end that with false. |
| `zeno.pane.mark_unread(pane, [opts])` | 0.5 | Mark an idle agent's finish unread, as one that finished out of sight is. |
| `zeno.pane.mark_seen(pane, [opts])` | 0.5 | Mark a pane's finish seen. |
| `zeno.pane.hide(pane, [opts])` | 0.5 | Hide a pane from every window, in a tab of its own, with its agent running. |
| `zeno.pane.show(pane, [opts])` | 0.5 | Show the hidden tab that holds a pane. |
| `zeno.pane.restart(pane, [opts])` | 0.5 | End a pane's agent and start it again in its session, as `zeno pane restart` does. `env` in opts is a table of variables to set for it. The intent that ended `done` has `program`, `killed` and `typed`. |
| `zeno.pane.send(pane, opts)` | 0.10 | Type into any terminal pane at once, as `zeno pane send` does: `text`, then `keys`, then Return with `enter`. It works on a plain shell and on a dialog, and does not wait for an agent to be ready. To give an agent a line once it is idle at an empty prompt, use `pane:type`. Returns an intent. It ends `done` once the input is handed to the pane's terminal, or with `confirm` once the pane shows it. A send that was typed and could not be confirmed ends `unknown` with `interrupted`, and is never typed again under its operation. When the daemon has a sentence about why it typed nothing, or could not confirm, the ending has it as `message`. |
| `zeno.pane.read(pane, [opts])` | 0.10 | Read a terminal pane's text, as `zeno pane read` does. With no options it is the newest page, up to 4 MiB. Or give one of: `rows` (also `newest`), the newest that many rows; `from`, a row number to start at, with an optional `count`; `turn = true`, what the pane's agent printed since it last went to work; or `find`, literal text to search for, ignoring ASCII case. Rows are numbered from the start of the pane's history and keep their numbers as older ones are trimmed. A page is `{ text, first_row, rows, oldest_row, end_row, turn_row, turn_moved }`, where `rows` counts the rows in `text`, `end_row` is the row after the last one held, and `turn_row` is nil unless `turn` was asked for. `find` returns `{ rows, alternate }`: the number of each row where a match starts, and whether they number the alternate screen. Returns nil and a reason on failure: `no_pane`, `invalid` for a pane with no terminal, `cannot` when no turn has started, a search matches too much or the result is more than the plugin's memory holds, `unreachable` when the link is down or does not answer within 2 seconds, or `peer_too_old`. Options that do not go together raise an error. |
| `zeno.pane.new{ operation, [run | command], [directory], [env], [name], [helper_of], [hidden], [quiet], [show_in_sidebar], [machine], [tab], [window], [split], [floating], [scope], [rect], [minimized] }` | 0.5 | Make a pane, as `zeno pane new` does with no window. `operation` is required. `run` is a shell line, and `command` a list of words quoted into one. `helper_of` is the pane it is a helper of, and the pane its guards are about. `machine` is the daemon to make it on, as a pane's `source.daemon` or a machine's `daemon` names it. `tab`, `window`, `split`, `floating`, `scope` ("tab" or "window"), `rect` ({x, y, w, h}) and `minimized` place the new pane in the workspace. `tab` is a tab's id, or a pane's id for the tab that pane is in, and with `scope` "window" it means the window holding that tab. With neither `tab` nor `window` the pane goes to the focused window. Since 0.6, `show_in_sidebar = false` leaves the pane out of the sidebar. The intent that ended `done` has the new pane's `pane` and `callsign`. |
| `zeno.pane.new{ ..., [beside], [ratio] }` | 0.10 | `beside` names the tiled pane to split, by record, ID or callsign, where `split` alone splits the selected pane of `tab`. It needs `split` and takes no `tab` or `window`. `ratio` is the share of the split the existing pane keeps, between 0 and 1, and half without it. It needs `split` too. |
| `zeno.pane.reopenable()` | 0.10 | Read the closed panes that can still be reopened, here and on linked machines, the last to close first. Each is a `ReopenablePane`, which `zeno.pane.reopen` takes. A field its machine did not say, as one on an older Zeno does not, is absent, and a pane with no `closed_at_ms` is listed last. While a link is down, its machine's panes are listed as last known. |
| `zeno.pane.reopen(pane, [opts])` | 0.10 | Bring back a closed pane, as `zeno pane reopen` does: under its id and callsign, where it was in its tab, with its agent's session started again. `pane` is its id, its callsign as it closed, or a record of it, such as one `zeno.pane.reopenable` returned. It reopens on the daemon a record names as its `source.daemon`, else on the one that remembers closing it; `machine` names another. A pane closed out of a tab that still holds panes on other machines gets a tab of its own. The keyboard stays where it is unless `focus` is true, which also shows the pane's tab if it was hidden. Takes no guards, since they read a live pane. The answer can take a few seconds, while what ran in the pane ends. The intent that ended `done` has the `pane` and the `callsign` it came back with. Refused `no_pane` when no daemon remembers the pane: its time is up, or it is open already. |
| `zeno.pane.adopt(target, parent, [opts])` | 0.10 | Make a helper the helper of another pane, as `zeno pane adopt` does. `target` is the helper, or `{ helpers_of = pane }` for every helper of a pane but `parent` itself. The panes may be on any linked machine, and a pane in `helpers_of` that has closed is named by its id. A helper in a hidden tab its old parent's helpers had to themselves moves to the new parent's helpers' tab. The intent that ended `done` has `helpers`, the IDs of those that changed parent, and is `already` when none did. Nothing changes when it is refused: `no_pane` for a pane that is not open, and `cannot`, with a `message`, for a pane that is no helper, a pane with no helpers, or a parent that is one of the helpers or below one. It ends `unknown` when only some were handed over, and `message` names them. Guards are about the one helper, so `helpers_of` takes none. |
| `zeno.msg.history(group, [opts])` | 0.10 | Read a group's log, as `msg.history` in the API does. `group` is a group or its name. With no options it is the newest 100 entries. `after` and `before` are entry numbers, and leave out those two entries themselves; `limit` is how many to read, at most 1000. When more match, the newest are kept. A page is `{ group, entries, more, held_after, deleted }`. `entries` run oldest first, and each is an entry as the API gives it: `number`, `at_ms`, and `what`, which names the field holding the rest, such as `post` with its `author`, `to` and `body`. `more` says that older entries of the range were left out, by `limit` or because a page holds at most 4 MiB; read them with `before` set to the number of the page's first entry. No entry at or below `held_after` is kept. `deleted` is true for a deleted group, which has no entries. Returns nil and a reason on failure: `no_group`, `cannot` when the page is more than the plugin's memory holds, `unreachable` when the link to the machine that keeps the group is down or does not answer within 2 seconds, or `peer_too_old`. |
| `zeno.msg.group_new(group, { operation, members, [policy] })` | 0.10 | Make a message group on this daemon, as `zeno msg group new` does. `operation` is required. `members` is a list of participants, each a name, a pane or its ID or callsign, or `"@human"`; at least one is needed, since the group is Zeno's to make and not to join. `policy` is a table of the fields to set over what a new group starts with, spelled as `zeno.group_defaults` spells them. A name that means nobody makes no group. Returns an intent, as every function below does. It ends refused with `exists` when the name is taken. |
| `zeno.msg.group_set(group, { policy })` | 0.10 | Change the fields of a group's policy that `policy` gives: `ring`, `allow`, `membership`, `may_override` and `delivery`. The group keeps the others. A plugin acts as Zeno, whom no group's `membership` holds, so it can change a group that only its director may. |
| `zeno.msg.group_add(group, members, [opts])` | 0.10 | Add a member, or a list of them, to a group. A refusal adds nobody, and adding somebody already there ends `done` with `already`. |
| `zeno.msg.group_remove(group, members, [opts])` | 0.10 | Remove a member, or a list of them, from a group. A refusal removes nobody, and is `not_member` for somebody who is not in the group. |
| `zeno.msg.group_delete(group, [opts])` | 0.10 | Delete a group with its log, letting every member go. |
| `zeno.msg.pause(group, [opts])` | 0.10 | Pause a group: its posts are kept and ring nobody but the person until it is resumed. Pausing a paused group ends `done` with `already`. |
| `zeno.msg.resume(group, [opts])` | 0.10 | Resume a paused group, ringing each member once for what it holds unread there. |
| `zeno.msg.open(group, { [hidden], [tab], [window], [split], [floating], [scope], [rect], [minimized] })` | 0.10 | Show the person a group's conversation in a pane, as `zeno msg open` does, and move the keyboard there. A pane already open for the group, on any machine, is brought forward, and the placement options are not read, except that `minimized = true` leaves it and the keyboard alone, as `hidden` does. Otherwise one is made on the person's own machine, placed as `zeno.pane.new` places a pane, or to the right of the pane the keyboard is in when no option is given, or in a tab of its own when the window has none. `hidden = true` makes it hidden, takes no placement, and leaves the keyboard alone. The intent that ended `done` has the pane's `pane` and `callsign`, and `already` when there was nothing to change. Refused `not_member` when the person is not in the group. |
| `zeno.msg.close(conversation, [opts])` | 0.10 | Close a conversation's pane, named by its group, or by the pane, its ID or its callsign. The person stays in the group. Refused `no_pane` when no pane is open for the group, or the pane named shows no conversation. |
| `zeno.forward.add{ machine, listen, to, [reverse] }` | 0.10 | Forward a port or a Unix socket over the SSH link to a machine, as `zeno forward add` does. `machine` is the SSH machine's name in config.toml. `listen` is where to listen on this machine, and `to` what that reaches on the other; with `reverse = true` it listens on the SSH machine and reaches this one. Each is a TCP port on loopback or the absolute path of a Unix socket, and a `listen` of 0 takes any free port. The forward stays until it is removed. Returns an intent, which ended `done` has the forward's `id` and the address it got as `listen`, and `already` when one was asked for with the same two ends. Like every function here it works only on the daemon of the machine the app runs on, and is refused `unsupported` on an SSH machine. A refusal has the daemon's sentence as `message`. |
| `zeno.forward.list([machine])` | 0.10 | Read the SSH forwards, of one machine or of all. Each is `{ id, machine, reverse, listen, to, active, detail, pane }`: `listen` and `to` are addresses such as `127.0.0.1:3000` or a socket's path, `detail` says why one that is not `active` is down, and `pane` is the pane whose port it forwards, when it was opened for one. Returns nil and `unsupported` on an SSH machine. |
| `zeno.forward.remove(forward, [opts])` | 0.10 | Close a forward, given its id or a table that has one, such as a row of the list or the intent that made it. Refused `invalid` when there is no such forward. |
| `zeno.forward.open(pane, { [port] })` | 0.10 | Find a port a pane's processes listen on and make it reachable from this machine, as `zeno forward open` does without opening a browser. `port` says which, and is needed when the pane listens on several. The intent that ended `done` has the `url`, to pass to `zeno.open_url`. For a pane on an SSH machine it also has the forward's `id` and `listen`; a second call for the pane finds the same forward, and a window removes it once the pane closes. Refused `cannot` when the pane listens on no port, or not on that one, and `invalid` when it listens on several and none was named. |
| `zeno.canvas.open{ operation, kind, body | url, [image_type], [title], [name], [beside], [side], [ratio], [show_in_sidebar] }` | 0.5 | Make a canvas pane holding a document, as `zeno canvas open` does. `operation` is required. `kind` is "markdown" or "html", and `body` its text. Since 0.10, `kind = "url"` shows the page at `url`, an `http://` or `https://` address, and takes no `body`; `kind = "image"` shows the bytes in `body`, with `image_type` "image/png", "image/jpeg", "image/gif", "image/webp" or "image/svg+xml". The options of a call hold at most 4 MiB, an image's bytes included, so a plugin writes a smaller document than the 12 MiB `zeno canvas write` takes. A URL ends the intent `policy` when `open_urls` is set to deny and `invalid` when a canvas does not load it, and either new kind ends `peer_too_old` on a linked daemon before 1.28. `beside` is the pane it splits, and the pane its guards are about; `side` is "left", "right" (when not said), "up" or "down", and `ratio` the share of the split that pane keeps. With no `beside` it gets a tab of its own. Since 0.6, `show_in_sidebar = false` leaves the canvas out of the sidebar. The intent that ended `done` has the canvas's `pane`, `callsign` and `revision`. |
| `zeno.canvas.write(pane, { kind, body | url, [image_type], [title] })` | 0.5 | Replace a canvas's document whole, with a document of any kind `zeno.canvas.open` takes. The intent that ended `done` has the `revision` the write became. |
| `zeno.canvas.emit(pane, event, [data])` | 0.8 | Send a transient event to an open HTML canvas by pane record, ID or callsign. The event name is 1 to 128 UTF-8 bytes. Pass a JSON value of at most 64 KiB after encoding (nil becomes null). Returns true when an attached app accepted the event, or nil and a reason: `invalid` for an oversized or empty name or oversized data, `no_pane` for a closed or unknown pane, `cannot` for a pane without an HTML canvas or no app accepting events, `unreachable` for a failed daemon link, or `peer_too_old` for a linked daemon before 1.26. Invalid Lua types raise an error. Only listeners registered through `window.zeno.on` for that HTML revision can receive it. Requires `canvas_policy = "unrestricted"` in the app for delivery. See `zeno docs canvas`. |
| `zeno.canvas.read(pane)` | 0.5 | Read the last written document: `revision`, `kind`, `body`, `title`, and `image_type` for an image. Since 0.7, a URL canvas also returns its stored address as `url`. If a window reported on this HTML revision, `script_errors` is a list of `{ kind, message, line, column, source }` and `script_errors_truncated` says whether the report was cut short. An empty list means no errors were reported. Error kinds are "parse", "exception", "rejection" and, since 0.8, "load" for a `<script src>` that did not load. Line and column start at 1, or are 0 when unavailable. Returns nil and a reason on failure: `no_pane`, `cannot` for a pane without a canvas, `unreachable` when the link is down, or `peer_too_old` when the daemon cannot serve the read. |
| `zeno.canvas.screenshot(pane, { [full_page] })` | 0.8 | Take a PNG of a canvas's page as the Zeno window drawing it shows it, at the display's scale: the part in view, or since 0.12 the whole page with `full_page = true`. Only a canvas this daemon runs, by pane record, ID or callsign. Returns `{ png, width_px, height_px }`, where `png` is the file's bytes as a string, or nil and a reason: `no_pane` for a pane this daemon does not run, `invalid` for a pane that is not a canvas, `needs_window` when no Zeno window attached to this daemon can take it, `cannot` when the window could not (the canvas is hidden or still loading, or the whole page is too large for one picture) or the picture is more than the plugin's memory holds, or `no_answer` when it did not answer within 10 seconds. The call waits for the window, so take one from a handler rather than on every event. Raises in a link rule's preview. See `zeno docs canvas`. |
| `zeno.canvas.scroll(pane, { to | by })` | 0.12 | Scroll a canvas's page, of any kind. Give one of the two: `to` is "top", "bottom", a distance from the top in CSS pixels, or a CSS selector whose first match goes to the top of the view, and `by` a number of views to move down, or up when negative, fractions included. Only a canvas this daemon runs, by pane record, ID or callsign. Returns `{ y_css_px, height_css_px, visible_css_px }`: where the view starts now, the page's height, and how much of it shows at once. Or returns nil and a reason: `invalid` for a pane that is not a canvas or a place that says neither or both, `cannot` when the selector matches nothing, and nothing moves, or the canvas is hidden or still loading, `no_answer` when the window did not answer within 10 seconds and the page may have moved, and `no_pane` and `needs_window` as `zeno.canvas.screenshot` does. The call waits for the window. Raises in a link rule's preview. See `zeno docs canvas`. |
| `zeno.canvas.reload(pane)` | 0.10 | Reload the page of a URL canvas, by pane record, ID or callsign, on this machine or a linked one. Returns true once the Zeno window is told, without waiting for the page, or nil and a reason: `no_pane`, `cannot` for a pane that is not a URL canvas or one `canvas_policy` keeps off the network, `needs_window` when no current Zeno window is attached to the canvas's daemon, `unreachable`, `peer_too_old` for a linked daemon before 1.28, or `no_answer` when the window did not answer within 10 seconds and the page may have moved. The call waits for the window, so make it from a handler that can. |
| `zeno.canvas.back(pane)` | 0.10 | Go to the page before this one in a URL canvas, as its Back button does. Returns what `zeno.canvas.reload` does. With no earlier page, nothing moves and it still returns true. |
| `zeno.canvas.forward(pane)` | 0.10 | Go to the page after this one in a URL canvas, as its Forward button does. Returns what `zeno.canvas.reload` does. With no later page, nothing moves and it still returns true. |
| `zeno.open_url(url)` | 0.10 | Open an `http://` or `https://` page in the person's browser, through the Zeno window attached to this daemon, which shows a notice naming the plugin. `localhost` means the machine the plugin runs on: over SSH the port is forwarded to the window's machine, and stays forwarded until that machine detaches or somebody runs `zeno forward remove`. Returns true once the window has asked for the page, or nil and a reason: `invalid` for any other URL, `policy` with `open_urls` set to deny, `needs_window` with no current window attached, `rate_limited` past 4 pages in 10 seconds from one plugin or 8 from everyone, `unreachable` when the window's connection failed, `cannot` when the port could not be forwarded, or `no_answer` when the window did not answer within 10 seconds and the page may have opened. The call waits for the window. |
| `zeno.groups()` | 0.2 | Read groups this daemon knows. |
| `zeno.group(name)` | 0.2 | Read one group. Returns nil when absent. |
| `zeno.holding([filter])` | 0.2 | Read unread holdings. Filters are group, member and pane. |
| `zeno.holding({ own = true, [group], [member], [pane] })` | 0.5 | Also include unread posts the calling plugin addressed to a local or linked pane. |
| `zeno.now_ms()` | 0.1 | Unix time in milliseconds. |
| `zeno.duration_ms(duration)` | 0.1 | Parse a duration with units and return milliseconds. |
| `zeno.post(opts)` | 0.2 | Post a message. Returns an intent. |
| `ui.pick({ title, options, [multiple] })` | 0.2 | Ask the person who ran this action to pick one of `options`, in the window they ran it from. The handler waits, and gets the option, or nil when they dismissed it. Since 0.12 an option may be `{ id, [label], [detail], [section], [selected] }`, whose id is what the handler gets, and `multiple = true` lets them tick any number: the handler gets a list of ids in the order of `options`, empty when they accepted with none ticked. Raises outside an action a person ran from a window. |
| `ui.input({ title, placeholder })` | 0.2 | Ask the person who ran this action for a line of text, in the window they ran it from. The handler waits, and gets the text, or nil when they dismissed it. Raises outside an action a person ran from a window. |
| `ui.confirm({ title, [body = { markdown }], [confirm], [tone], [type_to_confirm] })` | 0.12 | Ask the person who ran this action to confirm something, in the window they ran it from. The handler waits, and gets true, or nil when they dismissed it. `confirm` is the button's words, `Confirm` by default. `tone` is `neutral`, `info`, `success`, `warning` or `error`. With `type_to_confirm` the button works once they have typed that text exactly. Return confirms, except for `tone = "error"` without `type_to_confirm`, which takes a click or Command-Return. Raises outside an action a person ran from a window. |
| `zeno.ring(opts)` | 0.2 | Ring a member again about what holds them in a group. Returns an intent. |
| `zeno.cancel(operation)` | 0.2 | Cancel queued work for an operation. |
| `zeno.forget(operation)` | 0.2 | Cancel and forget an operation so its name may be used again. |
| `zeno.intent(operation)` | 0.2 | Read how an operation stands, or nil if it is unknown. One that ended `no_answer` reads as it really ended once this daemon knows. |
| `zeno.store` | 0.1 | This plugin's durable store. |
| `zeno.schedule(opts)` | 0.1 | Schedule a durable timer. |
| `zeno.unschedule(key)` | 0.1 | Remove a durable timer. |
| `zeno.scheduled([key])` | 0.1 | Read durable timers. |
| `zeno.set_record(namespace, key, value, [opts])` | 0.2 | Publish a record. |
| `zeno.delete_record(namespace, key)` | 0.1 | Remove a record. |
| `zeno.emit(namespace, name, [value])` | 0.2 | Send a typed event to other plugins. |
| `zeno.null` | 0.2 | An explicit null for a map or list. |
| `zeno.array(table)` | 0.2 | Mark a Lua table as a list. |
| `zeno.log` | 0.1 | Functions for writing to the run log. |
| `zeno.log.debug(event, [fields])` | 0.1 | Write at debug level. |
| `zeno.log.info(event, [fields])` | 0.1 | Write at info level. |
| `zeno.log.warn(event, [fields])` | 0.1 | Write at warning level. |
| `zeno.log.error(event, [fields])` | 0.1 | Write at error level. |
| `store:get(key)` | 0.1 | Read a stored value. |
| `store:set(key, value)` | 0.1 | Set a stored value. |
| `store:delete(key)` | 0.1 | Delete a stored value. |
| `store:keys()` | 0.1 | List stored keys. |
| `timer.cancel()` | 0.1 | Cancel a timer returned by zeno.after, zeno.every or zeno.at. |
| `watch:run([pane])` | 0.2 | Ask for a run of this watch, for a pane when the watch matches it. |

### Test functions

| Name | Since | Meaning |
|---|---|---|
| `t.case(name, fn)` | 0.1 | One test. It fails if `fn` raises. |
| `t.eq(got, want, [what])` | 0.1 | Fails unless the two are equal, tables compared by content. |
| `t.pane{...}` | 0.1 | Opens a pane and returns it. Any field a plugin reads on a pane can be given; `id` and `callsign` are made up when left out. `t.pane{ machine = "devenv", owned = false }` is a pane on another machine. Giving a closed pane's `id` reopens it. |
| `t.forwards([forwards])` | 0.10 | Set the SSH forwards `zeno.forward.list` finds, in place of those it held. Each is a row as that read gives it, such as `{ machine = "devenv", listen = "127.0.0.1:3000", to = "127.0.0.1:3000" }`, with an `id` made up and `active` true when left out. Called with nothing, the daemon is an SSH machine's, where the read returns `unsupported`. |
| `t.group_log(group, { entries, [held_after], [deleted] })` | 0.10 | Set the log `zeno.msg.history` finds for a group, in place of what it held. Each of `entries` is an entry as the API gives it, such as `{ number = 4, post = { author = "otter", body = "Done" } }`, oldest first. An entry with no `number` follows the one before it. `t.post` adds its post to the log. |
| `t.pane_text(pane, { rows, [oldest_row], [turn_row], [turn_moved], [alternate] })` | 0.10 | Set what `zeno.pane.read` finds in a pane, in place of what it held. `rows` is a list of strings, oldest first, numbered from `oldest_row`, which defaults to 0. `turn_row` is where the agent's last turn began; without it a read of the turn returns `cannot`. `alternate` is what `find` reports. |
| `t.group{...}` | 0.1 | Makes a group. `members` may be pane callsigns. |
| `t.group_default([name])` | 0.1 | Read the policy a new group would start with, including the daemon's fallback and any declared overrides. |
| `t.close(pane)` | 0.1 | Close a pane, and end the time in which it can be reopened. |
| `t.forget(pane)` | 0.1 | Close a pane, and end the time in which it can be reopened. |
| `t.state(pane, to, [source])` | 0.1 | Change a pane's state. `source` defaults to `hook`. |
| `t.facts(pane, {...})` | 0.1 | An agent's report: `context_used`, `model` and so on. |
| `t.session(pane, id, [change])` | 0.1 | A new session id, or the same one `cleared` or `compacted`. |
| `t.turn(pane, {...})` | 0.1 | Begin a turn with `by`, `number` and `since_ms`. Defaults to `typed`, the next episode number and the current time. |
| `t.update_pane(pane, {...})` | 0.2 | Change several pane fields in one batch. Use `t.null` to clear an optional field. |
| `t.null` | 0.2 | The value with which `t.update_pane` clears an optional field. |
| `t.orphan(pane, parent)` | 0.1 | A helper's parent closed. `nil` for the parent undoes it. |
| `t.post{ group, author, to, body, delivery, override }` | 0.1 | Store a post. `delivery` is `now` or `when_idle`. Returns the entry number. |
| `t.post{ group, author, to, body, via_plugin }` | 0.5 | Store a post by Zeno for the named plugin. The addressed pane holds it for that plugin until `t.read`. |
| `t.read(member, group, through)` | 0.1 | A member read up to a message. |
| `t.holding(member, group, {...})` | 0.1 | What a member holds unread. `nil` in place of the table means nothing. |
| `t.busy(participant, answer)` | 0.1 | `busy`, `free` or `unknown`. |
| `t.reach(in_reach)` | 0.1 | Whether the person can be reached. |
| `t.link(machine, up)` | 0.1 | Take the link to a machine down or bring it up. While it is down that machine's panes read `unreachable`, and a try for one waits unsent, until the link is back or its deadline ends it `gave_up` with `unreachable`. |
| `t.emit(name, value)` | 0.2 | Another plugin's event, named `plugin.<id>.<namespace>.<name>`. |
| `t.drop_observations(n)` | 0.1 | Lose the next `n` events, then deliver `resync`. |
| `t.advance(duration)` | 0.1 | Move the clock, running each timer when it comes due and ending each try whose deadline passes. |
| `t.config{...}` | 0.1 | Set the plugin's settings, for every pane or for one. |
| `t.pane_config(pane, {...})` | 0.1 | Set the plugin's settings, for every pane or for one. |
| `t.expect_intent{...}` | 0.1 | The next thing the plugin asked for must have these fields. Returns all of its fields. |
| `t.expect_no_intent()` | 0.1 | The plugin asked for nothing and cancelled nothing since the last assertion. |
| `t.expect_cancel(operation)` | 0.2 | The next operation the plugin cancelled must be this one. Forgetting an in-flight operation counts as a cancel. |
| `t.overlays()` | 0.8 | Read the live publications with their plugin, key, generation and spec. |
| `t.overlay_action(key, button)` | 0.8 | Press a button on a live overlay as a person at the window. |
| `t.overlay_feedback(key, fields)` | 0.8 | Report a presentation change or a response for a live overlay. An optional generation must match the live publication. |
| `t.overlay_applied(key, [opts])` | 0.8 | Deliver a confirmed human `applied` effect for a live overlay. Defaults `effect`, `subject` and `generation` from the live publication, or takes explicit overrides (including a stale `generation`). |
| `t.workspace{...}` | 0.8 | Update the workstation's workspace snapshot: `windows`, `focused_window` and `focused_pane`. Use `t.null` to clear focus. |
| `t.workspace{...}` | 0.10 | Also takes `font_sizes`, each sized pane's offset in points by its ID or callsign. `zeno.pane.font_size` returns nil until a test gives it. |
| `t.window_closed(window)` | 0.8 | Mark a workspace window closed and deliver `window.closed`. |
| `t.tab_reordered(window, tabs)` | 0.8 | Deliver `tab.reordered` for a window and its resulting tab ID list. |
| `t.canvas_events()` | 0.8 | Read the canvas events the plugin emitted so far, in order, as `{ pane, name, data }` records. Give `t.pane` a `canvas = { kind = "html" }` fixture. |
| `t.canvas_steps()` | 0.10 | Read the steps `zeno.canvas.reload`, `back` and `forward` asked for so far, in order, as `{ pane, step }` records. Give `t.pane` a `canvas = { kind = "url" }` fixture. |
| `t.opened_urls()` | 0.10 | Read the URLs `zeno.open_url` opened so far, in order. A URL no window would open is refused `invalid` and left out. |
| `t.intents()` | 0.1 | Everything it asked for since the last assertion, which counts as asserting on it. |
| `t.calls()` | 0.2 | Count calls that reached the daemon, including refusals and answers from existing bindings. |
| `t.refuse([reason])` | 0.2 | Refuse calls that would begin a try. Omit reason to clear the refusal. |
| `t.finish(which, outcome, [why])` | 0.2 | End a try, which delivers `intent.ended`. `which` is an operation's name, a `submission` number, or the table `t.expect_intent` returned. `why` is a reason, or a table of `reason`, `guard`, `step`, and (on a `done` ending) `pane`, `callsign`, `revision`, `window`, `tab` or `helpers`. Since 0.10 a `done` ending also takes `id`, `listen` and `url`, for a forward, and any ending takes the daemon's sentence as `message`, given without those: `t.finish(asked, "refused", { guard = "session" })`, `t.finish(asked, "done", { window = "window-2" })`. A try that was never sent, because its machine's link is down, cannot be finished. One that ended `no_answer` delivers no event: its late ending is read with `pane:intent`. |
| `t.posted()` | 0.1 | What the plugin posted, published, drew, emitted and logged. |
| `t.records()` | 0.1 | What the plugin posted, published, drew, emitted and logged. |
| `t.decorations(pane)` | 0.1 | What the plugin posted, published, drew, emitted and logged. |
| `t.emitted()` | 0.1 | What the plugin posted, published, drew, emitted and logged. |
| `t.logged()` | 0.1 | What the plugin posted, published, drew, emitted and logged. |
| `t.restart([downtime])` | 0.1 | Restart with the same store and a new daemon instance. Advance the clock by the optional downtime and raise each pane's `context_generation` once. |
| `t.answer_post(operation, { answer | reply })` | 0.8 | The person answers the tracked post made under `operation`, with one of its options or with words of their own, which delivers `msg.answered`. |
| `t.reload()` | 0.2 | Reload the plugin in the same runtime, keeping its store and the daemon's in-flight work. |
| `t.handoff()` | 0.1 | Hand the plugin's state to a newer daemon, or have that refused. |
| `t.handoff_refused()` | 0.1 | Hand the plugin's state to a newer daemon, or have that refused. |
| `t.run_action(name, [args], [{ pane, interactive, selection }])` | 0.1 | Run an action. Returns `stdout`, `stderr`, `exit` and `json`. With `interactive = true` it runs as a person at a window ran it, and returns `{ prompt = { id, kind, title, options | placeholder | body, confirm, tone, type_to_confirm } }` when the handler asks them. Returns `{ waits = true }` when the handler waits on an intent it called with `await`. |
| `t.link_preview(rule, { match, [captures], [pane] })` | 0.11 | Load a link rule's preview as a pointer resting on `match` does. Returns what `t.run_action` does, with the card in `json`. |
| `t.answer_prompt(answer, [asked])` | 0.2 | The person answers a prompt with the option they picked or the text they typed, a `ui.pick` with `multiple` with a list of ids, or a `ui.confirm` with true or the text its `type_to_confirm` asks for, which resumes the handler. Returns what `t.run_action` does. `asked` is the table that returned the prompt; the default is the newest prompt. |
| `t.dismiss_prompt([asked])` | 0.2 | The person dismisses a prompt, and the handler gets nil. Returns what `t.run_action` does. |
| `t.resumed()` | 0.5 | How the handler that has waited longest on an intent went on after `t.finish` ended it: what `t.run_action` returns, or nil while every waiting handler still waits. |
| `t.spawn_fixture(events)` | 0.5 | Give the next spawn scripted output and exit on the fake clock. Each event has an optional duration `at` from launch and one of `stdout`, `stderr`, or `exit_code`. |
| `t.pid_fixture(pid, start_time_ns, [exit_after])` | 0.5 | Make a process available to `zeno.proc.watch_pid` with the given start time and an optional duration until it exits. |
| `t.file_fixture(path, [content])` | 0.5 | Write bytes to the fake filesystem, creating parents. Omit content to remove the file. |
| `t.exec_fixture(result)` | 0.5 | Queue a result for the next exec. Fields are at, exit_code, signal, stdout, stderr and timed_out. An otherwise empty result exits zero. |
| `t.exec_requests()` | 0.5 | Read the fake host's exec requests in arrival order, each with argv, cwd, env and timeout_ms. |
| `t.run_command(argv, [{ pane, cwd }])` | 0.1 | Run a command as typed after `zeno`: a string, or a list of words. Returns `{ waits = true }` when the handler waits on an intent. |
| `t.fail_saves(failing)` | 0.1 | Make saving the store fail, as a full disk does. |
| `t.now_ms()` | 0.1 | The fake clock's time. |
| `t.cancels()` | 0.2 | Read each cancellation since the last assertion. |

### Pane methods (Lua)

| Name | Since | Meaning |
|---|---|---|
| `pane:compact(opts)` | 0.2 | Compact this pane's agent context. Returns an intent. |
| `pane:clear(opts)` | 0.2 | Clear this pane's agent context. Returns an intent. |
| `pane:type(text, opts)` | 0.2 | Type a line when the pane's agent is ready. Returns an intent. |
| `pane:cancel(operation)` | 0.2 | Cancel queued work for an operation. |
| `pane:forget(operation)` | 0.2 | Cancel and forget an operation. Operation names are shared across the plugin. |
| `pane:intent(operation)` | 0.2 | Read how an operation stands, as `zeno.intent` does. |
| `pane:close(opts)` | 0.2 | Close this pane. Returns an intent. |
| `pane:expect(...)` | 0.2 | Build an intent guard from the named fields of this pane. |
| `pane:store()` | 0.1 | This plugin's durable store for the pane. |
| `pane:config()` | 0.1 | Settings resolved for this plugin and pane. |
| `pane:decorate(key, spec)` | 0.1 | Put a badge, subtitle or status on the pane. |
| `pane:undecorate(key)` | 0.1 | Remove a decoration. |
| `pane:tag(name)` | 0.12 | Mark the pane for a pane filter's `tag`. Never drawn, not saved, and gone when the plugin unloads. |
| `pane:untag(name)` | 0.12 | Take off a tag this plugin set. |
| `pane:set_record(namespace, key, value, [opts])` | 0.2 | Publish a record for this pane. |
| `pane:delete_record(namespace, key)` | 0.1 | Remove a record for this pane. |
| `pane:emit(namespace, name, [value])` | 0.2 | Send a typed event about this pane. |

### Common intent options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `operation` | string | 0.2 | Name for this work within the plugin. Omit to generate a name. |
| `expect` | table | 0.2 | Fields that must still match. pane:expect builds this table. |
| `unless` | list of strings | 0.2 | Suppress the try under pending, out_of_reach or holding. |
| `give_up_after` | duration | 0.2 | How long to wait before giving up. Defaults to 10 minutes. |
| `give_up_at_ms` | integer | 0.2 | An absolute deadline, instead of give_up_after. |
| `retry_after` | duration or false | 0.2 | Wait before trying again. False prevents a retry for an ending that did nothing. |
| `data` | value | 0.2 | Up to 4 KiB to keep with the operation and return with its ending. |
| `await` | boolean | 0.5 | Wait for the ending: the call returns the intent as it ended. Only in an action's or a command's handler, and not in a coroutine it made. Up to 8 of a plugin's handlers wait at once, on intents and on the person together. |

### `pane:compact` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `focus` | string | 0.1 | Optional focus passed to the harness. |
| `then_prompt` | string | 0.2 | A follow-up line to type when ready. |

### `pane:clear` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `then_prompt` | string | 0.2 | A follow-up line to type when ready. |

### `pane:type` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `text` | string | 0.1 | The line to type, as the first argument. |
| `turn_by` | message or chore | 0.2 | Count the turn as a message by default. A chore is a line nobody waits on an answer to. |

### `zeno.pane.send` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `text` | string | 0.10 | Text to type first. Refused `not_ready` while the prompt of the pane's agent holds a draft, unless `append` is set. |
| `keys` | list of strings | 0.10 | Keys to press after the text, each named as a keybinding is: `esc`, `down`, `ctrl+c`, `shift+tab`. One that does not read refuses the whole send `invalid`. |
| `enter` | boolean | 0.10 | Press Return last. |
| `append` | boolean | 0.10 | Add the text to a draft the agent's prompt holds. |
| `confirm` | boolean | 0.10 | Read the pane back for about a second, and end `done` only once the text shows or, for keys alone, the pane changes. |
| `force` | boolean | 0.10 | Send a line longer than the pane's terminal takes, which is otherwise refused `invalid`. |

### `pane:close` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `with_parent` | boolean | 0.3 | Close an orphaned helper with its parent. The helper must be at rest, without an agent starting, and nobody may have taken it over. |
| `after_turn` | boolean | 0.12 | Queue a close for the current agent's next rest. The result acknowledges the queue. An agent must be present. |

### `zeno.post` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `body` | string | 0.1 | Message text. |
| `to` | pane, string or list | 0.1 | Recipients. |
| `group` | string | 0.1 | Conversation to post in. |
| `between` | list of panes or strings | 0.2 | Use the group of exactly these participants, their only shared group, or a new group for them, in that order. |
| `about` | pane or string | 0.2 | Pane the post's pane guards check. The default is its one recipient when that recipient is a pane. |
| `delivery` | now or when_idle | 0.2 | When to tell recipients. |
| `options` | list of strings | 0.1 | Suggested replies. |
| `recommended` | string | 0.2 | The option the plugin recommends. |
| `no_reply` | boolean | 0.2 | The post needs no answer. |
| `track_reply` | boolean | 0.8 | Deliver the person's answer as `msg.answered`. Defaults to false and requires `@human` as the sole recipient. An omitted operation gets a fresh ID. |

### `zeno.window.new` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `tab` | string | 0.5 | Move this tab into the new window. |
| `machine` | string | 0.5 | Daemon for the window's first tab. Pass either machine or tab. |

### `zeno.window.set_frame` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `display` | string | 0.5 | Display ID from zeno.displays(). |

### `zeno.window.set_sidebar` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `width_points` | number | 0.8 | The sidebar's width in points. Omit to keep its width. |

### `zeno.workspace.batch`

Takes the common intent options.


### `zeno.tab.new` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `window` | string | 0.5 | Destination window. Defaults to the focused window. |
| `machine` | string | 0.5 | Daemon for the first terminal. |
| `pane` | string | 0.5 | Source pane for the daemon and working directory. |
| `directory` | string | 0.5 | Absolute directory for the first terminal. |
| `run` | string | 0.5 | Command to run in the first terminal. |
| `name` | string | 0.5 | Name of the first pane. |
| `focus` | boolean | 0.5 | Show the new tab and focus its window. |

### `zeno.pane.move` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `tab` | string | 0.5 | Destination tab ID. |
| `window` | string | 0.5 | Destination window ID, or its active tab when tiling or floating over a tab. A window float defaults to the pane's own window. |
| `split` | string | 0.5 | Cardinal split direction beside the target tab's selected pane (left, right, up, down). |
| `floating` | boolean | 0.5 | True to float the pane; false to return a floating pane to tiles. |
| `scope` | string | 0.5 | Float over the tab ("tab", default) or over the window ("window"). Requires floating = true. |
| `rect` | Rect | 0.5 | Fractional rectangle {x, y, w, h} within the tab or window. |
| `minimized` | boolean | 0.5 | Minimize or restore a floating pane. |
| `onto` | pane | 0.10 | Tiled pane to go beside, on the `split` side, or to trade places with when `split` is omitted and one tab holds both. |
| `new_tab` | boolean | 0.10 | Move the pane into a tab of its own. |
| `name` | string | 0.10 | Name of the tab `new_tab` makes. |

### `zeno.pane.resize` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `direction` | string | 0.10 | Which way a divider moves (left, right, up, down). |
| `by` | number | 0.10 | Share of the split's length the divider moves, between 0 and 1. Defaults to the keyboard's step. |
| `equalize` | boolean or string | 0.10 | Even out splits instead: true or "tab", "row" or "column". |

### `zeno.ring` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `member` | string | 0.1 | Member to ring. |
| `group` | string | 0.1 | Group whose holding to ring. |

### `pane:decorate` spec

| Field | Type | Since | Meaning |
|---|---|---|---|
| `kind` | badge, subtitle or status | 0.1 | Where the shell draws it. |
| `text` | string | 0.1 | What it says: up to 24 characters for a badge, 120 for a subtitle and 48 for a status. |
| `tone` | neutral, info, ok, warn or error | 0.1 | How it reads. Defaults to neutral. |
| `color` | string | 0.3 | A terminal hue (red, green, yellow, blue, magenta or cyan) or #rrggbb, drawn in place of the tone and kept legible on the row. |
| `progress_percent` | integer | 0.1 | For a status, a bar from 0 to 100. |

### Events

Every event includes `kind` and `at_ms` and, where applicable, `pane` or `group`.

| Kind | Fields | Since | Sent when |
|---|---|---|---|
| `pane.opened` |  | 0.2 | A pane opened or reopened. |
| `pane.closed` | `reason`, `by`, `last` | 0.2 | A pane closed. Last holds its final record. A linked close may have no reason or closer. |
| `pane.forgotten` |  | 0.2 | A closed pane can no longer be reopened. |
| `pane.changed` | `changed` | 0.2 | A top-level pane field changed. Title and last_input_at_ms are quiet. |
| `pane.state` | `from`, `to`, `from_source`, `source` | 0.2 | State, state source, reachability, rest, block or wait changed. |
| `pane.facts` | `changed` | 0.2 | An agent's facts changed. Changed lists the fact names. |
| `pane.session` | `from`, `to`, `change` | 0.2 | Session, context generation or self-compaction changed. From and to are session IDs. |
| `pane.harness` | `from`, `to` | 0.2 | Harness or capabilities changed. |
| `pane.moved` | `from`, `to` | 0.2 | The pane changed its working directory. |
| `pane.unread_input` |  | 0.2 | Unread input appeared, changed or cleared. |
| `pane.turn` | `by` | 0.2 | The turn or work episode changed. |
| `pane.parent` |  | 0.3 | Parent or orphan state changed. |
| `msg.posted` | `entry` | 0.2 | A post was kept in a group. The entry includes up to 4 KiB of its body. |
| `msg.answered` | `question`, `entry`, `operation`, `data`, `answer`, `reply` | 0.8 | The person answered a tracked post from this plugin. Question and entry are the numbers of the post and its answer in the group. Answer is the option picked, and reply is the text typed. |
| `msg.read` | `member`, `place` | 0.2 | A member's read position moved in a group this daemon keeps or replicates. |
| `msg.holding` | `member`, `holding` | 0.2 | A holding began, changed or ended. |
| `person.reach` | `in_reach` | 0.2 | The person came into or went out of reach. |
| `machine.changed` | `daemon`, `state` | 0.2 | Link state changed. A first too_old contact can have no daemon ID. |
| `intent.ended` | `operation`, `submission`, `intent`, `outcome`, `step`, `reason`, `guard`, `already`, `attempt`, `retry_at_ms`, `data`, `program`, `killed`, `typed`, `callsign`, `revision`, `tab`, `window`, `helpers`, `id`, `listen`, `url`, `message` | 0.2 | An intent this plugin submitted ended. |
| `timer` | `key`, `data`, `late_ms`, `attempt` | 0.2 | A durable timer came due. |
| `ui.feedback` | `key`, `generation`, `signal`, `window`, `tab`, `reason`, `effect`, `invocation`, `subject`, `button`, `origin`, `submission`, `choice`, `text` | 0.8 | An overlay this plugin owns changed or received a response. |
| `resync` | `dropped` | 0.2 | Events were dropped or a plugin was enabled. |
| `config.changed` |  | 0.2 | This plugin's settings changed. |
| `daemon.started` | `how` | 0.2 | The daemon loaded its plugins after a start, restore or handoff. |
| `window.opened` | `window` | 0.5 | The workspace now records a window as open. |
| `window.closed` | `window` | 0.5 | The workspace now records a window as closed. |
| `window.focused` | `window` | 0.5 | The workspace records a different window in front. |
| `window.frame_changed` | `window`, `frame`, `display` | 0.5 | A window's recorded frame or display changed. |
| `displays.changed` | `displays` | 0.5 | The displays the workstation reported changed. |
| `tab.opened` | `window`, `tab` | 0.5 | A tab joined the workspace. |
| `tab.closed` | `window`, `tab` | 0.5 | A tab left the workspace. |
| `tab.focused` | `window`, `tab` | 0.5 | An open window has a different active tab. |
| `tab.reordered` | `window`, `tabs` | 0.5 | A window's existing tabs changed order or a tab moved into the window. Tabs lists the resulting order. |
| `pane.focused` | `window`, `tab`, `daemon` | 0.5 | The workstation keyboard moved to this pane. |
| `plugin.<id>.<namespace>.<name>` | `plugin`, `namespace`, `name`, `value` | 0.2 | Another plugin called zeno.emit. |

### Pane

| Field | Type | Since |
|---|---|---|
| `pane` | string | 0.2 |
| `source` | Source | 0.2 |
| `callsign` | string | 0.2 |
| `name` | string | 0.2 |
| `title` | string | 0.2 |
| `directory` | string | 0.2 |
| `harness` | string | 0.2 |
| `state` | PaneState | 0.2 |
| `facts` | Facts | 0.2 |
| `unread_input` | UnreadInput | 0.2 |
| `session` | string | 0.2 |
| `parent` | string | 0.3 |
| `hidden` | bool | 0.2 |
| `quiet` | bool | 0.2 |
| `adapter` | Adapter | 0.2 |
| `context_change` | ContextChange | 0.2 |
| `name_from_session` | bool | 0.2 |
| `canvas` | Canvas | 0.2 |
| `session_transcript` | SessionTranscript | 0.2 |
| `last_state` | PaneState | 0.2 |
| `last_input_at_ms` | uint64 | 0.2 |
| `state_source` | StateSource | 0.2 |
| `display_state` | DisplayState | 0.2 |
| `display_state_source` | StateSource | 0.2 |
| `display_program_status_id` | string | 0.2 |
| `program_status` | list of ProgramStatus | 0.2 |
| `context_generation` | uint64 | 0.2 |
| `terminal` | Terminal | 0.2 |
| `conversation` | ConversationTarget | 0.2 |
| `decorations` | list of PaneDecoration | 0.2 |
| `state_since_ms` | uint64 | 0.2 |
| `turn` | PaneTurn | 0.2 |
| `work` | PaneWork | 0.2 |
| `rest` | PaneEpisode | 0.2 |
| `block` | PaneEpisode | 0.2 |
| `wait` | PaneWait | 0.2 |
| `orphan` | PaneOrphan | 0.2 |
| `in_reach` | bool | 0.2 |
| `compacting_itself` | bool | 0.2 |
| `pending` | list of PanePending | 0.2 |
| `can` | PaneCan | 0.2 |
| `reopened_after` | uint64 | 0.2 |
| `crash` | PaneCrash | 0.4 |
| `show_in_sidebar` | bool | 0.2 |
| `tags` | list of PaneTag | 0.2 |
| `kind` | selected arm's name | 0.2 |
| `owned` | boolean (Lua) | 0.2 |
| `floating` | PaneFloat (Lua) | 0.5 |

### Source

| Field | Type | Since |
|---|---|---|
| `daemon` | string | 0.2 |
| `instance` | uint64 | 0.2 |

### Facts

| Field | Type | Since |
|---|---|---|
| `context_used` | float | 0.2 |
| `subagents` | uint32 | 0.2 |
| `model` | string | 0.2 |
| `cost_usd` | double | 0.2 |
| `other` | map of string | 0.2 |
| `effort` | string | 0.2 |
| `context_tokens` | uint64 | 0.2 |
| `context_window_tokens` | uint64 | 0.3 |

### UnreadInput

| Field | Type | Since |
|---|---|---|
| `bytes` | uint32 | 0.2 |
| `since_ms` | uint64 | 0.2 |
| `program` | string | 0.2 |
| `pid` | int32 | 0.2 |
| `number` | uint64 | 0.2 |

### ContextChange

| Field | Type | Since |
|---|---|---|
| `kind` | ContextChangeKind | 0.2 |
| `at_ms` | uint64 | 0.2 |

### Canvas

| Field | Type | Since |
|---|---|---|
| `revision` | uint64 | 0.2 |
| `kind` | CanvasKind | 0.2 |
| `title` | string | 0.2 |
| `bytes` | uint64 | 0.2 |
| `opened_by` | string | 0.2 |

### SessionTranscript

| Field | Type | Since |
|---|---|---|
| `session_id` | string | 0.2 |
| `path` | string | 0.2 |
| `directory` | string | 0.2 |

### ProgramStatus

| Field | Type | Since |
|---|---|---|
| `id` | string | 0.2 |
| `state` | State | 0.2 |
| `kind` | Kind | 0.2 |
| `progress_percent` | uint32 | 0.2 |
| `app` | string | 0.2 |
| `title` | string | 0.2 |
| `message` | string | 0.2 |
| `since_ms` | uint64 | 0.2 |
| `source` | StateSource | 0.2 |

### Terminal

| Field | Type | Since |
|---|---|---|

### ConversationTarget

| Field | Type | Since |
|---|---|---|
| `daemon` | string | 0.2 |
| `group` | string | 0.2 |

### PaneDecoration

| Field | Type | Since |
|---|---|---|
| `plugin` | string | 0.2 |
| `key` | string | 0.2 |
| `kind` | Kind | 0.2 |
| `text` | string | 0.2 |
| `tone` | Tone | 0.2 |
| `progress_percent` | uint32 | 0.2 |
| `color` | string | 0.3 |

### PaneTurn

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.2 |
| `since_ms` | uint64 | 0.2 |
| `by` | By | 0.2 |

### PaneWork

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.2 |
| `since_ms` | uint64 | 0.2 |
| `reported` | bool | 0.2 |

### PaneEpisode

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.2 |
| `since_ms` | uint64 | 0.2 |

### PaneWait

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.2 |
| `since_ms` | uint64 | 0.2 |
| `reason` | string | 0.2 |
| `source` | Source | 0.2 |
| `ends_on` | EndsOn | 0.2 |
| `limit_ms` | uint64 | 0.2 |
| `ran_out` | bool | 0.2 |
| `deadline_ms` | uint64 | 0.4 |

### PaneOrphan

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.2 |
| `since_ms` | uint64 | 0.2 |
| `parent` | string | 0.3 |
| `parent_label` | string | 0.3 |
| `parent_closing` | uint64 | 0.3 |
| `kept` | bool | 0.2 |

### PaneCan

| Field | Type | Since |
|---|---|---|
| `compact` | bool | 0.2 |
| `compact_focus` | bool | 0.2 |
| `clear` | bool | 0.2 |
| `type` | bool | 0.2 |

### PaneCrash

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.4 |
| `since_ms` | uint64 | 0.4 |
| `exit_status` | int32 | 0.4 |
| `signal` | string | 0.4 |
| `report_path` | string | 0.4 |
| `report_pending` | bool | 0.4 |
| `harness` | string | 0.4 |
| `resumes` | bool | 0.4 |

### PaneTag

| Field | Type | Since |
|---|---|---|
| `plugin` | string | 0.2 |
| `name` | string | 0.2 |

### Group

| Field | Type | Since |
|---|---|---|
| `group` | string | 0.2 |
| `home` | Home | 0.2 |
| `members` | list of string | 0.2 |
| `policy` | Policy | 0.2 |
| `paused` | bool | 0.2 |
| `latest` | uint64 | 0.2 |
| `human_place` | uint64 | 0.2 |
| `held_after` | uint64 | 0.2 |
| `participants` | list of Participant | 0.8 |
| `owned` | boolean (Lua) | 0.2 |

### Home

| Field | Type | Since |
|---|---|---|
| `daemon` | string | 0.2 |
| `machine` | string | 0.2 |

### Policy

| Field | Type | Since |
|---|---|---|
| `ring` | map of zeno.api.Names | 0.2 |
| `allow` | map of zeno.api.Names | 0.2 |
| `membership` | list of string | 0.2 |
| `may_override` | Names | 0.2 |
| `delivery` | Delivery | 0.2 |

### Names

| Field | Type | Since |
|---|---|---|
| `names` | list of string | 0.2 |

### Participant

| Field | Type | Since |
|---|---|---|
| `name` | string | 0.8 |
| `pane` | string | 0.8 |
| `daemon` | string | 0.8 |

### ReopenablePane

| Field | Type | Since |
|---|---|---|
| `pane` | string | 0.10 |
| `harness` | string | 0.10 |
| `directory` | string | 0.10 |
| `callsign` | string | 0.10 |
| `name` | string | 0.10 |
| `closed_at_ms` | uint64 | 0.10 |
| `reopen_until_ms` | uint64 | 0.10 |
| `parent` | string | 0.10 |
| `closed_with_parent` | bool | 0.10 |
| `source` | Source | 0.10 |
| `owned` | boolean (Lua) | 0.2 |

### Entry

| Field | Type | Since |
|---|---|---|
| `number` | uint64 | 0.2 |
| `at_ms` | uint64 | 0.2 |
| `post` | Post | 0.2 |
| `made` | Made | 0.2 |
| `joined` | Joined | 0.2 |
| `left` | Left | 0.2 |
| `changed` | Changed | 0.2 |
| `what` | selected arm's name | 0.2 |

### Post

| Field | Type | Since |
|---|---|---|
| `author` | string | 0.2 |
| `to` | list of string | 0.2 |
| `body` | string | 0.2 |
| `options` | list of string | 0.2 |
| `answering` | Answering | 0.2 |
| `answered_by` | uint64 | 0.2 |
| `via` | string | 0.2 |
| `recommended` | string | 0.2 |
| `no_reply` | bool | 0.2 |
| `via_plugin` | string | 0.2 |
| `delivery` | Delivery | 0.2 |
| `override` | bool | 0.2 |
| `via_pane` | string | 0.2 |
| `author_kind` | AuthorKind | 0.2 |
| `author_participant` | Participant | 0.8 |
| `to_participants` | list of Participant | 0.8 |

### Answering

| Field | Type | Since |
|---|---|---|
| `question` | uint64 | 0.2 |
| `answer` | string | 0.2 |

### Made

| Field | Type | Since |
|---|---|---|
| `by` | string | 0.2 |

### Joined

| Field | Type | Since |
|---|---|---|
| `who` | string | 0.2 |

### Left

| Field | Type | Since |
|---|---|---|
| `who` | string | 0.2 |

### Changed

| Field | Type | Since |
|---|---|---|
| `by` | string | 0.2 |
| `change` | Change | 0.2 |
| `policy` | Policy | 0.2 |

### Machine (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `daemon` | string | 0.2 | Daemon identity. |
| `name` | string | 0.2 | Local machine name. |
| `version` | string | 0.2 | Zeno build version. |
| `home` | string | 0.2 | Local home directory. |

### MachineStatus (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `daemon` | string | 0.2 | Daemon identity. |
| `name` | string | 0.2 | Machine name in this daemon's configuration. |
| `version` | string | 0.2 | Zeno build version. |
| `state` | string | 0.2 | What this daemon knows of its connection. |

### Person (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `in_reach` | boolean | 0.1 | Whether the person can be reached. |

### Intent (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `operation` | string | 0.2 | Operation name. |
| `intent` | string | 0.2 | Verb name. |
| `pane` | string | 0.2 | Pane this try concerns, when it has one. |
| `submission` | integer | 0.2 | Try number, when accepted. |
| `outcome` | string | 0.2 | Outcome, when the try already ended or was refused. |
| `step` | string | 0.2 | Where the try ended. |
| `reason` | string | 0.2 | Reason for an outcome, when given. |
| `guard` | string | 0.2 | Guard that refused the try, when applicable. |
| `already` | boolean | 0.2 | The operation had already ended. |
| `attempt` | integer | 0.2 | Number of tries remembered for the operation. |
| `retry_at_ms` | integer | 0.2 | When a repeat may next submit a try, if known. |
| `data` | value | 0.2 | The data recorded when this try was submitted. |
| `callsign` | string | 0.5 | The callsign of the pane a `new` or a `canvas_open` that ended `done` made. Its ID is `pane`. |
| `revision` | integer | 0.5 | The revision of the document a `canvas_open` or a `canvas_write` that ended `done` wrote. |
| `program` | string | 0.5 | The program a restart that ended `done` ended. |
| `killed` | boolean | 0.5 | A restart's program did not end when asked, and was killed. |
| `typed` | string | 0.5 | The line a restart typed at the pane's shell to resume the session. |
| `helpers` | list of strings | 0.10 | The IDs of the helpers an `adopt` that ended `done` gave a new parent. Empty when each was its helper already. |

### Holding (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `member` | string | 0.1 | The member holding the unread messages. |
| `pane` | string | 0.1 | The member's pane, when known. |
| `group` | string | 0.1 | Conversation name. |
| `first` | integer | 0.1 | First unread entry number. |
| `first_at_ms` | integer | 0.1 | Time of that entry. |
| `authors` | list of strings | 0.1 | Authors of unread posts. |
| `woken` | boolean | 0.1 | The member was rung for the holding. |
| `wake` | string | 0.1 | Wake state. |
| `held_reason` | string | 0.1 | Why it was held, when known. |
| `can_ring` | boolean | 0.1 | Whether this holding can ring. |
| `prompt` | string | 0.1 | What detector knows about the prompt. |
| `closed` | HoldingClose | 0.2 | The member's pane closed. |
| `revision` | string | 0.2 | Opaque revision, usable as a guard. |
| `agent_starting` | boolean | 0.2 | Its agent is starting. |
| `parents` | list of strings | 0.3 | Parents that may moderate this holding. |
| `grid` | HeldGrid | 0.2 | Pane grid size. |
| `zoomed_on` | string | 0.2 | Pane zoomed over the member's pane. |
| `zoomed_more` | integer | 0.5 | Number of tiles zoomed alongside zoomed_on. |
| `prompt_diagnosis` | PromptDiagnosis | 0.2 | How detection read the prompt. |
| `drawn_ms_ago` | integer | 0.2 | How long ago it last drew. |
| `held_kind` | string | 0.2 | Kind of wait, when known. |
| `stale` | boolean | 0.1 | The member's daemon is out of reach. |

### HoldingClose (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `by` | list of strings | 0.2 | Who closed the pane, when known. |
| `at_ms` | integer | 0.2 | When the pane closed. |
| `callsign` | string | 0.13 | The callsign the pane had, when known. |

### HeldGrid (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `cols` | integer | 0.2 | Columns. |
| `rows` | integer | 0.2 | Rows. |

### PromptDiagnosis (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `rule` | string | 0.2 | The detector rule. |
| `shape` | string | 0.2 | Shape of the prompt. |
| `title_shape` | string | 0.2 | Shape of the pane title. |

### Workspace window (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `id` | string | 0.5 | Stable window ID. |
| `open` | boolean | 0.5 | Whether the workspace records this window as open. |
| `title` | string | 0.5 | Window title, when recorded. |
| `active_tab` | string | 0.5 | ID of the window's shown tab, when it has one. |
| `frame` | table | 0.5 | Recorded x, y, w and h in logical points from the primary display's top left. |
| `display` | string | 0.5 | Display ID, when recorded. |
| `full_screen` | boolean | 0.5 | Whether the window is full-screen. |
| `sidebar` | boolean | 0.8 | Whether the window shows its sidebar. |
| `sidebar_width_points` | number | 0.8 | The sidebar's width in points, when recorded. |
| `floating` | list of WindowFloat | 0.5 | Window-scoped floating panes from back to front. |

### WindowFloat (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `pane` | string | 0.5 | Floating pane ID. |
| `daemon` | string | 0.5 | Daemon ID running the pane. |
| `rect` | Rect | 0.5 | Fractional bounds within the window's content area. |
| `minimized` | boolean | 0.5 | Whether the floating pane is minimized. |
| `order` | integer | 0.5 | Zero-based stacking position, zero at the back. |

### PaneFloat (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `scope` | string | 0.5 | Float scope: "tab" or "window". |
| `window` | string | 0.5 | Window ID holding the float, when known. |
| `tab` | string | 0.5 | Tab ID for a tab-scoped float; nil for a window-scoped float. |
| `rect` | Rect | 0.5 | Fractional bounds within the tab or window, when known to this daemon. |
| `minimized` | boolean | 0.5 | Whether the float is minimized, when known to this daemon. |
| `order` | integer | 0.5 | Zero-based stacking position, when known to this daemon. |

### Rect (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `x` | number | 0.5 | Left edge as a fraction of the tab or window (0..1). |
| `y` | number | 0.5 | Top edge as a fraction of the tab or window (0..1). |
| `w` | number | 0.5 | Width as a fraction of the tab or window (0..1). |
| `h` | number | 0.5 | Height as a fraction of the tab or window (0..1). |

### Workspace tab (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `id` | string | 0.5 | Stable tab ID. |
| `window` | string | 0.5 | ID of the window holding this tab. |
| `name` | string | 0.5 | Tab name, when set. |
| `color` | string | 0.5 | Tab palette color or RGB value, when set. |
| `zoomed` | list of strings | 0.5 | Ordered tiled pane IDs shown while zoomed. Empty when unzoomed. |
| `layout` | Layout node | 0.10 | The tab's tiled panes as a tree of splits, as `zeno window --json` gives a tab's `layout`. Nil while the tab has no tiled pane. |

### Layout node (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `pane` | string | 0.10 | On a leaf: the ID of the pane tiled there. |
| `daemon` | string | 0.10 | On a leaf: the window's name for the machine running the pane, as a window float's `daemon` gives it. |
| `axis` | string | 0.10 | On a split: "columns" for two children side by side, "rows" for one above the other. |
| `ratio` | number | 0.10 | On a split: the first child's share of it, between 0 and 1. |
| `first` | Layout node | 0.10 | On a split: the left or upper child. |
| `second` | Layout node | 0.10 | On a split: the right or lower child. |

### Action menu options (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `menus` | list of strings | 0.5 | Use any of omni, pane, agent_row, and tab. Omit the list to use only omni. An empty list places the action in no menu. |
| `when` | table | 0.5 | Show the action when this pane filter matches the menu's target. Since 0.12, a list of filters, any of which may match. |
| `run_on` | string | 0.5 | Pane runs on the target daemon. Workstation runs keybinding, omni bar and menu invocations on the workstation daemon. |

### Pane filter (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `kind` | string | 0.5 | Pane kind, terminal, canvas, or conversation. |
| `harness` | string or list of strings | 0.5 | Match any of these harness IDs. |
| `state` | string or list of strings | 0.5 | Match any of these displayed pane states. |
| `floating` | boolean | 0.5 | Whether the pane floats. |
| `hidden` | boolean | 0.5 | Whether the tab is hidden. |
| `quiet` | boolean | 0.5 | Whether the pane is quiet. |
| `daemon` | string | 0.5 | Use local, remote, or a configured daemon name. |
| `has_decoration` | string | 0.5 | Match a decoration key on the pane. |
| `owned` | boolean | 0.2 | Whether the plugin's own daemon runs the pane. |
| `directory` | string | 0.2 | Match a pane in this directory or under it. `~/` is the home of the plugin's machine. |
| `parent` | string | 0.2 | Match the helpers of the pane with this ID. |
| `helper` | boolean | 0.2 | Whether the pane is a helper. |
| `tag` | string | 0.12 | Match a tag any plugin set on the pane. |
| `selection` | boolean | 0.12 | Whether text is selected in the pane. Only in an action's `when`. |

### Action context (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `args` | map | 0.1 | Named action arguments. |
| `pane` | Pane | 0.1 | Pane this action is about. For a workstation action, the focused or clicked pane. |
| `caller_pane` | Pane | 0.2 | Pane the caller sits in, when known. |
| `tab` | string | 0.5 | ID of the clicked tab or the tab holding a workstation action's pane. |
| `daemon` | string | 0.5 | ID of the daemon holding the context pane or tab. |
| `window` | string | 0.5 | ID of the window that invoked the workstation action. |
| `selection` | string | 0.12 | Text selected in the pane, when the action's `when` has `selection = true`, it was run from a window and some was selected. |
| `interactive` | boolean | 0.1 | The caller can interact with the action. |
| `caller` | string | 0.1 | Who invoked the action. |

### Command spec (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `summary` | string | 0.1 | One line for `zeno --help` and the command's own help. |
| `flags` | map of command parameters | 0.1 | Flags by name. `json` and `help` are taken. |
| `args` | list of command parameters | 0.1 | Positional arguments in order, each with a `name`. |
| `run` | function | 0.1 | Handler, called with the command context. |
| `subcommands` | map of command specs | 0.1 | Commands under this one, by name. |
| `target` | pane or caller | 0.5 | Whose daemon runs it. `pane`, the default, is the daemon of the pane `--pane` names. `caller` is the daemon of the pane it is called from, and is what a repeatable `--pane` means. A subcommand takes its parent's unless it sets its own. |

### Command parameter (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `type` | string | 0.1 | string, int, number, bool, duration, time, pane or enum. |
| `values` | list of strings | 0.1 | The words an enum may be. |
| `required` | boolean | 0.1 | Refuse the command line without it. |
| `default` | value | 0.1 | What the handler gets when it is left out. A repeatable flag or a variadic argument has a list here. On a pane flag, but not on a positional argument, `current` is the pane the command is called from; a repeatable one writes { "current" }. |
| `help` | string | 0.1 | Its line in the command's help. |
| `repeatable` | boolean | 0.5 | On a flag: it may be given more than once. The handler gets a list, empty when it is left out. |
| `variadic` | boolean | 0.5 | On the last positional argument: it takes every word the arguments before it did not, and everything after `--`, which never fills an earlier one. The handler gets a list, empty when there are none. |

### Command context (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `args` | map | 0.1 | Named command arguments. |
| `flags` | map | 0.1 | Parsed flags. |
| `pane` | Pane | 0.1 | Pane the command runs for, when given. |
| `caller_pane` | Pane | 0.2 | Pane the caller sits in, when known. |
| `interactive` | boolean | 0.1 | The caller can interact with the command. |
| `caller` | string | 0.1 | Who invoked the command. |
| `json` | boolean | 0.1 | The caller asked for a JSON answer. |
| `cwd` | string | 0.1 | The caller's working directory, when given. |

### Scheduled timer (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `key` | string | 0.1 | Timer's name. |
| `at_ms` | integer | 0.1 | When it is due. |
| `pane` | string | 0.1 | Pane it is about, when given. |
| `data` | value | 0.1 | Value passed to the timer. |

### Plugin (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `name` | string | 0.1 | Plugin ID. |
| `version` | string | 0.1 | Plugin's own version. |
| `source` | string | 0.1 | Layer it was loaded from. |
