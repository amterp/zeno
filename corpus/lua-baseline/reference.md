## Lua API reference

Lua API 0.9. Oldest supported version 0.3.

The 0.1 API was used during development. The first release ships 0.2.

### Functions and live values

| Name | Since | Meaning |
|---|---|---|
| `ui.overlay(key, spec)` | 0.8 | Publish or replace an overlay from a handler. Returns its generation and private response handle, or nil and a reason. |
| `ui.remove_overlay(key)` | 0.8 | Withdraw this load's overlay under key, if present. |
| `ui.respond(handle, generation, button)` | 0.8 | Press a button from a workstation handler using a publisher's response handle. Returns true, or nil and a reason. |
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
| `zeno.command(name, spec)` | 0.1 | Register a CLI command. |
| `zeno.group_defaults({ default, named })` | 0.2 | Declare a default policy and policies for named groups, applied when a group is made. |
| `zeno.panes([filter])` | 0.2 | Read local and linked panes. Filters are owned, harness, state, kind, directory, parent and helper. |
| `zeno.pane(ref)` | 0.1 | Read one pane by ID, callsign or name. Returns nil when absent. |
| `zeno.pane.focused()` | 0.5 | Read the pane with the workstation keyboard, or nil. |
| `zeno.windows()` | 0.5 | Read the workstation's saved windows, including closed ones. Each has an id, open flag, optional title, active_tab, frame, display, full_screen flag, sidebar flag, sidebar_width_points, and floating list. |
| `zeno.window.focused()` | 0.5 | Read the focused workstation window, or nil. |
| `zeno.window.new(opts)` | 0.5 | Open a window with a new terminal on opts.machine or move opts.tab into it. Requires operation. The result carries the window ID. |
| `zeno.window.close(window_id, [opts])` | 0.5 | Close the window and keep its tabs. The last open window and a window held open by a sheet are refused. |
| `zeno.window.focus(window_id, [opts])` | 0.5 | Bring a window forward, reopening it if closed. |
| `zeno.window.set_frame(window_id, {x, y, w, h}, [opts])` | 0.5 | Move and resize a window in logical points. Set opts.display to name a display. Requires a platform that positions windows. |
| `zeno.window.set_sidebar(window_id, shown, [opts])` | 0.8 | Show or hide a window's sidebar. Set opts.width_points to resize it as well; a width outside 140 to 480 points is held to the nearer limit. |
| `zeno.tabs([window_id])` | 0.5 | Read a window's tabs in order. Each has an id and its window's id. Omit window_id to use the focused window. |
| `zeno.tab.active([window_id])` | 0.5 | Read the tab a window shows, or nil. Omit window_id to use the focused window. |
| `zeno.tab.new(opts)` | 0.5 | Make a tab and its first terminal in opts.window or the focused window. Takes pane, machine, directory, run, name and focus. Requires operation. The result carries tab, pane and callsign. |
| `zeno.tab.focus(tab_id, [opts])` | 0.5 | Show the tab and focus its window, reopening it if closed. |
| `zeno.tab.reorder(tab_id, [placement], [opts])` | 0.5 | Place the tab in placement.window or its current window. Specify before, after, or the one-based final index. Omit all three to append. |
| `zeno.tab.rename(tab_id, name, [opts])` | 0.5 | Name a tab. Pass nil to clear the name. |
| `zeno.tab.color(tab_id, color, [opts])` | 0.5 | Color a tab. Pass nil to clear the color. |
| `zeno.tab.close(tab_id, [opts])` | 0.5 | Close the tab and all its panes. |
| `zeno.tab.zoom(tab_id, pane_ids, [opts])` | 0.5 | Show an ordered selection of the tab's tiles. The tab record's zoomed field holds those IDs. |
| `zeno.tab.unzoom(tab_id, [opts])` | 0.5 | Show all the tab's tiles. |
| `zeno.pane.focus(pane, [opts])` | 0.5 | Focus the pane, its tab and its window. Restores and raises a floating pane. |
| `zeno.pane.move(pane, opts)` | 0.5 | Move or float a pane within the workspace on the daemon that runs it. Target opts.tab or the active tab of opts.window, split beside the target tab's selected pane, or set floating, scope ("tab" or "window"), rect ({x, y, w, h}) and minimized. |
| `zeno.pane.set_rect(pane, {x, y, w, h}, [opts])` | 0.5 | Move and resize a floating pane in fractional coordinates of its tab or window. |
| `zeno.workspace.batch(changes, [opts])` | 0.8 | Apply several workspace changes as one intent. Each change is a verb, a target and the options that verb takes as its own call, named in the same table: `{ "tab.zoom", tab_id, panes = { pane_id } }` or `{ "window.set_sidebar", window_id, shown = false }`. The verbs are window.focus, window.set_frame, window.set_sidebar, tab.focus, tab.reorder, tab.rename, tab.color, tab.zoom, tab.unzoom, pane.focus, pane.move and pane.set_rect, up to 64 changes. Zeno checks every change before any takes effect, so one bad change refuses the whole batch and the refusal names it. A zoom or pane.set_rect after a pane.move is judged when it runs, and a change that fails after an earlier one took effect ends the batch `unknown`. The changes run in order, and consecutive changes to frames, sidebars, focus and tab order are written in one commit, which the window lays out once. A guard is about the pane the first change is about. |
| `zeno.workspace.batch(changes, [opts])` | 0.9 | A change may also hold its options as a table in third place: `{ "pane.move", pane_id, { tab = tab_id, split = "right" } }`. An option set both by name and in that table, a third element that is not a table, or an element past the third raises an error naming the change. |
| `zeno.displays()` | 0.5 | Read the last displays the workstation saw. Each has id, name, frame, visible_frame, scale and primary. Rectangles use x, y, w and h in logical points from the primary display's top left. A daemon without a workspace returns empty lists and nil single records. |
| `zeno.pane.lifecycle(id)` | 0.5 | Read a local or linked pane by ID. Returns `open`, `closed` while it can be reopened, or `unknown`. Linked panes reflect the last known state while the link is down. |
| `zeno.pane.rename(pane, name, [opts])` | 0.5 | Name a pane, or take its name away with nil. `pane` is a pane, its ID or its callsign. Returns an intent, as every function under `zeno.pane` does. |
| `zeno.pane.color(pane, color, [opts])` | 0.5 | Color a pane with a terminal hue or #rrggbb, or take its color away with nil. |
| `zeno.pane.quiet(pane, quiet, [opts])` | 0.5 | Make a pane quiet, so that nothing about it interrupts the person, or end that with false. |
| `zeno.pane.mark_unread(pane, [opts])` | 0.5 | Mark an idle agent's finish unread, as one that finished out of sight is. |
| `zeno.pane.mark_seen(pane, [opts])` | 0.5 | Mark a pane's finish seen. |
| `zeno.pane.hide(pane, [opts])` | 0.5 | Hide a pane from every window, in a tab of its own, with its agent running. |
| `zeno.pane.show(pane, [opts])` | 0.5 | Show the hidden tab that holds a pane. |
| `zeno.pane.restart(pane, [opts])` | 0.5 | End a pane's agent and start it again in its session, as `zeno pane restart` does. `env` in opts is a table of variables to set for it. The intent that ended `done` has `program`, `killed` and `typed`. |
| `zeno.pane.new{ operation, [run | command], [directory], [env], [name], [helper_of], [hidden], [quiet], [show_in_sidebar], [machine], [tab], [window], [split], [floating], [scope], [rect], [minimized] }` | 0.5 | Make a pane, as `zeno pane new` does with no window. `operation` is required. `run` is a shell line, and `command` a list of words quoted into one. `helper_of` is the pane it is a helper of, and the pane its guards are about. `machine` is the daemon to make it on, as a pane's `source.daemon` or a machine's `daemon` names it. `tab`, `window`, `split`, `floating`, `scope` ("tab" or "window"), `rect` ({x, y, w, h}) and `minimized` place the new pane in the workspace. `tab` is a tab's id, or a pane's id for the tab that pane is in, and with `scope` "window" it means the window holding that tab. With neither `tab` nor `window` the pane goes to the focused window. Since 0.6, `show_in_sidebar = false` leaves the pane out of the sidebar. The intent that ended `done` has the new pane's `pane` and `callsign`. |
| `zeno.canvas.open{ operation, kind, body, [title], [name], [beside], [side], [ratio], [show_in_sidebar] }` | 0.5 | Make a canvas pane holding a document, as `zeno canvas open` does. `operation` is required. `kind` is "markdown" or "html", and `body` its text; the options of a call hold at most 4 MiB of text, so a plugin writes a smaller document than the 12 MiB `zeno canvas write` takes. `beside` is the pane it splits, and the pane its guards are about; `side` is "left", "right" (when not said), "up" or "down", and `ratio` the share of the split that pane keeps. With no `beside` it gets a tab of its own. Since 0.6, `show_in_sidebar = false` leaves the canvas out of the sidebar. The intent that ended `done` has the canvas's `pane`, `callsign` and `revision`. |
| `zeno.canvas.write(pane, { kind, body, [title] })` | 0.5 | Replace a canvas's document whole. The intent that ended `done` has the `revision` the write became. |
| `zeno.canvas.emit(pane, event, [data])` | 0.8 | Send a transient event to an open HTML canvas by pane record, ID or callsign. The event name is 1 to 128 UTF-8 bytes. Pass a JSON value of at most 64 KiB after encoding (nil becomes null). Returns true when an attached app accepted the event, or nil and a reason: `invalid` for an oversized or empty name or oversized data, `no_pane` for a closed or unknown pane, `cannot` for a pane without an HTML canvas or no app accepting events, `unreachable` for a failed daemon link, or `peer_too_old` for a linked daemon before 1.26. Invalid Lua types raise an error. Only listeners registered through `window.zeno.on` for that HTML revision can receive it. Requires `canvas_policy = "unrestricted"` in the app for delivery. See `zeno docs canvas`. |
| `zeno.canvas.read(pane)` | 0.5 | Read the last written document: `revision`, `kind`, `body`, `title`, and `image_type` for an image. Since 0.7, a URL canvas also returns its stored address as `url`. If a window reported on this HTML revision, `script_errors` is a list of `{ kind, message, line, column, source }` and `script_errors_truncated` says whether the report was cut short. An empty list means no errors were reported. Error kinds are "parse", "exception", "rejection" and, since 0.8, "load" for a `<script src>` that did not load. Line and column start at 1, or are 0 when unavailable. Returns nil and a reason on failure: `no_pane`, `cannot` for a pane without a canvas, `unreachable` when the link is down, or `peer_too_old` when the daemon cannot serve the read. |
| `zeno.canvas.screenshot(pane)` | 0.8 | Take a PNG of a canvas's page as the Zeno window drawing it shows it: the part in view, at the display's scale. Only a canvas this daemon runs, by pane record, ID or callsign. Returns `{ png, width_px, height_px }`, where `png` is the file's bytes as a string, or nil and a reason: `no_pane` for a pane this daemon does not run, `invalid` for a pane that is not a canvas, `needs_window` when no Zeno window attached to this daemon can take it, `cannot` when the window could not (the canvas is hidden or still loading) or the picture is more than the plugin's memory holds, or `no_answer` when it did not answer within 10 seconds. The call waits for the window, so take one from a handler rather than on every event. See `zeno docs canvas`. |
| `zeno.groups()` | 0.2 | Read groups this daemon knows. |
| `zeno.group(name)` | 0.2 | Read one group. Returns nil when absent. |
| `zeno.holding([filter])` | 0.2 | Read unread holdings. Filters are group, member and pane. |
| `zeno.holding({ own = true, [group], [member], [pane] })` | 0.5 | Also include unread posts the calling plugin addressed to a local or linked pane. |
| `zeno.now_ms()` | 0.1 | Unix time in milliseconds. |
| `zeno.duration_ms(duration)` | 0.1 | Parse a duration with units and return milliseconds. |
| `zeno.post(opts)` | 0.2 | Post a message. Returns an intent. |
| `ui.pick({ title, options })` | 0.2 | Ask the person who ran this action to pick one of `options`, in the window they ran it from. The handler waits, and gets the option, or nil when they dismissed it. Raises outside an action a person ran from a window. |
| `ui.input({ title, placeholder })` | 0.2 | Ask the person who ran this action for a line of text, in the window they ran it from. The handler waits, and gets the text, or nil when they dismissed it. Raises outside an action a person ran from a window. |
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
| `t.window_closed(window)` | 0.8 | Mark a workspace window closed and deliver `window.closed`. |
| `t.tab_reordered(window, tabs)` | 0.8 | Deliver `tab.reordered` for a window and its resulting tab ID list. |
| `t.canvas_events()` | 0.8 | Read the canvas events the plugin emitted so far, in order, as `{ pane, name, data }` records. Give `t.pane` a `canvas = { kind = "html" }` fixture. |
| `t.intents()` | 0.1 | Everything it asked for since the last assertion, which counts as asserting on it. |
| `t.calls()` | 0.2 | Count calls that reached the daemon, including refusals and answers from existing bindings. |
| `t.refuse([reason])` | 0.2 | Refuse calls that would begin a try. Omit reason to clear the refusal. |
| `t.finish(which, outcome, [why])` | 0.2 | End a try, which delivers `intent.ended`. `which` is an operation's name, a `submission` number, or the table `t.expect_intent` returned. `why` is a reason, or a table of `reason`, `guard`, `step`, and (on a `done` ending) `pane`, `callsign`, `revision`, `window` and `tab`: `t.finish(asked, "refused", { guard = "session" })`, `t.finish(asked, "done", { window = "window-2" })`. A try that was never sent, because its machine's link is down, cannot be finished. One that ended `no_answer` delivers no event: its late ending is read with `pane:intent`. |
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
| `t.run_action(name, [args], [{ pane, interactive }])` | 0.1 | Run an action. Returns `stdout`, `stderr`, `exit` and `json`. With `interactive = true` it runs as a person at a window ran it, and returns `{ prompt = { id, kind, title, options | placeholder } }` when the handler asks them. Returns `{ waits = true }` when the handler waits on an intent it called with `await`. |
| `t.answer_prompt(answer, [asked])` | 0.2 | The person answers a prompt with the option they picked or the text they typed, which resumes the handler. Returns what `t.run_action` does. `asked` is the table that returned the prompt; the default is the newest prompt. |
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

### `pane:close` options

| Field | Type | Since | Meaning |
|---|---|---|---|
| `with_parent` | boolean | 0.3 | Close an orphaned helper with its parent. The helper must be at rest, without an agent starting, and nobody may have taken it over. |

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
| `intent.ended` | `operation`, `submission`, `intent`, `outcome`, `step`, `reason`, `guard`, `already`, `attempt`, `retry_at_ms`, `data`, `program`, `killed`, `typed`, `callsign`, `revision`, `tab`, `window`, `message` | 0.2 | An intent this plugin submitted ended. |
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

### Action menu options (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `menus` | list of strings | 0.5 | Use any of omni, pane, agent_row, and tab. Omit the list to use only omni. An empty list places the action in no menu. |
| `when` | table | 0.5 | Show the action when every predicate matches the menu's target. See Action menu predicates. |
| `run_on` | string | 0.5 | Pane runs on the target daemon. Workstation runs keybinding, omni bar and menu invocations on the workstation daemon. |

### Action menu predicates (Lua)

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

### Action context (Lua)

| Field | Type | Since | Meaning |
|---|---|---|---|
| `args` | map | 0.1 | Named action arguments. |
| `pane` | Pane | 0.1 | Pane this action is about. For a workstation action, the focused or clicked pane. |
| `caller_pane` | Pane | 0.2 | Pane the caller sits in, when known. |
| `tab` | string | 0.5 | ID of the clicked tab or the tab holding a workstation action's pane. |
| `daemon` | string | 0.5 | ID of the daemon holding the context pane or tab. |
| `window` | string | 0.5 | ID of the window that invoked the workstation action. |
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
