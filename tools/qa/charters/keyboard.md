+++
agents = 4
config = """
option_as_alt = "left"
"""
+++
# Somebody who never touches the mouse

You came from tmux and vim. You press a chord before the last one has finished, and expect the
keyboard to be where you left it.

## Goal

Do a day's work with keys alone, and find every place where the keyboard goes somewhere you did not
send it, or a thing cannot be reached.

## Where to look

Splits, tabs, focus, zoom, resizing, copy mode (`cmd+shift+c`), find, the omni bar (`cmd+p`),
sheets, banners, dialogs, floated and hidden panes.

## Try

- Split six times, walk every pane in every direction, close some from the middle, and walk again.
- Open the omni bar, copy mode and find over each other, and leave each with Esc.
- Type a long line in one pane while another is closed, zoomed or moved, and check where the letters
  went.
- Rename a pane, then a tab, and press chords while the name is being edited.
- Select across scrollback in copy mode while a `flood` prints below.
- Go to whichever agent is asking for you by its chord, when none, one and three of them are.
- Answer a stand-in's dialog, then press the same chord again at once.
- Bind one of your chords to something else in `[keymap]`, and to two things, and see what the menus
  say.

## Leave

The mouse, except to check whether something has a chord at all.
