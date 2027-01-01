# Writing a pane type

A pane type is a kind of pane that you write in Lua: a shell with keys and commands of its own, or a pane
that draws its own rows. It can remember things through a restart, and other panes, agents and scripts can
use it from outside. This page builds four from an empty directory. You need to know a little Lua, and
nothing about how Zeno works.

`zeno docs pane-types` is about using a pane by its type. `zeno docs plugins` has everything else a
plugin can do, and the reference of every call.

Steps 1 to 6 make `desk.tests`: a shell that runs a project's tests when you press ⌘⌃R, shows the result
in its title, and tells whoever is waiting for it. Steps 7 to 11 make `desk.browser` and `desk.viewer`, which
draw their own rows: a list of files, and beside it the file that you are on. Step 12 makes `desk.todo`, whose
list your own code fills.

## 1. Make the plugin

A type belongs to a plugin, and a plugin is a directory with a `plugin.toml`. Yours go in
`~/.zeno/plugins/`. Make `~/.zeno/plugins/desk/`, with this in it:

```toml
# plugin.toml
name = "desk"
version = "1.0.0"
api = "0.14"
summary = "Panes for my projects."
```

`name` has to be the directory's name. `api` is the oldest version of Zeno's Lua API that the plugin
runs on, and pane types came with 0.14.

## 2. Make a type

Each file in the plugin's `panes/` is one type, and returns one table that describes it. This is
`panes/tests.lua`, so the type is `desk.tests`:

```lua
-- panes/tests.lua
return {
  content = "shell",

  args = { command = { type = "string", default = "make test" } },

  title = function(view) return "tests" end,
}
```

- `content = "shell"` says that the pane holds a shell, like any terminal.
- `args` is what the pane is made with. This one has a default, so it can be left out.
- `title` says what to call the pane. It is shown beside the pane's callsign, the word such as `otter`
  that Zeno gives every pane. A name that you give the pane is shown in its place.
- Every function of a type gets `view`, which stands for the one pane that it runs in.

Check the plugin, and open a pane:

    zeno plugin check ~/.zeno/plugins/desk
    zeno pane new --type desk.tests --cwd ~/src/project --focus "command=cargo test"

`--cwd` is the directory that the shell starts in, which is otherwise the one of the pane you are in. `--focus`
puts the keyboard in the new pane. The command prints the new pane's callsign.

Zeno loads a plugin again when you save one of its files, and the panes that are open get the new code.
Their shells go on running. `zeno plugin check` loads nothing. Zeno notices a save a moment later, so if a
command says that there is no such type, or a pane still runs the old code, run `zeno plugin reload`.

## 3. Remember something

`view.fields` holds what the pane remembers. Zeno saves it, so it is there again after a restart, a
reload and a reopen.

`open` is the function that runs first, each time the code starts. Once it has ended, each field must
have a value: its `default`, or one that `open` set. A field with `optional = true` may go without.

```lua
-- panes/tests.lua
return {
  content = "shell",

  args = { command = { type = "string", default = "make test" } },

  fields = {
    command = { type = "string", optional = true },
    result  = { type = "enum", values = { "none", "passed", "failed" }, default = "none" },
  },

  open = function(view, args)
    view.fields.command = view.fields.command or args.command
  end,

  title = function(view) return "tests: " .. view.fields.result end,
}
```

**`open` prefers the field to the argument.** It gets the arguments the pane was made with every time,
and by then the field may hold something newer.

For what can be worked out again, such as a list that was read from disk, use `view.scratch`. It is a
plain table, and nothing in it is saved.

## 4. Do something when a key is pressed

`keys` gives a function for each key. In a shell, choose keys with ⌘ in them: a plain letter would never
reach the shell again.

Running tests takes a while, and a key's function may not wait: the next key would have to wait with it.
So it starts a **task**, which may, and returns at once.

```lua
-- panes/tests.lua
local function run_tests(view)
  local ran = zeno.exec({ "sh", "-c", view.fields.command }, {
    cwd = zeno.pane(view.pane).directory,
    timeout_ms = 300000,
  })
  view.fields.result = ran.ok and "passed" or "failed"
  view:emit("finished", { passed = ran.ok })
  return ran.ok
end

return {
  content = "shell",

  args = { command = { type = "string", default = "make test" } },

  fields = {
    command = { type = "string", optional = true },
    result  = { type = "enum", values = { "none", "passed", "failed" }, default = "none" },
  },

  events = { finished = { passed = "bool" } },

  open = function(view, args)
    view.fields.command = view.fields.command or args.command
  end,

  title = function(view) return "tests: " .. view.fields.result end,

  keys = {
    ["cmd+ctrl+r"] = function(view)
      view:task("tests", function() run_tests(view) end)
    end,
  },

  methods = {
    run = {
      args = {},
      run = function(view) return { passed = run_tests(view) } end,
    },
  },
}
```

- `zeno.exec` runs a program and waits for it. `cwd` is the directory it runs in. `view.pane` is the
  pane's id, and `zeno.pane` looks a pane up by its id, so this is the directory the shell is in. A program
  is ended after 30 seconds unless `timeout_ms` says longer, and five minutes is the most. For longer work,
  start the program with `zeno.spawn`, which does not wait and calls its `on_exit` when the program ends.
- `view:task("tests", ...)` runs one task of that name at a time. Pressing the key twice runs the tests
  twice, one after the other. `view:load` is the other kind: a new load drops the one before, which is
  right for showing something and wrong for doing something.
- `view:emit` announces one of the type's `events`.
- **If a function fails, what it did is undone**, and the pane says what went wrong. One that waits, as at
  `zeno.exec`, keeps what it did before the wait.

## 5. Use it from outside

The file above also has a **method**, which others can call. An agent can now run the tests in this pane
and read the answer. With the callsign that `zeno pane new` printed in place of `otter`:

    zeno pane describe otter
    zeno pane call otter run
    zeno pane get otter result

A method may wait, as a task may. What it returns is what the caller gets.

A script can also wait for the next run, whoever starts it. This hears only what happens after it began, so
start it first, and then press the key in the pane:

    zeno pane next-event otter finished --timeout 10m

## 6. Test it

A file in the plugin's `tests/` tests it with no daemon and no window. Programs do not really run: the
test says how each one ends.

```lua
-- tests/tests.lua
local t = require("zeno.test")

t.case("the key runs the tests and says how they ended", function()
  local pane = t.open_type("desk.tests", { args = { command = "cargo test" } })
  t.eq(t.view(pane).title, "tests: none")

  t.exec_fixture{ at = "5s", exit_code = 1 }
  t.key(pane, "cmd+ctrl+r")
  t.eq(t.view(pane).fields.result, "none")

  t.advance("5s")
  t.eq(t.view(pane).title, "tests: failed")
  t.eq(t.view(pane).events, { { name = "finished", value = { passed = false } } })
end)

t.case("a restart remembers the command and the result", function()
  local pane = t.open_type("desk.tests", { args = { command = "cargo test" } })
  t.exec_fixture{}
  t.eq(t.call(pane, "run").ended, "done")

  t.restart()
  t.eq(t.view(pane).fields, { command = "cargo test", result = "passed" })
end)
```

    zeno plugin test ~/.zeno/plugins/desk

## 7. Draw the pane yourself

With `content = "rows"` a pane has no shell. Your code says what each row shows, and gets every key that
Zeno does not use itself. The next type, `desk.browser`, lists the files of a directory:

```lua
-- panes/browser.lua
local ui = require("zeno.ui")

local function list_root(view)
  view.scratch.entries = zeno.fs.open_list(view.fields.root)
end

local function go_to(view, directory, selected)
  view.fields.root = directory
  view.fields.selected = selected
  view.fields.filter = ""
end

local function go_up(view)
  local above = zeno.fs.parent(view.fields.root)
  if above then go_to(view, above, view.fields.root) end
end

local function enter(view)
  local entry = view.scratch.entries:get(view.fields.selected)
  if entry and entry.directory then go_to(view, entry.file) end
end

return {
  content = "rows",

  args = { root = { type = "file", optional = true } },

  fields = {
    root     = { type = "file" },
    selected = { type = "file", optional = true },
    filter   = { type = "string", default = "" },
  },

  open = function(view, args)
    view.fields.root = view.fields.root or args.root or zeno.fs.file("~")
    list_root(view)
  end,

  changed = { root = list_root },

  title = function(view) return ui.printable(view.fields.root.path:match("[^/]+$") or "/") end,

  draw = function(view)
    return {
      ui.line { { ui.printable(view.fields.root.path), bold = true }, cut = "start" },
      ui.list {
        id = "entries",
        source = view.scratch.entries,
        selected = "selected",
        filter = "filter",
        empty = "Nothing here",
        row = function(entry)
          return { { ui.printable(entry.name), fg = entry.directory and "blue" }, file = entry.file }
        end,
      },
    }
  end,

  keys = { h = go_up, enter = enter },
}
```

    zeno pane new --type desk.browser --focus root=~/.zeno

- `draw` returns the pieces of the pane from top to bottom: here one line, and a list that gets the rest.
  It runs again after each of your functions, so nothing else has to say what to draw.
- A `file` is a table with the `path` and the machine that it is on. `zeno.fs.file("~")` makes one for
  your home directory, and `zeno.fs.parent` gives the directory above, or nil at the top.
- `zeno.fs.open_list` lists a directory and keeps up with what changes in it. It reads only what is near
  the screen, so a directory of any size opens at once.
- **The list answers to keys by itself**: `j`, `k`, the arrows, `g` and `G` move, and `/` filters. It
  puts the item that it is on into the field that `selected` names, and what was typed after `/` into the
  one that `filter` names. When you set such a field, the list follows. The filter is for the person who
  searches, and takes `todo` and `TODO` for the same.
- `changed` runs a function when a field has a new value, whoever set it. So `go_to` sets `root`, and the
  list of the new directory follows from that.
- `row` gives the row of one item, as a list of parts that each have a text and perhaps a color. Its
  `file` says what the row stands for. With it, the row can be dragged to another pane or to the Finder.
- A file's name may hold a line break, which a row leaves out. `ui.printable` writes it as `\n`.
- A row that is too long loses its end. `cut = "start"` takes the start of the path instead, so the name of
  the directory stays.

## 8. Show a file

The list of `zeno.fs.open_lines` has an item for each line of a file, and a file of any size opens as
fast. This type shows one, and lets another pane change which:

```lua
-- panes/viewer.lua
local ui = require("zeno.ui")

local function open_file(view)
  view.scratch.lines = zeno.fs.open_lines(view.fields.file)
end

return {
  content = "rows",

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

  title = function(view) return ui.printable(view.fields.file.path:match("[^/]+$")) end,

  draw = function(view)
    return {
      ui.list {
        id = "text",
        source = view.scratch.lines,
        top = "top",
        wrap = true,
        empty = "This file is empty",
        row = function(line)
          return { left = { { ("%4d "):format(line.number), dim = true } }, { line.text } }
        end,
      },
    }
  end,

  methods = {
    show = {
      args = { file = "file" },
      run = function(view, args)
        view.fields.file = args.file
        view.fields.top = 1
      end,
    },
  },
}
```

    zeno pane new --type desk.viewer --focus file=~/.zeno/plugins/desk/panes/viewer.lua
    zeno pane call otter show file=~/.zeno/plugins/desk/plugin.toml

- `args = { file = "file" }` is short for `{ file = { type = "file" } }`. It has no default, so the pane
  cannot be made without one.
- This list has no `selected`, so its keys scroll. `top` names the field with the first line on screen,
  which is how the viewer comes back to the same place after a restart.
- `wrap = true` continues a long line on the next row. The `left` of a row is what stays beside it, here the
  line's number, so the text goes on under the text.

## 9. Let one pane drive another, and take files

Now the browser can open a viewer beside itself, and have it show each file that you move to. It also copies
the files that somebody drops on it. This is the whole browser:

```lua
-- panes/browser.lua
local ui = require("zeno.ui")

local function list_root(view)
  view.scratch.entries = zeno.fs.open_list(view.fields.root)
end

local function show_selected(view)
  local file = view.fields.selected
  if file and file.kind == "file" and zeno.pane(view.fields.viewer) then
    zeno.pane.call_latest(view.fields.viewer, "show", { file = file })
  end
end

local function go_to(view, directory, selected)
  view.fields.root = directory
  view.fields.selected = selected
  view.fields.filter = ""
end

local function go_up(view)
  local above = zeno.fs.parent(view.fields.root)
  if above then go_to(view, above, view.fields.root) end
end

local function enter(view)
  local entry = view.scratch.entries:get(view.fields.selected)
  if not entry then return end
  if entry.directory then return go_to(view, entry.file) end
  if not zeno.pane(view.fields.viewer) then
    view.fields.viewer = view:open_pane {
      type = ".viewer",
      args = { file = entry.file },
      split = "right",
    }
  end
end

local function take_files(view, files, target)
  local into = target and target.directory and target.file or view.fields.root
  view:task("copy", function()
    local copied = zeno.fs.copy(files, into)
    if not copied.ok then view:fail(copied.error) end
  end)
end

return {
  content = "rows",

  args = { root = { type = "file", optional = true } },

  fields = {
    root     = { type = "file" },
    selected = { type = "file", optional = true },
    filter   = { type = "string", default = "" },
    viewer   = { type = "pane", optional = true },
  },

  open = function(view, args)
    view.fields.root = view.fields.root or args.root or zeno.fs.file("~")
    list_root(view)
  end,

  changed = { root = list_root, selected = show_selected },

  title = function(view) return ui.printable(view.fields.root.path:match("[^/]+$") or "/") end,

  draw = function(view)
    return {
      ui.line { { ui.printable(view.fields.root.path), bold = true }, cut = "start" },
      ui.list {
        id = "entries",
        source = view.scratch.entries,
        selected = "selected",
        filter = "filter",
        empty = "Nothing here",
        row = function(entry)
          return { { ui.printable(entry.name), fg = entry.directory and "blue" }, file = entry.file }
        end,
      },
    }
  end,

  drop = take_files,

  keys = { h = go_up, enter = enter },
}
```

- `view:open_pane` returns the id of the new pane at once. The field `viewer` keeps it, so the two still
  belong together after a restart. `.viewer` is the type `viewer` of this same plugin.
- `zeno.pane(id)` is nil for a pane that was closed, and for no id at all. So Return opens a new viewer
  when you have closed the last one.
- `zeno.pane.call_latest` calls a method and does not wait. When you hold `j` down, the calls that the
  viewer has not begun are dropped for the newest one, so it ends on the file that you stop at.
- `drop` gets the files that were dropped, from the Finder or another pane, and as `target` the item under the
  pointer. Here they go into the directory under the pointer, or else into the one on screen. Nothing is
  copied until `zeno.fs.copy` does it, and a file may come from another machine. Copying waits, so it is a
  task. `view:fail` ends the task and shows the reason in the pane.
- **A file says what it is in `kind` only when it came from a list.** One that you named on the command line
  has none. Ask `zeno.fs.stat` when it matters, from a task or a method.

## 10. Put it in the omni bar

What belongs to the plugin and to no single pane goes in its `init.lua`. An **action** there is found by its
title in the omni bar (⌘P), and can be given a key in `config.toml`:

```lua
-- init.lua
zeno.action("browse", { title = "Browse Files", pane = "optional" }, function(ctx)
  local pane = ctx.pane or ctx.caller_pane
  local directory = pane and pane.directory or ""
  if directory == "" then directory = "~" end
  local made = zeno.pane.new{
    operation = "browse:" .. zeno.now_ms(),
    type = ".browser",
    args = { root = zeno.fs.file(directory) },
    beside = pane,
    split = pane and "right",
    await = true,
  }
  if made.outcome ~= "done" then
    return { exit = 1, stderr = made.message or made.reason or made.outcome }
  end
end)
```

    zeno action run desk.browse

- `pane = "optional"` gives the action the pane that you are in as `ctx.pane`, when there is one.
  `ctx.caller_pane` is the pane that a command was run from. A pane with no shell has the `directory` `""`.
- **`zeno.pane.new` needs an `operation`**, a name for this one request. Asking again under the same name
  does not make a second pane, so a request that may have been lost can be repeated. Here each run is meant
  to make a pane, so the time is part of the name. `view:open_pane` needs none.
- `await = true` waits until the pane is there or could not be made.

## 11. Test panes of rows

A test can press keys and read the rows, and it gives the files too:

```lua
-- tests/browser.lua
local t = require("zeno.test")

local function file(path)
  return { daemon = "here", path = path }
end

local function open_browser()
  t.file_fixture(file("/work/a.txt"), "first\n")
  t.file_fixture(file("/work/b.txt"), "other\n")
  t.file_fixture(file("/work/src/main.rs"), "fn main() {}\n")
  return t.open_type("desk.browser", { args = { root = file("/work") } })
end

t.case("Return goes into a directory, and h goes back up to it", function()
  local pane = open_browser()
  t.eq(t.view(pane).rows[1], "/work")
  t.eq(t.view(pane).rows[2], "src")

  t.key(pane, "enter")
  t.eq(t.view(pane).title, "src")
  t.key(pane, "h")
  t.eq(t.view(pane).fields.selected.path, "/work/src")
end)

t.case("the viewer follows the selection", function()
  local pane = open_browser()
  t.key(pane, "j")
  t.key(pane, "enter")
  t.key(pane, "j")

  local calls = t.latest_calls()
  t.eq(calls[#calls].method, "show")
  t.eq(calls[#calls].args.file.path, "/work/b.txt")
end)

t.case("a file dropped on a directory is copied into it", function()
  local pane = open_browser()
  t.drop(pane, { file("/work/a.txt") }, { row = 2 })
  t.key(pane, "enter")
  t.eq(t.view(pane).rows[2], "a.txt")
end)
```

## 12. Fill a list yourself

The lists so far came from `zeno.fs`. For items of any other kind, make a list with `zeno.list` and give it the
items. This type shows the lines of a file that have `TODO` in them:

```lua
-- panes/todo.lua
local ui = require("zeno.ui")

local function read_todos(view)
  view:load("read", function()
    local read = zeno.fs.read(view.fields.file)
    if not read.ok then view:fail(read.error) end

    local todos, number = {}, 0
    for text in (read.content .. "\n"):gmatch("(.-)\n") do
      number = number + 1
      if text:find("TODO", 1, true) then
        todos[#todos + 1] = { number = number, text = text }
      end
    end
    view.scratch.todos:set(todos)
  end)
end

return {
  content = "rows",

  args = { file = "file" },

  fields = {
    file     = { type = "file" },
    selected = { type = "int", optional = true },
  },

  open = function(view, args)
    view.fields.file = view.fields.file or args.file
    view.scratch.todos = zeno.list{ key = "number", text = "text" }
    read_todos(view)
  end,

  title = function(view) return "TODO" end,

  draw = function(view)
    return {
      ui.list {
        id = "todos",
        source = view.scratch.todos,
        selected = "selected",
        empty = "No TODO in this file",
        row = function(todo)
          return { { ("%4d "):format(todo.number), dim = true }, { todo.text } }
        end,
      },
    }
  end,

  keys = { r = read_todos },
}
```

    zeno pane new --type desk.todo --focus file=~/src/project/main.rs

- `zeno.list` is made once, in `open`. `key` names the part of an item that no other item has, and that is what
  goes into the field `selected`. Here it is a number, so the field is an `int`. `text` names the part that a
  filter would search.
- `:set(items)` replaces what the list holds. After `r` the selection stays on the same line, if that line is
  still there.
- `zeno.fs.read` reads a whole file into Lua, of at most 4 MiB. The list of `zeno.fs.open_lines` is for showing a
  file: your code sees only the lines that are near the screen.
- Reading waits, so it is in a `view:load`. If you press `r` again before the file is read, the first read is
  dropped.

```lua
-- tests/todo.lua
local t = require("zeno.test")

t.case("the lines with TODO are listed, and r reads them again", function()
  local file = { daemon = "here", path = "/work/notes.txt" }
  t.file_fixture(file, "first\nTODO sweep\ntodo\nTODO mop\n")
  local pane = t.open_type("desk.todo", { args = { file = file } })
  t.eq(t.view(pane).rows, { "   2 TODO sweep", "   4 TODO mop" })

  t.key(pane, "j")
  t.eq(t.view(pane).fields.selected, 4)

  t.file_fixture(file, "TODO dust\nfirst\n\nTODO mop\n")
  t.key(pane, "r")
  t.eq(t.view(pane).rows, { "   1 TODO dust", "   4 TODO mop" })
  t.eq(t.view(pane).fields.selected, 4)
end)
```

Zeno's own file browser is a plugin like this one, made with the same calls. `zeno plugin show files` prints it,
and is a good next thing to read.

## When something is wrong

- **The type is not there.** Run `zeno plugin reload`. `zeno plugin status desk` says whether the plugin loaded, and names the
  file and line of a mistake. While a file is broken, open panes keep their shells.
- **An error is too long for the pane.** `zeno plugin logs desk` has all of it.
- **A key does nothing.** Zeno's own shortcuts and those in your `config.toml` go first, so a key that one
  of them uses never reaches the type. `zeno pane describe otter` marks such a key and says what Zeno
  uses it for, while a Zeno window is open. Choose another key.
- **To see what a type is doing**, call `zeno.log.info("something")` in it and read `zeno plugin logs desk`.
