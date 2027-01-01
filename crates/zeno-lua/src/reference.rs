use std::collections::BTreeSet;
use std::fmt::Write as _;

use prost_reflect::{DescriptorPool, Kind as FieldKind, MessageDescriptor};

use crate::host::Kind;
use crate::{PLUGIN_API, PLUGIN_API_MINIMUM};

pub const HEADING: &str = "## Lua API reference";

const V01: &str = "0.1";
const V02: &str = "0.2";
const V03: &str = "0.3";
const V04: &str = "0.4";
const V05: &str = "0.5";
const V08: &str = "0.8";
const V09: &str = "0.9";
const V10: &str = "0.10";
const V11: &str = "0.11";
const V12: &str = "0.12";
const V13: &str = "0.13";
const V14: &str = "0.14";

struct Item {
    name: &'static str,
    signature: &'static str,
    meaning: &'static str,
    since: &'static str,
}

macro_rules! items {
    ($($since:ident $name:literal $signature:literal $meaning:literal;)*) => {
        &[$(Item { name: $name, signature: $signature, meaning: $meaning, since: $since }),*]
    };
}

const FUNCTIONS: &[Item] = items![
    V08 "ui.overlay" "(key, spec)" "Publish or replace an overlay from a handler. Returns its generation and private response handle, or nil, a reason and, since 0.12, a sentence saying what is wrong, which the plugin's log has too.";
    V08 "ui.remove_overlay" "(key)" "Withdraw this load's overlay under key, if present.";
    V08 "ui.respond" "(handle, generation, button)" "Press a button from a workstation handler using a publisher's response handle. Returns true, or nil, a reason and, since 0.12, a sentence saying what is wrong.";
    V01 "zeno.api_version" "" "Version of the Lua API.";
    V01 "zeno.plugin" "" "This plugin's name, version and source.";
    V01 "zeno.config" "" "Settings resolved for this plugin.";
    V01 "zeno.person" "" "Whether the person is in reach.";
    V02 "zeno.machine" "" "This daemon's identity, name, version and home.";
    V02 "zeno.machines" "()" "Known daemons and the state of their links.";
    V02 "zeno.on" "(kind, [opts], fn)" "Register an event handler. Pass a name, a list of names or a prefix ending in .*.";
    V01 "zeno.every" "(duration, fn)" "Run a handler at an interval. Returns a cancellable timer.";
    V05 "zeno.exec" "(argv, [opts])" "Run a command on this daemon. Pass `on_exit` for a callback, or omit it in an action or command to await the result. An optional `match` byte regex checks stdout lines and sets `matched` in the result.";
    V05 "zeno.spawn" "(argv, [opts])" "Start a subprocess on this daemon. Deliver output to `on_lines` and the exit to `on_exit`. Since 0.14, `into` in a pane type names a `zeno.list` that gets every line as `{ text = line }` in place of `on_lines`. Returns a handle with `:stop()`, or nil and an error. Pass `await = true` in an action or command to wait for the child to launch.";
    V05 "zeno.proc" "" "Watch a process on the daemon running this plugin.";
    V05 "zeno.proc.watch_pid" "(pid, opts)" "Watch a PID until it exits. Pass `on_exit` and an optional `expected_start_time_ns`. Returns a handle and the process identity, or nil and an error.";
    V05 "zeno.fs" "" "Read, write and inspect local files on the daemon running this plugin.";
    V05 "zeno.fs.read" "(path, [opts])" "Read a regular file, up to 4 MiB. Returns a result with bytes and content.";
    V05 "zeno.fs.write" "(path, content, [opts])" "Write up to 4 MiB, atomically by default. Options are atomic, append and create_parents.";
    V05 "zeno.fs.stat" "(path)" "Read existence, kind, size in bytes and modification time in Unix milliseconds.";
    V14 "zeno.fs.file" "(path)" "Make a file of this machine, `{ daemon, machine, path }`, from an absolute path or one that starts with `~`. The file calls, and the `cwd` of `zeno.exec` and `zeno.spawn`, take one in place of a path, and in a pane it may be on a linked machine. Reads no disk.";
    V14 "zeno.fs.copy" "(files, directory)" "In a pane, copy a list of files and folders into a directory, from and to any linked machine. It waits, for as long as the copy takes, and the window shows a copy that takes over a second. A name that is taken there gets a number. Returns `{ ok, files }` with where each file is now; after a failure `files` holds those that arrived.";
    V14 "zeno.fs.open_list" "(file)" "In a pane, a list of a directory's entries for the pane to show, directories first and then by name. It returns at once and loads on the file's machine. A directory of this machine is kept up to date. An item's key is its `file`.";
    V14 "zeno.fs.open_lines" "(file, [opts])" "In a pane, a list of a file's lines for the pane to show, read as they are needed. `follow = true` adds lines as a file of this machine grows. An item's key is the line's number.";
    V14 "zeno.fs.parent" "(file)" "The directory above a file, on the same machine, or nil at the root. Reads no disk.";
    V14 "zeno.list" "([{ key, text, max_items }])" "In a pane, a list for the pane to show whose items the type gives it. `key` names the part of an item that tells it from the others, and without one items are numbered from 1 as they arrive. `text` names the part that a filter searches, which is otherwise the key. Past `max_items` the oldest go.";
    V09 "zeno.json" "" "Turn Lua values into JSON text and back, by the rules that carry records and events.";
    V09 "zeno.json.encode" "(value)" "Return JSON text for a value. A table with only a sequence is an array, `zeno.array({})` an empty one, and any other table an object with string keys; an empty table is `{}`. `nil` and `zeno.null` are `null`, and object keys come out sorted. Raises for a function, a table nested more than 32 deep or holding itself, a table mixing a sequence with named keys, NaN or infinity, text that is not UTF-8, or more than 100000 values or 4 MiB of text.";
    V09 "zeno.json.decode" "(text)" "Parse JSON text. Returns the value, or nil and a reason naming the line and column; text nested more than 128 deep is refused that way too. Arrays come back marked with `zeno.array`. A number written without a fraction or exponent and within the signed 64-bit range comes back an integer, and any other a float. It decodes `null` in an array as `zeno.null` and in an object as an absent key, and a document that is only `null` as `zeno.null`. Raises when text is not a string, or when what it holds passes the plugin's memory limit.";
    V01 "zeno.after" "(duration, fn)" "Run once after a duration. Returns a cancellable timer.";
    V02 "zeno.at" "(at_ms, fn)" "Run once at a Unix timestamp in milliseconds. Returns a cancellable timer.";
    V02 "zeno.watch_panes" "(kinds, filter, fn)" "Run fn(pane) for each matching pane whose record or dependencies changed. Returns a watch.";
    V02 "zeno.watch" "(kinds, fn)" "Run fn() when an event or a requested dependency changes. Returns a watch.";
    V02 "zeno.again" "(opts)" "From a watch, request one more run at a time (at_ms or after), when pane changes, or when panes matching a filter change.";
    V01 "zeno.action" "(name, spec, fn)" "Register an action for the omni bar and CLI.";
    V05 "zeno.link_rule" "({ id, pattern, [priority], [preview], url or action })" "Register a custom terminal link rule at workstation plugin load. A lower priority matches earlier (default 100). Pass a URL template or an action registered by this plugin.";
    V11 "zeno.link_rule" "({ ..., preview = fn or { load = fn, [cache_ms], [pin], [overlay] } })" "Load a rule's card when the pointer rests on a match. `fn(ctx)` gets `ctx.args.match`, `ctx.args.captures`, `ctx.pane`, `ctx.daemon` and `ctx.caller == \"hover\"`, may wait on `zeno.exec`, and returns a card (`title`, `body`, `tone`, `status`, `shortcut`) or nil. `overlay` shows until it returns. A card is kept for `cache_ms` (default 60000, at most 3600000). The match is untrusted terminal text, and the function runs with no click.";
    V01 "zeno.command" "(name, spec)" "Register a CLI command.";
    V02 "zeno.group_defaults" "({ default, named })" "Declare a default policy and policies for named groups, applied when a group is made.";
    V02 "zeno.panes" "([filter])" "Read local and linked panes. `filter` is a pane filter, or since 0.12 a list of them, any of which may match.";
    V01 "zeno.pane" "(ref)" "Read one pane by ID, callsign or name. Returns nil when absent.";
    V05 "zeno.pane.focused" "()" "Read the pane with the workstation keyboard, or nil.";
    V05 "zeno.windows" "()" "Read the workstation's saved windows, including closed ones. Each has an id, open flag, optional title, active_tab, frame, display, full_screen flag, sidebar flag, sidebar_width_points, and floating list.";
    V05 "zeno.window.focused" "()" "Read the focused workstation window, or nil.";
    V05 "zeno.window.new" "(opts)" "Open a window with a new terminal on opts.machine or move opts.tab into it. Requires operation. The result carries the window ID.";
    V05 "zeno.window.close" "(window_id, [opts])" "Close the window and keep its tabs. The last open window and a window held open by a sheet are refused.";
    V12 "zeno.window.forget" "(window_id, [opts])" "Remove a closed window and close its idle shells. Refuses if a pane holds an agent or a running command.";
    V05 "zeno.window.focus" "(window_id, [opts])" "Bring a window forward, reopening it if closed.";
    V05 "zeno.window.set_frame" "(window_id, {x, y, w, h}, [opts])" "Move and resize a window in logical points. Set opts.display to name a display. Requires a platform that positions windows.";
    V08 "zeno.window.set_sidebar" "(window_id, shown, [opts])" "Show or hide a window's sidebar. Set opts.width_points to resize it as well; a width outside 140 to 480 points is held to the nearer limit.";
    V11 "zeno.window.screenshot" "(window_id)" "Take a PNG of a whole window as the Zeno app draws it: its chrome, terminals, canvases, and the panels and sheets over it, at the display's scale. Returns `{ png, width_px, height_px, width_points, height_points }`, where `png` is the file's bytes as a string, or nil and a reason: `no_window` for a window that does not exist or is closed, `needs_window` when no Zeno app attached to this daemon can take it, `cannot` when the window is minimized or the picture is more than the plugin's memory holds, or `no_answer` when the app did not answer within 10 seconds. The call waits for the app, so take one from a handler rather than on every event. Raises in a link rule's preview. See `zeno docs window`.";
    V05 "zeno.tabs" "([window_id])" "Read a window's tabs in order. Each has an id and its window's id. Omit window_id to use the focused window.";
    V05 "zeno.tab.active" "([window_id])" "Read the tab a window shows, or nil. Omit window_id to use the focused window.";
    V05 "zeno.tab.new" "(opts)" "Make a tab and its first terminal in opts.window or the focused window. Takes pane, machine, directory, run, name and focus. Requires operation. The result carries tab, pane and callsign.";
    V05 "zeno.tab.focus" "(tab_id, [opts])" "Show the tab and focus its window, reopening it if closed.";
    V05 "zeno.tab.reorder" "(tab_id, [placement], [opts])" "Place the tab in placement.window or its current window. Specify before, after, or the one-based final index. Omit all three to append.";
    V05 "zeno.tab.rename" "(tab_id, name, [opts])" "Name a tab. Pass nil to clear the name.";
    V05 "zeno.tab.color" "(tab_id, color, [opts])" "Color a tab. Pass nil to clear the color.";
    V05 "zeno.tab.close" "(tab_id, [opts])" "Close the tab and all its panes.";
    V10 "zeno.tab.hide" "(tab_id, [opts])" "Take the tab out of its window with its panes still running, as core.hide_tab does. Every machine holding part of the tab hides its part. A tab already hidden ends `done` with `already`. `zeno.pane.show` brings back the part on that pane's machine.";
    V05 "zeno.tab.zoom" "(tab_id, pane_ids, [opts])" "Show an ordered selection of the tab's tiles. The tab record's zoomed field holds those IDs.";
    V05 "zeno.tab.unzoom" "(tab_id, [opts])" "Show all the tab's tiles.";
    V05 "zeno.pane.focus" "(pane, [opts])" "Focus the pane, its tab and its window. Restores and raises a floating pane.";
    V05 "zeno.pane.move" "(pane, opts)" "Move or float a pane within the workspace on the daemon that runs it. Target opts.tab or the active tab of opts.window, split beside the target tab's selected pane, or set floating, scope (\"tab\" or \"window\"), rect ({x, y, w, h}) and minimized.";
    V10 "zeno.pane.move" "(pane, opts)" "`onto` names a tiled pane, by record, ID or callsign, to put this one beside: on the `split` side of it, or with no `split` trading places with it when one tab holds both, and landing to the right of it in its tab otherwise. `new_tab = true` moves the pane into a tab of its own, in the window that shows it and without showing the tab; `name` names that tab, and the intent that ended `done` has the new tab's `tab`. Each is a destination of its own: `onto` takes only `split`, and `new_tab` only `name`.";
    V10 "zeno.pane.resize" "(pane, { direction, [by] } | { equalize })" "Move a divider of a tiled pane's tab, as `zeno pane resize` does. `direction` (\"left\", \"right\", \"up\" or \"down\") moves the pane's edge on that side that way, or the edge on the far side where the pane has no divider there. `by` is the share of the split's length the divider moves, between 0 and 1; without it the divider moves the step a keyboard resize takes. `equalize` evens out splits instead: `true` or \"tab\" for every split of the tab, \"row\" for the panes side by side with this one, \"column\" for the panes stacked with it. Ends `done` with `already` when no divider moved, and is refused `invalid` for a floating pane.";
    V05 "zeno.pane.set_rect" "(pane, {x, y, w, h}, [opts])" "Move and resize a floating pane in fractional coordinates of its tab or window.";
    V08 "zeno.workspace.batch" "(changes, [opts])" "Apply several workspace changes as one intent. Each change is a verb, a target and the options that verb takes as its own call, named in the same table: `{ \"tab.zoom\", tab_id, panes = { pane_id } }` or `{ \"window.set_sidebar\", window_id, shown = false }`. The verbs are window.focus, window.set_frame, window.set_sidebar, tab.focus, tab.reorder, tab.rename, tab.color, tab.zoom, tab.unzoom, pane.focus, pane.move and pane.set_rect, up to 64 changes. Zeno checks every change before any takes effect, so one bad change refuses the whole batch and the refusal names it. A zoom or pane.set_rect after a pane.move is judged when it runs, and a change that fails after an earlier one took effect ends the batch `unknown`. The changes run in order, and consecutive changes to frames, sidebars, focus and tab order are written in one commit, which the window lays out once. A guard is about the pane the first change is about.";
    V09 "zeno.workspace.batch" "(changes, [opts])" "A change may also hold its options as a table in third place: `{ \"pane.move\", pane_id, { tab = tab_id, split = \"right\" } }`. An option set both by name and in that table, a third element that is not a table, or an element past the third raises an error naming the change.";
    V10 "zeno.workspace.batch" "(changes, [opts])" "A batch also takes pane.resize (judged as it runs when it follows a pane.move), tab.hide (a later change naming the tab it hides, or a pane in it, refuses the whole batch), and pane.set_font_size (whose option is `size`). A pane.move with `new_tab` makes a tab, so it stays a call of its own.";
    V05 "zeno.displays" "()" "Read the last displays the workstation saw. Each has id, name, frame, visible_frame, scale and primary. Rectangles use x, y, w and h in logical points from the primary display's top left. A daemon without a workspace returns empty lists and nil single records.";
    V05 "zeno.pane.lifecycle" "(id)" "Read a local or linked pane by ID. Returns `open`, `closed` while it can be reopened, or `unknown`. Linked panes reflect the last known state while the link is down.";
    V10 "zeno.pane.font_size" "(pane)" "Read how far a pane's text is from the configured size, in whole points: 0 for a pane nobody sized. Returns nil for a pane this daemon does not see, and on a daemon that keeps no workspace, such as an SSH machine's.";
    V10 "zeno.pane.set_font_size" "(pane, size, [opts])" "Size a pane's text. `size` is a whole number of points from the configured size, held to 64 either way, or `larger`, `smaller` or `reset`.";
    V05 "zeno.pane.rename" "(pane, name, [opts])" "Name a pane, or take its name away with nil. `pane` is a pane, its ID or its callsign. Returns an intent, as every function under `zeno.pane` that acts on a pane does.";
    V05 "zeno.pane.color" "(pane, color, [opts])" "Color a pane with a terminal hue or #rrggbb, or take its color away with nil.";
    V05 "zeno.pane.quiet" "(pane, quiet, [opts])" "Make a pane quiet, so that nothing about it interrupts the person, or end that with false.";
    V05 "zeno.pane.mark_unread" "(pane, [opts])" "Mark an idle agent's finish unread, as one that finished out of sight is.";
    V05 "zeno.pane.mark_seen" "(pane, [opts])" "Mark a pane's finish seen.";
    V05 "zeno.pane.hide" "(pane, [opts])" "Hide a pane from every window, in a tab of its own, with its agent running.";
    V05 "zeno.pane.show" "(pane, [opts])" "Show the hidden tab that holds a pane.";
    V05 "zeno.pane.restart" "(pane, [opts])" "End a pane's agent and start it again in its session, as `zeno pane restart` does. `env` in opts is a table of variables to set for it. The intent that ended `done` has `program`, `killed` and `typed`.";
    V14 "zeno.pane.restart_type" "(pane, [opts])" "Start what a pane's type runs again, as `zeno pane restart-type` does. The pane keeps what it holds, and a shell its program. With `start_over = true` in opts, what the type saved is forgotten first. Refused `cannot`, with a `message` saying why, for a pane whose type has nothing to start.";
    V10 "zeno.pane.send" "(pane, opts)" "Type into any terminal pane at once, as `zeno pane send` does: `text`, then `keys`, then Return with `enter`. It works on a plain shell and on a dialog, and does not wait for an agent to be ready. To give an agent a line once it is idle at an empty prompt, use `pane:type`. Returns an intent. It ends `done` once the input is handed to the pane's terminal, or with `confirm` once the pane shows it. A send that was typed and could not be confirmed ends `unknown` with `interrupted`, and is never typed again under its operation. When the daemon has a sentence about why it typed nothing, or could not confirm, the ending has it as `message`.";
    V10 "zeno.pane.read" "(pane, [opts])" "Read a terminal pane's text, as `zeno pane read` does. With no options it is the newest page, up to 4 MiB. Or give one of: `rows` (also `newest`), the newest that many rows; `from`, a row number to start at, with an optional `count`; `turn = true`, what the pane's agent printed since it last went to work; or `find`, literal text to search for, ignoring ASCII case. Rows are numbered from the start of the pane's history and keep their numbers as older ones are trimmed. A page is `{ text, first_row, rows, oldest_row, end_row, turn_row, turn_moved }`, where `rows` counts the rows in `text`, `end_row` is the row after the last one held, and `turn_row` is nil unless `turn` was asked for. `find` returns `{ rows, alternate }`: the number of each row where a match starts, and whether they number the alternate screen. Returns nil and a reason on failure: `no_pane`, `invalid` for a pane with no terminal, `cannot` when no turn has started, a search matches too much or the result is more than the plugin's memory holds, `unreachable` when the link is down or does not answer within 2 seconds, or `peer_too_old`. Options that do not go together raise an error.";
    V14 "zeno.pane.describe" "(pane)" "Read what the type of a pane declares, as `zeno pane describe` does: `{ pane, type, type_source, content, args, fields, methods, events, keys, problem }`. Each of `args` and `fields` is `{ name, type, values, required, default, list, help }`, each method `{ name, args }` and each event `{ name, fields }`. A pane whose type has no code, such as a terminal, has empty lists. `problem` says why the type's code does not run in the pane, when it should. Returns nil and a reason on failure: `no_pane`, `unreachable` when the link is down or does not answer within 2 seconds, or `peer_too_old`. In a pane type it waits when the pane is on another machine, so call it there in a load, a task or a method.";
    V14 "zeno.pane.get" "(pane, [field])" "Read the fields that a pane's type makes public, or one of them, as `zeno pane get` does. Returns `{ fields, revision }`, where `fields` is a table by name that leaves out a field with no value, and `revision` is nil for a pane whose type has no code. `zeno.on(\"pane.type_event\", fn)` hears of each change. Returns nil and a reason on failure: `invalid` for a field the type does not have, `cannot` when the fields are more than the plugin's memory holds, and otherwise those of `zeno.pane.describe`. In a pane type it waits when the pane is on another machine, so call it there in a load, a task or a method.";
    V14 "zeno.pane.items" "(pane, [list], [{ [from], [limit] }])" "Read the items of a list in a pane that draws rows, as `zeno pane items` does: those its filter leaves, on the screen or not. `list` is the list's id, and may be nil when the pane has one list. `from` is the position of the first item to read, counted from 1, and `limit` how many, 100 when left out and at most 512. Returns `{ list, from, items, matching, total, filter, loading }`: `items` as the type's own code gets them, `from` the position of the first of them, `matching` how many the filter leaves, `total` how many there are, and `loading` whether more may come. Works while the type's code is busy or broken. Returns nil and a reason on failure: `invalid` when there is no such list, `cannot` for a list that cannot be read or items that are more than the plugin's memory holds, `unreachable` also for a list that gives nothing within 5 seconds, and otherwise those of `zeno.pane.describe`. In a pane type it waits when the pane is on another machine and for a list of files or of a program, so call it there in a load, a task or a method.";
    V14 "zeno.pane.call" "(pane, method, [args], [opts])" "Run a method that a pane's type declares, as `zeno pane call` does. `args` is a table of its arguments by name, which are checked first. Returns an intent. It ends `done` with the method's `result`, which is absent when it returned nothing, and the pane's `revision` once it had. It ends `refused` with `failed` and a `message` when the method says that nothing happened, and so may be called again under the same `operation`. It ends `unknown` with `interrupted` when the method was stopped partway. Refused `no_method` when the type has none of that name, `invalid` for arguments it does not take, and `call_loop` when the pane is already waiting for this call. `zeno.cancel` asks the method to end early, and the method says how it ended.";
    V14 "zeno.pane.call_latest" "(pane, method, [args])" "Run a method in a pane that follows this one, such as a viewer that shows the row a list is on. It has no result and is kept only in memory. A pane runs one such call at a time, and a newer one replaces one that has not begun, so calling at the pace of a held key ends on the last. It does not count against a plugin's rate of verbs. A call to a pane that `view:open_pane` is opening waits for the pane. In a pane type's handler the call goes out once the handler has succeeded, and this returns true. Elsewhere it returns true, or nil and a reason when it was dropped at once: those `zeno.pane.call` is refused with, `unreachable` or `peer_too_old`. Use `zeno.pane.call` when the method has to run.";
    V05 "zeno.pane.new" "{ operation, [run | command], [directory], [env], [name], [helper_of], [hidden], [quiet], [show_in_sidebar], [machine], [tab], [window], [split], [floating], [scope], [rect], [minimized] }" "Make a pane, as `zeno pane new` does with no window. `operation` is required. `run` is a shell line, and `command` a list of words quoted into one. `helper_of` is the pane it is a helper of, and the pane its guards are about. `machine` is the daemon to make it on, as a pane's `source.daemon` or a machine's `daemon` names it. `tab`, `window`, `split`, `floating`, `scope` (\"tab\" or \"window\"), `rect` ({x, y, w, h}) and `minimized` place the new pane in the workspace. `tab` is a tab's id, or a pane's id for the tab that pane is in, and with `scope` \"window\" it means the window holding that tab. With neither `tab` nor `window` the pane goes to the focused window. Since 0.6, `show_in_sidebar = false` leaves the pane out of the sidebar. The intent that ended `done` has the new pane's `pane` and `callsign`.";
    V10 "zeno.pane.new" "{ ..., [beside], [ratio] }" "`beside` names the tiled pane to split, by record, ID or callsign, where `split` alone splits the selected pane of `tab`. It needs `split` and takes no `tab` or `window`. `ratio` is the share of the split the existing pane keeps, between 0 and 1, and half without it. It needs `split` too.";
    V14 "zeno.pane.new" "{ ..., [type], [args] }" "`type` names the pane's type, `terminal` when left out and `.viewer` for the type `viewer` of this plugin, and `args` is a table of the arguments the type declares, by name. Both are checked before anything is made. Refused `no_type` when no type has that name, `invalid` for arguments it does not take, and `limit` when the machine has as many panes whose type runs code as `max_typed_panes` allows. A type that draws rows runs no program, so it takes no `run`, `command`, `directory`, `env` or `helper_of`.";
    V10 "zeno.pane.reopenable" "()" "Read the closed panes that can still be reopened, here and on linked machines, the last to close first. Each is a `ReopenablePane`, which `zeno.pane.reopen` takes. A field its machine did not say, as one on an older Zeno does not, is absent, and a pane with no `closed_at_ms` is listed last. While a link is down, its machine's panes are listed as last known.";
    V10 "zeno.pane.reopen" "(pane, [opts])" "Bring back a closed pane, as `zeno pane reopen` does: under its id and callsign, where it was in its tab, with its agent's session started again. `pane` is its id, its callsign as it closed, or a record of it, such as one `zeno.pane.reopenable` returned. It reopens on the daemon a record names as its `source.daemon`, else on the one that remembers closing it; `machine` names another. A pane closed out of a tab that still holds panes on other machines gets a tab of its own. The keyboard stays where it is unless `focus` is true, which also shows the pane's tab if it was hidden. Takes no guards, since they read a live pane. The answer can take a few seconds, while what ran in the pane ends. The intent that ended `done` has the `pane` and the `callsign` it came back with. Refused `no_pane` when no daemon remembers the pane: its time is up, or it is open already.";
    V10 "zeno.pane.adopt" "(target, parent, [opts])" "Make a helper the helper of another pane, as `zeno pane adopt` does. `target` is the helper, or `{ helpers_of = pane }` for every helper of a pane but `parent` itself. The panes may be on any linked machine, and a pane in `helpers_of` that has closed is named by its id. A helper in a hidden tab its old parent's helpers had to themselves moves to the new parent's helpers' tab. The intent that ended `done` has `helpers`, the IDs of those that changed parent, and is `already` when none did. Nothing changes when it is refused: `no_pane` for a pane that is not open, and `cannot`, with a `message`, for a pane that is no helper, a pane with no helpers, or a parent that is one of the helpers or below one. It ends `unknown` when only some were handed over, and `message` names them. Guards are about the one helper, so `helpers_of` takes none.";
    V10 "zeno.msg.history" "(group, [opts])" "Read a group's log, as `msg.history` in the API does. `group` is a group or its name. With no options it is the newest 100 entries. `after` and `before` are entry numbers, and leave out those two entries themselves; `limit` is how many to read, at most 1000. When more match, the newest are kept. A page is `{ group, entries, more, held_after, deleted }`. `entries` run oldest first, and each is an entry as the API gives it: `number`, `at_ms`, and `what`, which names the field holding the rest, such as `post` with its `author`, `to` and `body`. `more` says that older entries of the range were left out, by `limit` or because a page holds at most 4 MiB; read them with `before` set to the number of the page's first entry. No entry at or below `held_after` is kept. `deleted` is true for a deleted group, which has no entries. Returns nil and a reason on failure: `no_group`, `cannot` when the page is more than the plugin's memory holds, `unreachable` when the link to the machine that keeps the group is down or does not answer within 2 seconds, or `peer_too_old`.";
    V10 "zeno.msg.group_new" "(group, { operation, members, [policy] })" "Make a message group on this daemon, as `zeno msg group new` does. `operation` is required. `members` is a list of participants, each a name, a pane or its ID or callsign, or `\"@human\"`; at least one is needed, since the group is Zeno's to make and not to join. `policy` is a table of the fields to set over what a new group starts with, spelled as `zeno.group_defaults` spells them. A name that means nobody makes no group. Returns an intent, as every function below does. It ends refused with `exists` when the name is taken.";
    V10 "zeno.msg.group_set" "(group, { policy })" "Change the fields of a group's policy that `policy` gives: `ring`, `allow`, `membership`, `may_override` and `delivery`. The group keeps the others. A plugin acts as Zeno, whom no group's `membership` holds, so it can change a group that only its director may.";
    V10 "zeno.msg.group_add" "(group, members, [opts])" "Add a member, or a list of them, to a group. A refusal adds nobody, and adding somebody already there ends `done` with `already`.";
    V10 "zeno.msg.group_remove" "(group, members, [opts])" "Remove a member, or a list of them, from a group. A refusal removes nobody, and is `not_member` for somebody who is not in the group.";
    V10 "zeno.msg.group_delete" "(group, [opts])" "Delete a group with its log, letting every member go.";
    V10 "zeno.msg.pause" "(group, [opts])" "Pause a group: its posts are kept and ring nobody but the person until it is resumed. Pausing a paused group ends `done` with `already`.";
    V10 "zeno.msg.resume" "(group, [opts])" "Resume a paused group, ringing each member once for what it holds unread there.";
    V10 "zeno.msg.open" "(group, { [hidden], [tab], [window], [split], [floating], [scope], [rect], [minimized] })" "Show the person a group's conversation in a pane, as `zeno msg open` does, and move the keyboard there. A pane already open for the group, on any machine, is brought forward, and the placement options are not read, except that `minimized = true` leaves it and the keyboard alone, as `hidden` does. Otherwise one is made on the person's own machine, placed as `zeno.pane.new` places a pane, or to the right of the pane the keyboard is in when no option is given, or in a tab of its own when the window has none. `hidden = true` makes it hidden, takes no placement, and leaves the keyboard alone. The intent that ended `done` has the pane's `pane` and `callsign`, and `already` when there was nothing to change. Refused `not_member` when the person is not in the group.";
    V10 "zeno.msg.close" "(conversation, [opts])" "Close a conversation's pane, named by its group, or by the pane, its ID or its callsign. The person stays in the group. Refused `no_pane` when no pane is open for the group, or the pane named shows no conversation.";
    V10 "zeno.forward.add" "{ machine, listen, to, [reverse] }" "Forward a port or a Unix socket over the SSH link to a machine, as `zeno forward add` does. `machine` is the SSH machine's name in config.toml. `listen` is where to listen on this machine, and `to` what that reaches on the other; with `reverse = true` it listens on the SSH machine and reaches this one. Each is a TCP port on loopback or the absolute path of a Unix socket, and a `listen` of 0 takes any free port. The forward stays until it is removed. Returns an intent, which ended `done` has the forward's `id` and the address it got as `listen`, and `already` when one was asked for with the same two ends. Like every function here it works only on the daemon of the machine the app runs on, and is refused `unsupported` on an SSH machine. A refusal has the daemon's sentence as `message`.";
    V10 "zeno.forward.list" "([machine])" "Read the SSH forwards, of one machine or of all. Each is `{ id, machine, reverse, listen, to, active, detail, pane }`: `listen` and `to` are addresses such as `127.0.0.1:3000` or a socket's path, `detail` says why one that is not `active` is down, and `pane` is the pane whose port it forwards, when it was opened for one. Returns nil and `unsupported` on an SSH machine.";
    V10 "zeno.forward.remove" "(forward, [opts])" "Close a forward, given its id or a table that has one, such as a row of the list or the intent that made it. Refused `invalid` when there is no such forward.";
    V10 "zeno.forward.open" "(pane, { [port] })" "Find a port a pane's processes listen on and make it reachable from this machine, as `zeno forward open` does without opening a browser. `port` says which, and is needed when the pane listens on several. The intent that ended `done` has the `url`, to pass to `zeno.open_url`. For a pane on an SSH machine it also has the forward's `id` and `listen`; a second call for the pane finds the same forward, and a window removes it once the pane closes. Refused `cannot` when the pane listens on no port, or not on that one, and `invalid` when it listens on several and none was named.";
    V05 "zeno.canvas.open" "{ operation, kind, body | url, [daemon], [image_type], [title], [name], [beside], [side], [ratio], [show_in_sidebar] }" "Make a canvas pane holding a document, as `zeno canvas open` does. `operation` is required. `kind` is \"markdown\" or \"html\", and `body` its text. Since 0.10, `kind = \"url\"` shows the page at `url`, an `http://` or `https://` address, and takes no `body`; `kind = \"image\"` shows the bytes in `body`, with `image_type` \"image/png\", \"image/jpeg\", \"image/gif\", \"image/webp\" or \"image/svg+xml\". The options of a call hold at most 4 MiB, an image's bytes included, so a plugin writes a smaller document than the 12 MiB `zeno canvas write` takes. A URL ends the intent `policy` when `open_urls` is set to deny and `invalid` when a canvas does not load it, and either new kind ends `peer_too_old` on a linked daemon before 1.28. Since 0.14, `daemon` with a `url` is the identity of the daemon whose machine `localhost` means there, as a `file` names it; without it, that is the canvas's own machine. `beside` is the pane it splits, and the pane its guards are about; `side` is \"left\", \"right\" (when not said), \"up\" or \"down\", and `ratio` the share of the split that pane keeps. With no `beside` it gets a tab of its own. Since 0.6, `show_in_sidebar = false` leaves the canvas out of the sidebar. The intent that ended `done` has the canvas's `pane`, `callsign` and `revision`.";
    V05 "zeno.canvas.write" "(pane, { kind, body | url, [daemon], [image_type], [title] })" "Replace a canvas's document whole, with a document of any kind `zeno.canvas.open` takes. The intent that ended `done` has the `revision` the write became.";
    V08 "zeno.canvas.emit" "(pane, event, [data])" "Send a transient event to an open HTML canvas by pane record, ID or callsign. The event name is 1 to 128 UTF-8 bytes. Pass a JSON value of at most 64 KiB after encoding (nil becomes null). Returns true when an attached app accepted the event, or nil and a reason: `invalid` for an oversized or empty name or oversized data, `no_pane` for a closed or unknown pane, `cannot` for a pane without an HTML canvas or no app accepting events, `unreachable` for a failed daemon link, or `peer_too_old` for a linked daemon before 1.26. Invalid Lua types raise an error. Only listeners registered through `window.zeno.on` for that HTML revision can receive it. Requires `canvas_policy = \"unrestricted\"` in the app for delivery. See `zeno docs canvas`.";
    V05 "zeno.canvas.read" "(pane)" "Read the last written document: `revision`, `kind`, `body`, `title`, and `image_type` for an image. Since 0.7, a URL canvas also returns its stored address as `url`, and since 0.14 the `daemon` it was written with. If a window reported on this HTML revision, `script_errors` is a list of `{ kind, message, line, column, source }` and `script_errors_truncated` says whether the report was cut short. An empty list means no errors were reported. Error kinds are \"parse\", \"exception\", \"rejection\" and, since 0.8, \"load\" for a `<script src>` that did not load. Line and column start at 1, or are 0 when unavailable. Returns nil and a reason on failure: `no_pane`, `cannot` for a pane without a canvas or, since 0.14, one that nothing is written to yet, `unreachable` when the link is down, or `peer_too_old` when the daemon cannot serve the read.";
    V08 "zeno.canvas.screenshot" "(pane, { [full_page] })" "Take a PNG of a canvas's page as the Zeno window drawing it shows it, at the display's scale: the part in view, or since 0.12 the whole page with `full_page = true`. Only a canvas this daemon runs, by pane record, ID or callsign. Returns `{ png, width_px, height_px }`, where `png` is the file's bytes as a string, or nil and a reason: `no_pane` for a pane this daemon does not run, `invalid` for a pane that is not a canvas, `needs_window` when no Zeno window attached to this daemon can take it, `cannot` when the window could not (the canvas is hidden or still loading, or the whole page is too large for one picture) or the picture is more than the plugin's memory holds, or `no_answer` when it did not answer within 10 seconds. The call waits for the window, so take one from a handler rather than on every event. Raises in a link rule's preview. See `zeno docs canvas`.";
    V12 "zeno.canvas.scroll" "(pane, { to | by })" "Scroll a canvas's page, of any kind. Give one of the two: `to` is \"top\", \"bottom\", a distance from the top in CSS pixels, or a CSS selector whose first match goes to the top of the view, and `by` a number of views to move down, or up when negative, fractions included. Only a canvas this daemon runs, by pane record, ID or callsign. Returns `{ y_css_px, height_css_px, visible_css_px }`: where the view starts now, the page's height, and how much of it shows at once. Or returns nil and a reason: `invalid` for a pane that is not a canvas or a place that says neither or both, `cannot` when the selector matches nothing, and nothing moves, or the canvas is hidden or still loading, `no_answer` when the window did not answer within 10 seconds and the page may have moved, and `no_pane` and `needs_window` as `zeno.canvas.screenshot` does. The call waits for the window. Raises in a link rule's preview. See `zeno docs canvas`.";
    V10 "zeno.canvas.reload" "(pane)" "Reload the page of a URL canvas, by pane record, ID or callsign, on this machine or a linked one. Returns true once the Zeno window is told, without waiting for the page, or nil and a reason: `no_pane`, `cannot` for a pane that is not a URL canvas or one `canvas_policy` keeps off the network, `needs_window` when no current Zeno window is attached to the canvas's daemon, `unreachable`, `peer_too_old` for a linked daemon before 1.28, or `no_answer` when the window did not answer within 10 seconds and the page may have moved. The call waits for the window, so make it from a handler that can.";
    V10 "zeno.canvas.back" "(pane)" "Go to the page before this one in a URL canvas, as its Back button does. Returns what `zeno.canvas.reload` does. With no earlier page, nothing moves and it still returns true.";
    V10 "zeno.canvas.forward" "(pane)" "Go to the page after this one in a URL canvas, as its Forward button does. Returns what `zeno.canvas.reload` does. With no later page, nothing moves and it still returns true.";
    V10 "zeno.open_url" "(url)" "Open an `http://` or `https://` page in the person's browser, through the Zeno window attached to this daemon, which shows a notice naming the plugin. `localhost` means the machine the plugin runs on: over SSH the port is forwarded to the window's machine, and stays forwarded until that machine detaches or somebody runs `zeno forward remove`. Returns true once the window has asked for the page, or nil and a reason: `invalid` for any other URL, `policy` with `open_urls` set to deny, `needs_window` with no current window attached, `rate_limited` past 4 pages in 10 seconds from one plugin or 8 from everyone, `unreachable` when the window's connection failed, `cannot` when the port could not be forwarded, or `no_answer` when the window did not answer within 10 seconds and the page may have opened. The call waits for the window.";
    V02 "zeno.groups" "()" "Read groups this daemon knows.";
    V02 "zeno.group" "(name)" "Read one group. Returns nil when absent.";
    V02 "zeno.holding" "([filter])" "Read unread holdings. Filters are group, member and pane.";
    V05 "zeno.holding" "({ own = true, [group], [member], [pane] })" "Also include unread posts the calling plugin addressed to a local or linked pane.";
    V01 "zeno.now_ms" "()" "Unix time in milliseconds.";
    V01 "zeno.duration_ms" "(duration)" "Parse a duration with units and return milliseconds.";
    V02 "zeno.post" "(opts)" "Post a message. Returns an intent.";
    V02 "ui.pick" "({ title, options, [multiple] })" "Ask the person who ran this action to pick one of `options`, in the window they ran it from. The handler waits, and gets the option, or nil when they dismissed it. Since 0.12 an option may be `{ id, [label], [detail], [section], [selected] }`, whose id is what the handler gets, and `multiple = true` lets them tick any number: the handler gets a list of ids in the order of `options`, empty when they accepted with none ticked. Raises outside an action a person ran from a window.";
    V02 "ui.input" "({ title, placeholder })" "Ask the person who ran this action for a line of text, in the window they ran it from. The handler waits, and gets the text, or nil when they dismissed it. Raises outside an action a person ran from a window.";
    V12 "ui.confirm" "({ title, [body = { markdown }], [confirm], [tone], [type_to_confirm] })" "Ask the person who ran this action to confirm something, in the window they ran it from. The handler waits, and gets true, or nil when they dismissed it. `confirm` is the button's words, `Confirm` by default. `tone` is `neutral`, `info`, `success`, `warning` or `error`. With `type_to_confirm` the button works once they have typed that text exactly. Return confirms, except for `tone = \"error\"` without `type_to_confirm`, which takes a click or Command-Return. Raises outside an action a person ran from a window.";
    V02 "zeno.ring" "(opts)" "Ring a member again about what holds them in a group. Returns an intent.";
    V02 "zeno.cancel" "(operation)" "Cancel queued work for an operation.";
    V02 "zeno.forget" "(operation)" "Cancel and forget an operation so its name may be used again.";
    V02 "zeno.intent" "(operation)" "Read how an operation stands, or nil if it is unknown. One that ended `no_answer` reads as it really ended once this daemon knows.";
    V01 "zeno.store" "" "This plugin's durable store.";
    V01 "zeno.schedule" "(opts)" "Schedule a durable timer.";
    V01 "zeno.unschedule" "(key)" "Remove a durable timer.";
    V01 "zeno.scheduled" "([key])" "Read durable timers.";
    V02 "zeno.set_record" "(namespace, key, value, [opts])" "Publish a record.";
    V01 "zeno.delete_record" "(namespace, key)" "Remove a record.";
    V02 "zeno.emit" "(namespace, name, [value])" "Send a typed event to other plugins.";
    V02 "zeno.null" "" "An explicit null for a map or list.";
    V02 "zeno.array" "(table)" "Mark a Lua table as a list.";
    V01 "zeno.log" "" "Functions for writing to the run log.";
    V01 "zeno.log.debug" "(event, [fields])" "Write at debug level.";
    V01 "zeno.log.info" "(event, [fields])" "Write at info level.";
    V01 "zeno.log.warn" "(event, [fields])" "Write at warning level.";
    V01 "zeno.log.error" "(event, [fields])" "Write at error level.";
    V01 "store:get" "(key)" "Read a stored value.";
    V01 "store:set" "(key, value)" "Set a stored value.";
    V14 "store:update" "(key, fn)" "Change a stored value with nothing written between the read and the write. `fn` gets the value, or nil, and returns the one to store, or nil to delete it. Use it when a plugin and its panes both write a key. `fn` may not call Zeno: any call in it raises. Returns true, or nil and a reason, as `store:set` does, and stores nothing when `fn` raises.";
    V01 "store:delete" "(key)" "Delete a stored value.";
    V01 "store:keys" "()" "List stored keys.";
    V01 "timer.cancel" "()" "Cancel a timer returned by zeno.after, zeno.every or zeno.at.";
    V02 "watch:run" "([pane])" "Ask for a run of this watch, for a pane when the watch matches it.";
];

const TEST_FUNCTIONS: &[Item] = items![
    V01 "t.case" "(name, fn)" "One test. It fails if `fn` raises.";
    V01 "t.eq" "(got, want, [what])" "Fails unless the two are equal, tables compared by content.";
    V01 "t.pane" "{...}" "Opens a pane and returns it. Any field a plugin reads on a pane can be given; `id` and `callsign` are made up when left out. `t.pane{ machine = \"devenv\", owned = false }` is a pane on another machine, and `directory = \"\"` is a shell whose directory is not known, which reads as nil. Left out, a shell is in `~/project` and any other pane has none. Giving a closed pane's `id` reopens it.";
    V10 "t.forwards" "([forwards])" "Set the SSH forwards `zeno.forward.list` finds, in place of those it held. Each is a row as that read gives it, such as `{ machine = \"devenv\", listen = \"127.0.0.1:3000\", to = \"127.0.0.1:3000\" }`, with an `id` made up and `active` true when left out. Called with nothing, the daemon is an SSH machine's, where the read returns `unsupported`.";
    V10 "t.group_log" "(group, { entries, [held_after], [deleted] })" "Set the log `zeno.msg.history` finds for a group, in place of what it held. Each of `entries` is an entry as the API gives it, such as `{ number = 4, post = { author = \"otter\", body = \"Done\" } }`, oldest first. An entry with no `number` follows the one before it. `t.post` adds its post to the log.";
    V10 "t.pane_text" "(pane, { rows, [oldest_row], [turn_row], [turn_moved], [alternate] })" "Set what `zeno.pane.read` finds in a pane, in place of what it held. `rows` is a list of strings, oldest first, numbered from `oldest_row`, which defaults to 0. `turn_row` is where the agent's last turn began; without it a read of the turn returns `cannot`. `alternate` is what `find` reports.";
    V14 "t.latest_calls" "()" "List what `zeno.pane.call_latest` was asked for, oldest first, each as `{ pane, method, args }`.";
    V14 "t.pane_type" "(pane, { [description], [fields], [revision], [items] })" "Set what `zeno.pane.describe`, `zeno.pane.get` and `zeno.pane.items` find for a pane, in place of what it held. `description` has any fields that `zeno.pane.describe` returns, and those left out are empty lists. `items` is a table of lists by their ids, such as `{ files = { { name = \"a\" } } }`. A pane with none set has no fields and no lists.";
    V01 "t.group" "{...}" "Makes a group. `members` may be pane callsigns.";
    V01 "t.group_default" "([name])" "Read the policy a new group would start with, including the daemon's fallback and any declared overrides.";
    V01 "t.close" "(pane)" "Close a pane, and end the time in which it can be reopened.";
    V01 "t.forget" "(pane)" "Close a pane, and end the time in which it can be reopened.";
    V01 "t.state" "(pane, to, [source])" "Change a pane's state. `source` defaults to `hook`.";
    V01 "t.facts" "(pane, {...})" "An agent's report: `context_used`, `model` and so on.";
    V01 "t.session" "(pane, id, [change])" "A new session id, or the same one `cleared` or `compacted`.";
    V01 "t.turn" "(pane, {...})" "Begin a turn with `by`, `number` and `since_ms`. Defaults to `typed`, the next episode number and the current time.";
    V02 "t.update_pane" "(pane, {...})" "Change several pane fields in one batch. Use `t.null` to clear an optional field.";
    V02 "t.null" "" "The value with which `t.update_pane` clears an optional field.";
    V01 "t.orphan" "(pane, parent)" "A helper's parent closed. `nil` for the parent undoes it.";
    V01 "t.post" "{ group, author, to, body, delivery, override }" "Store a post. `delivery` is `now` or `when_idle`. Returns the entry number.";
    V05 "t.post" "{ group, author, to, body, via_plugin }" "Store a post by Zeno for the named plugin. The addressed pane holds it for that plugin until `t.read`.";
    V01 "t.read" "(member, group, through)" "A member read up to a message.";
    V01 "t.holding" "(member, group, {...})" "What a member holds unread. `nil` in place of the table means nothing.";
    V01 "t.busy" "(participant, answer)" "`busy`, `free` or `unknown`.";
    V01 "t.reach" "(in_reach)" "Whether the person can be reached.";
    V01 "t.link" "(machine, up)" "Take the link to a machine down or bring it up. While it is down that machine's panes read `unreachable`, and a try for one waits unsent, until the link is back or its deadline ends it `gave_up` with `unreachable`.";
    V02 "t.emit" "(name, value)" "Another plugin's event, named `plugin.<id>.<namespace>.<name>`.";
    V01 "t.drop_observations" "(n)" "Lose the next `n` events, then deliver `resync`.";
    V01 "t.advance" "(duration)" "Move the clock, running each timer when it comes due and ending each try whose deadline passes.";
    V01 "t.config" "{...}" "Set the plugin's settings, for every pane or for one.";
    V01 "t.pane_config" "(pane, {...})" "Set the plugin's settings, for every pane or for one.";
    V01 "t.expect_intent" "{...}" "The next thing the plugin asked for must have these fields. Returns all of its fields.";
    V01 "t.expect_no_intent" "()" "The plugin asked for nothing and cancelled nothing since the last assertion.";
    V02 "t.expect_cancel" "(operation)" "The next operation the plugin cancelled must be this one. Forgetting an in-flight operation counts as a cancel.";
    V08 "t.overlays" "()" "Read the live publications with their plugin, key, generation and spec.";
    V08 "t.overlay_action" "(key, button)" "Press a button on a live overlay as a person at the window.";
    V08 "t.overlay_feedback" "(key, fields)" "Report a presentation change or a response for a live overlay. An optional generation must match the live publication.";
    V08 "t.overlay_applied" "(key, [opts])" "Deliver a confirmed human `applied` effect for a live overlay. Defaults `effect`, `subject` and `generation` from the live publication, or takes explicit overrides (including a stale `generation`).";
    V08 "t.workspace" "{...}" "Update the workstation's workspace snapshot: `windows`, `focused_window` and `focused_pane`. Use `t.null` to clear focus.";
    V10 "t.workspace" "{...}" "Also takes `font_sizes`, each sized pane's offset in points by its ID or callsign. `zeno.pane.font_size` returns nil until a test gives it.";
    V08 "t.window_closed" "(window)" "Mark a workspace window closed and deliver `window.closed`.";
    V08 "t.tab_reordered" "(window, tabs)" "Deliver `tab.reordered` for a window and its resulting tab ID list.";
    V08 "t.canvas_events" "()" "Read the canvas events the plugin emitted so far, in order, as `{ pane, name, data }` records. Give `t.pane` a `canvas = { kind = \"html\" }` fixture.";
    V10 "t.canvas_steps" "()" "Read the steps `zeno.canvas.reload`, `back` and `forward` asked for so far, in order, as `{ pane, step }` records. Give `t.pane` a `canvas = { kind = \"url\" }` fixture.";
    V10 "t.opened_urls" "()" "Read the URLs `zeno.open_url` opened so far, in order. A URL no window would open is refused `invalid` and left out.";
    V01 "t.intents" "()" "Everything it asked for since the last assertion, which counts as asserting on it.";
    V02 "t.calls" "()" "Count calls that reached the daemon, including refusals and answers from existing bindings.";
    V02 "t.refuse" "([reason])" "Refuse calls that would begin a try. Omit reason to clear the refusal.";
    V02 "t.finish" "(which, outcome, [why])" "End a try, which delivers `intent.ended`. `which` is an operation's name, a `submission` number, or the table `t.expect_intent` returned. `why` is a reason, or a table of `reason`, `guard`, `step`, and (on a `done` ending) `pane`, `callsign`, `revision`, `window`, `tab` or `helpers`. Since 0.10 a `done` ending also takes `id`, `listen` and `url`, for a forward, and any ending takes the daemon's sentence as `message`, given without those. Since 0.14 a `done` ending of a `zeno.pane.call` takes what the method returned as `result`, and the pane's `revision` as text: `t.finish(asked, \"done\", { result = 3, revision = \"a.4\" })`, `t.finish(asked, \"refused\", { guard = \"session\" })`, `t.finish(asked, \"done\", { window = \"window-2\" })`. A try that was never sent, because its machine's link is down, cannot be finished. One that ended `no_answer` delivers no event: its late ending is read with `pane:intent`.";
    V01 "t.posted" "()" "What the plugin posted, published, drew, emitted and logged.";
    V01 "t.records" "()" "What the plugin posted, published, drew, emitted and logged.";
    V01 "t.decorations" "(pane)" "What the plugin posted, published, drew, emitted and logged.";
    V01 "t.emitted" "()" "What the plugin posted, published, drew, emitted and logged.";
    V01 "t.logged" "()" "What the plugin posted, published, drew, emitted and logged.";
    V01 "t.restart" "([downtime])" "Restart with the same store and a new daemon instance. Advance the clock by the optional downtime and raise each pane's `context_generation` once.";
    V08 "t.answer_post" "(operation, { answer | reply })" "The person answers the tracked post made under `operation`, with one of its options or with words of their own, which delivers `msg.answered`.";
    V02 "t.reload" "()" "Reload the plugin in the same runtime, keeping its store and the daemon's in-flight work.";
    V01 "t.handoff" "()" "Hand the plugin's state to a newer daemon, or have that refused.";
    V01 "t.handoff_refused" "()" "Hand the plugin's state to a newer daemon, or have that refused.";
    V01 "t.run_action" "(name, [args], [{ pane, interactive, selection }])" "Run an action. Returns `stdout`, `stderr`, `exit` and `json`. With `interactive = true` it runs as a person at a window ran it, and returns `{ prompt = { id, kind, title, options | placeholder | body, confirm, tone, type_to_confirm } }` when the handler asks them. Returns `{ waits = true }` when the handler waits on an intent it called with `await`.";
    V11 "t.link_preview" "(rule, { match, [captures], [pane] })" "Load a link rule's preview as a pointer resting on `match` does. Returns what `t.run_action` does, with the card in `json`.";
    V02 "t.answer_prompt" "(answer, [asked])" "The person answers a prompt with the option they picked or the text they typed, a `ui.pick` with `multiple` with a list of ids, or a `ui.confirm` with true or the text its `type_to_confirm` asks for, which resumes the handler. Returns what `t.run_action` does. `asked` is the table that returned the prompt; the default is the newest prompt.";
    V02 "t.dismiss_prompt" "([asked])" "The person dismisses a prompt, and the handler gets nil. Returns what `t.run_action` does.";
    V05 "t.resumed" "()" "How the handler that has waited longest on an intent went on after `t.finish` ended it: what `t.run_action` returns, or nil while every waiting handler still waits.";
    V05 "t.spawn_fixture" "(events)" "Give the next spawn scripted output and exit on the fake clock. Each event has an optional duration `at` from launch and one of `stdout`, `stderr`, or `exit_code`.";
    V05 "t.pid_fixture" "(pid, start_time_ns, [exit_after])" "Make a process available to `zeno.proc.watch_pid` with the given start time and an optional duration until it exits.";
    V05 "t.file_fixture" "(path, [content])" "Write bytes to the fake filesystem, creating parents. Omit content to remove the file.";
    V05 "t.exec_fixture" "(result)" "Queue a result for the next exec. Fields are at, exit_code, signal, stdout, stderr and timed_out. An otherwise empty result exits zero.";
    V05 "t.exec_requests" "()" "Read the fake host's exec requests in arrival order, each with argv, cwd, env and timeout_ms.";
    V01 "t.run_command" "(argv, [{ pane, cwd }])" "Run a command as typed after `zeno`: a string, or a list of words. Returns `{ waits = true }` when the handler waits on an intent.";
    V01 "t.fail_saves" "(failing)" "Make saving the store fail, as a full disk does.";
    V01 "t.now_ms" "()" "The fake clock's time.";
    V02 "t.cancels" "()" "Read each cancellation since the last assertion.";
    V14 "t.open_type" "(type, { [args], [size], [fields], ... })" "Open a pane of a type the plugin defines, such as `standup.board` or `.board`, with its code running, and return it. `size` is `{ cols, rows }`, 80 by 24 when left out and refused for a page, and `fields` what the pane had saved. The rest is as for `t.pane`.";
    V14 "t.view" "(pane)" "What a pane of the plugin's type holds and has sent: `fields`, `focus`, `title`, `notice`, which is what the type says to the person until the next key, `failed`, `events`, a list of `{ name, value }`, in a pane of rows `rows`, the text of each, and in a page `document`, what its last write that `t.finish` ended `done` left there, with the fields of `zeno.canvas.write`.";
    V14 "t.rows" "(pane)" "The rows that a pane of rows shows, down to the last that is not blank. Each has its `text`, whether it is `selected`, its `parts`, such as `{ text = \"M\", fg = \"yellow\" }`, and its `file` and `link`. Every character takes one cell here. What the type says to the person is in `t.view(pane).notice`, and not in a row.";
    V14 "t.key" "(pane, chord)" "Press a key: any key in a pane of rows, such as `\"down\"` or `\"/\"`, and in any other pane one that its type declares.";
    V14 "t.type_text" "(pane, text)" "Type text into the input or the filter that has the keys in a pane of rows. Raises when none has.";
    V14 "t.click" "(pane, { row, [col] })" "Click in a pane of rows, at a row and a column that count from 1.";
    V14 "t.drop" "(pane, files, [{ row, [col] }])" "Drop files on a pane whose type has a `drop`. A file is a path or a `{ daemon, path }`. The place is for a pane of rows, and counts from 1.";
    V14 "t.resize" "(pane, { cols, rows })" "Give the pane a new size.";
    V14 "t.call" "(pane, method, [args], [{ caller }])" "Call a method of the pane's type. Returns `{ ended = \"done\", value }`, `{ ended = \"refused\" or \"unknown\", error }`, or `{ waits = true, call }`. `caller` is a pane.";
    V14 "t.call_ended" "(pane, call)" "How a call that waited has ended since, as `t.call` returns it.";
    V14 "t.cancel_call" "(pane, call)" "Cancel a call that has not ended.";
    V14 "t.file_fixture" "(file, [content])" "The path may be a file, `{ daemon, path }`, on another machine. A call for it fails with `unreachable` while `t.link(daemon, false)` holds the link down, and so does a program with a `cwd` there.";
    V14 "t.exec_requests" "()" "`cwd` is a file where the plugin gave one on another machine.";
];

const PANE_METHODS: &[Item] = items![
    V02 "compact" "(opts)" "Compact this pane's agent context. Returns an intent.";
    V02 "clear" "(opts)" "Clear this pane's agent context. Returns an intent.";
    V14 "type_line" "(text, opts)" "Type a line when the pane's agent is ready. Returns an intent.";
    V02 "cancel" "(operation)" "Cancel queued work for an operation.";
    V02 "forget" "(operation)" "Cancel and forget an operation. Operation names are shared across the plugin.";
    V02 "intent" "(operation)" "Read how an operation stands, as `zeno.intent` does.";
    V02 "close" "(opts)" "Close this pane. Returns an intent.";
    V02 "expect" "(...)" "Build an intent guard from the named fields of this pane.";
    V01 "store" "()" "This plugin's durable store for the pane.";
    V01 "config" "()" "Settings resolved for this plugin and pane.";
    V01 "decorate" "(key, spec)" "Put a badge, subtitle or status on the pane.";
    V01 "undecorate" "(key)" "Remove a decoration.";
    V12 "tag" "(name)" "Mark the pane for a pane filter's `tag`. Never drawn, not saved, and gone when the plugin unloads.";
    V12 "untag" "(name)" "Take off a tag this plugin set.";
    V02 "set_record" "(namespace, key, value, [opts])" "Publish a record for this pane.";
    V01 "delete_record" "(namespace, key)" "Remove a record for this pane.";
    V02 "emit" "(namespace, name, [value])" "Send a typed event about this pane.";
];

/// What the file of a pane type returns.
const PANE_TYPE: &[Item] = items![
    V14 "content" "string" "What the pane holds. `shell` is a terminal, `rows` what `draw` returns, and `web` the page the type writes with `zeno.canvas.write`. Required.";
    V14 "title" "function(view)" "Returns the pane's title. It may read `view` and change nothing.";
    V14 "args" "table" "What the pane is made with, by name: a type's name, or a table that declares it as a command's parameter is declared.";
    V14 "run" "string or function(args)" "The first command of the pane's shell. A command the caller gives replaces it, and neither runs again when a pane is brought back.";
    V14 "fields" "table" "What the pane saves, by name and declared as `args` are, with a `default`, or `optional = true`.";
    V14 "open" "function(view, args)" "Runs first, when the pane opens and each time its code starts again.";
    V14 "changed" "table of function(view)" "By a field's name, what runs after any function of the type gave it a new value. Not for what `open` set.";
    V14 "resized" "function(view)" "Runs once `view.size` has a new value, and not for the size at `open`. Of several in a row only the newest counts.";
    V14 "methods" "table" "What others may call, by name: `{ args, run = function(view, args) }`. `run` may wait, and returns plain data of at most 64 KiB.";
    V14 "events" "table" "What the pane sends with `view:emit`, by name, each with the fields of its value.";
    V14 "keys" "table of function(view) or string" "By chord, what runs when it is pressed in the pane. In a pane that holds rows also a list's command, `down` for the list that has the keys or `files.down` for one by its id: `down`, `up`, `top`, `bottom`, `page_down`, `page_up`, `half_page_down` or `half_page_up`.";
    V14 "draw" "function(view)" "Returns a list of the pane's pieces from the top, skipping nil and false. Runs after every other function of the type and when a list has something new. It may read `view` and change only `view.scratch`. Required with `rows`, and refused without.";
    V14 "drop" "function(view, files, target)" "Takes files that a person drops on the pane. Each is a file on whatever machine it was dragged from, and nothing is copied: `zeno.fs.copy` does that, in a `view:task`. In a pane of rows `target` is the item under the pointer, as its source gives it, or nil where there is none. A shell whose type has no `drop` gets the files' paths typed, and a pane of rows whose type has none takes no files.";
    V14 "run_on" "string" "Where a pane opens when nobody names a machine. `pane`, the default, is the machine that all its `file` arguments are on, or else where a pane of no type would open. `workstation` is the person's own machine.";
];

/// `local ui = require("zeno.ui")`.
const UI: &[Item] = items![
    V14 "ui.line" "(row)" "One row: a list of parts, each a table with its text first and any of `fg`, `bg`, `bold`, `dim`, `link` and `file`, such as `{ { \"M \", fg = \"yellow\" }, { path } }`. A color is one of the theme's, such as `red` or `bright_red`, or `#a42e80`. The row also takes `right`, a list of parts at the right edge, and `file` and `link` for all of it. A part that is nil or false is empty.";
    V14 "ui.input" "(options)" "One line of text that a person edits. Options are `id`, `field`, the name of a `string` field, `prompt`, text or a list of parts, `submit`, a `function(view, text)` for Return, and `cancel`, a `function(view)` for Esc.";
    V14 "ui.list" "(options)" "A row for each item of a list.";
    V14 "ui.printable" "(text)" "The text with each control character written out, a line break as `\\n`, and bytes that are not UTF-8 as `\u{FFFD}`. Rows and titles leave control characters out, so use it for text that may hold one and has to show it, such as a file's name.";
];

const UI_LIST: &[Item] = items![
    V14 "id" "string" "A name of its own in the pane. Required.";
    V14 "source" "list" "What `zeno.list`, `zeno.fs.open_list` or `zeno.fs.open_lines` returned. Each list of a pane needs one of its own. Required.";
    V14 "row" "function(item)" "Returns the row of an item, as `ui.line` takes it. Runs for the items on screen, and changes nothing. Required.";
    V14 "selected" "string" "The field that holds the key of the selected item. It is `optional` or has a `default`. Without it the list only scrolls.";
    V14 "filter" "string" "The `string` field that `/` edits, and that the items shown match.";
    V14 "top" "string" "The field that holds the key of the first item on screen.";
    V14 "follow" "string" "The `bool` field that keeps the list at its end while it is true.";
    V14 "height" "integer" "How many rows the list has. Lists without one share what is left.";
    V14 "wrap" "boolean" "Wrap long rows. Refused with `columns`.";
    V14 "columns" "list" "One table for each part of a row: `width` in cells, or `min` for one that shares what is left; `drop`, to go in that order when there is no room, 1 first; `align`, `left` or `right`; and `cut`, `end` or `start`, for the side that text too long for it loses.";
    V14 "empty" "string" "What the list says when it has no items.";
];

/// What `zeno.list`, `zeno.fs.open_list` and `zeno.fs.open_lines` return.
const SOURCE: &[Item] = items![
    V14 "source:get" "(key)" "Return the item with this key, or nil. Never waits: in a list of files it looks among the items that the pane holds now, which are those around the screen.";
    V14 "source:items" "([from], [count])" "Return items that the filter leaves, by position: `count` of them, 100 without one and at most 512, from position `from`, 1 without one. In a list of files it waits, so call it in a load, a task or a method, and it returns nil and a message when the read fails.";
    V14 "source:set" "(items)" "Have a `zeno.list` hold these items and no others. Items that are there again keep their place on screen. Refused when two have one key.";
    V14 "source:append" "(items)" "Add items at the end of a `zeno.list`.";
];

/// `view`, the first argument of a pane type's functions.
const VIEW: &[Item] = items![
    V14 "view.fields" "" "What the pane saves. A value read from it is read-only, so assign a list whole. Nil puts the default back.";
    V14 "view.scratch" "" "A table for what can be made again. Not saved.";
    V14 "view.focus" "" "The id of the piece that has the keys. It can be set.";
    V14 "view.pane" "" "The pane's id.";
    V14 "view.size" "" "The pane's `cols` and `rows`, or nil before a window has drawn it.";
    V14 "view.caller" "" "In a method, the id of the pane it was called from, or nil when that was no pane. Nil elsewhere.";
    V14 "view:emit" "(name, value)" "Send one of the type's events once the handler has ended well.";
    V14 "view:open_pane" "([opts])" "Open a pane beside this one. Takes what `zeno.pane.new` does except `operation`. Returns the new pane's id at once.";
    V14 "view:close" "()" "Close the pane.";
    V14 "view:load" "(name, fn)" "Start work that may wait and return at once. Drops the one of this name that is running, and ends what it waited for.";
    V14 "view:task" "(name, fn)" "Start work that may wait and return at once. It waits its turn behind the others of its name.";
    V14 "view:cancel" "(name)" "Drop a load or the tasks of this name.";
    V14 "view:fail" "(message, [{ nothing_happened }])" "End the handler, undo it and tell the person why, or a method's caller. Not a fault of the type. `nothing_happened = true` says that a method did nothing even though a program or a write it waited for has an unknown end.";
    V14 "view:act" "(command)" "Move a list of the pane. Raises in a pane that holds none.";
];

struct Verb {
    call: &'static str,
    options: &'static [Item],
}

const GUARDS: &[Item] = items![
    V02 "operation" "string" "Name for this work within the plugin. Omit to generate a name.";
    V02 "expect" "table" "Fields that must still match. pane:expect builds this table.";
    V02 "unless" "list of strings" "Suppress the try under pending, out_of_reach or holding.";
    V02 "give_up_after" "duration" "How long to wait before giving up. Defaults to 10 minutes.";
    V02 "give_up_at_ms" "integer" "An absolute deadline, instead of give_up_after.";
    V02 "retry_after" "duration or false" "Wait before trying again. False prevents a retry for an ending that did nothing.";
    V02 "data" "value" "Up to 4 KiB to keep with the operation and return with its ending.";
    V05 "await" "boolean" "Wait for the ending: the call returns the intent as it ended. Only in an action's or a command's handler, and not in a coroutine it made. Up to 8 of a plugin's handlers wait at once, on intents and on the person together.";
];

const VERBS: &[Verb] = &[
    Verb {
        call: "pane:compact",
        options: items![
            V01 "focus" "string" "Optional focus passed to the harness.";
            V02 "then_prompt" "string" "A follow-up line to type when ready.";
        ],
    },
    Verb {
        call: "pane:clear",
        options: items![
            V02 "then_prompt" "string" "A follow-up line to type when ready.";
        ],
    },
    Verb {
        call: "pane:type_line",
        options: items![
            V01 "text" "string" "The line to type, as the first argument.";
            V02 "turn_by" "message or chore" "Count the turn as a message by default. A chore is a line nobody waits on an answer to.";
        ],
    },
    Verb {
        call: "zeno.pane.send",
        options: items![
            V10 "text" "string" "Text to type first. Refused `not_ready` while the prompt of the pane's agent holds a draft, unless `append` is set.";
            V10 "keys" "list of strings" "Keys to press after the text, each named as a keybinding is: `esc`, `down`, `ctrl+c`, `shift+tab`. One that does not read refuses the whole send `invalid`.";
            V10 "enter" "boolean" "Press Return last.";
            V10 "append" "boolean" "Add the text to a draft the agent's prompt holds.";
            V10 "confirm" "boolean" "Read the pane back for about a second, and end `done` only once the text shows or, for keys alone, the pane changes.";
            V10 "force" "boolean" "Send a line longer than the pane's terminal takes, which is otherwise refused `invalid`.";
        ],
    },
    Verb {
        call: "pane:close",
        options: items![
            V03 "with_parent" "boolean" "Close an orphaned helper with its parent. The helper must be at rest, without an agent starting, and nobody may have taken it over.";
            V12 "after_turn" "boolean" "Queue a close for the current agent's next rest. The result acknowledges the queue. An agent must be present.";
        ],
    },
    Verb {
        call: "zeno.post",
        options: items![
            V01 "body" "string" "Message text.";
            V01 "to" "pane, string or list" "Recipients.";
            V01 "group" "string" "Conversation to post in.";
            V02 "between" "list of panes or strings" "Use the group of exactly these participants, their only shared group, or a new group for them, in that order.";
            V02 "about" "pane or string" "Pane the post's pane guards check. The default is its one recipient when that recipient is a pane.";
            V02 "delivery" "now or when_idle" "When to tell recipients.";
            V01 "options" "list of strings" "Suggested replies.";
            V02 "recommended" "string" "The option the plugin recommends.";
            V02 "no_reply" "boolean" "The post needs no answer.";
            V08 "track_reply" "boolean" "Deliver the person's answer as `msg.answered`. Defaults to false and requires `@human` as the sole recipient. An omitted operation gets a fresh ID.";
        ],
    },
    Verb {
        call: "zeno.window.new",
        options: items![
            V05 "tab" "string" "Move this tab into the new window.";
            V05 "machine" "string" "Daemon for the window's first tab. Pass either machine or tab.";
        ],
    },
    Verb {
        call: "zeno.window.set_frame",
        options: items![
            V05 "display" "string" "Display ID from zeno.displays().";
        ],
    },
    Verb {
        call: "zeno.window.set_sidebar",
        options: items![
            V08 "width_points" "number" "The sidebar's width in points. Omit to keep its width.";
        ],
    },
    Verb { call: "zeno.workspace.batch", options: &[] },
    Verb {
        call: "zeno.tab.new",
        options: items![
            V05 "window" "string" "Destination window. Defaults to the focused window.";
            V05 "machine" "string" "Daemon for the first terminal.";
            V05 "pane" "string" "Source pane for the daemon and working directory.";
            V05 "directory" "string" "Absolute directory for the first terminal.";
            V05 "run" "string" "Command to run in the first terminal.";
            V05 "name" "string" "Name of the first pane.";
            V05 "focus" "boolean" "Show the new tab and focus its window.";
        ],
    },
    Verb {
        call: "zeno.pane.move",
        options: items![
            V05 "tab" "string" "Destination tab ID.";
            V05 "window" "string" "Destination window ID, or its active tab when tiling or floating over a tab. A window float defaults to the pane's own window.";
            V05 "split" "string" "Cardinal split direction beside the target tab's selected pane (left, right, up, down).";
            V05 "floating" "boolean" "True to float the pane; false to return a floating pane to tiles.";
            V05 "scope" "string" "Float over the tab (\"tab\", default) or over the window (\"window\"). Requires floating = true.";
            V05 "rect" "Rect" "Fractional rectangle {x, y, w, h} within the tab or window.";
            V05 "minimized" "boolean" "Minimize or restore a floating pane.";
            V10 "onto" "pane" "Tiled pane to go beside, on the `split` side, or to trade places with when `split` is omitted and one tab holds both.";
            V10 "new_tab" "boolean" "Move the pane into a tab of its own.";
            V10 "name" "string" "Name of the tab `new_tab` makes.";
        ],
    },
    Verb {
        call: "zeno.pane.resize",
        options: items![
            V10 "direction" "string" "Which way a divider moves (left, right, up, down).";
            V10 "by" "number" "Share of the split's length the divider moves, between 0 and 1. Defaults to the keyboard's step.";
            V10 "equalize" "boolean or string" "Even out splits instead: true or \"tab\", \"row\" or \"column\".";
        ],
    },
    Verb {
        call: "zeno.ring",
        options: items![
            V01 "member" "string" "Member to ring.";
            V01 "group" "string" "Group whose holding to ring.";
        ],
    },
];

const DECORATION: &[Item] = items![
    V01 "kind" "badge, subtitle or status" "Where the shell draws it.";
    V01 "text" "string" "What it says: up to 24 characters for a badge, 120 for a subtitle and 48 for a status.";
    V01 "tone" "neutral, info, ok, warn or error" "How it reads. Defaults to neutral.";
    V03 "color" "string" "A terminal hue (red, green, yellow, blue, magenta or cyan) or #rrggbb, drawn in place of the tone and kept legible on the row.";
    V01 "progress_percent" "integer" "For a status, a bar from 0 to 100.";
];

const API_RECORDS: &[&str] = &["Pane", "Group", "ReopenablePane", "Entry", "Post"];

/// API fields newer than the Lua API that first shipped their record, as `Record.field`. A
/// helper's parent was its `maker` before 0.3.
const SCHEMA_SINCE: &[(&str, &str)] = &[
    ("ReopenablePane.pane", V10),
    ("ReopenablePane.harness", V10),
    ("ReopenablePane.directory", V10),
    ("ReopenablePane.callsign", V10),
    ("ReopenablePane.name", V10),
    ("ReopenablePane.closed_at_ms", V10),
    ("ReopenablePane.reopen_until_ms", V10),
    ("ReopenablePane.parent", V10),
    ("ReopenablePane.closed_with_parent", V10),
    ("ReopenablePane.source", V10),
    ("PaneDecoration.color", V03),
    ("Facts.context_window_tokens", V03),
    ("Pane.parent", V03),
    ("Pane.type", V14),
    ("Pane.type_source", V14),
    ("Pane.type_title", V14),
    ("Pane.content", V14),
    ("Pane.body", V14),
    ("Pane.rows", V14),
    ("Pane.asks", V14),
    ("PaneAsks.type", V14),
    ("PaneAsks.title", V14),
    ("PaneAsks.since_ms", V14),
    ("PaneOrphan.parent", V03),
    ("PaneOrphan.parent_label", V03),
    ("PaneOrphan.parent_closing", V03),
    ("PaneWait.deadline_ms", V04),
    ("Pane.crash", V04),
    ("PaneCrash.number", V04),
    ("PaneCrash.since_ms", V04),
    ("PaneCrash.exit_status", V04),
    ("PaneCrash.signal", V04),
    ("PaneCrash.report_path", V04),
    ("PaneCrash.report_pending", V04),
    ("PaneCrash.harness", V04),
    ("PaneCrash.resumes", V04),
    ("Group.participants", V08),
    ("Post.author_participant", V08),
    ("Post.to_participants", V08),
    ("Participant.name", V08),
    ("Participant.pane", V08),
    ("Participant.daemon", V08),
];

fn schema_since(path: &str) -> &'static str {
    SCHEMA_SINCE.iter().find(|(name, _)| *name == path).map_or(V02, |(_, since)| since)
}

/// Events newer than the first Lua API release.
const EVENT_SINCE: &[(&str, &str)] = &[
    ("msg.answered", V08),
    ("ui.feedback", V08),
    ("pane.parent", V03),
    ("window.opened", V05),
    ("window.closed", V05),
    ("window.focused", V05),
    ("window.frame_changed", V05),
    ("displays.changed", V05),
    ("tab.opened", V05),
    ("tab.closed", V05),
    ("tab.focused", V05),
    ("tab.reordered", V05),
    ("pane.focused", V05),
];

struct Record {
    name: &'static str,
    fields: &'static [Item],
}

const RECORDS: &[Record] = &[
    Record {
        name: "Machine",
        fields: items![
            V02 "daemon" "string" "Daemon identity.";
            V02 "name" "string" "Local machine name.";
            V02 "version" "string" "Zeno build version.";
            V02 "home" "string" "Local home directory.";
        ],
    },
    Record {
        name: "MachineStatus",
        fields: items![
            V02 "daemon" "string" "Daemon identity.";
            V02 "name" "string" "Machine name in this daemon's configuration.";
            V02 "version" "string" "Zeno build version.";
            V02 "state" "string" "What this daemon knows of its connection.";
        ],
    },
    Record {
        name: "Person",
        fields: items![
            V01 "in_reach" "boolean" "Whether the person can be reached.";
        ],
    },
    Record {
        name: "Intent",
        fields: items![
            V02 "operation" "string" "Operation name.";
            V02 "intent" "string" "Verb name.";
            V02 "pane" "string" "Pane this try concerns, when it has one.";
            V02 "submission" "integer" "Try number, when accepted.";
            V02 "outcome" "string" "Outcome, when the try already ended or was refused.";
            V02 "step" "string" "Where the try ended.";
            V02 "reason" "string" "Reason for an outcome, when given.";
            V02 "guard" "string" "Guard that refused the try, when applicable.";
            V02 "already" "boolean" "The operation had already ended.";
            V02 "attempt" "integer" "Number of tries remembered for the operation.";
            V02 "retry_at_ms" "integer" "When a repeat may next submit a try, if known.";
            V02 "data" "value" "The data recorded when this try was submitted.";
            V05 "callsign" "string" "The callsign of the pane a `new` or a `canvas_open` that ended `done` made. Its ID is `pane`.";
            V05 "revision" "integer" "The revision of the document a `canvas_open` or a `canvas_write` that ended `done` wrote.";
            V05 "program" "string" "The program a restart that ended `done` ended.";
            V05 "killed" "boolean" "A restart's program did not end when asked, and was killed.";
            V05 "typed" "string" "The line a restart typed at the pane's shell to resume the session.";
            V10 "helpers" "list of strings" "The IDs of the helpers an `adopt` that ended `done` gave a new parent. Empty when each was its helper already.";
        ],
    },
    Record {
        name: "Holding",
        fields: items![
            V01 "member" "string" "The member holding the unread messages.";
            V01 "pane" "string" "The member's pane, when known.";
            V01 "group" "string" "Conversation name.";
            V01 "first" "integer" "First unread entry number.";
            V01 "first_at_ms" "integer" "Time of that entry.";
            V01 "authors" "list of strings" "Authors of unread posts.";
            V01 "woken" "boolean" "The member was rung for the holding.";
            V01 "wake" "string" "Wake state.";
            V01 "held_reason" "string" "Why it was held, when known.";
            V01 "can_ring" "boolean" "Whether this holding can ring.";
            V01 "prompt" "string" "What detector knows about the prompt.";
            V02 "closed" "HoldingClose" "The member's pane closed.";
            V02 "revision" "string" "Opaque revision, usable as a guard.";
            V02 "agent_starting" "boolean" "Its agent is starting.";
            V03 "parents" "list of strings" "Parents that may moderate this holding.";
            V02 "grid" "HeldGrid" "Pane grid size.";
            V02 "zoomed_on" "string" "Pane zoomed over the member's pane.";
            V05 "zoomed_more" "integer" "Number of tiles zoomed alongside zoomed_on.";
            V02 "prompt_diagnosis" "PromptDiagnosis" "How detection read the prompt.";
            V02 "drawn_ms_ago" "integer" "How long ago it last drew.";
            V02 "held_kind" "string" "Kind of wait, when known.";
            V01 "stale" "boolean" "The member's daemon is out of reach.";
        ],
    },
    Record {
        name: "HoldingClose",
        fields: items![
            V02 "by" "list of strings" "Who closed the pane, when known.";
            V02 "at_ms" "integer" "When the pane closed.";
            V13 "callsign" "string" "The callsign the pane had, when known.";
        ],
    },
    Record {
        name: "HeldGrid",
        fields: items![
            V02 "cols" "integer" "Columns.";
            V02 "rows" "integer" "Rows.";
        ],
    },
    Record {
        name: "PromptDiagnosis",
        fields: items![
            V02 "rule" "string" "The detector rule.";
            V02 "shape" "string" "Shape of the prompt.";
            V02 "title_shape" "string" "Shape of the pane title.";
        ],
    },
    Record {
        name: "Workspace window",
        fields: items![
            V05 "id" "string" "Stable window ID.";
            V05 "open" "boolean" "Whether the workspace records this window as open.";
            V05 "title" "string" "Window title, when recorded.";
            V05 "active_tab" "string" "ID of the window's shown tab, when it has one.";
            V05 "frame" "table" "Recorded x, y, w and h in logical points from the primary display's top left.";
            V05 "display" "string" "Display ID, when recorded.";
            V05 "full_screen" "boolean" "Whether the window is full-screen.";
            V08 "sidebar" "boolean" "Whether the window shows its sidebar.";
            V08 "sidebar_width_points" "number" "The sidebar's width in points, when recorded.";
            V05 "floating" "list of WindowFloat" "Window-scoped floating panes from back to front.";
        ],
    },
    Record {
        name: "WindowFloat",
        fields: items![
            V05 "pane" "string" "Floating pane ID.";
            V05 "daemon" "string" "Daemon ID running the pane.";
            V05 "rect" "Rect" "Fractional bounds within the window's content area.";
            V05 "minimized" "boolean" "Whether the floating pane is minimized.";
            V05 "order" "integer" "Zero-based stacking position, zero at the back.";
        ],
    },
    Record {
        name: "PaneFloat",
        fields: items![
            V05 "scope" "string" "Float scope: \"tab\" or \"window\".";
            V05 "window" "string" "Window ID holding the float, when known.";
            V05 "tab" "string" "Tab ID for a tab-scoped float; nil for a window-scoped float.";
            V05 "rect" "Rect" "Fractional bounds within the tab or window, when known to this daemon.";
            V05 "minimized" "boolean" "Whether the float is minimized, when known to this daemon.";
            V05 "order" "integer" "Zero-based stacking position, when known to this daemon.";
        ],
    },
    Record {
        name: "Rect",
        fields: items![
            V05 "x" "number" "Left edge as a fraction of the tab or window (0..1).";
            V05 "y" "number" "Top edge as a fraction of the tab or window (0..1).";
            V05 "w" "number" "Width as a fraction of the tab or window (0..1).";
            V05 "h" "number" "Height as a fraction of the tab or window (0..1).";
        ],
    },
    Record {
        name: "Workspace tab",
        fields: items![
            V05 "id" "string" "Stable tab ID.";
            V05 "window" "string" "ID of the window holding this tab.";
            V05 "name" "string" "Tab name, when set.";
            V05 "color" "string" "Tab palette color or RGB value, when set.";
            V05 "zoomed" "list of strings" "Ordered tiled pane IDs shown while zoomed. Empty when unzoomed.";
            V10 "layout" "Layout node" "The tab's tiled panes as a tree of splits, as `zeno window --json` gives a tab's `layout`. Nil while the tab has no tiled pane.";
        ],
    },
    Record {
        name: "Layout node",
        fields: items![
            V10 "pane" "string" "On a leaf: the ID of the pane tiled there.";
            V10 "daemon" "string" "On a leaf: the window's name for the machine running the pane, as a window float's `daemon` gives it.";
            V10 "axis" "string" "On a split: \"columns\" for two children side by side, \"rows\" for one above the other.";
            V10 "ratio" "number" "On a split: the first child's share of it, between 0 and 1.";
            V10 "first" "Layout node" "On a split: the left or upper child.";
            V10 "second" "Layout node" "On a split: the right or lower child.";
        ],
    },
    Record {
        name: "Action menu options",
        fields: items![
            V05 "menus" "list of strings" "Use any of omni, pane, agent_row, and tab. Omit the list to use only omni. An empty list places the action in no menu.";
            V05 "when" "table" "Show the action when this pane filter matches the menu's target. Since 0.12, a list of filters, any of which may match.";
            V05 "run_on" "string" "Pane runs on the target daemon. Workstation runs keybinding, omni bar and menu invocations on the workstation daemon.";
        ],
    },
    Record {
        name: "Pane filter",
        fields: items![
            V14 "type" "string or list of strings" "Match any of these pane types by name: terminal, canvas, conversation, or a plugin's, such as files.browser.";
            V14 "content" "string" "What the pane holds: shell, rows, web or conversation.";
            V05 "harness" "string or list of strings" "Match any of these harness IDs.";
            V05 "state" "string or list of strings" "Match any of these displayed pane states.";
            V05 "floating" "boolean" "Whether the pane floats.";
            V05 "hidden" "boolean" "Whether the tab is hidden.";
            V05 "quiet" "boolean" "Whether the pane is quiet.";
            V05 "daemon" "string" "Use local, remote, or a configured daemon name.";
            V05 "has_decoration" "string" "Match a decoration key on the pane.";
            V02 "owned" "boolean" "Whether the plugin's own daemon runs the pane.";
            V02 "directory" "string" "Match a pane in this directory or under it. `~/` is the home of the plugin's machine.";
            V02 "parent" "string" "Match the helpers of the pane with this ID.";
            V02 "helper" "boolean" "Whether the pane is a helper.";
            V12 "tag" "string" "Match a tag any plugin set on the pane.";
            V12 "selection" "boolean" "Whether text is selected in the pane. Only in an action's `when`.";
        ],
    },
    Record {
        name: "Action context",
        fields: items![
            V01 "args" "map" "Named action arguments.";
            V01 "pane" "Pane" "Pane this action is about. For a workstation action, the focused or clicked pane.";
            V02 "caller_pane" "Pane" "Pane the caller sits in, when known.";
            V05 "tab" "string" "ID of the clicked tab or the tab holding a workstation action's pane.";
            V05 "daemon" "string" "ID of the daemon holding the context pane or tab.";
            V05 "window" "string" "ID of the window that invoked the workstation action.";
            V12 "selection" "string" "Text selected in the pane, when the action's `when` has `selection = true`, it was run from a window and some was selected.";
            V01 "interactive" "boolean" "The caller can interact with the action.";
            V01 "caller" "string" "Who invoked the action.";
        ],
    },
    Record {
        name: "Command spec",
        fields: items![
            V01 "summary" "string" "One line for `zeno --help` and the command's own help.";
            V01 "flags" "map of command parameters" "Flags by name. `json` and `help` are taken.";
            V01 "args" "list of command parameters" "Positional arguments in order, each with a `name`.";
            V01 "run" "function" "Handler, called with the command context.";
            V01 "subcommands" "map of command specs" "Commands under this one, by name.";
            V05 "target" "pane or caller" "Whose daemon runs it. `pane`, the default, is the daemon of the pane `--pane` names. `caller` is the daemon of the pane it is called from, and is what a repeatable `--pane` means. A subcommand takes its parent's unless it sets its own.";
        ],
    },
    Record {
        name: "Command parameter",
        fields: items![
            V01 "type" "string" "string, int, number, bool, duration, time, pane or enum.";
            V01 "values" "list of strings" "The words an enum may be.";
            V01 "required" "boolean" "Refuse the command line without it.";
            V01 "default" "value" "What the handler gets when it is left out. A repeatable flag or a variadic argument has a list here. On a pane flag, but not on a positional argument, `current` is the pane the command is called from; a repeatable one writes { \"current\" }.";
            V01 "help" "string" "Its line in the command's help.";
            V05 "repeatable" "boolean" "On a flag: it may be given more than once. The handler gets a list, empty when it is left out.";
            V05 "variadic" "boolean" "On the last positional argument: it takes every word the arguments before it did not, and everything after `--`, which never fills an earlier one. The handler gets a list, empty when there are none.";
        ],
    },
    Record {
        name: "Command context",
        fields: items![
            V01 "args" "map" "Named command arguments.";
            V01 "flags" "map" "Parsed flags.";
            V01 "pane" "Pane" "Pane the command runs for, when given.";
            V02 "caller_pane" "Pane" "Pane the caller sits in, when known.";
            V01 "interactive" "boolean" "The caller can interact with the command.";
            V01 "caller" "string" "Who invoked the command.";
            V01 "json" "boolean" "The caller asked for a JSON answer.";
            V01 "cwd" "string" "The caller's working directory, when given.";
        ],
    },
    Record {
        name: "Scheduled timer",
        fields: items![
            V01 "key" "string" "Timer's name.";
            V01 "at_ms" "integer" "When it is due.";
            V01 "pane" "string" "Pane it is about, when given.";
            V01 "data" "value" "Value passed to the timer.";
        ],
    },
    Record {
        name: "Plugin",
        fields: items![
            V01 "name" "string" "Plugin ID.";
            V01 "version" "string" "Plugin's own version.";
            V01 "source" "string" "Layer it was loaded from.";
        ],
    },
];

fn item_row(out: &mut String, item: &Item, prefix: &str) {
    writeln!(
        out,
        "| `{prefix}{}{}` | {} | {} |",
        item.name, item.signature, item.since, item.meaning
    )
    .unwrap();
}

fn table(out: &mut String, heading: &str, items: &[Item], prefix: &str) {
    writeln!(out, "\n### {heading}\n\n| Name | Since | Meaning |\n|---|---|---|").unwrap();
    for item in items {
        item_row(out, item, prefix);
    }
}

fn fields_table(out: &mut String, heading: &str, fields: &[Item]) {
    writeln!(out, "\n### {heading}\n\n| Field | Type | Since | Meaning |\n|---|---|---|---|")
        .unwrap();
    for item in fields {
        writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            item.name, item.signature, item.since, item.meaning
        )
        .unwrap();
    }
}

fn schema_record(out: &mut String, seen: &mut BTreeSet<String>, descriptor: &MessageDescriptor) {
    if !seen.insert(descriptor.full_name().into()) {
        return;
    }
    let record = descriptor.name();
    writeln!(out, "\n### {record}\n\n| Field | Type | Since |\n|---|---|---|").unwrap();
    let mut nested = Vec::new();
    for field in descriptor.fields() {
        let kind = match field.kind() {
            FieldKind::Message(message) if field.is_map() => {
                format!("map of {:?}", message.map_entry_value_field().kind())
            }
            FieldKind::Message(message) => {
                let kind = message.name().to_owned();
                nested.push(message);
                kind
            }
            FieldKind::Enum(enumeration) => enumeration.name().to_owned(),
            scalar => format!("{scalar:?}").to_ascii_lowercase(),
        };
        let list = if field.is_list() { "list of " } else { "" };
        let path = format!("{record}.{}", field.name());
        let since = schema_since(&path);
        let kind = match path.as_str() {
            "Pane.directory" | "ReopenablePane.directory" => "string, nil when it has none".into(),
            _ => kind,
        };
        writeln!(out, "| `{}` | {list}{kind} | {since} |", field.name()).unwrap();
    }
    for oneof in descriptor.oneofs().filter(|oneof| !oneof.is_synthetic()) {
        let since = schema_since(&format!("{record}.{}", oneof.name()));
        writeln!(out, "| `{}` | selected arm's name | {since} |", oneof.name()).unwrap();
    }
    if API_RECORDS[..3].contains(&record) {
        writeln!(out, "| `owned` | boolean (Lua) | {V02} |").unwrap();
    }
    if record == "Pane" {
        writeln!(out, "| `floating` | PaneFloat (Lua) | {V05} |").unwrap();
    }
    for child in nested {
        schema_record(out, seen, &child);
    }
}

/// Every live Lua function and pane method documented in the reference (pane methods prefixed
/// with `pane:`). [`tests::runtime_registrations_and_reference_names_match`] pins this set 1:1
/// against the live Lua runtime.
pub fn runtime_symbols() -> BTreeSet<String> {
    FUNCTIONS
        .iter()
        .map(|item| item.name.to_owned())
        .chain(PANE_METHODS.iter().map(|item| format!("pane:{}", item.name)))
        .collect()
}

/// Reference appended to the CLI's plugin guide and kept with each release.
pub fn render() -> String {
    let mut out = format!(
        "{HEADING}\n\nLua API {PLUGIN_API}. Oldest supported version {PLUGIN_API_MINIMUM}.\n\n\
         The 0.1 API was used during development. The first release ships 0.2.\n"
    );
    table(&mut out, "Functions and live values", FUNCTIONS, "");
    table(&mut out, "Test functions", TEST_FUNCTIONS, "");
    table(&mut out, "Pane methods (Lua)", PANE_METHODS, "pane:");
    fields_table(&mut out, "Pane type", PANE_TYPE);
    table(&mut out, "In a pane type's functions", VIEW, "");
    table(&mut out, "Pieces of a pane that holds rows (`local ui = require(\"zeno.ui\")`)", UI, "");
    fields_table(&mut out, "`ui.list` options", UI_LIST);
    table(&mut out, "Lists that a pane shows", SOURCE, "");
    fields_table(&mut out, "Common intent options", GUARDS);
    for verb in VERBS {
        if verb.options.is_empty() {
            writeln!(out, "\n### `{}`\n\nTakes the common intent options.\n", verb.call).unwrap();
        } else {
            fields_table(&mut out, &format!("`{}` options", verb.call), verb.options);
        }
    }
    fields_table(&mut out, "`pane:decorate` spec", DECORATION);
    writeln!(out, "\n### Events\n\nEvery event includes `kind` and `at_ms` and, where applicable, `pane` or `group`.\n\n| Kind | Fields | Since | Sent when |\n|---|---|---|---|").unwrap();
    for &kind in Kind::NAMED.iter().chain([&Kind::Plugin]) {
        let name =
            if kind == Kind::Plugin { "plugin.<id>.<namespace>.<name>" } else { kind.name() };
        let fields =
            kind.fields().iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ");
        let since = EVENT_SINCE.iter().find(|(event, _)| *event == name).map_or(V02, |(_, v)| v);
        writeln!(out, "| `{name}` | {fields} | {since} | {} |", kind.meaning()).unwrap();
    }
    let pool = DescriptorPool::decode(zeno_api::DESCRIPTOR_SET).expect("API descriptors decode");
    let mut seen = BTreeSet::new();
    for name in API_RECORDS {
        let message =
            pool.get_message_by_name(&format!("zeno.api.{name}")).expect("catalog record exists");
        schema_record(&mut out, &mut seen, &message);
    }
    for record in RECORDS {
        fields_table(&mut out, &format!("{} (Lua)", record.name), record.fields);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use mlua::{Table, Value};

    use crate::host::{FakeClock, Settings};
    use crate::loader::{Layer, PluginSource};
    use crate::store::MemoryStore;
    use crate::testing::RecordingHost;
    use crate::{ApiVersion, Runtime};

    use super::*;

    fn names(table: &Table, prefix: &str) -> BTreeSet<String> {
        table
            .pairs::<String, Value>()
            .map(|pair| {
                let (name, _) = pair.unwrap();
                format!("{prefix}{name}")
            })
            .collect()
    }

    #[test]
    fn runtime_registrations_and_reference_names_match() {
        let mut runtime = Runtime::new(
            Box::new(RecordingHost::default()),
            Arc::new(FakeClock::new()),
            Box::new(MemoryStore::new()),
            crate::Limits::default(),
        );
        let source = PluginSource::in_memory(
            "name = \"reference\"\nversion = \"1.0.0\"\napi = \"0.3\"",
            &[(
                "init.lua",
                "reference_timer = zeno.after('1m', function() end)\n\
                 reference_watch = zeno.watch({}, function() end)",
            )],
            Layer::Local,
        )
        .unwrap();
        let testing = crate::testing::reference_library_names(&source);
        let reports = runtime.load(&[source], &Settings::default());
        let lua = runtime.reference_lua().unwrap_or_else(|| panic!("{reports:?}"));
        let zeno: Table = lua.globals().get("zeno").unwrap();
        let mut exported = names(&zeno, "zeno.");
        let live: Table = lua.named_registry_value("reference.live").unwrap();
        exported.extend(names(&live, "zeno."));
        exported.extend(names(&lua.globals().get("ui").unwrap(), "ui."));
        exported.extend(names(&zeno.get("log").unwrap(), "zeno.log."));
        let fs: Table = lua.named_registry_value("reference.fs").unwrap();
        exported.extend(names(&fs, "zeno.fs."));
        let proc: Table = lua.named_registry_value("reference.proc").unwrap();
        exported.extend(names(&proc, "zeno.proc."));
        let json: Table = lua.named_registry_value("reference.json").unwrap();
        exported.extend(names(&json, "zeno.json."));
        exported.extend(names(&zeno.get("pane").unwrap(), "zeno.pane."));
        for namespace in ["canvas", "forward", "msg", "window", "tab", "workspace"] {
            let name = format!("zeno.{namespace}");
            assert!(exported.remove(&name));
            exported.extend(names(&zeno.get(namespace).unwrap(), &format!("{name}.")));
        }
        exported.extend(names(&zeno.get("store").unwrap(), "store:"));
        exported.extend(names(&lua.globals().get("reference_timer").unwrap(), "timer."));
        exported.extend(names(&lua.globals().get("reference_watch").unwrap(), "watch:"));
        let described = FUNCTIONS.iter().map(|row| row.name.to_owned()).collect();
        assert_eq!(exported, described);
        let methods = names(&lua.named_registry_value("reference.pane_methods").unwrap(), "");
        assert_eq!(methods, PANE_METHODS.iter().map(|row| row.name.to_owned()).collect());
        assert_eq!(testing, TEST_FUNCTIONS.iter().map(|row| row.name.to_owned()).collect());
    }

    #[test]
    fn a_pane_type_and_its_view_match_the_reference() {
        let described: Vec<_> = PANE_TYPE.iter().map(|row| row.name).collect();
        assert_eq!(described, crate::pane_type::TAKES);
        let registered: BTreeSet<_> = include_str!("pane_view.lua")
            .lines()
            .filter_map(|line| line.strip_prefix("function methods:")?.split_once('('))
            .map(|(name, _)| name)
            .collect();
        assert!(!registered.is_empty());
        let methods = VIEW.iter().filter_map(|row| row.name.strip_prefix("view:")).collect();
        assert_eq!(registered, methods);
        let added = |text: &'static str, before: &'static str| -> Vec<&str> {
            let lines = text.lines().filter_map(move |line| line.trim().strip_prefix(before));
            lines.filter_map(|rest| Some(rest.split_once('"')?.0)).collect()
        };
        let made = include_str!("pane_ui.rs");
        let (pieces, others) = (added(made, "add(\""), added(made, "ui.set(\""));
        assert_eq!(
            (&pieces[..], &others[..]),
            (&["line", "input", "list"][..], &["printable"][..])
        );
        let described = UI.iter().filter_map(|row| row.name.strip_prefix("ui."));
        assert_eq!([pieces, others].concat(), described.collect::<Vec<_>>());
    }

    fn table_fields(reference: &str, record: &str) -> BTreeSet<String> {
        reference
            .split_once(&format!("### {record}\n"))
            .unwrap()
            .1
            .split("\n### ")
            .next()
            .unwrap()
            .lines()
            .filter_map(|row| {
                row.strip_prefix("| `")?.split_once('`').map(|(name, _)| name.to_owned())
            })
            .collect()
    }

    #[test]
    fn schema_record_fields_and_lua_additions_match_the_reference() {
        let reference = render();
        let pool = DescriptorPool::decode(zeno_api::DESCRIPTOR_SET).unwrap();
        for name in API_RECORDS {
            let record = pool.get_message_by_name(&format!("zeno.api.{name}")).unwrap();
            let expected = record
                .fields()
                .map(|field| field.name().to_owned())
                .chain(
                    record
                        .oneofs()
                        .filter(|oneof| !oneof.is_synthetic())
                        .map(|oneof| oneof.name().to_owned()),
                )
                .chain(API_RECORDS[..3].contains(name).then(|| "owned".to_owned()))
                .chain((*name == "Pane").then(|| "floating".to_owned()))
                .collect();
            assert_eq!(table_fields(&reference, name), expected, "{name}");
        }
    }

    #[test]
    fn machine_status_fields_match_the_reference() {
        let status = crate::host::MachineStatus {
            daemon: "far-daemon".into(),
            name: "far".into(),
            version: "0.31.0".into(),
            state: "unreachable".into(),
        };
        let status = serde_json::to_value(status).unwrap();
        let actual = status.as_object().unwrap().keys().cloned().collect();
        assert_eq!(table_fields(&render(), "MachineStatus (Lua)"), actual);
    }

    fn changed_at_same_version(
        saved: &str,
        shipped: ApiVersion,
        generated: &str,
        current: ApiVersion,
    ) -> bool {
        shipped == current && saved != generated
    }

    #[test]
    fn the_shipped_reference_changes_only_with_the_lua_minor() {
        let saved = include_str!("../../../corpus/lua-baseline/reference.md");
        if saved == "Unreleased Lua API 0.2\n" {
            assert_eq!(
                PLUGIN_API,
                V02.parse().unwrap(),
                "the first Lua API release must record the reference"
            );
            return;
        }
        let line =
            saved.lines().find(|line| line.starts_with("Lua API ")).expect("reference version");
        let shipped: ApiVersion = line
            .strip_prefix("Lua API ")
            .unwrap()
            .split_once(". Oldest supported version ")
            .unwrap()
            .0
            .parse()
            .unwrap();
        assert!(shipped <= PLUGIN_API, "the Lua API version went backwards");
        let generated = render();
        assert!(
            !changed_at_same_version(saved, shipped, &generated, PLUGIN_API),
            "raise the Lua API minor before changing the shipped reference",
        );
    }

    #[test]
    fn changing_a_shipped_reference_requires_a_new_minor() {
        let since_v01 = V01.parse().unwrap();
        let since_v02 = V02.parse().unwrap();
        assert!(changed_at_same_version("earlier", since_v02, "current", since_v02));
        assert!(!changed_at_same_version("earlier", since_v01, "current", since_v02));
        assert!(!changed_at_same_version("current", since_v02, "current", since_v02));
    }

    #[test]
    fn action_and_command_contexts_document_caller_pane() {
        let reference = render();
        assert!(table_fields(&reference, "Action context (Lua)").contains("caller_pane"));
        assert!(table_fields(&reference, "Command context (Lua)").contains("caller_pane"));
    }
}
