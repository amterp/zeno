# Mocks

A mock lets a person choose between several looks for one piece of Zeno's window, in Zeno itself:

    ./dev --mock <name>

A mock lasts only until its look is chosen, so there may be none open: `tools/mocks/` holds a directory for each one,
beside the `lib` they share.

That builds this checkout and opens its Zeno on sample panes, with a panel that lists the looks. The panel, or
`⌃⌥←`, `⌃⌥→` and `⌃⌥1` to `⌃⌥9`, flips between them while the window runs. A mock can have a counter too, such as how
many lights a look draws, which `⌃⌥↑` and `⌃⌥↓` or `--count N` change. The first look is always the one Zeno ships.

The core, the daemon, the terminals and the animations are real, and the theme and fonts are the ones in
`~/.zeno/config.toml`. The home is a temporary one, deleted when that Zeno quits. The settings are copied without the
machines, schedules, packages, plugins and harnesses, so a mock reaches no other machine and runs nothing of yours.
Files that the config includes are left out too, since they can hold any of those. A theme from a package needs
`--theme` with another one.

## Why the looks are written in the app

A look drawn somewhere else, such as a web page, has to be drawn again to build it, and the second drawing differs
from the one that was chosen. So each look here is a layer or a layout the app can ship:

1. The code for the piece asks its mock which look to draw. With no mock running the answer is nil, and it draws its
   own.
2. Choosing a look means moving its code out of `Sources/ZenoMac/Mocks/`, making it the default, and deleting the
   other looks and the mock. Nobody draws it again.
3. Before that work is done, compare the finished window with the picture kept from the choice.

Everything about mocks is inside `#if DEBUG`, so a release build has none of it.

A look only has to be right in the cases its sample shows. Increase Contrast, Reduce Motion and the light themes are
finished once a look is chosen, and `--theme` shows how it stands in another theme before that.

## Pictures and recordings

For a chat, a review, or an agent that cannot watch a screen, two forms open no window:

    tools/mock <name> --pictures out/     a PNG of each look
    tools/mock <name> --record out/       how each look moves

`--record` writes a directory for each look:

| File | What it is |
|---|---|
| `strip.png` | up to twelve frames in one picture, cut to the mocked piece, each under its time |
| `motion.gif` | every frame, cut the same way |
| `frame-001.png` and on | every frame, whole window |
| `motion.json` | the mean brightness of the cut area at each step, from 0 to 1 |

It prints the lowest and highest brightness too, so a glow that hardly changes shows as two numbers close together.
`--seconds` (3) and `--fps` (8) say how much to record and how finely. The frames are exact steps of the animation's
time, however long each takes to draw, so they show the shape of a movement and not whether it runs smoothly. Only Core
Animation's animations move in them; SwiftUI's are drawn at rest.

Both take `--look 3` for one look only, and `--step 1` to run the sample's `next` action once first, where it has one,
to show the piece in another place.

These are drawn by the app rather than by the window server, and that drawing ignores a layer's `shadowPath`: a glow
that the path widens is narrower here than on screen. Choose in the live window.

## Adding one

1. Write the looks in `Sources/ZenoMac/Mocks/`, as a `Mock` whose `redraw` makes the piece draw itself again, and list
   it in `Mocks.all`. Its `area` says where the piece is, which is what a recording is cut to.
2. Where the piece is drawn, ask for `Mocks.<name>.look` inside `#if DEBUG`, and draw as before when it is nil.
3. Write the sample as a Lua plugin, `tools/mocks/<name>/init.lua`. Its `build` action makes the panes, with the help of
   `tools/mocks/lib/scene.lua`. A `next` action is optional.

`Tests/ZenoMacTests/MockTests.swift` checks that every mock has a sample and starts on the look that ships.
