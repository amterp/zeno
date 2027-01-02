# Pane types

Every pane has a **type**: a named definition that picks what the pane holds, and can add fields,
methods, events and keys to it. `terminal` and `canvas` are types that ship with Zeno. A person or a
plugin writes others the same way: a file browser, a review queue, or a terminal with a key of its own.
Agents in other panes can ask such a pane what is selected and tell it what to do.

Three spikes in December 2026 tried the risky parts, and section 2 has what they measured. Sections 3 to
15 are the design. Section 16 says what a person notices after upgrading, 17 how we check it, and 18 the
order to build it in.

## 1. What it has to do

The owner set these between 2026-12-22 and 2026-12-30:

- **Zeno's own panes and a person's use one interface.** A copy of the built-in terminal type, made in
  somebody's own plugin, behaves exactly like the original. We don't expect people to replace the
  terminal. The rule keeps us from building it on something they cannot use.
- A person can write a type with its own fields, methods, events and keys. An agent in another pane can
  read and drive it.
- A file browser and its like are drawn in the terminal's grid, in the terminal's font. HTML and
  JavaScript belong in a web view.
- Lua is the default. A type can be written in any language instead. No third-party code is loaded into
  the app.
- Work on a file happens on the machine that has the file, wherever the pane is.
- Files can be dragged out of a pane to other panes and to Finder, and into it.
- Plugins stop sharing one thread.
- Plugins share facts, such as a badge on a pane, and never depend on another plugin's internals.
- Zeno does not manage a server that a type shows. That is up to the type's author.
- Splits, focus, keyboard routing, agent state and message delivery are never plugins. Zeno works with
  every plugin broken.

**Not in this design:** docking a view at a window's edge, horizontal tabs, and moving the sidebar
onto these primitives. Section 15 says what we do now so that they stay possible.

## 2. What the spikes showed

| Question | Answer |
|---|---|
| Can a plugin draw a pane through today's bridge, core and Swift shell? | Yes, unchanged. A browser and a viewer took 89 and 43 lines of Lua. |
| Does such a pane survive? | Yes: a plugin reload, a killed process, a reopen, a daemon restart and a handoff. Without a change to the handoff, the panes were lost and it still reported success. |
| Can plugins run in parallel without a rewrite? | Yes: one new file of about 1,300 lines and about 475 lines elsewhere. With another plugin stuck, a key took 4.5 s at the median before and 0.12 ms after. |
| What does a Lua state cost? | About 0.23 MB and 0.5 ms to start. |
| How long does a key take in a Lua pane with a state of its own? | 1.0 ms at the median on an idle Mac and 0.5 ms beside a busy plugin, against 0.3 and 0.16 ms in a terminal running `cat`. |
| Where does that time go? | A third is the pane's own Lua and a quarter is reading its rows into Rust. Changing threads costs about 0.02 ms. |
| Is Lua fast enough for large lists? | Not to hold them. Passing 10,000 entries to Lua takes 9 ms, and filtering 100,000 paths takes 172 ms in Lua against 2.4 ms in Rust. |
| Can files be dragged out of a terminal pane? | Yes, to panes on either machine and to Finder. A 1 GiB file arrived in Finder with the same checksum. |
| What does a large copy do to typing? | On a 10 MB/s link, echo went from 2.6 to 300 ms when the copy shared the pane's SSH connection. |

The interface below has changed since the spikes, which drew rows alone. We wrote seven types against
it, five that draw rows, one on a shell and one on a page, in 21 to 91 lines each, and ran them on
[a small model of it](pane-types-model). The model has no threads, terminal or
daemon, so it checks what an author writes and nothing about speed.

## 3. Contents, bases and types

| Term | Meaning |
|---|---|
| **Pane** | A place in a tab, with a header, a callsign and the keyboard. |
| **Content** | What a pane holds: a `shell`, `rows` or `web`. A pane has one, for as long as it is open. |
| **Base** | What draws the content: the grid, through libghostty, or a web view. The content decides it. |
| **Type** | A named definition that picks a content and may add behavior. |
| **Fields** | The data that a type makes public and Zeno saves, such as `selected`. "State" stays the word for whether a pane's agent is working, blocked or idle. |
| **Methods, events, keys** | What another pane can call, what it can wait for, and what a person can press. |

| Content | Base | Where the picture comes from | Built-in types |
|---|---|---|---|
| `shell` | grid | A program running in the pane's shell prints it. Zeno shows the characters without knowing what they mean. | `terminal` |
| `rows` | grid | The type gives Zeno a list, and Zeno draws it. Zeno does the scrolling, filtering and clicking, and knows what is selected. | `files.browser`, `files.viewer` |
| `web` | web view | A Markdown, HTML or image document, or a page at a URL. The type can replace one with another at any time. | `canvas` |

Use `shell` to run a program that exists, and `rows` to build something native to Zeno. `lazygit` and a
file browser can look alike, but Zeno can only say which file is selected in the second.

A plugin cannot add a content or a base, since both are compiled into Zeno. A type that needs two
contents opens two panes.

**A conversation is a private exception.** It is drawn in SwiftUI, so no type can use its content. It has
a type name, and no fields, methods or events. Rebuilding it on `web` can follow once types on `web`
exist, and would test whether they are strong enough.

### 3.1 The daemon owns the content

**A type adds behavior to a content and never owns it.** The content stays when the type's plugin is
reloaded, breaks, is turned off or is missing. For a shell this matters most, since an agent may be in
the middle of a turn in it.

| When | A shell | Rows | A document or a URL | The type's code |
|---|---|---|---|---|
| The type's file changes | Nothing happens to it | Drawn again | Stays | The new code starts with the saved fields. |
| The plugin is turned off or does not load | Nothing happens to it | The last rows stay, with the reason | Stays | None runs. |
| The daemon hands over | Moves live, as today | Drawn again | Moves, as today | It stops, and starts in the new daemon. |
| A handoff is refused before anything stopped | Nothing happens to it | Nothing | Nothing | It goes on. |
| A handoff fails later | Nothing happens to it | Drawn again | Stays | It starts again in the old daemon. |
| The daemon restarts | A new shell, with an agent's session resumed, as today | Drawn again | Loaded again, as today | It starts with the saved fields. |

**A pane remembers its type's name, its source and its content.** The source is the plugin layer and the
package that it came from. If the name later comes from another source, or names another content, the
pane keeps what it holds, and the type's keys and code stay off until the two match again.

**What a pane accepts depends on its content and on live facts, never on its type's name.** Any pane with
a shell can be sent text and shows its agent's state, and its agent can be restarted under today's
conditions. Any pane on the grid can be read. Any pane on `web` can be written to with `zeno canvas
write`. Any pane answers a call to a method that its type declares.

### 3.2 A type without behavior

The built-in terminal, whole:

```lua
return { content = "shell" }
```

**Such a type runs no code and has no Lua state.** The daemon holds `terminal` and `canvas` as data, so a
shell opens when no plugin loads. A test checks that this data equals what the same declaration in a
plugin gives, and section 17 checks that the two behave alike.

A new tab or split opens `terminal`. A setting that names another type for them is left out. It is easy
to add, and nothing in the design depends on it.

## 4. A type in Lua

A type is one file in a plugin's `panes/` directory. `files/panes/viewer.lua` is the type
`files.viewer`, named as a plugin's actions are. The person's own types go in `panes/` beside their
`init.lua` and are named `user.<file>`. A type's file name follows the rule for plugin names.

This is the file viewer, whole:

```lua
local ui = require("zeno.ui")

local function open_file(view) view.scratch.lines = zeno.fs.open_lines(view.fields.file) end

return {
  content = "rows",

  title = function(view) return view.fields.file.path:match("[^/]+$") end,

  args = { file = "file" },

  fields = {
    file = { type = "file" },
    top  = { type = "int", default = 1 },
  },

  open = function(view, args)
    view.fields.file = view.fields.file or args.file
    open_file(view)
  end,

  changed = { file = open_file },

  draw = function(view)
    return {
      ui.list {
        id = "text", source = view.scratch.lines, top = "top", wrap = true,
        row = function(line) return { left = { { ("%4d "):format(line.number), dim = true } }, { line.text } } end,
      },
    }
  end,

  methods = {
    show = {
      args = { file = "file", line = { type = "int", optional = true } },
      run = function(view, args) view.fields.file, view.fields.top = args.file, args.line or 1 end,
    },
  },
}
```

Two more on rows are worth reading. The [git diff](pane-types-model/panes/diff.lua) has two lists, runs
`git` in the background and stages a file on `s`. The [review queue](pane-types-model/panes/queue.lua)
refreshes every minute, has a box to type a comment in, and lets an agent comment through a method.
Sections 6 and 7 have a type on a shell and one on a page.

**`args` declares what the pane is made with**, by the rules of a method's arguments. They are checked
before the pane exists, so `zeno pane new --type review.queue rpeo=.` is refused with the list of
arguments. On the command line a `file` is a path from the caller's directory, or `devenv:/path` as in
`zeno cp`. The command asks the daemon what the type declares, turns such a word into the file it names,
and sends that.

**`title` says what to call the pane**, whatever it holds. It is a function of the view that changes
nothing, and Zeno runs it after each handler. The title is one line, drawn beside the pane's callsign. A
name that a person gave the pane is drawn in its place, and a pane with an agent keeps the agent's own
title and directory. The pane keeps the last title while the type's code does not run, through a handoff
and a restart of the daemon. The CLI, the API and Lua give it as `type_title`, apart from `title`, which
is what the program in the pane calls itself.

### 4.1 Fields

**`view.fields` is public and saved. `view.scratch` is neither.** The daemon answers other panes from
its own copy of the fields, saves it with the pane, and hands it to `open` after a restart, a reload or
a reopen. An author has one path to test for all of them. `scratch` holds anything that can be made
again.

- A field has a `type`: those of an action's arguments (`string`, `int`, `number`, `bool`,
  `duration`, `time`, `pane` and `enum`), and `file` and `list`.
- A field with no `default` that is not `optional` must have a value once `open` ends.
- A value read from `view.fields` cannot be changed in place. `view.fields.root.path = x` and
  `table.insert(view.fields.marks, x)` raise, and the author assigns the whole field instead.
- **When a type's fields change**, after an edit or an update, a saved value that no longer fits goes
  back to its default, and one with no field is dropped. The log names both.

`open` gets the arguments the pane was made with every time, so it prefers the fields, as above.

### 4.2 Handlers

A handler is any function of the type's that Zeno calls to do something: `open`, `resized`, `drop`, a key's
function, an input's `submit` and `cancel`, a listener, a timer's function, and `on_exit` and
`on_lines`. Each stretch of a load, a task or a method between two waits is one too (4.3). A state runs
one handler at a time.

After each handler, and each time Zeno itself moves a list or edits an input:

1. **`changed` runs for each field that has a new value**, in the order of the fields' names.
2. **`draw` runs and returns the pieces.** It may not change the fields.
3. **The lists settle.** Each moves to the item its field names, or sets the field if that item is gone
   (section 5).
4. If a list or a `changed` function set a field, this starts again at step 1. After eight rounds it
   fails, and the message names the fields that keep changing.
5. `row` runs for the items on screen.

This is how a browser drives its viewer, and how a list of groups can fill a list of pull requests that
fills a third. Moving the cursor runs `draw` once. `changed` does not run for what `open` set, since
`open` sets up everything itself. It does run for what a list sets after `open`, such as its first
selected item. A source that loads or changes starts at step 2. A type on a shell or
on `web` has only step 1, and no `draw`.

**A type on rows whose `draw` or `row` keeps failing stops**, since its pane has nothing else to show. The
two count as one. The pane keeps its last rows until the code starts again.

**All of this is kept or undone together.** If any of it raises, the fields, the focus, the entries of
`scratch` and the contents of lists go back to what they were, and none of its events, calls, documents
or new panes are sent. A table inside `scratch` that it changed in place and a process it started are not
undone.

**A type whose `open` fails stops at once**, and its pane says why until the code starts again. Its fields
may be half set, and any other handler would save them so. A `changed` that fails counts against itself and
not against the handler that set the field.

**`resized(view)` runs once `view.size` has a new value**, such as to load what a wider pane has room for.
While a divider is dragged, a size that still waits is replaced by the next, so a type hears the last one and
perhaps a few before it. It does not run for the size at `open`. A pane of rows is laid out again first
(section 5.2), and what `resized` changes is drawn after it.

### 4.3 Work that waits

**Only a load, a task or a method may wait.** Starting a load or a task returns at once, so a key that
needs `git` never holds the next key:

```lua
view:load("lines", function()
  local ran = zeno.exec({ "git", "diff", "--", path }, { cwd = view.fields.repo })
  view.scratch.lines:set(split(ran.stdout))
end)
```

| Call | When one of that name is running | Use it to |
|---|---|---|
| `view:load(name, fn)` | It is dropped, and what it was running is ended. | Fetch what the pane shows. Holding `j` in a file list loads only the last file's diff. |
| `view:task(name, fn)` | This one waits its turn. | Do what the person asked for. Staging two files quickly stages both. |

`view:cancel(name)` drops either. For both, and for a method:

- **Its changes are kept, and the pane is drawn, each time it waits and when it ends.** A failure
  undoes only what changed since the last wait, so it cannot undo what the person typed meanwhile.
- **Other handlers run while it waits.** It must read `view.fields` again afterwards.

**`view:fail(message)` ends a handler that could not do its work**, such as when `gh` is not logged in.
It undoes what a raised error undoes and does not count as a fault in the type. The message shows until
the next key, at the bottom of a pane that holds rows and in the header of a shell or a page. At the bottom
it wraps, up to five rows and half the pane. When the type has stopped and its error is longer than that, the
last of those rows names the command that prints all of it, `zeno plugin logs <plugin>`.

These calls wait: `zeno.exec` without `on_exit`, `zeno.fs.read`, `write` and `stat`, a verb with
`await = true`, `ui.pick`, `ui.input`, `ui.confirm`, and any other call that asks the app or another
machine. In any other handler they raise, and the message says to start a load or a task. One that a key
or a click started may ask the person. A pane can have 8 of them waiting, as a plugin can today.

`zeno.fs.read` and the other two wait even for a file on this machine. If they waited only for another
machine's, a type would work until somebody opened it there. A pane makes one file call at a time, and the
rest queue. In a plugin's `init.lua` they work as they do today.

**A canceled read keeps its turn until the disk has answered.** Zeno cannot end a thread that waits for a
disk, so a load that replaces another waits for its turn, and of several only the newest does. Once a file
call has taken 5 s and a handler waits for it or for its turn, the pane says which file that is, where a
notice would be.

### 4.4 What else a type can call

| On `view` | |
|---|---|
| `view:emit(name, value)` | Sends one of the type's events. |
| `view:open_pane{ type, args, split }` | Opens a pane beside this one, such as one of type `".viewer"`. The id is made here, so it is returned at once. `zeno.pane(id)` says `opening` until the pane is there, and is nil if it could not be made. |
| `view:act("files.down")` | Runs a list's command, as a key would. |
| `view:close()` | Closes the pane. |
| `view.focus` | The id of the list or input that has the keys. It can be set, and is saved. When that piece is no longer drawn, the first list gets the keys. |
| `view.pane`, `view.size`, `view.caller` | This pane's id, its columns and rows, and the id of the pane that called the method. A new size runs `resized` (4.2). |

Setting any other field on `view` is an error. In the spike the type's own functions shared a table
with these, so `self:open("viewer")` called the type's own `open` and reset the pane with no error.

**A plugin names a type of its own with a dot in front**: `type = ".viewer"` in the plugin `files` is
`files.viewer`. A file then works unchanged in a plugin of another name and in a person's `panes/`. This
holds in Lua only, where Zeno knows whose code asks. A saved pane, the command line and the API have the
whole name.

**A pane that drives another keeps its id in a field of type `pane`.** An id survives a restart and a
reopen, so the browser still drives its viewer afterwards. `zeno.pane(id)` is nil once it has closed. It
also gives the facts that Zeno knows about any pane, such as a shell's directory and its agent.

**`zeno.pane.call_latest(pane, method, args)` is for one pane that follows another.** It has no answer
and is kept only in memory. A newer call replaces one that is still waiting, and one to a pane that is
opening waits for it. `pane call` is a recorded verb, and a plugin gets 20 verbs a second, so holding
`j` in the browser would run out and leave the viewer on the wrong file.

**The file runs in the pane's own Lua state, where `init.lua` does not run.** The spike ran `init.lua`
again for each pane, which would have registered its listeners and timers twice. A type shares code
with its plugin through `require`. It may call `zeno.on` in `open`, and `zeno.after`, `zeno.every`,
`zeno.exec` and `zeno.spawn` in any handler, and all of them end with the pane. `zeno.action`,
`zeno.command`, `zeno.link_rule`, `zeno.group_defaults`, `zeno.schedule`, `zeno.watch` and
`zeno.ui.overlay` belong to `init.lua` and raise, as does a post's `track_reply`, whose answer may come
once the pane has closed. A pane's `zeno.emit` reaches `init.lua` and the plugin's other panes.

## 5. Rows

**A type gives Zeno rows, and Zeno draws them.** A row is a list of spans. A span has text, a style,
and optionally a `link` and a `file`. Zeno therefore knows what is under the pointer. A style names a
theme color or gives a hex value.

Pieces stack from top to bottom, and an entry that is `nil` or `false` is skipped. In a row such an
entry is an empty part instead, so that those after it keep their columns. Nothing goes side by
side inside a pane, since splits do that.

| Piece | What it does |
|---|---|
| `ui.line` | One row, with an optional part at the left and at the right. With `cut = "start"`, for a path, a row too long for the pane loses its beginning and shows `…` there. |
| `ui.input` | One line of text with a cursor, bound to a `string` field. Return calls its `submit(view, text)` and Esc its `cancel(view)`. A line break in a paste becomes a space. |
| `ui.list` | Rows from a list kept in Rust. It scrolls, filters, and handles the wheel and clicks. |

There is no piece for raw cells. The spike never wanted one, and it can be added.

### 5.1 Lists

**Lists stay in Rust, and Lua sees only the rows on screen.** Each source returns at once and loads in
the background, and the list shows "Loading" until then:

| Source | Its items | An item's key |
|---|---|---|
| `zeno.fs.open_list(file)` | A directory's entries, sorted, and kept up to date. | the `file` |
| `zeno.fs.open_lines(file, { follow = true })` | A file's lines, read as they are needed. `follow` adds lines as the file grows. | the line's number |
| `zeno.list{ key, text, max_items }` | What the type gives it, with `:set(items)` and `:append(items)`. Past `max_items` the oldest go. | the field that `key` names, or a number in order of arrival |

`zeno.spawn(argv, { into = list })` puts a program's output lines straight into a `zeno.list`, each as
`{ text = line }`. Going through Lua, `on_lines` drops lines when there are many. With `into` the program
waits instead. The list may have no `key`, since a program may print a line twice, and a program whose
list is full is stopped, which `max_items` avoids. Search in files and highlighting get sources of the
same shape when a plugin needs them.

**A list is bound to fields by name.** Zeno sets the field when the list moves, and moves the list when a
handler sets the field.

| Option | The field |
|---|---|
| `selected` | The key of the selected item, or nil when there is none. Without this option the list scrolls and selects nothing. |
| `filter` | The text that `/` edits. Rust searches the item's name or `text`. The list's last row shows the filter while it is edited or hides items, unless an input is bound to the same field. |
| `top` | The key of the first item on screen. |
| `follow` | A `bool`. While it is true the list stays at its end. Moving up makes it false, and going to the bottom makes it true. |

- **While its source loads, a list leaves `selected` alone**, so a restart keeps the selection.
- **A key that runs a function waits for a list that is moving.** A move to an item near the screen is done
  at once. For one further away, or after the filter changed, the source has to answer first, and until
  then `selected` names the item that the person has left. So the function runs once the answer is there,
  and the keys after it wait in turn. Down and then Return never act on two rows.
- **A move made while the source loads waits for it too**, and starts from the item that is selected once it
  has loaded. So Return into a slow directory, Down and Return open the second item. A function's key with no
  move before it runs at once, so the person can leave a directory that loads slowly. If the load fails, the
  machine is away, or the type sets `selected`, the move is dropped and the keys behind it go on.
- **A load that does not end holds nobody up.** Once a key has waited for 2 s, the next key drops the move and
  the keys that waited for it, and runs at once. So does the next one once 500 keys wait, whatever the time.
- **A key that waits keeps its meaning.** When something else, such as a timer, gives the keys to another
  piece meanwhile, that key still does what it was pressed for. What was pressed or typed after it is dropped,
  and files that were dropped on the pane stay. What is typed after a key that itself moves the focus goes
  where that key takes it.
- **`zeno pane send` says so of a key that was dropped.**
- **If the item is not there once it has loaded**, because it was deleted or the filter hides it, the
  list selects the item that took its place, and sets the field.
- `height` is a number of rows. Lists without one share what is left.
- **`wrap = true` wraps long rows**, which a list with `columns` cannot do. What a row has in `left`, such as
  a line's number, stays at the left, and its text goes on under its text. Only the finished rows say how
  many items fit, so a list that wraps finds its end, how far a page goes, and which item the wheel leaves
  selected once it has them. It then sets `top` or `selected`, and `changed` runs for that as for any move.
- **What a list says for itself wraps too**: that it is empty, that it loads, or why it failed. Below items that
  it still has, that takes at most half of its rows.
- **`columns` lines up the rows**, one span to a column:
  `{ { width = 6 }, { min = 20 }, { width = 12, drop = 1 } }`. A column has a `width` in cells or shares
  what is left. When one that shares would get less than its `min`, the columns with `drop` go, 1 first.
  `align = "right"` puts the text at the column's right edge. Text too long for its column loses its
  end, or with `cut = "start"`, for paths, its beginning, and shows `…` there.
- **A source belongs to one list of the pane.** Two that show the same one are refused, since a source has
  one filter and keeps the items around one place.
- **No two items of a list have one key.** `:set` and `:append` refuse them, since a field could not say
  which of the two is selected.
- `source:get(key)` returns an item, so a type needs no copy of its own. It never waits. On a list of
  files it looks among the items that the pane holds now, and gives nil for one that is not there.
- `source:items(from, count)` returns some of the items the filter leaves. On a list of files it may have
  to ask another machine, so it waits, and is allowed where other calls that wait are (4.3).

### 5.2 How it reaches the screen

`crates/zeno-rows` keeps a pane's lists and inputs and puts its rows together. It is a value that the
type's code owns, so a handler that fails is undone by putting back a copy. The daemon turns those rows into
terminal output, and the app receives the same bytes as from any terminal.

- It sends only the rows that differ from those on screen, inside synchronized-output marks, so a
  frame appears at once.
- It uses the alternate screen, so frames stay out of scrollback.
- It drops control characters from text, so a hostile file name stays on its row.
- It takes character widths from libghostty, so that the two cannot disagree.
- It colors a highlighted row by erasing with a background color. Padding with spaces put 40 spaces
  into every copied line.
- The highlight is the theme's background with 16% of its text color mixed in, and the text keeps its
  own colors. Black on the theme's white would leave some colored text unreadable in every theme
  that Zeno ships.
- On a resize it lays the last pieces out at the new size at once, and then the type draws again.
- It puts the terminal's cursor in the input that has the keys, which is where macOS places an input
  method's window.

⌘F searches the rows on screen, as it does today, and a list's items that are not on screen. In a
pane with a list it searches the list that has the keys, or else the first one, among the items that
the list's filter leaves. The find bar counts the items that hold the text, which can be more than
once in one of them. Return, ⌘G and the down button move the list to the next match, and the up
button to the one before, round the ends. The keys stay with the find bar, and a list that follows its
end stops doing so unless the match is there. The matches on screen are marked in any piece.

This changes `lua-ui-and-cli-surfaces`, which gives plugins no layout language. That ruling kept
plugins from building native widgets and from running Lua on the app's main thread. Rows in a grid do
neither.

## 6. A type on a shell

This adds a bookmark key and a method to an otherwise ordinary terminal:

```lua
return {
  content = "shell",

  fields = { bookmarks = { type = "list", of = "file", default = {} } },

  events = { bookmarked = { file = "file" } },

  keys = {
    ["cmd+j"] = function(view)
      local here = zeno.fs.file(zeno.pane(view.pane).directory)
      local all = { here }
      for _, file in ipairs(view.fields.bookmarks) do all[#all + 1] = file end
      view.fields.bookmarks = all
      view:emit("bookmarked", { file = here })
    end,
  },

  methods = {
    bookmarks = { run = function(view) return view.fields.bookmarks end },
  },
}
```

- **The program's output never passes through the type.** It goes from the PTY to libghostty as it does
  today, and Zeno never writes rows into a shell's pane.
- **The pane is always Zeno's shell**, with its login environment, integration and SSH handling. `run`
  gives it a first command, such as `run = "lazygit"`. When that ends, the shell is back.
- **`run` may be a function of the arguments** that returns the line. It runs before the shell starts and
  may not wait. If it fails, no pane is made.
- **`run` is for opening a pane.** `zeno pane new --run` with a type replaces it. A daemon restart brings
  back an agent's session or a plain shell, as today, and does not run it again.
- **Everything Zeno does for a terminal comes with the content**: agent detection and state, wakes,
  compaction, session resume, scrollback and restart.
- A type cannot change what the shell receives, other than by sending it text as another pane would.

## 7. A type on a page

This starts a dev server and shows its page:

```lua
local function show(view, url)
  if url == view.scratch.url then return end
  view.scratch.url = url
  zeno.canvas.write(view.pane, { kind = "url", url = url, daemon = view.fields.directory.daemon })
end

return {
  content = "web",

  title = function(view) return "preview " .. view.fields.directory.path:match("[^/]+$") end,

  args = { directory = "file" },

  fields = { directory = { type = "file" } },

  open = function(view, args)
    view.fields.directory = view.fields.directory or args.directory
    if not zeno.pane(view.pane).canvas then
      zeno.canvas.write(view.pane, { kind = "markdown", body = "Starting the server" })
    end
    zeno.spawn({ "npm", "run", "dev" }, {
      cwd = view.fields.directory,
      on_lines = function(batch)
        for _, line in ipairs(batch.lines) do
          local url = line:match("http://localhost:%d+%S*")
          if url then show(view, url) end
        end
      end,
    })
  end,
}
```

- **A type writes its page with the canvas calls that plugins have today.** The document store, the
  revisions, the navigation strip, `localhost` forwarding from an SSH machine and screenshots come with the
  content. The pane is empty until the first write, and a write that is refused leaves what was there.
- **It has no `draw`, `run` or `resized`**, and `view.size` is nil: a page has no rows, no shell and no columns.
- **Zeno knows nothing about the server.** A handoff ends what `zeno.spawn` started, and `open` starts it
  again. A server that must outlast an upgrade belongs in an ordinary terminal pane.
- **`canvas_policy` applies to every load.** Starting a server gives its page no exemption.
- **A page cannot call its type's methods in this design.** An agent can write the HTML in a pane, and a
  server's page can come from anywhere, so either could then run the type's code. `window.zeno` stays as it
  is. Letting a page that ships inside the plugin call them needs a design of its own.
- **Keys the page wants go to the page**, once Zeno's keymap and the type's keys have been tried.

## 8. Using a pane from another pane

| CLI | Lua | What it does |
|---|---|---|
| `zeno pane describe <pane>` | `zeno.pane.describe(pane)` | Lists its type, content, fields, methods, events and keys. |
| `zeno pane get <pane> [field]` | `zeno.pane.get(pane, field)` | Reads the fields, or one of them, with the pane's `revision`. |
| `zeno pane next-event <pane> [name]` | `zeno.on("pane.type_event", ...)` | Waits for an event of its type, or for a field to change. |
| `zeno pane items <pane> [list]` | `zeno.pane.items(pane, list, { from, limit })` | Reads the items a list holds after its filter, 100 unless asked for more. |
| `zeno pane call <pane> <method> name=value` | `zeno.pane.call(pane, method, args, { ... })` | Runs a method and prints its result. |

The API for programs gets the same five requests, so the three interfaces stay equal.

They work on a pane of any type. An ordinary terminal has no fields or methods, and `describe` says so.
What Zeno itself knows about a pane, such as its directory and its agent's state, stays in `zeno window
--json` and `zeno.pane(id)`. `pane send`, `pane compact` and the rest act on any pane with a shell, as
they do now.

**Nothing is missed between two commands.** Every change to the fields and every event gives the pane a
new `revision`, an opaque word like the one a holding has (`contracts.md` 3.5). `get` and `call` return
it, and `next-event --after <revision>` answers at once if something has happened since. The daemon keeps
each field's last change and the pane's last 256 events. When the revision is older than that, or from
before the daemon restarted, the answer says that events may have been missed, and the caller reads the
fields again.

**`pane call` is a verb like the others** (`shared-verbs`). It takes an `operation`, so asking again
returns the first answer and does not run the method twice.

- It goes to the machine that holds the pane. One too old for it answers `peer_too_old`.
- Its arguments are checked first. A wrong one is refused as `invalid`, with the method's own list. Text that
  reads as the argument's type is taken and turned into it, since the command line sends text: for an `int`,
  `"9"` is 9 and `"nine"` is refused.
- It ends `done` with the method's result. A method that calls `view:fail` ends `refused`, with
  `failed` and its message: the author is saying that nothing happened. Section 11.1 has the
  exception. One that raises ends the same way if it has not waited yet. After it has waited, or when
  a reload or a handoff stops it, the call ends `unknown`, because part of it may have happened.
- The CLI stops waiting after 30 s, as it does for an action.
- A call carries the panes it came through. One that would enter the same pane twice is refused as
  `call_loop`, so two panes cannot call each other forever.

**`pane wait --until idle` is refused on a pane without a shell**, and the message names `next-event`.
**`pane read` returns what is drawn** on the grid, cut to the pane's width. For rows its help points to
`pane items`.

## 9. Keys

**Zeno's keymap goes first, then the type's keys, then the content.** A person's own bindings then work
in every pane. A type may bind ⌘ chords. If Zeno or the person later binds the same chord, it stops
reaching the type. `zeno plugin check` warns when the default keymap hides one of a type's keys, and
`pane describe` marks each key that this person's keymap hides.

### 9.1 In a pane that holds rows

**Every list answers to the same keys, with nothing written:** arrows, `j`, `k`, `g`, `G`, ⌃D, ⌃U, page
up and down, and `/` to filter. Return leaves the filter as it is and gives the keys back to the list,
and Esc clears it. Tab moves between lists and inputs. A type's own binding for a key replaces that. In
`keys`, a value is a function, a command such as `"down"` for the list that has the keys, or one such as
`"files.down"` for a list by name. The commands are `down`, `up`, `top`, `bottom`, `page_down`,
`page_up`, `half_page_down` and `half_page_up`, and ⌃D and ⌃U are the last two. The wheel scrolls the
list under the pointer, which keeps its selection while that is on screen. A click gives a list the keys
and selects the item, and in an input it moves the cursor.

**An input that has the keys takes text, the editing keys, Return and Esc.** A letter bound in `keys`
then types itself. Every other key, Tab and ⌃ chords among them, goes to `keys` as usual. The editing
keys are those of a Mac's text fields: the arrows, Home and End, and Delete, with ⌥ for a word and ⌘ for
the whole line. The ⌃ chords that a shell's line has, such as ⌃A, ⌃E, ⌃W and ⌃U, work where `keys` binds
nothing to them.

Text from an input method arrives as text once it is composed. While no input or filter has the keys,
the app sends each key without showing it to the input method, so that `j` moves in a list whatever
language a person writes. The pane's record says which it is, in `takes_text`.

**`pane send` types its text as one paste, and presses its keys after that.** Where no input or filter has
the keys, it is refused and nothing of it is done, its keys and Return included. The refusal names
`--key`. When a part of it has to be undone, because the fields get too large or `draw` fails, what comes
after that part is not done, and the sender is told. Return would otherwise act on the row that Down was
to leave. All this is decided once the send reaches the front of the pane's queue. When the type takes longer
than two seconds to come to it, the answer says that the send is still queued.

**The pane's record lists the chords a type binds on its rows, in `type_keys_in_rows`.** The app sends
every key whether or not it is listed. It reads the list for the keypad's Enter, which stands for Return
only where nothing is bound to `NumpadEnter` itself: a Return in Zeno's own menus must not take a key that
the type binds. A record without the list, as an older daemon sends, leaves the keypad's Enter as Return.

### 9.2 In a pane that holds a shell or a page

- **The app compares a key with the type's declared keys in Rust**, before the key is encoded for the
  shell. The daemon gives it the list when the type loads. A key that is not declared goes on as it does
  now, and no Lua runs.
- **A declared key belongs to the type from its press to its release.** It never reaches the content, even
  when the type's code fails. Its function goes into the type's queue, and later keys do not wait for it.
- **A type's keys apply whatever the shell is running.** Zeno cannot know in time that `lazygit` has quit
  or opened an editor, least of all over SSH. A type that wraps a program should bind chords, since a
  letter would be taken from the shell afterwards.
- Text sent by `pane send`, a paste, composed text, a wake and an agent's restart never pass through the
  type's keys. On a page that holds for what is typed into the address field. What the page itself is
  composing does pass through them, because WebKit says only afterwards that it was composing.
- In `keys`, a value is a function.

## 10. Where the code runs

This replaces `lua-state-per-plugin`, which runs every plugin on one thread.

**Each plugin has one Lua state for its `init.lua`, and each open pane whose type has code has one of its
own.** Each state has a queue and runs one handler at a time. A pool of threads runs the states.

- **A slow or broken pane affects itself alone.** The memory limit, the instruction budget and the
  circuit breaker each belong to one state. With one state for each type, a browser that leaked would
  stop every browser.
- **Input goes first.** For rows, keys, text, paste, clicks, the wheel, drops and `pane send` share one
  queue for each pane, so a paste and the Return after it stay in order. For a shell or a page, only
  declared keys and drops that the type takes enter it. A state takes input before anything else it has
  queued, and a free thread takes input before other work.
- **A queue holds 1,000 inputs.** Past that, new input is dropped until the code has done half of them, and
  the bottom row says so, as a terminal does when its program stops reading. A pane with no rows says it in
  its header, and what is typed for its shell or page still gets there. It takes input again with half
  left because 500 keys may wait for a list, and the next key is what ends that wait. Dropping the oldest
  instead would turn Down, Down, Return into Return on the wrong row. A `pane send` goes in whole or is
  refused.
- **The pool has half as many threads as the machine has cores**, at least 2 and at most 4, and one
  more that takes only input. `[plugins] threads` sets the first number. With 50 states, 2, 4 and 8
  threads gave the same median.

**A pane runs two programs with `zeno.exec` at a time, and more wait their turn.** The daemon runs 8 for all
plugins. If it refused the ninth, one pane with 8 stuck `git`s would stop every plugin's commands. So an
`exec` past any limit waits, and 2 of the 8 are kept for plugins that have none running. A plugin with 256
waiting is refused the next, with `exec_limit`.

**A call that waits gives up its place in the pool.** Another thread takes that place, so a plugin
stuck on a dead network disk costs the others nothing. The spike paused the Lua code itself instead, which
took up to twice as long with 50 states waiting. Only file calls hold a thread while they wait,
and a state makes one at a time. A state that ends may leave its thread behind, waiting for a disk. Once 16
file calls and copies of a plugin were canceled and still wait, it is refused the next, with `file_limit`.

**A handoff does not wait for a stuck state.** A listener stuck on a dead disk would otherwise keep the
daemon from handing over, and so from being upgraded, until the disk came back. After 5 s the daemon
leaves that state behind and sends its store and its panes' saved fields, which are both kept outside
Lua.

**Today's plugins see no new pauses.** Only an action or a command that awaits lets its plugin's other
handlers run, as `contracts.md` 5.4 and 5.9 say now. While a listener reads a file, nothing else in
that plugin runs. The spike let other handlers in, and that would have broken `watch`, which reads
files while it goes through a table that `zeno watch add` changes. Loads, tasks and methods are new, so
no code depends on their order.

**What does change for them:**

- Two plugins that hear the same event may act in either order. Within one plugin the order stays.
- An event sent with `zeno.emit` is queued like any other.
- Settings that turn a plugin off apply before its next handler starts. In the spike they waited
  behind a queued answer, and the plugin still heard it.
- `zeno.panes()` and the other reads of the workspace come from one copy, made again only after a
  change. Before, each handler took the session lock and copied everything.

**A plugin's store is one object in Rust, used by all its states.** `zeno.store:update(key, fn)` is
new. It reads, runs `fn` and writes with nobody in between, and `fn` may not call Zeno. Without it, two
panes that each add to one list would lose an entry. A plugin and its panes otherwise talk through
`zeno.emit`.

**A reload gives each open pane a new state and runs `open` with its saved fields.** What its old state
was running is ended. A pane whose new code fails shows the error, and the others go on. The next save
tries again. This is what `lua-plugins.md` 5.3 does for plugins: old code never runs under a new file.

**Terminals never wait on a plugin.** The input thread hands a key to the pane's writer without taking
a lock that Lua code can hold, and the reader sends output to the bridge before the daemon parses it.
This is true today and section 17 tests it.

## 11. Files and machines

**A file is a value that names its machine.** Fields, arguments and events all carry files this way.

| Part | Meaning |
|---|---|
| `daemon` | The machine's identity, with its name beside it for showing |
| `path` | An absolute, normalized path |
| `kind`, `size_bytes` | Present when known, as for an entry of a list |

- **Two files are the same when `daemon` and `path` are.** A file that grows stays selected.
- A devenv that was rebuilt has a new identity. When a saved file names one that is gone, and one attached
  machine has its name, the pane uses that machine.
- `zeno.fs.file(path)` makes one for the pane's machine, and `zeno.fs.parent(file)` gives the directory
  above. Neither reads the disk.

**Work happens where the file is.** A pane on the Mac can show and change a repository on an SSH machine:

| Call | Where it runs |
|---|---|
| `zeno.fs.open_list`, `open_lines`, `read`, `write`, `stat` and `copy`, given a file | the file's machine |
| `zeno.exec` and `zeno.spawn` with a file as `cwd` | the file's machine, in that directory |
| Either with a path as `cwd`, or none | the pane's machine |
| `zeno.canvas.write` of a URL with a `daemon` | its `localhost` is that machine's |

A type therefore says `cwd = view.fields.repo` and is right on every machine. Taking the path out of the
file and passing that alone is how `git` could run in a directory of the same name on the wrong machine.
`zeno plugin check` warns about a `cwd` built from a file's `path`. A program still gets its other
arguments as plain text, so a path among them has to be one on the machine it runs on.

In a plugin's `init.lua`, the file calls refuse a file on another machine. They do not wait there, so a
listener would hold up its plugin on the network. `zeno.exec` and `zeno.spawn` take one, as they do in a pane.

### 11.1 How a call says it failed

**A failed `exec` or file call returns `ok = false` and an `error` fit to show, and a `reason` when it was
Zeno that could not do it.** A program that ran and exits with an error has an `error` and no `reason`, since
plugins read `reason` as "it did not start". One that ran out of time has `timed_out`.

| `reason` | What happened |
|---|---|
| `unreachable` | It was never sent. |
| `unknown` | It was sent and the link went. It may have run. |
| `timeout` | A file call took too long. Part of it may be done. |
| `peer_too_old` | The Zeno on that machine is from before files and programs could be shared. Nothing was sent. |
| `far_limit` | That machine does as much for this one as it will at a time. Nothing was done. |
| `file_limit` | 16 file calls and copies of this plugin were canceled and still wait for a disk. Nothing was done. |
| `cancelled` | The pane, the load or the person stopped it. A write or a program that had begun may have done part. |
| `not_found`, `permission_denied`, `not_regular`, `invalid_path`, `home_unavailable` | The path cannot be used, for the reason that the word gives. |
| `too_large` | The file, the list, or a program's arguments and environment are past a limit. |
| `not_supported` | It cannot be done from where it was asked, as with another machine's file in `init.lua`. |
| `io_error` | Anything else. `error` has the system's words. |

A daemon that gets a reason it does not know, from a newer one, hands on `io_error` with the same `error`.

**Zeno never repeats a command or a write by itself.** Reads are safe to repeat, and it does so.

**A method in which an `exec` or a write ended `unknown` or ran out of time ends its call `unknown`**, even when
it then calls `view:fail`. An agent that is told `refused` would ask again and post a comment twice.
`view:fail(message, { nothing_happened = true })` says otherwise.

### 11.2 How it travels

- **File and command traffic has an SSH connection of its own**, the one that copies use (section 13). A
  single 256 KiB answer takes 128 ms on a 2 MB/s link, and on the shared connection every key would wait
  behind it.
- **If a second connection cannot be made**, such as to a machine that asks for a key touch at each login,
  this traffic uses the shared one, in pages of 32 KiB with one in flight for each machine.
- **Each program, list and read is a stream** with messages to open, send data, give credit and close, and
  a limit in both directions.
- **A list's source stays on the file's machine**, with its line index and its filter. Only the rows on
  screen travel, so `/` and `G` on a large log do not fetch the log.
- **A list on another machine does not follow changes.** It loads again when the pane gets the keyboard, and
  the type can open it anew.
- **The far daemon holds the work to its own limits**, with one bound on how much runs for each machine
  that asks.
- An SSH machine gains no new power over the Mac. Zeno already trusts an attached machine fully: a pane
  there can type into a shell on the Mac today (`docs/cli/limits.md`).
- A daemon without this answers `peer_too_old`. Two SSH machines are not linked to each other, so a pane on
  one that asks for a file on the other gets `unreachable`.

### 11.3 When a machine goes away

- **A list keeps its rows and says "devenv is not connected".** It loads again when the machine is back. The
  pane's fields, selection included, stay as they were.
- **A program started there belongs to one run of the pane's code.** When the link returns, the asking
  daemon names what it still wants, and the far one ends the rest. After a handoff of the pane's daemon,
  a new program starts there once those of the old daemon are gone, so an old server does not hold the port
  of the new one. A program that nobody claims for 60 s ends too.
- **When the far daemon hands over or restarts, `on_exit` is called with that reason**, so the type
  can start its program again.
- **No code hears of a loss that its own daemon's handoff caused.** The daemon holds every answer back from
  the moment it closes its links. If the handoff succeeds, that code ends with the daemon. If it fails, the
  daemon asks again for what was cut off and then gives the answers. A write or a `zeno.exec` that had begun
  and was not done within a second is `unknown`, since it may have happened.

**A pane opens on the machine its files are on**, unless the caller names one. That is still the better
place: it needs no link to work, and it goes on while the Mac sleeps. Zeno sends plugins to every machine
it attaches, so a Lua type is there already. A type can say `run_on = "workstation"`, as an action can,
to open on the Mac unless the caller names another machine. That suits one that needs a program installed
only there. A pane whose files are on several machines, or that takes none, opens where a shell would.

## 12. A type in any language

`panes/browser.toml` in place of `browser.lua` names a command that powers the type. It also
declares the contract's version and the type's content, arguments, fields, methods, events and keys, so
`pane describe` and `zeno plugin check` work while the process is stopped or missing.

```toml
contract = "0.1"
content = "rows"
command = ["files-go"]
args.root = { type = "file", optional = true }
fields.root = { type = "file" }
fields.selected = { type = "file", optional = true }
keys = { enter = "enter", h = "go_up" }
```

The daemon starts one process for each open pane, on the pane's machine, in the environment
`zeno.spawn` gives. `ZENO_PANE` and `ZENO_DAEMON_SOCKET` are set too, so a `zeno` command that it runs acts
on its own pane and daemon. The process has no terminal. It reads messages on stdin and writes them on
stdout, one JSON object to a line. What it writes to stderr goes to the plugin's log. It is the type's
code, as Lua is in other types. It is not what a shell runs.

**A type's code is Lua or a process, never both.** Two of them could set one field or answer one call
differently.

**For rows, a process sends the pieces of section 5, and Zeno does the rest.** It gives a list's items
with their rows already made, and Zeno scrolls, filters, wraps and selects. The spike had processes send
screen rows, so each had to write its own scrolling, and rows made for the old size could arrive after
a resize. For a shell it has keys, fields, methods and a title alone. A program for a page comes after
those: `content = "web"` is refused until then.

**A list's items may stay in the program.** A list says `asks`, Zeno asks for the items that it needs as
the person moves, and the program answers with a page. A directory on another machine is read the same way,
since the program passes each such `ask` on to the list that it had Zeno open.

`docs/cli/pane-programs.md` has every message, and `proto/zeno_pane.schema.json` describes them. This is how
they fit together:

- **One `update` message** may carry changed fields, pieces, changes to a list's items, events, a title, a
  notice and the answer to a call. Zeno applies all of it at once, so an agent whose call has returned
  reads the fields the call left.
- **When a process writes faster than the pane is drawn**, newer pieces replace older ones, and changes
  to items are applied in order. None is skipped.
- **Each message to the process has a number, and an `update` repeats the last one it has handled.** If
  Zeno has changed a field since then, Zeno's value stays.
- **Zeno tells a process what it changed.** Zeno moves the lists and edits the inputs, so a `changed`
  message carries each field it set and the new value. A process's browser drives its viewer with it.
- **Zeno asks for work with `open`, `key`, `submit`, `input_canceled`, `ask`, `call`, `cancel`, `drop`,
  `resize`, `shown` and `close`.** `close` has a `reason`, so that a program removes its temporary files when
  the pane is closed, and not when the pane stays and the program is to start again. That may be later, once
  a person has repaired the type's file or turned its plugin on. A process asks for `open_pane`, `call`,
  `close`, a question for the person, and the file and command calls of section 11, and gets an answer. That
  is how it works on another machine's files. A question is refused unless a key, a drop or an input that
  the person gave began it.
- **Both sides ignore a message or a field they do not know.** The daemon refuses a contract version it
  does not serve, and says which it does.
- **Values follow `contracts.md` 5.12**, so a whole number keeps all 64 bits. Names are written as they
  are in Lua. A JSON Schema describes the messages, since protobuf's JSON form would rename
  `size_bytes` to `sizeBytes` and write its value as a string.

The messages are a contract of their own, 0.1, and may still change. One recording holds three browsers to
the same rows, fields and events: the one in Lua that Zeno ships, one in Rust, and one in Go, which is the
example in `extras/pane-type-go`.

- **A process that exits is started again** after 1, 2, 4 and 8 s, with its saved fields. After five
  exits, each within 10 s of its start, the pane shows the error and waits for the person.
- **A process that stops reading** is reported in its pane after 5 s.
- **Closing the pane** sends `close`, waits 2 s, and ends the process group.

**Zeno does not send the command to other machines.** It sends plugins to each machine it attaches, but
at most 1 MiB for a file and 8 MiB in all, and a Go program is larger. So `command` is looked up on the
pane's machine, on its `PATH`, or in the plugin's directory when it begins with `./`. A pane whose command
is missing says so with the machine's name. With `run_on = "workstation"` it has to be on the Mac alone,
and reaches other machines through the calls above. One that opens files itself sees its own machine's
disk.

It runs as the person, like any command in a pane. Installing a package that has one is trusting its
author, as it is for a plugin that calls `zeno.exec`.

## 13. Dragging files

**Out of a shell:** ⌘-drag on a `file://` link, such as `ls --hyperlink` prints. A plain drag still
selects text, and ⌘-click still opens. **Out of rows:** a plain drag on a row that has a `file`.

**Into a pane:** a shell gets the file's path typed, and the file is copied to that machine first if
it is elsewhere, as a Finder drop is today. A type that wants drops has `drop = function(view, files,
target)`, and `target` is the item under the pointer. `zeno.fs.copy(files, directory)` waits, and has
the copy service bring them there from any machine. A pane of rows whose type has no `drop` takes none.
Over a page the type's `drop` gets the files with no `target`, and a page whose type has none gets them
itself.

- **A drag on a row with a modifier held, or from a second click, selects text.** So does one on a row
  with no `file`.
- **A drop on a type that is stopped, starting or behind is refused**, and the person is told why. A shell
  whose type is gone or turned off gets the paths typed.
- **A drag copies, and never moves.** A name that is taken in the target folder gets a number: `notes
  2.txt`. `zeno cp` still replaces a file at the path it is given.
- **The drag shows the file's real name and machine**, because a program can print one name and link to
  another.
- **A link to a machine Zeno is not attached to is refused**, and the message names the machine.

**One copy service in the Mac's daemon** does every copy between machines: drops on panes, drops on Finder,
`zeno cp` and `zeno.fs.copy`. A `zeno.fs.copy` within one SSH machine is done by that machine's daemon, and
is shown and canceled in the same way.
That daemon holds the SSH connections, and `zeno cp` works with no window open. Finder drops on an SSH
pane and `zeno cp` used SFTP on the connection that the panes share. This changes `remote-file-drops` and
`ssh-file-copy`.

- It uses an SSH connection of its own, or the shared one where a second cannot be made.
- Zeno shows each copy that takes over a second, with its name, machine, progress and a cancel button.
  Finder cannot be relied on for that: it showed nothing during a 23 s copy, because it draws progress
  only on a file that already exists.
- A copy that has moved nothing for 5 s says so. A stalled connection otherwise showed nothing for 58 s.
- A copy whose size differs from the original has failed. The spike only logged it.
- Quitting with copies running asks first.
- A folder travels as a `tar` stream. In the spike `sftp` dropped symbolic links with no error, and took 11
  times as long on many small files. The SFTP drop refused a folder that held a link.
- What `remote-file-drops` says about private folders, their cleanup after 7 days, the 1 GiB limit and
  typing that waits behind a drop stays.

## 14. In the daemon

- **A pane's screen is separated from its program.** `PaneScreen` holds the terminal grid, and `PaneIo` adds
  the PTY of a pane that has a program, so code that needs a program cannot be handed a pane without one. The
  spike had one struct for both, and gave its panes `/dev/null` for a PTY.
- **`PaneBody` is what a pane holds**: `Terminal`, `Rows`, `Canvas` or `Conversation`.
  They are exclusive, as `pane-body` ruled. The pane's record also names its type and the type's source.
- **A type's code is told what happened, and answers with what the pane should now hold.** Being told
  only queues, so the daemon never waits for the code. The pane's id and a number for each start of the
  code say which start an answer is from, and an answer from an earlier start is dropped.
- **Outside the daemon, `type` and `content` replace `kind`** in `zeno window --json`, Lua and the API.
  `kind` would have to mean one of them.
- **`pane.new` gets `type` and `args`**, on the CLI, in Lua and in the API. `zeno canvas open` makes a pane
  of type `canvas`.
- **The state file keeps the type, its source, the arguments, fields and focus, in format 11**, which is
  written only while an open or a reopenable pane has a type that is not built in or holds rows. An older
  daemon then leaves the file alone and says why. Reading it as the format it knows, it would find a pane
  with no cells, call the file corrupt and start with no tabs.
- **A handoff moves each shell live, as today, and each type as its saved fields.** Lua states and type
  processes stop before the daemon takes its final copy, and their input is held from then on. If the
  handoff fails, they start again.
- **Zeno sends `panes/` beside `init.lua` to each machine**, also when there is no `init.lua`. A plugin
  directory is sent whole.

**Versions:**

- **An older daemon hands over to a new one as today.** Its terminals and canvases move with their built-in
  types.
- **An older app still attaches to a newer daemon.** Rows are a new arm of the pane's body in the
  daemon's protocol, which an older app reads as a kind it does not know and will not type into.
  Refusing the app would strand a person who goes back a version, with live agents that no window can
  show. Stage 2 tests this with the last release's app, and refuses only its subscription if a pane of
  rows does harm there.
- **A linked daemon or an API client from before types is refused**, and told to upgrade. The API
  changes in a way that breaks its clients.
- **A daemon that holds, or can reopen, a pane whose type is not built in refuses to hand over to one
  without types**, and names the panes. It checks before it stops anything, and again after its final copy.
  Any content the successor does not know is refused in the same way.

**When a type is broken**, a pane that holds rows keeps its last rows and shows the error in its bottom
row. One with a shell or a page works on, and its header shows the error. A page that its type has not
written yet shows the error in its middle too, whole, so that a type which fails in `open` does not look
like an empty page. Failures are counted for each handler, as they are for plugins today (`contracts.md`
5.13), so a refresh that keeps failing is turned off alone. Two things stop the whole type: an `open`
that fails once (4.2), and on rows a `draw` or `row` that fails five times in a row, or ten times in ten
minutes. In a pane with rows, Enter then starts it again with its fields, and `r` starts it over from its
first arguments, for fields that the type can no longer draw. No other key does anything there, and
`pane send` is refused and names `zeno pane restart-type`, since an agent's `r` is meant for the type. A
pane in which one handler failed keeps getting its keys. In any pane, the header's menu does both. If no
plugin provides the type, the pane says so, and the type comes back when one does.
`zeno-daemon --no-scripts` already starts with the built-in plugins alone, and a pane whose type is not
among them says the same.

**Limits**, all in `config.toml`:

| Setting | Default |
|---|---|
| `[plugins] threads` | half the cores, from 2 to 4 |
| `[lua] pane_memory_mib` | 16, for each pane's Lua |
| `[plugins] pane_lists_mib` | 64, for each pane's lists in Rust |
| `[plugins] pane_fields_kib` | 64, for each pane |
| `[plugins] max_typed_panes` | 100 on a machine, counting those whose type has code |

What `draw` returns, the rows on screen, and the pieces that one function makes may take 16 MiB each in Rust,
which no setting changes. One Lua table given a thousand times over would otherwise be copied a thousand
times. So would a field that a thousand inputs show, so its text counts for each of them that is on the
screen, and is left out of those that are not. For a program, the rows on screen have the same limit.
Each list also keeps copies of its filter and of the keys in its `selected` and `top` fields, whether or
not it is on the screen, so a pane has 64 lists at most.

**The run log** gets an event when a type opens, fails, restarts or is stopped, and one for any key that
takes over 50 ms, with the time of each step. It never holds a key, a row or a field's value. Usage
records count opens by built-in type, and all others together, since a person names their own.

## 15. Room for other places

A view knows its size and its pieces, and nothing about where it is shown. Placement is an argument of the
caller, such as `split = "right"`, and a type cannot ask where it is.

Messages and saved fields belong to a pane. If a view is ever shown somewhere else, both can name it by an
id of its own, and one without an id then means the pane's view. Nothing written before would break.

We build nothing else for it now.

## 16. What a person notices after upgrading

**Somebody who writes no plugins keeps the Zeno they had, with these differences:**

| Change | Stage |
|---|---|
| A slow or stuck plugin no longer holds up the others, and no longer keeps Zeno from upgrading. | 1 |
| A file browser and viewer can be opened from the omni bar. Nothing opens them by itself, and they have no default shortcut. | 4 |
| Files can be dragged from the file browser, and with ⌘ from file links in a terminal, to other panes and to Finder. | 6 |
| Copies to and from SSH machines show progress, can be canceled and no longer slow typing. A dropped folder may hold symbolic links. Quitting during a copy asks first. | 6 |

**Terminals look and act the same:** keys, speed, scrollback, agent state, resume and the layout. So do
canvases and conversations. Panes that are open during the upgrade stay open with their agents running.

**What can break for somebody** (`docs/cli/migrate.md` has every such change, and what to do about it):

- A script that reads `kind` from `zeno window --json`, or a plugin or API client that reads it, has to
  read `content` or `type`.
- Two plugins that hear one event may act in either order.
- An API client built before the change has to be rebuilt.
- After going back to an older Zeno, the newer daemon keeps running and its terminals work, as today.
  A file browser shows as a pane that Zeno does not know. If that daemon is then restarted by the
  older version while a file browser is open or can be reopened, it starts with no tabs and says why.
  The newer Zeno still reads the file.

## 17. How we check it

- **One interface for all.** The daemon's terminal tests run twice, on `terminal` and on a copy of it in a
  person's plugin, and must give the same results. From stage 7 the canvas tests do too.
- **A live agent survives its type.** With an agent working in a pane whose type has one key and one
  method: change the type, break it, turn its plugin off, hand over, and have a handoff refused and fail.
  The process id, screen and wait stay the same, no input runs twice, and queued input fares as it does in
  an ordinary terminal.
- **Terminals are as fast as before.** `./dev --latency` and `--perf` compare key echo and output with
  the release before, not only with another pane of the same build, which would hide both getting
  slower. They do so with no declared keys and with 100, beside a stuck type, at 1 and 15 panes. The
  key is timed from the app, where the lookup is.
- **Rows are fast enough:** a key in a Lua list pane takes at most 1 ms longer than in a terminal running
  `cat` at the median, and 3 ms at the 95th percentile, idle and beside a busy plugin. The spike measured
  0.7 and 2.1 ms when idle. We do not promise MIP-3's 0.5 ms over a bare PTY: the `cat` pane is itself 0.26
  ms over.
- **A key press stays whole** across a reload, a repeat, an input method and lost focus.
- **Isolation:** with one plugin spinning, one waiting on a window that never answers, one reading
  from a disk that never answers and one with 8 programs that never end, a key in another pane stays
  within those limits, terminal echo is unchanged, and the daemon can still hand over to a new one.
- **Survival:** one test opens a browser and its viewer, and takes them through a reload, a killed
  process, a reopen, a daemon restart, a handoff, and a refused handoff to a daemon without types.
- **Versions:** a daemon from the last release hands its live panes to a new one. Its app attaches to
  a new daemon and its terminals work. A linked daemon and an API client are refused. It leaves a
  format 11 file alone.
- **Files on another machine**, in `./dev --ssh`: the browser, the viewer and the diff on a Mac pane
  with an SSH machine's repository. Both machines have a repository at the same path, and only the
  right one changes. The link is cut while a list loads, while `git` runs and after it has run, and a
  call that may have run ends `unknown`. Each side hands over with a program running on the other, and
  one is left. Beside a long file being read on a 2 MB/s link, typing echo rises by at most 10 ms at
  the median.
- **Following keeps up:** 49 presses of `j` at once in the browser end with the viewer on the selected file.
- **What an author relies on:** the 80 checks of the interface model run against the real thing, with
  others for a list that loads after a restart and a reload onto changed fields.
- **One contract:** recorded message exchanges in `corpus/` run against a Lua type and a Go process, and
  must give the same rows, fields and events.
- **Order:** daemon tests can take a seed that chooses which state runs next, so a failure can be run
  again.
- **For authors:** `zeno plugin test` opens a type at a given size, resizes it, sends keys and calls, reads rows,
  documents, fields and events, disconnects a machine, and presses other keys while a task waits. `zeno
  plugin check` finds an undeclared field, a field and an event with one name, a bad argument type, and
  `draw` on a type that holds no rows.
- **Copies**, in `./dev --ssh`: checksums, a taken name, a stalled link, a cut link, cancel, and typing
  echo beside a copy on a limited link.

## 18. Order of work

Each stage ships on its own.

1. **Parallel plugins** (section 10), for today's plugins. The only change to the contract is that two
   plugins may hear one event in either order. *Done when* the isolation test passes for listeners and
   actions, a handoff succeeds beside a stuck plugin, and the built-in plugins' tests pass unchanged.
2. **Contents and types in the daemon** (sections 3 and 14): the `PaneIo` split, `Rows`, the pane record,
   `type` and `content` in place of `kind`, the versions, state format 11 and the handoff. `terminal` and
   `canvas` become types. A test type draws one fixed row. *Done when* the version tests pass, and the
   survival test passes for the test type.
3. **Lua types on a shell** (sections 4, 6, 8 and 9.2): fields, methods, events, keys, loads and tasks,
   with nothing to draw. Also `panes/` sent beside `init.lua`, `zeno plugin check` and `test` for types, the
   header's error and menu, the limits, how a call says it failed (11.1) and what makes two files the same.
   *Done when* the checks for one interface, a live agent, a key press and terminal
   speed pass.
4. **Lua types on rows** (sections 5 and 9.1), with a `files` plugin that ships with Zeno and holds the
   browser and the viewer. The git diff and the review queue are built with it as test plugins, since a
   file browser alone uses half of the interface. *Done when* rows are fast enough on this Mac and on an
   SSH machine.
5. **Files on another machine** (section 11). From stage 3 every call takes a file and waits where section
   4.3 says, and one for another machine's file ends `not_supported`. Turning it on then changes no type.
6. **Dragging** (section 13): the copy service, ⌘-drag on links, dragging rows, and `drop`. The copy
   service and ⌘-drag need none of the stages before, so they can be built beside them.
7. **Lua types on `web`** (section 7).
8. **Types in any language** (section 12). *Done when* a Go browser passes the same exchanges as the Lua
   one.

Docking follows, with a spec of its own and horizontal tabs as its test.

## 19. What we rejected

| Alternative | Why not |
|---|---|
| Plugin panes as a fourth kind, `custom`, beside terminal, canvas and conversation | The built-in kinds would stay on private code, and a plugin could not add a key or a method to a shell or a page. |
| A type that names a program with one of three interfaces: a terminal, messages or HTTP | A shell, a type's own code and a web server start, stop and survive an upgrade differently. One concept for all three let a type's reload end a live agent. |
| Zeno runs the server that a type shows | Readiness, ports and restarts differ for every server, and an author can already start one. |
| Rows and a shell in one pane | Two writers to one grid would disagree about the cursor, the alternate screen, resizing and replay. Two panes do the job. |
| A type that runs a command in place of the shell | Restarting an agent, `--run` and telling an idle pane from a busy one all need the shell underneath. |
| Refusing files on another machine | Types would be written as if every file were local, and would have to change later. |
| Turning a type's keys off when its program quits | Zeno learns of it too late, and a program such as `lazygit` can open an editor. |
| Sending older versions a pane with rows as a terminal | They would draw it, and would also treat it as a shell. |
| Refusing an older app | Someone who goes back a version would have live agents and no window that shows them. |
| Web pages for a file browser and its like | Each page takes 12 to 101 MB, and it neither looks nor behaves like the terminal beside it. |
| A terminal program that prints special escape codes to say what is selected | The program would draw characters, and Zeno would have to guess what they mean. A type gives rows instead. |
| Native widgets from a layout language | Each platform would need its own, and it would not match the grid. |
| Plugins as libraries loaded into the app | A crash takes Zeno down, and signing refuses libraries from others. |
| Luau, or LuaJIT | Luau was no faster in our tests, and its states take 458 KiB against 21. |
| One thread for each plugin | With 50 states most are idle, and nothing limits how many cores they take. |
| One Lua state for all panes of a type | A slow or leaking pane would stop the others. |
| Letting any handler wait | A slow `git` would hold the next key, or let it act on half-changed fields, and today's plugins would meet changes halfway through a listener. |
| Keeping the old code when a reload fails | The likeliest failure is new code meeting old fields, which shows only once the new code runs. A restarted daemon would run the new code anyway. |
| Raw characters or cells from the type | Zeno could not tell which file is under the pointer. |

## 20. Decisions

**The owner has decided** that the `files` plugin ships turned on, that parallel plugins come first, that
types may bind ⌘ chords, that conversations stay native for now, that Zeno runs no server for a type, and
that work happens where the file is.

**Approving this spec changes these recorded decisions:**

| Decision | Change |
|---|---|
| `lua-state-per-plugin` | Replaced by section 10. |
| `pane-body` | A fourth body, rows. The record also names a type. `content` and `type` replace `kind`. |
| `lua-ui-and-cli-surfaces` | Plugins may lay out rows in a grid. Native widgets stay out. |
| `linked-daemons-older-than-the-feed` | The oldest linked daemon accepted rises. |
| `remote-file-drops`, `ssh-file-copy` | Copies get a connection of their own, progress and folders with links. |

## 21. Not known yet

- **What sources, loads and `changed` cost for each key, and what the key lookup in the app costs a
  terminal.** The spike's latency is from before them. `./dev --latency` times both, and holds a list to the
  limits in section 17 and the lookup of 100 declared keys to 0.1 ms.
- **Why a key is slower when the Mac is idle.** Every step takes about twice as long, the bare PTY's
  too. We have only a guess, that the CPU slows down between keys.
- **Rows on an SSH machine.** The spike ran them on the Mac alone. Stage 4 cannot end without it.
- **How it feels to browse another machine's files over a slow link.** Nobody has tried it.
- **Whether a page on a `localhost` port should load again after a restart**, when another project may be
  using the port. Canvases load it today.
- **How long states wait for each other on the session lock.** Nobody measured it. The shared copy in
  section 10 should remove most of it.
- **Input methods, and VoiceOver on a pane that holds rows.**
- **Whether macOS asks before a drop on the Desktop.** It did not in our test, which was started from
  a Zeno pane and may have used the installed Zeno's permission.
