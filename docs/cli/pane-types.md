# Using a pane by its type

This page is about panes whose type somebody else wrote. `zeno docs pane-type-guide` builds a type of your
own from an empty directory.

Every pane has a type. Zeno ships `terminal`, `canvas` and `conversation`, and a plugin may add its
own, such as a file browser. A plugin's type can declare what other panes, agents and scripts may use:
**fields** to read, **methods** to run, and **events** to wait for. `zeno window --json` gives each
pane's `type`, and these commands use what the type declares:

    zeno pane describe otter              what it declares, and what each method takes
    zeno pane get otter                   every field; name one to print its value alone
    zeno pane items otter                 the items of a list, on the screen or not
    zeno pane call otter sort by=size     run a method, and print what it returns
    zeno pane next-event otter            wait for an event, or for a field to change

Each takes the pane as `--pane otter` too, like the other commands of `zeno pane`.

The names `sort`, `path` and `opened` below stand for whatever `describe` lists. Each command asks the
daemon, so it works with no window open, and on a pane of a linked machine too. With `--socket`, it
asks the daemon of the Zeno whose window that is. A terminal declares nothing, and `describe` says so.
Use `zeno pane send`, `read` and `wait` on a pane with a shell. `send` and `read` work on a pane that
draws rows as well.

Add `--json` to any of them for the message that the API gives (`zeno docs api`).

`describe` lists the keys that the type takes, and marks each one that never reaches the pane because
Zeno uses it, by default or in your `config.toml`. The open window says which those are, so with no
window open none is marked. A shortcut that macOS catches for Zeno in every app is not marked either.
With `--json` they are in `hidden_keys`, which is left out when no window answers.

## Reading a list

`zeno pane read` gives what is drawn, cut to the pane's width. `items` gives what a list holds, one
line of JSON for each item its filter leaves:

    zeno pane items otter files --from 101 --limit 50

It prints 100 items unless `--limit` says otherwise, 512 at most, and the last line says how to read on
when there are more. The list's name can be left out when the pane has one list. It works while the
type's code is busy or broken. With `--json`, `matching` and `total` count the items with the filter
and without it.

## Making a pane of a type

    zeno pane new --type files.browser root=~/src

An app from before 0.41 cannot make one, so the command is refused and says to update the app.

The arguments are `NAME=VALUE`, and `describe` on a pane of that type lists them. A name given more than
once makes a list, where the type takes one.

**A `file` argument is a path**, in `pane new` and in `pane call` alike:

| Written | Names |
|---|---|
| `notes.md`, `/srv/notes.md` | a file on this machine, from your directory |
| `~/notes.md` | a file in your home on this machine |
| `devenv:/srv/notes.md` | a file on the attached machine `devenv`, as in `zeno cp` |
| `./devenv:/notes.md` | a file here whose name looks like the line above |

The type gets the machine and the absolute path. Nothing is copied, and the file need not exist. A
machine that is not attached is refused.

## Running a method

`pane call` waits until the method ends and prints its result: text as it is, anything else as JSON,
and nothing for a method that returns nothing. It exits 1 when the arguments are wrong, and when the
method says that nothing happened.

It stops waiting after 30 seconds and exits 4, while the method goes on. The message names the call's
operation. Call again with that `--operation` to wait for the same result, without running the method a
second time. Give an `--operation` of your own when you may have to retry:

    zeno pane call otter export to=report.csv --operation nightly-export

Exit 4 with another message means that the method was stopped partway, as by a reload of its plugin,
and part of what it does may have happened.

## Waiting without missing anything

`next-event` prints a revision and what happened, and ends. The revision marks a moment in the pane's
history. Pass it back as `--after`, and whatever has happened since is answered at once:

    zeno pane next-event otter opened --timeout 10m
    zeno pane next-event otter opened --timeout 10m --after REVISION

Without `--after`, it waits for what happens from now on. `zeno pane get otter --json` gives the
fields with the revision they were read at, so read first and then wait from there. Name an event or a
field to hear only of that one. `--timeout` takes a time such as `30s` or `10m`, and exits 5 when it
runs out.

**`missed` in place of an event means that something may have happened that nobody can tell you.**
The daemon restarted, or more happened than it keeps: the last 256 events of a pane, or 1 MiB of them.
Read the fields again and go on from the revision printed.

`zeno pane wait --until idle` is refused on a pane that runs no program, since it has no agent state.
Wait with `next-event` there.

## From a plugin or a program

In Lua, `zeno.pane.describe`, `zeno.pane.get`, `zeno.pane.items`, `zeno.pane.call` and the event
`pane.type_event` do the same (`zeno docs plugins`). `zeno.pane.call_latest` is for a pane that follows
another, such as a preview that follows a selection: when calls come faster than the method ends, only
the newest waits, and those between are dropped. The API has `pane.describe`, `pane.get`,
`pane.items`, `pane.call` and `pane.next_event` (`zeno docs api`).
