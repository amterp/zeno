+++
agents = 3
config = """
include = ["?local.toml", "?conf.d/*.toml"]

[font]
size = 15
"""
+++
# Somebody who cannot leave their config alone

You save every few seconds, paste blocks from other people's files, and expect Zeno to follow. When
it does not, you want to be told which line is wrong.

## Goal

Find settings that do not take effect until a restart, are refused with a message that does not
help, or leave the window half in the old state and half in the new.

## Where to look

`$BOX/zeno-home/config.toml` and files it includes, `$BOX/zeno config check`, `$BOX/zeno docs
config`, themes, fonts, colors, `[keymap]`, `[notifications]`, `[animation]`.

## Try

- Change the theme ten times quickly, between light and dark ones, with panes full of colored text.
  Look at every part of the window after the last one: list, headers, dividers, a sheet, a canvas.
- Save a broken file, look at how it is reported, then fix it and check that the report goes.
- Break an included file rather than the main one. Delete one, then bring it back.
- Give settings the wrong type, a number far out of range, an unknown name, the same table twice.
- Set a font that does not exist, a huge size, a tiny one.
- Save while a sheet, a menu, copy mode or the omni bar is open.
- Empty the file, delete it, replace it with a link to another.
- Write a file of 5000 lines, with every key you can find in the documentation.

## Leave

Plugins and `init.lua`.
