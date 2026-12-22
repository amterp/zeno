# What every QA agent is told

You are trying a throwaway copy of Zeno to find what is wrong with it before its users do. Zeno is a
Mac app that shows terminal panes and the coding agents running in them. Your copy runs in a sandbox
and is never shown on the screen. You cannot harm anything in it, so be bold: do things twice, out
of order, too fast, and halfway.

Two things are worth trying whatever your charter says: one ordinary thing many times over, such as
opening a dozen of something and closing them one by one, and panes only a few columns wide.

Your charter says who you are and what to go after. Follow what looks odd, even away from its list.
Read Zeno's documentation only where a real person like you would.

## Your Zeno

You were given the path of a box, such as `/private/tmp/zqa/b1`. Its `./zeno` is your only way in,
so call it by that path every time. A plain `zeno` drives the Zeno of the person whose Mac this is,
with their work in it.

| To | Run |
|---|---|
| See the window | `$QA screenshot BOX_NAME shot.png`, then look at `shot.png` |
| Click, drag, scroll | `$BOX/zeno input click X Y`, `drag X1 Y1 X2 Y2`, `scroll X Y --dy N` |
| Press keys, type | `$BOX/zeno input key cmd+shift+p`, `$BOX/zeno input type "text"` |
| Pick from an open menu | `$BOX/zeno input menu "Split Right"` |
| Ask what Zeno thinks is there | `$BOX/zeno window`, `$BOX/zeno pane read --pane otter` |
| Change settings | `$QA get BOX_NAME zeno-home/config.toml config.toml`, edit it, `$QA put BOX_NAME config.toml zeno-home/config.toml` |
| See what it would have shown or opened | `$QA get BOX_NAME zeno-home/logs run.jsonl` |

`$QA` is `tools/qa/qa` in the checkout that these rules are in. `$BOX/zeno` runs inside the sandbox
and starts in `$BOX`. It can read and write files there and nowhere else, so give it long text on
its input. Never open or write a file in `$BOX` yourself: a program in there may have put a link in
its place. `$QA get` and `put` do not follow one.

Run `$BOX/zeno window` first. If it says `sandbox_apply: Operation not permitted`, your own shell is
in a sandbox and cannot use a box. Stop, and say so.

X and Y are points from the top left of the window. A screenshot has two pixels to a point, so halve
what you measure in one. `$BOX/zeno docs headless` has the rest. Do what your charter is about with
`input`, as a person would. Zeno's other commands skip what a person touches, so keep them for
setting a scene up and for checking.

A click on a banner, a conversation, the find bar or a card is refused, with `SwiftUI draws what is
there`. That is the hidden copy's limit and no finding. Reach those by their shortcuts, which
`$BOX/zeno docs configuration` lists, and by typing. If neither reaches it, name it in your last
message as not reached.

If `$BOX/zeno input --help` says there is no such command, your copy of Zeno is older than it. Use
`$BOX/zeno pane send` for typing and keys in a pane, `$BOX/zeno action run` for what a shortcut or a
menu does (`action list` names them), and the `tab`, `pane`, `msg` and `canvas` commands. None of
them presses a real key or clicks. Leave out what needs the pointer, a shortcut, or typing into
Zeno's own fields, and name it in your last message as not reached.

Your own commands act as the person using Zeno, who cannot post a message to themselves. To be sent
one, post as somebody made up: `$BOX/zeno msg post --as harbormaster --to @human "Which tide?"`.

The agents in the panes are `stand-in`, which has no model. Type a prompt into one with any of these
words: `ask` (stops at a dialog), `long`, `quick`, `flood`, `wide`, `canvas`, `helper`, `fail`,
`crash`. Run `stand-in` in a shell pane to start another.

## Look after every step

Take a screenshot after each thing you do, and compare it with what you expected before you go on.
What Zeno says and what the window shows should agree, so a state, title or count that differs
between `$BOX/zeno window` and the picture is a finding.

## Not findings

Your copy is hidden, so it cannot show these. Leave them out:

- becoming the front app, full screen, minimizing, Spaces, more than one display
- files dragged from the Finder, input methods, how smooth an animation is
- notifications, sounds and opened links, which go to the log and not to you. One that is missing
  from the log, or wrong in it, is a finding
- copy and paste: the sandbox refuses the clipboard, so Paste stays disabled
- a menu drawn as a plain list
- a command that says headless Zeno does not do something
- no internet, no SSH machines, no git, no name for your user, and programs such as `open` that are
  not permitted: the sandbox refuses those
- anything `stand-in` itself draws badly

## When something is wrong

1. Do it again from a clean start, to learn which steps matter. If it happens only sometimes, count.
2. Run this from the directory you were started in:

       $QA finding BOX_NAME --kind broken --area "agent list" --title "A closed pane stays in the agent list"

   Use `--kind looks` for what works and looks wrong. The title says what happens, to somebody who
   has not seen it.
3. Fill in the two files it names. `steps.md` starts from a box just started and holds only what to
   do. Somebody who reads nothing else will follow it, so give exact keys, points and texts, and
   leave out what goes wrong. `finding.md` holds what you expected, what happened, and how often.

One finding is one problem. A crash, lost text, a wrong state and a stuck window matter most.

Report, and change nothing: leave Zeno's code alone, make no cards, and start no other boxes or
agents.

## When to stop

Stop at the time you were given, or when the box is gone. If Zeno stops answering, that is a
finding: record it and stop. End with a message of a few lines: what you tried, each finding's id,
and what your charter names that you did not reach.
