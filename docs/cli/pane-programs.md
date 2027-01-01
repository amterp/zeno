# Writing a pane type in any language

A pane type is Lua, or a program of yours. The program says what the pane shows, and Zeno draws it,
scrolls its lists, filters them and keeps the pane's fields. Other panes, agents and scripts use the
type as they use any other (`zeno docs pane-types`).

This is contract **0.1**. It may still change in a way that breaks a program, and then its number
changes too. `zeno docs pane-programs --schema` prints a JSON Schema of every message.

**A program runs as you, with everything you may do.** Zeno puts it in no sandbox. Installing a package
that has one is trusting its author, as it is for a plugin that calls `zeno.exec`.

## The type's file

`panes/fruit.toml` beside your `init.lua` is the type `user.fruit`, and in the plugin `shop` it is
`shop.fruit`:

```toml
contract = "0.1"
content = "rows"
command = ["fruit-pane"]

args.basket = { type = "string", optional = true }
fields.selected = { type = "string", optional = true }
fields.filter = { type = "string", default = "" }
fields.eaten = { type = "list", of = "string", default = [] }
events.ate = { fruit = "string" }
methods.eat = { args = { fruit = "string" } }
keys = { enter = "eat", J = "page_down" }
```

| Key | What it says |
|---|---|
| `contract` | The version of the messages. Zeno refuses one that it does not speak, and names those it does. |
| `content` | `rows` for a pane that the program draws, or `shell` for a terminal to which it adds keys, fields and methods. |
| `command` | The program and its arguments. |
| `run` | In a `shell`, the line that a new pane's shell runs first, as in Lua. |
| `args`, `fields`, `events`, `methods` | What the type declares, as a type in Lua does (`zeno docs plugins`). |
| `keys` | A name for each key. One of a list's commands, such as `down` or `fruit.page_down`, is done by Zeno. Any other is sent to the program. |
| `drops` | `true` for a program that takes files dropped on its pane. |
| `run_on` | `"workstation"` has the pane open on your Mac always. `"pane"`, the default, opens it where its files are. |

Zeno reads this file without running the program, so `zeno pane describe` and `zeno plugin check` work
while it is stopped or missing. `fruit.lua` and `fruit.toml` in one directory are an error.

**The program has to be on the machine its pane is on.** Zeno sends the `.toml` to each machine it
attaches, and never the file that `command` names. It looks for `command` on the `PATH` of that machine.
A command that begins with `./` is a file in the plugin's directory, which only your own Mac has. For a
pane on another machine, install the program on its `PATH`, or set `run_on = "workstation"` so that the
pane opens on your Mac. A pane whose program is missing says so and names the machine.

A plugin with a `plugin.toml` is sent with all its other files, each of 1 MiB at most. Keep a large one,
such as a second program, outside the plugin's directory.

## The messages

**Zeno starts one process for each open pane.** It writes messages on the program's stdin and reads
them from its stdout, each a JSON object on a line of its own, in UTF-8. The program has no terminal.
What it writes to stderr goes to the plugin's log (`zeno plugin logs`), so print there to debug.

This is a whole program in Python:

```python
#!/usr/bin/env python3
import json, sys

FRUIT = ["apple", "fig", "pear", "plum"]
fields = {}

def send(message):
    print(json.dumps(message), flush=True)

def item(name):
    done = name in fields["eaten"]
    return {"key": name, "row": {"spans": [{"text": name, "dim": done}]}}

def show(handled, **more):
    items = [{"source": "fruit", "set": [item(name) for name in FRUIT]}]
    send({"type": "update", "handled": handled, "items": items, **more})

def eat(told, name, **more):
    fields["eaten"] = fields["eaten"] + [name]
    event = {"name": "ate", "value": {"fruit": name}}
    show(told["seq"], fields={"eaten": fields["eaten"]}, events=[event], **more)

for line in sys.stdin:
    told = json.loads(line)
    if told["type"] == "open":
        fields = told["fields"]
        fruit = {"type": "list", "id": "fruit", "source": "fruit",
                 "selected": "selected", "filter": "filter"}
        show(told["seq"], title="Fruit", pieces=[fruit])
    elif told["type"] == "changed":
        fields.update(told["fields"])
    elif told["type"] == "key" and told["name"] == "eat" and fields.get("selected"):
        eat(told, fields["selected"])
    elif told["type"] == "call":
        eat(told, told["args"]["fruit"], answers=[{"call": told["seq"], "result": None}])
    elif told["type"] == "close":
        break
```

Below, `Zeno:` marks a line that Zeno writes and `Program:` one that the program does. Each is one line
in the pipe. The first message of every run is `open`:

    Zeno: {"type": "open", "seq": 1, "contract": "0.1", "pane": "p1w3r07bsd", "pane_type": "user.fruit", "machine": {"daemon": "d4k2m9x7q1", "name": "laptop", "home": "/Users/kim"}, "args": {}, "fields": {"filter": "", "eaten": []}, "size": {"cols": 80, "rows": 24}, "on_screen": true}
    Program: {"type": "update", "handled": 1, "title": "Fruit", "pieces": [{"type": "list", "id": "fruit", "source": "fruit", "selected": "selected"}], "items": [{"source": "fruit", "set": [{"key": "fig", "row": {"spans": [{"text": "fig"}]}}]}]}
    Zeno: {"type": "changed", "seq": 2, "fields": {"selected": "fig"}, "focus": "fruit"}

**Skip what you do not know.** Both sides ignore a message or a field they have not heard of, so a
later 0.1 can add some. Zeno logs the name of each that it ignored, once, which finds a misspelled one.

**Read stdin all the time.** After 5 seconds in which the program reads nothing while messages wait, the
pane says that it does not answer. Do slow work on another thread. Zeno never stops reading because the
program has stopped, so writing a long answer before the next read cannot lock the two up.

### `update`: what the pane should now hold

One `update` may carry any of these, and Zeno applies all of it at once. An agent whose call has
returned therefore reads the fields that the call left.

| Part | What it does |
|---|---|
| `handled` | The `seq` of the last message you have handled. Always there. |
| `fields` | The fields to change. `null` puts a field's default back. |
| `pieces` | Everything the pane shows, from the top. |
| `items` | Changes to the items of lists. |
| `focus` | The piece to give the keys. |
| `act` | Commands for the lists, such as `["fruit.bottom"]`. |
| `title`, `notice` | The pane's title, and something to tell the person until the next key. |
| `events` | What happened, for whoever waits for it. |
| `answers` | The calls that ended. |

**Zeno and the program both change fields, and `handled` settles who wins.** When Zeno has changed a
field in a message later than the one you name, your value for it is dropped, and the `changed` that
tells you is on its way. An `update` sent later than a message, as from a timer, still names the last
message you have handled.

**An `update` that is not valid changes nothing.** The pane shows what is wrong and names the part, such
as `pieces[0].id`, and so does the plugin's log. The program goes on.

**Send as often as you like.** Zeno draws the newest pieces and may skip older ones. It applies every
change to items, fields and calls, in order.

### Pieces, rows and spans

A pane of rows is a stack of pieces: a `line` is one row, an `input` is one line of text that the person
edits, and a `list` scrolls.

    Program: {"type": "update", "handled": 4, "pieces": [{"type": "line", "row": {"spans": [{"text": "basket", "bold": true}], "right": [{"text": "4", "dim": true}]}}, {"type": "input", "id": "add", "field": "draft", "prompt": [{"text": "Add: ", "fg": "blue"}]}, {"type": "list", "id": "fruit", "source": "/srv/basket", "asks": true, "selected": "selected", "filter": "filter", "columns": [{"min": 20}, {"width": 8, "align": "right", "drop": 1}]}]}

A row has `spans`, each with a `text` and optionally `fg`, `bg`, `bold`, `dim`, a `link` and a `file`. A
color is one of the theme's, such as `blue` or `bright_red`, or a hex value. A row with a `file` of its
own, beside `spans`, can be dragged out of the pane.

**`left` and `right` hold spans that stay at the edges of a row**, such as a line's number. `spans` too
long for the room between lose their end, or their start with `"cut": "start"`, which suits a path. In a
list with `columns`, each column has a `cut` of its own and the row's is not used. In a list with
`"wrap": true` the spans go on below instead, after `left`.

**A list is bound to fields by name.** With `"selected": "selected"`, Zeno sets the field `selected` to
the key of the item the person moves to and sends you `changed`. Set the field yourself, and the list
moves there. `filter`, `top` and `follow` work the same way. Arrows, `j`, `k`, `/`, the wheel and clicks
all work with nothing written.

**`source` names what a list shows**, such as a directory's path. While it stays the same the list keeps
its place. Under another name it starts at its top.

### A list's items

**The simple way is to send them all.** Zeno keeps them, filters them and shows those on screen:

    Program: {"type": "update", "handled": 5, "items": [{"source": "fruit", "set": [{"key": "fig", "row": {"spans": [{"text": "fig"}]}}, {"key": "pear", "row": {"spans": [{"text": "pear"}]}}]}, {"source": "log", "append": [{"key": 101, "text": "ready", "row": {"left": [{"text": "101 ", "dim": true}], "spans": [{"text": "ready"}]}}]}]}

A `key` is a string, a whole number or a file, and no two items of a list have the same. A filter
searches `text`, or the key without one. `value` is what `zeno pane items` prints for the item. The
lists of a pane may take 64 MiB in all, which `pane_lists_mib` under `[plugins]` changes. A list may have
64 `columns`.

**A list with `"asks": true` leaves the items in the program**, which suits many of them. Zeno asks for
the few that it needs, and the program answers with a `page`:

    Zeno: {"type": "ask", "seq": 9, "source": "/srv/basket", "filter": "", "from": {"index": 120}, "count": 2, "screen": true}
    Program: {"type": "page", "ask": 9, "total": 1000000, "matching": 1000000, "from": 120, "items": [{"key": 120, "row": {"spans": [{"text": "plum 120"}]}}, {"key": 121, "row": {"spans": [{"text": "plum 121"}]}}]}

- **Positions count the items that the filter leaves**, from 0. `matching` says how many those are, and
  `total` how many there are without the filter.
- **`from` is one of three:** `{"index": 120}` for the items from that position on, `{"end": true}` for the
  last ones, and `{"around": KEY}` for those on both sides of an item. Answer the last with `at`, which
  says where the item is, or where it would be when it is gone:

      Zeno: {"type": "ask", "seq": 12, "source": "/srv/basket", "filter": "plum", "from": {"around": 121}, "count": 3, "screen": true}
      Program: {"type": "page", "ask": 12, "total": 1000000, "matching": 250000, "from": 29, "items": [{"key": 117, "row": {"spans": [{"text": "plum 117"}]}}, {"key": 121, "row": {"spans": [{"text": "plum 121"}]}}, {"key": 125, "row": {"spans": [{"text": "plum 125"}]}}], "at": {"index": 30, "exact": true}}

- **Answer every `ask`.** Zeno sends the next one for the screen only once the last is answered, and leaves
  out those between, so you never fall behind a held key. Until then the last rows stay on screen.
- **When it takes long, answer `"state": "loading"` at once** with what there is, and again when there is
  more:

      Program: {"type": "page", "ask": 12, "state": "loading", "total": 400000, "matching": 0, "from": 0, "items": []}

- **A slow program answers `loading` first and goes on reading.** Do the work on another thread. When a
  newer `ask` with `"screen": true` arrives, drop the older work, since nobody will see it.
- **A slow answer is felt most on a jump.** Zeno asks for more rows than the screen has, so most small
  moves need no wait. On one Mac, a program that took 50 ms for each answer showed the next row of
  1,000,000 in 5 ms, the next page in 17 ms and the last row in 53 ms, each the median of 100 or more.
- **An `ask` may have `find` beside `filter`**, and then an item has to hold both texts. ⌘F sends it for a
  list that is filtered:

      Zeno: {"type": "ask", "seq": 13, "source": "/srv/basket", "filter": "plum", "find": "12", "from": {"index": 0}, "count": 1, "screen": false}
      Program: {"type": "page", "ask": 13, "total": 1000000, "matching": 9000, "from": 0, "items": [{"key": 12, "row": {"spans": [{"text": "plum 12"}]}}]}

- **When items change, send another `page` for the last `ask` that had `"screen": true`.** Asks without it
  are from `zeno pane items`, ⌘F and the like, and get one answer.

### Keys, inputs and calls

    Zeno: {"type": "key", "seq": 14, "name": "eat", "chord": "enter"}
    Zeno: {"type": "submit", "seq": 15, "input": "add", "text": "quince"}
    Zeno: {"type": "input_canceled", "seq": 16, "input": "add"}
    Zeno: {"type": "resize", "seq": 17, "size": {"cols": 120, "rows": 40}}
    Zeno: {"type": "shown", "seq": 18, "on_screen": false}
    Zeno: {"type": "drop", "seq": 19, "files": [{"daemon": "d4k2m9x7q1", "machine": "laptop", "path": "/Users/kim/fig.png", "kind": "file"}], "list": "fruit", "item": "fig"}

Messages come in the order things happened. A `changed` for a list that moved comes before the key that
was pressed after it, so your copy of the fields is right for each key. When a list with `asks` needs a
`page` to know where a move ends, the `key`, `submit`, `input_canceled` or `drop` after the move waits for that
page. A `call` or a `resize` does not wait, so it may come before such a key. When your `update` gives
the keys to another piece meanwhile, the first of them still comes, as do files that were dropped, and
what was pressed or typed after it is lost. **A list that does not answer holds up nobody for long.**
Once a key or a `drop` has waited for 2 seconds, the next key ends the move, comes at once, and
everything that waited is lost. So does the next one once 500 wait, whatever the time. `zeno pane send`
says so of what it sent.

**A `drop` has the files that a person dropped on the pane**, when the type's `.toml` says `drops = true`.
Each file is on the machine it was dragged from, and nothing has been copied. `list` and `item` name what
was under the pointer, and are left out where there was no list or no item.

**A method is a `call`, and an `update` answers it** by its `seq`, at once or later. An answer has a
`result`, or `refused` when nothing happened, or `unknown` when part of the work may be done. An agent
that reads `refused` may call again, so do not say it of a call that may have posted a comment.

    Zeno: {"type": "call", "seq": 20, "method": "eat", "args": {"fruit": "fig"}, "caller": "p7m2k4x9ha"}
    Program: {"type": "update", "handled": 20, "fields": {"eaten": ["fig"]}, "events": [{"name": "ate", "value": {"fruit": "fig"}}], "answers": [{"call": 20, "result": {"left": 3}}]}
    Zeno: {"type": "call", "seq": 21, "method": "eat", "args": {"fruit": "fig"}}
    Zeno: {"type": "cancel", "seq": 22, "call": 21}
    Program: {"type": "update", "handled": 22, "answers": [{"call": 21, "refused": "the fig is eaten"}]}

### A program beside a shell

With `content = "shell"` the pane is a terminal, and the program adds keys, fields, methods, a title and
notices to it. The shell is a process of its own, and goes on when the program crashes.

```toml
contract = "0.1"
content = "shell"
command = ["deploy-pane"]
run = "ssh deploy@shop"
fields.target = { type = "string", default = "staging" }
keys = { "cmd+j" = "next_target" }
```

    Zeno: {"type": "key", "seq": 5, "name": "next_target", "chord": "cmd+j"}
    Program: {"type": "update", "handled": 5, "fields": {"target": "production"}, "title": "deploy to production"}

The messages are the same but for three things. A key in `keys` goes to the program in place of the shell,
and every other key goes to the shell. An `update` with `pieces`, `items`, `focus` or `act` is not valid,
since those are for rows. `open` may have no `size` in a new pane, and a `resize` says it then.

## What a program can ask for

Give each request an `id`. The `answer` repeats it, with the parts that the same call has in Lua:

    Program: {"type": "exec", "id": 1, "argv": ["git", "status", "--short"], "cwd": {"daemon": "d8n5v2c6t3", "machine": "devenv", "path": "/srv/shop"}, "timeout_ms": 5000}
    Zeno: {"type": "answer", "seq": 30, "id": 1, "ok": true, "result": {"exit_code": 0, "stdout": " M fig.go\n", "stderr": "", "timed_out": false}}
    Program: {"type": "read", "id": 2, "file": {"daemon": "d8n5v2c6t3", "path": "/srv/shop/fig.go"}}
    Zeno: {"type": "answer", "seq": 31, "id": 2, "ok": false, "reason": "unreachable", "error": "devenv is not connected"}

| Request | What it does |
|---|---|
| `open_pane` | Opens a pane beside this one. The result has its id in `pane`. |
| `call` | Runs a method of another pane. `"latest": true` is for a pane that follows this one. |
| `pick`, `input`, `confirm` | Asks the person to choose, to type a line, or to agree. |
| `exec` | Runs a command to its end. |
| `spawn` | Starts a command. Its output arrives as `lines`, and the answer when it ends. |
| `read`, `write`, `stat` | A file's content, up to 4 MiB, or its facts. |
| `copy` | Copies `files`, folders too, into a `directory`, between any machines. A name that is taken there gets a number. |
| `open_list`, `open_lines` | Has Zeno read a directory or a file's lines, and keep them up to date. |
| `read_list` | Reads some items of a list that Zeno opened, with a filter. |
| `cancel` | Ends a request, which answers `cancelled`, or closes a list that Zeno opened. |
| `close` | Closes the pane. It has no `id`. |

**Requests run side by side**, and their answers come in any order. Wait for the answer to a `write`
before you `read` the same file. Calls of methods are the exception: they are sent in the order you ask,
but for one with `"latest": true`, which waits for no other.

**What has not ended when the pane closes is canceled**, calls of other panes included. A method that has
begun is asked to end, and may finish all the same. Wait for the answer to one that matters before you send
`close`.

**These work on any machine Zeno is attached to**, when they are given a file that is there. A program
that opens a file itself sees its own machine's disk. A `file` in a message is
`{"daemon": ..., "path": ...}`, and `machine.daemon` in `open` makes one for the pane's own machine. The
`cwd` of a command may also be a path on that machine that begins with `/` or `~/`. Without one, a
command runs in the home directory.

    Program: {"type": "open_pane", "id": 3, "pane_type": "files.viewer", "args": {"file": {"daemon": "d4k2m9x7q1", "path": "/Users/kim/fig.png"}}, "split": "right"}
    Zeno: {"type": "answer", "seq": 32, "id": 3, "ok": true, "result": {"pane": "p5t8c1y6eo"}}
    Program: {"type": "call", "id": 4, "pane": "p5t8c1y6eo", "method": "show", "args": {"file": {"daemon": "d4k2m9x7q1", "path": "/Users/kim/pear.png"}}, "latest": true}
    Program: {"type": "spawn", "id": 5, "argv": ["tail", "-f", "shop.log"], "cwd": "/srv/shop"}
    Zeno: {"type": "lines", "seq": 33, "id": 5, "stream": "stdout", "lines": ["ready"]}
    Program: {"type": "cancel", "id": 5}
    Program: {"type": "open_list", "id": 6, "file": {"daemon": "d8n5v2c6t3", "path": "/srv/shop"}}
    Zeno: {"type": "answer", "seq": 34, "id": 6, "ok": true}
    Program: {"type": "read_list", "id": 7, "list": 6, "from": {"index": 0}, "count": 50}
    Zeno: {"type": "answer", "seq": 35, "id": 7, "ok": true, "result": {"total": 0, "matching": 0, "from": 0, "items": []}}
    Zeno: {"type": "list_changed", "seq": 36, "id": 6}
    Program: {"type": "read_list", "id": 12, "list": 6, "from": {"index": 0}, "count": 50}

A `copy` may take minutes, and the window shows one that takes over a second. Its result has `files`, where
each one is now. After a failure those are the ones that arrived:

    Program: {"type": "copy", "id": 11, "files": [{"daemon": "d4k2m9x7q1", "path": "/Users/kim/fig.png"}], "directory": {"daemon": "d8n5v2c6t3", "path": "/srv/shop"}}
    Zeno: {"type": "answer", "seq": 40, "id": 11, "ok": true, "result": {"files": [{"daemon": "d8n5v2c6t3", "machine": "devenv", "path": "/srv/shop/fig.png"}]}}

**`read_list` takes the parts of an `ask` as they are**, so a pane that shows a directory on another
machine can pass each `ask` on, and make a `page` of the answer with a row for each item. When what the
last `read_list` gave is not so any more, `list_changed` says so, and you read again. Reads with
`"screen": false` do not count for that. Zeno looks for changes while a window shows the pane, and a
directory on another machine only when a read has `"reload": true`.

**Zeno asks the person only for what they began.** `pick`, `input` and `confirm` name in `during` the `seq`
of the `key`, `submit`, `input_canceled` or `drop` they are for, and are refused without one. What
`zeno pane send` types counts as theirs. The result has `picked`, `text` or `confirmed`. When the person
dismisses the question, the first two are `null` and the last is `false`:

    Program: {"type": "confirm", "id": 8, "during": 14, "title": "Eat the last fig?", "body": {"markdown": "There are **no more** until June."}, "confirm": "Eat", "tone": "warning"}
    Zeno: {"type": "answer", "seq": 37, "id": 8, "ok": true, "result": {"confirmed": true}}
    Program: {"type": "pick", "id": 9, "during": 14, "title": "Eat it with", "options": ["cheese", {"id": "ham", "detail": "2 slices left"}]}
    Zeno: {"type": "answer", "seq": 38, "id": 9, "ok": true, "result": {"picked": null}}
    Program: {"type": "input", "id": 10, "during": 14, "title": "Name the dish", "placeholder": "Figs"}
    Zeno: {"type": "answer", "seq": 39, "id": 10, "ok": true, "result": {"text": "Figs and ham"}}

**An answer with `"ok": false` has an `error` to show, and a `reason` when Zeno could not do it.**
`unreachable` means that it was never sent, and `unknown` that it may have happened. After `cancelled` part
of a command or a write may have been done. Zeno never repeats either by itself.

**The output of `spawn` waits for you.** While you have not read the last `lines`, the command is held up
and nothing is lost. A line longer than 64 KiB is cut, and `truncated` says so.

**Bytes that are not UTF-8 come as `content_base64`, `stdout_base64` or `stderr_base64`** in place of the
plain name. `write` takes `content_base64` too. In `lines` such bytes are replaced with `�`.

### Everything else that Zeno does

**Run the `zeno` command as any program would**, without `exec`. It is on your `PATH`, and your process has
`ZENO_PANE` and `ZENO_DAEMON_SOCKET`, so it speaks to the Zeno of your pane, about your pane:

```python
subprocess.run(["zeno", "canvas", "open", "recipe.md"])
```

**`zeno msg post` posts as you**, so an agent takes what your program says as your words. When an agent runs
in a `shell` pane, it posts as that agent.

This is where each thing is that the code of a type in Lua can call:

| In Lua | In a program |
|---|---|
| The pane's own functions, such as `view:emit` and `view:fail` | A part of `update`, or `open_pane` and `close` |
| `zeno.exec`, `zeno.spawn`, `zeno.fs.read`, `write`, `stat`, `copy`, `open_list` and `open_lines`, `zeno.pane.call`, `zeno.ui.pick`, `input` and `confirm` | The request of that name |
| `zeno.list` | `items` |
| `zeno.log` | A line on stderr |
| `zeno.after`, tasks, `zeno.json`, `zeno.fs.file` and `parent` | Your own language |
| `zeno.store` | A field, or a file of your own |
| Panes, tabs, windows, messages, canvases, ports and the rest of `zeno` | The `zeno` command, or the API for a program that follows events (`zeno docs api`) |

## Test it

A program reads lines and writes lines, so a test needs no Zeno. Feed it the ones that you want it to
handle, and compare what it prints:

```sh
open='{"type": "open", "seq": 1, "fields": {"selected": "fig", "filter": "", "eaten": []}}'
key='{"type": "key", "seq": 2, "name": "eat", "chord": "enter"}'
printf '%s\n' "$open" "$key" | ./fruit-pane
```

`zeno plugin check` reads the `.toml` and does not run the program.

## Starting, stopping and limits

- **A process that exits is started again** after 1, 2, 4 and 8 seconds, and `open` has the saved fields. After five
  exits, each within 10 seconds of its start, the pane shows the error and waits for you: Enter starts it
  again.
- **`close` is the last message, and two seconds later Zeno ends the process and whatever it started.** Its
  `reason` is `closed` only when the pane is closed, which is the time to remove temporary files or tell a
  server. It is `restart` whenever the pane stays. The program starts again with its fields, so leave alone
  what the next run will use. That run begins at once, as in an upgrade of Zeno, or later, such as when you
  have repaired the type's file or turned its plugin on again.
- **Some runs end without a `close`.** A program that crashes gets none, and a pane that is closed while
  its program is not running has nobody to tell.
- **After an upgrade of Zeno the next run may start before the last one has ended**, for up to 2 seconds.
  Otherwise a pane never has two at once.
- **Keep in fields what must outlast the process.** They may take 64 KiB in all, which `pane_fields_kib`
  under `[plugins]` changes.
- **A line from the program may be 8 MiB long.** A longer one is dropped with an error. Lines from Zeno
  may be longer, when they answer a request for that much, so read them with something that has no limit.
- **The rows on screen may take 16 MiB.** Past that the pane keeps its last rows and says so. The fields of
  your update are kept.
- **The filters and the keys in `selected` and `top` may take 1 MiB for all lists of a pane.** A field that
  several lists name counts for each. An update that goes past it is refused.
- **256 requests may wait for an answer.** The next is refused with `too_many`. Zeno does 8 `exec`, 8
  requests for files or lists, 4 `copy`, 32 `call` or `open_pane` and 8 questions at once, and the others
  wait their turn. The last `read_list` for the screen of each open list stops counting toward the 8 once
  it has begun. A program may have 32 `spawn` commands and 16 lists open, and one more is refused with
  `too_many`.
- **1,000 inputs may wait for the program.** Past that new ones are dropped until it has read half of
  them, and the pane says so. In a shell only the type's keys and dropped files count.
