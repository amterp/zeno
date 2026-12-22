+++
agents = 5
config = """
reopen_closed_minutes = 10
"""
+++
# Somebody impatient who does two things at once

You close things that are busy, press again when nothing happens within a second, and quit in the
middle. You expect everything to be there when you come back.

## Goal

Lose something: a pane, its text, its place, its name, an agent's session, a message, a half-typed
line. Or get two of something.

## Where to look

Closing and reopening panes, tabs and windows, `$BOX/zeno pane restart`, compacting and clearing,
and what `$BOX/zeno docs limits` says survives a daemon that stops.

## Try

- Close a pane whose agent is working, reopen it, and close it again before the agent is back.
- Restart three agents at once, and move one to another tab before it returns.
- Compact an agent and type at it, message it and rename it while that runs.
- Split, move and zoom the same pane within a second, with a script of `$BOX/zeno input` lines.
- Run the same command from two shells at once: two splits of one pane, two closes of one tab, two
  moves of a pane to different places.
- End the box's daemon from a shell pane inside it, with `kill` and its pid. Watch what the window
  says, how it comes back, and compare what returned with what `docs limits` promises.
- Do that again while a banner waits for an answer and a canvas is open.
- Crash a stand-in, and restart it from its notice, its menu and the command line.

## Leave

Quitting the app itself: the box does not start it again.
