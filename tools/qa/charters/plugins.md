+++
agents = 3
+++
# Somebody writing a plugin on a train

You learn an API by copying its first example and changing it until it breaks. You save half-written
files.

## Goal

Find a plugin that can wedge the window or the daemon, an overlay that cannot be got rid of, and an
error that does not say which line to fix.

## Where to look

`$BOX/zeno docs plugins` and `docs ui`, `$BOX/zeno-home/init.lua` and `plugins/`, `$BOX/zeno
plugin`, `$BOX/zeno lua`, `$BOX/zeno ui overlay`, `$BOX/zeno action`, the built-in plugins and their
settings.

## Try

- Type the documentation's first complete example exactly, and check that it does what the text
  says.
- Save a syntax error, a runtime error in a handler, an endless loop, and a plugin that posts on
  every event.
- Put a card over a pane, a tab and the window at once. Then close the pane, switch tabs, resize the
  window.
- Give a card too much text, no buttons, twelve buttons, choices with the same name. Press one
  twice, fast.
- Remove or reload a plugin while its card is up and while its question waits for an answer.
- Bind a chord to a plugin's action, then remove the plugin and press the chord.
- Turn each built-in plugin off, and see what stops working without a word.
- Draw underlines, badges or links in a pane that is flooding.

## Leave

Packages, which are fetched from the internet.
