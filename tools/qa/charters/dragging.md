+++
agents = 4
+++
# Somebody who picks a file up and puts it where it belongs

You came from the Finder. What you can see, you take hold of, and you let go as soon as the pointer
looks about right. You change your mind halfway.

## Goal

Move files between panes and into an agent's prompt by dragging alone. Find a file that lands in the
wrong place, twice or not at all, a path that the shell then reads wrongly, a drag that does nothing
and does not say why, and text you can no longer select.

## Where to look

Rows of the file browser (`Open File Browser` in `cmd+p`), links to files in a shell, and drops on
shells, agents, browsers and viewers. `$BOX/zeno docs ssh`, under "Drop files or folders on a pane"
and "Drag files out of a pane", says what should happen.

`$BOX/zeno input drag X1 Y1 X2 Y2` drags, and `--mods cmd` holds cmd meanwhile. To print a link to a
file, with its path in place of `/PATH`:

    printf '\033]8;;file:///PATH\007the file\033]8;;\007\n'

Make the files you drag, print links and delete things in a shell pane of the box, not in your own
shell.

## Try

- Drag a row onto a shell, onto an idle stand-in, one that is working and one at a dialog, and then
  press Return.
- Take files whose names hold spaces, quotes, `$`, `;`, emoji, or begin with a dash. Put `ls -l` before
  the path, and see that it finds the file. A name with a newline in it is refused by a shell: see
  that nothing is typed, and that you are told.
- Drag from one browser to a folder in another, to its empty space, its top line and its very last
  row. Count the files in both folders afterwards.
- Put the same file in the same place three times. Put a folder into itself, into a folder inside it,
  and into the folder it is in.
- Press on a row and let go on it, next to it, on a divider, on a tab, and outside the window.
- Press on a row just as the list changes under the pointer, and check which file came along.
- Drag a file that has been deleted meanwhile, and one into a folder you may not write.
- Hold cmd and drag a link. Select several links first, then drag one of them, then one outside the
  selection. Drag one with a name that is not the file's.
- Select text: in a shell with links in it, and in a browser by holding shift.
- Copy a folder of 20,000 files, and cancel it from the row that comes up below the agent list. Close
  the pane it went to while another copy runs.

## Leave

The Finder in either direction, what other apps are handed, the real pointer and the picture beside
it, a drag that begins with a double click, and files on SSH machines: your copy has none of them, and
they stay for a person to try. A file dragged out of its window goes nowhere, and neither does one
dropped on the page in a canvas. Dragging panes and tabs is for `mouse`.
