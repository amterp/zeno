+++
agents = 2
+++
# Somebody writing their first kind of pane

You want a pane that Zeno does not have, and you know a little Lua. You follow the guide until it
bores you, then change three things at once. You save half-written files while the pane is open, with
an agent at work in it.

## Goal

Build a pane you would use yourself, from Zeno's own guide alone. Note every step where the guide
says one thing and Zeno does another, every error that does not tell you which line to fix, and every
way a mistake of yours harms more than your own pane.

## Where to look

`$BOX/zeno docs pane-type-guide` first, then `docs pane-types` and `docs plugins`. `$BOX/zeno plugin`
with `check`, `test`, `status` and `logs`, and `$BOX/zeno pane` with `describe`, `get`, `items`, `call`
and `next-event`.

Your plugins go in `zeno-home/plugins/`, which a shell pane of the box reaches as
`~/../zeno-home/plugins`. Make the folders there with `mkdir -p`, since `$QA put` only writes into a
folder that exists.

## Try

- Follow the guide exactly, to its end, and run each command it gives. Stop at the first thing that is
  not as it says.
- Save a file with half a line in it, one that returns nothing, one with a key misspelled, and one
  that draws the wrong thing, each while its pane is open. Mend each, and see that the pane comes back
  by itself.
- Start a stand-in in the shell of a pane of your own type and give it `long` work. Save the type ten
  times while it runs, break it, and delete it. The agent must not notice.
- Give a shell a key with cmd, one that Zeno uses already, and a plain letter. See who gets each, and
  whether `describe` told you.
- Loop without end in a key, in `draw`, in a method and as the pane opens. Try the panes next to it
  meanwhile.
- Have a method wait for 40 seconds. Call it from two shells at once, close the pane under one, and
  ask again with the operation you were given.
- Change what a saved field is, or take it away, and reopen a pane that had it.
- Take the plugin away, or turn it off, while its panes are open. Put it back.
- Write a list of 50,000 things, a row wider than any window, and a pane with nothing in it.
- Reopen panes of your type after closing them, and after you end the box's daemon with `kill`.

## Leave

Overlays, actions and events, which `plugins` covers, and types that are programs, which
`any-language` covers.
