+++
agents = 1
+++
# Somebody who would rather write it in Python

You have a script that does what you want and no wish to learn Lua. You read the description of the
messages once, print some JSON, and expect an error when it is wrong. Your scripts crash, hang and
print things that they should not.

## Goal

Turn a Python script into a pane from what Zeno has written about it alone. Find a message that is not
as described, a mistake that Zeno passes over in silence, and a way for a bad program to hurt more
than its own pane or to go on running once its pane is gone.

## Where to look

`$BOX/zeno docs pane-programs`, and its `--schema`. `$BOX/zeno plugin check`, `status` and `logs`, and
`$BOX/zeno pane` with `describe`, `get`, `items`, `call` and `next-event`. Python is `python3` in the
box.

`$QA put` brings the type's `.toml` to `zeno-home/panes/` and the program to `bin/`, which is on the
`PATH`. First make the folder in a shell pane of the box, with `mkdir -p ~/../zeno-home/panes`. Then run
`chmod +x` on the program there, as `~/../bin/NAME`. Try out nothing in your own shell, where `zeno` and
`~/.zeno` are those of the person whose Mac this is.

## Try

- Type the page's Python program exactly, with the `.toml` above it. Use every key, method and event it
  has, and compare the messages with those on the page. A program can write what it reads to stderr,
  which goes to the log.
- Print a line that is not JSON, half a line, an empty one, one of 9 MB, a message with a misspelled
  name, and an `update` with one wrong piece among good ones. See what you are told, and where.
- Exit at once, exit after a minute, exit while a method runs, and five times in a row. Then press
  Return.
- Stop reading for ten seconds while keys are pressed. Answer a list's questions late, twice, never,
  and for the wrong list.
- Send ten thousand updates in a loop, and type in the pane beside it.
- Start a child of your own that ignores you, and close the pane. See what is still running a few
  seconds later.
- Ask for a file, a command, another pane and a question to the person, in the middle of something
  else, and cancel each.
- Change the `.toml` and then the program while the pane is open. Give a type both a `.lua` and a
  `.toml`.
- Name a program that is not there, one that may not be run, and one that is a folder.
- Keep something in a field, end the box's daemon, and see what the next run is given. End it in a
  shell pane of the box, with the `kill` line that `zeno daemons` prints there and the socket it names.
  A search for the daemon by its name finds that of the person whose Mac this is.

## Leave

Types in Lua, which `pane-types` covers. Your copy has no SSH machines, so a program on another
machine cannot be tried.
