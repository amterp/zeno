# muster

`muster` drives a Muster window from a script or an agent. Every command sends the same request
a keystroke sends, so anything a person can do to a window from the keyboard can be done from
here.

`muster --help` has the grammar. This says what the words mean.

## What a window holds

A window holds an ordered list of tabs and shows one of them, the way tabs work everywhere else.
A tab holds a tree of panes, and panes are where programs run.

A daemon owns the panes on one machine. One window can show panes from several daemons - a
laptop beside an SSH devenv - and a tab can hold panes from more than one of them, in one tree: a
devenv pane can sit below a laptop pane. `muster pane new --daemon` makes a pane on another machine
in a tab, and `muster pane move` puts one there.

Every tab is in exactly one window. A window lists its own tabs and no others, and `muster tab
move` hands one to another window. Any command works from any window all the same: one naming a
tab or pane another window holds is answered by that window.

Panes outlive the window: quitting Muster leaves the daemons running, and the agents in their
panes keep working - and the window keeps its tabs, so reopening it comes back to them, and
`muster` in a pane made before the relaunch reaches the window open now.

## Pane names

Call a pane by its callsign. Every pane gets one from its daemon when it is made: a short word
such as `otter`, `maple` or `cobalt`, which the agent list draws in blue at the start of the
pane's row and `muster window` prints at the start of its line. Every command that takes a pane
takes its callsign, and so does `msg post --to`. Renaming a pane does not change it.

A callsign is unique among one machine's open panes, and no two begin with the same three
letters, so three keystrokes say which one you mean. A daemon draws a callsign no open pane there
holds, and while others are free it passes over:

- one a pane on another machine the window shows holds, so a callsign means one pane across them.
  The daemon keeps the last such list a window gave it, so this holds for a pane `muster pane new`
  makes straight on the daemon too, such as a helper;
- one that appears in the pane's directory or in what its other panes and tabs are called, so
  `swan` is not drawn inside a project called swan;
- the callsign of a pane closed recently, so one still in somebody's messages does not reach a
  new pane straight away.

It never draws the callsign or the name of a closed pane that can still be reopened, which comes
back under its callsign (`muster docs agents`, "Bringing back a closed pane").

Panes made while their machines were not both attached to a window can still share a callsign,
and `otter@devenv` then says which, by the machine name below; a callsign two panes share is
refused, naming each one.

A pane can also be given a name, with `pane new --name` or `pane rename`, so a person can tell
agents apart. Commands take that too, after the callsigns. A given name need not be unique: one
several panes share is refused, naming each by its callsign. What a pane cannot be named is
another pane's callsign, which would always be matched first.

The id looks like `p1w3r07bsd`. Muster mints it rather than borrowing the daemon's own, it is
unique across every machine a window shows, and it is never given to another pane, where a
callsign is free again once its pane closes and can no longer be reopened. A pane reopened comes
back under its own id. A script that holds on to a pane should keep its id. `muster window
--json` carries all three, as `pane`, `callsign` and `name`.

Every command that acts on a pane takes `--pane`. Leaving it out means the pane the command is
running in, read from `$MUSTER_PANE`, and failing that the pane the window's keyboard is on. `pane
send` is the exception: it types, and a send meant for another pane must never land in your own, so
it needs the pane named, and `--self` asks for that default by name.
Giving it empty is not leaving it out: `--pane ""` is refused, as is an empty tab, `--daemon` or
`msg post --to` name, because it is nearly always a shell variable that was never set, and the pane
the keyboard is on is the worst place for that to land.

A verb whose only target is a pane also takes it bare: `muster pane close otter` is `muster pane
close --pane otter`, and so are `read`, `wait`, `restart`, `hide`, `show`, `quiet`, `reattach`,
`compaction`, `remove` and `reopen`. Giving both is refused. `send` takes it bare too, first:
`muster pane send otter 'go ahead' --enter`, and with `--pane` or `--self` every word is text.
`compact`, `rename`, `color` and `capture` read one word as their focus, name, color or file for
the pane they run in, and two or more as the pane and then that.

Muster sets three variables in every pane it creates: `$MUSTER_PANE`, the id, `$MUSTER_CALLSIGN`,
the callsign, and `$MUSTER_PANE_NAME`, what the pane was called as it was made. A program's
environment cannot follow a rename, so `muster window` says what a pane is called now. A pane
created by something else has an id and a callsign and can be addressed by anybody, but has
nothing in its environment - see `muster docs limits`.

## Tab names

A tab's name looks like `t1w3r07bsd`. The same registry mints it, on the same terms: unique
across every machine, so `muster tab focus t1w3r07bsd` needs nothing beside it. The leading
letter says which noun, so a tab's name can never be mistaken for a pane's.

The difference is that nothing tells a tab which tab it is: there is no `$MUSTER_TAB`. Muster
names a tab before it is made and passes the name in the request that makes it, as it does a
pane's. A tab holding panes on two machines is still one name, held on both daemons. To act on
the tab a
script is sitting in, read the name out of `muster window`, where every pane says which tab holds
it - see `muster docs limits`.

`muster tab focus` needs a name, because there is no "the tab I am in" to fall back on.
`muster tab rename` without one means the tab the window's keyboard is in, which is what the
menu item means, and `muster tab move` without one means the tab the window is showing.

## Tab and pane colors

Use `muster tab color <tab> <color>` or `muster pane color --pane <ref> <color>`. For example,
`muster tab color t1w3r07bsd blue` sets a tab's color, and
`muster pane color --pane otter '#a42e80'` sets a pane's color. Quote hex values in the shell.

The names `red`, `green`, `yellow`, `blue`, `magenta` and `cyan` follow the terminal palette.
A `#rrggbb` value supplies six hex digits in either case. Use `none` to clear a color.
The daemon keeps the color beside the tab or pane name, including across restart, reopen and
daemon replacement. `muster window` shows the saved value.

`pane color` can reach this machine's daemon with no window. `tab color` uses a window so it
can reach every daemon holding part of the tab.

Setting a color requires daemon protocol 1.18. A manual daemon replacement with an older
version can transfer the live sessions and drops their color records.

## Machine names

A machine's name is the `id` of its `[[daemon]]` block, and `local` when your config names
none. `muster window` lists each machine after the tabs, with its state, and puts the name at
the end of every pane's row once more than one machine is attached. `--json` carries it on
every pane as `daemon`.

`pane new` and `tab new` take `--daemon ID`, which says *where* rather than what to grow from -
so it ignores `$MUSTER_PANE` rather than sending the pane you are sitting in back to the machine
you were leaving:

    muster pane new --daemon devenv --run claude

On a machine already showing panes this splits the pane there the keyboard was last on. On a
machine showing nothing it opens the first pane there, which is the only reason the
flag exists: a pane's id is already a complete address, so the machine is worth naming only
when you have no pane on it.

That is the state a devenv is in the day you name it in your config, and the state your own
machine is in the moment you close its last pane. The window fills such a machine on its own
as soon as it says it holds nothing, so most of the time there is nothing to do; `--daemon` is
how a script says it outright, and how you ask again if a daemon refused.

Beside `--pane`, `--daemon` puts the new pane on that machine in the named pane's tab, which is
what right-clicking a pane and picking a machine does, to its right:

    muster pane new --pane p1w3r07bsd --daemon devenv --run claude

The new pane goes beside the named pane, on the side you asked for, whichever machine that pane
is on: a tab is one tree over every machine it spans, so `--down` from a laptop pane puts a devenv
pane below it.

## Which window

Every window of an app is a window of one process, which listens on one socket. `$MUSTER_SOCKET`
names it, and Muster sets it in every pane it creates, on an SSH machine as well as this one. Over
there it is a path on that machine, which the app's ssh connection carries back, so every verb
works from a devenv pane exactly as it does here. Without it, `muster` looks for the app listening
under `~/.muster/state`.

Remote SSH panes also receive `BROWSER=muster-open`, and `muster-open` is staged beside `muster`
in both `~/.muster/bin` and the daemon's data `bin/` directory. `muster open <url>` (and tools
that launch `$BROWSER`) sends `http://` and `https://` URLs back to the attached Mac window to
open in the system browser, showing a brief notice in that window and logging the pane and URL
origin in the run log. Other schemes (`file://`, `javascript:`, `ssh:`, custom schemes) and bare
file paths are refused.

The socket says which Muster, and the window is decided after that: `--window NAME` when it is
given; inside a pane, the window holding that pane's tab; outside every pane, the window in front.
A request naming a tab or a pane is answered by the window holding it, whichever that is. So from a
plain terminal, `muster window new` prints the new window's name and `muster --window window-3 pane
new` makes a pane there.

Only one app runs per install under one home: launching Muster again, with `open -n` or from
Finder, hands what it was asked to do to the app already running. Two installs - a development
build beside the release - are two apps with a socket each. With both listening, a change that
names its tab or pane goes to either, a change that names nothing refuses rather than guessing, and
`muster window` answers for both, headed by which app each answer is from. `muster pane read`
answers from the app holding the pane, and `muster daemons` answers for both. `--socket PATH` names one
outright.

`muster window list` lists the open windows under this `MUSTER_HOME`, marking the one this command
is running in, and `--closed` the closed ones. A Muster launched with a home of its own is not in
that list and is reached by spelling out its socket. `muster window new` asks the running app for
another window, waits for it to open, and prints its name: `window-3`. Its first tab is a new one
on the first machine here; `--daemon devenv` asks that machine for it instead, and `--tab
t1w3r07bsd` opens the window onto a tab that already exists, taking it from whichever window held
it.

`muster window reopen` brings back the window you closed last, and `muster window reopen
window-2` a particular one, each printing the name the same way. The two verbs differ in one
thing: a window you ask for holds nothing until it makes a tab of its own, and remembers it under
an arrangement nothing has ever held; a reopened window comes back to its own arrangement and the
tabs it kept. Going to one of its tabs, `muster tab focus <TAB>`, reopens a closed window too.

`muster window close window-2` closes a window as its close button does, and prints its name once
it is closed; with no name it closes the window this command is about. The last window open is
refused rather than closed, because closing it would quit Muster - `cmd+q` does that.

The workstation daemon can record `window new`, `window focus NAME` and `tab focus TAB` while the
app is off. The next attach shows the result. `window reopen` starts the app when it is off.
Every window open when Muster quits or crashes opens again at the next launch.

Names are not a window's: every window calls the same pane the same thing, because a name is the
daemon's. Tabs are a window's, and that follows from the daemon's rule rather than the window's -
one bridge may draw a pane, so a pane one window is drawing is a pane another cannot draw at the
same time. Which window holds each tab is written down in the install's state directory,
`~/.muster/state/<install>/holding/tabs.toml`, for the next launch to read.

A pane moves to another window with its tab, `muster tab move --tab <TAB> --window <WINDOW>`.
`muster tab reorder TAB --before ANCHOR` and `--after ANCHOR` change the order within a window.
Add `--window WINDOW` to place the tab in another window. Pane processes stay on their daemons.

Muster puts `~/.muster/bin` at the front of the `PATH` of every pane it makes, which is why
`muster` is there to run at all. That directory holds a link to the command belonging to the
running app, refreshed at every launch. A login shell rebuilds `PATH` from your profile
afterwards and can move it, so front is what Muster asks for rather than a guarantee. A profile
that drops it altogether, as Debian's does, still leaves `muster` at the end of the `PATH`,
which Muster appends once the profile has run; that is how a pane on an SSH machine finds it.

Outside a pane, add `~/.muster/bin` to your shell's `PATH`. If you still have a Homebrew link
to the CLI in `/Applications`, either command can drive your pane through `$MUSTER_SOCKET`.

## With no window

`muster window` (including `--watch`), the canvas commands, and the pane verbs below work with
no window open. The pane verbs are `new`, `rename`, `color`, `read`, `send`, `wait`, `compact`,
`compaction`, `restart`, `hide`, `show`, `adopt`, `quiet`, and `close`. The daemon owns the panes
and their contents. A pane shown or made with no window open joins the
next window that opens. When no window answers, these ask the
daemon holding the panes: the one `$MUSTER_DAEMON_SOCKET` names, which
every pane has, and otherwise this install's. That is what makes them work on an SSH devenv nothing
forwards a window to, and in a pane whose window has quit. They answer as a window would: the same
text, the same `--json`, the same exit codes, the same `--confirm` read-back and the same wait.
Panes are named as a window names them.

They fall back only when there is no window to ask: `$MUSTER_SOCKET` names one that is not there,
or with it unset none is listening, or every window there took the connection and did not answer
within two seconds - a devenv's forward of a laptop that is asleep. That last says on stderr which
window it passed over, or with `--json` says it in the answer's `note`, so the output stays one
document. A Muster named with `--socket` that is not there is refused, and so are two
apps with nothing saying which, a window named with `--window`, and a socket this process is not
permitted to open. `--no-window` asks the daemon even with a window open.

`muster window` says when the daemon answered: its first line names the daemon, and `--json`
carries `"answered_by": "daemon"`, which a window's answer never does. The daemon has no places,
no keyboard and nothing on screen, so those are left out rather than made up; a tab has no label
unless somebody gave it one, and the machine is called by its host name. The other commands use
the same output format as a window. The state watch reports terminal panes. A regular
`muster window` also lists canvases.

With no window there is no keyboard. Name a pane with `--pane` or `$MUSTER_PANE`. Muster looks up
that name among the panes of this machine.

`pane new` with no window splits the pane named, in its tab, and a window that comes back shows the
new pane there. `--hidden` puts it in a hidden tab of its own, starting in the named pane's
directory, and `--helper` or `--helper-of` makes a helper of a pane this daemon holds (`muster docs
agents`, "An agent's helpers"). With no pane named at all, as from a plain terminal, it gets a tab
of its own. It is told the `$MUSTER_SOCKET` of the command that made it, so it drives that window
once the window is back. `--focus` moves nothing, since there is no keyboard, and a pane on another
machine (`--daemon`) needs a window, which is what knows the machine by that name.

`canvas open` beside a named pane splits it on the local daemon. From a plain terminal it opens
a tab. Use `--tab` to choose a new tab from inside a pane. `--focus` and `--daemon` require a
window. See `muster docs canvas`.

Every other verb needs a window, and says so, except `muster msg`, which asks the daemon (`muster
docs msg`), and `harness install`, `docs` and `completions`, which ask neither. Arranging,
resizing, zooming and moving panes, and anything about tabs, is laying out a window's tabs, which
a window composes from each machine's copy of them, a tab's parts on several machines
included; focus, the asking chord, font, the sidebar and reload are about what a window shows;
and which window holds a tab is a window's record.
`muster daemons` is about the machine, so it answers with no window too: the CLI reads the records
under `~/.muster/state/daemons/` and dials each socket itself, and then cannot say which daemons a
window is using (`muster docs window`, "The daemons on this machine").
`muster upgrade` needs the app to start its bundled installer.

## Upgrading

`muster upgrade` and **Upgrade muster** in the app menu start the installer in a new tab on
the Mac. The CLI prints the pane's callsign. Read the result in that pane. Running the command
over SSH still upgrades the Mac, which updates the remote daemon when it reconnects.

The installer needs `gh` signed in to GitHub with access to `amterp/muster` and `rad` on the pane's
`PATH`. It checks for a newer release only when you ask. If the installed version is current or
newer, the app stays open. Otherwise the installer verifies the download, moves the old app
aside and opens the replacement. The daemon keeps your panes running through the swap.

Only a release installation at `/Applications/Muster.app` with the bundled installer can upgrade
itself. For a first install or to upgrade an older Homebrew build, run `./tools/install-release`
from a current checkout. See `muster docs limits` for version checks and rollback.

## Output

Plain output is for a person to read. `--json` answers the same thing for a program, and colour
goes to a terminal only - a pipe, a file, or `NO_COLOR` gets none. A refusal goes to stderr
either way, under `--json` as `{"error": "..."}`, so stdout holds the answer or nothing.

A few verbs have no page of their own, because `--help` says all there is: `muster pane rename`
names a pane, `muster tab close` closes a tab, `muster reload` reads the config again, and
`muster config check` says whether
every setting in it would apply, with no window (exit 1 when one would not), `muster sidebar` shows
or hides the agent list, `muster font larger`, `smaller` and `reset` size the text of the pane the
keyboard is on, and `muster completions <shell>` prints a completion script. `muster docs` lists these pages.

`muster zoom [REF]` toggles zoom on one pane. `muster zoom REF1 REF2 ...` zooms those panes
together and focuses `REF1` if the keyboard was outside the selection. The panes must be tiled
in the same tab. Use `muster zoom --add REF...` or `muster zoom --remove REF...` to change the
active tab's zoom, and `muster zoom --off` to show the whole tab again.

On macOS, Command-click sidebar rows or pane headers to select tiles in an unzoomed tab.
Shift-click a sidebar row to select a range in its tab. Press Command-Shift-Return to zoom the
selection, or Escape to clear it. A plain click on a pane's row or header clears the selection
and focuses the pane.

While zoomed, Command-click a sidebar tile in the active tab to add it to the zoom or remove it.
The gesture keeps keyboard focus where it is. Command-clicking the focused tile clears a
single-pane zoom. In a multi-pane zoom, Command-click leaves the focused tile in the zoom.
Choose **Remove from Zoom** to remove it and move focus to a remaining tile. **Add to Zoom**,
**Remove from Zoom**, and **Unzoom Tab** are available from pane and sidebar context menus and the
Omni Bar when they apply.

## Exit codes

| code | meaning                                       |
| ---- | --------------------------------------------- |
| 0    | it happened                                   |
| 1    | the window refused, and said why on stderr    |
| 2    | the command line was wrong                    |
| 3    | there was no window to ask                    |
| 4    | it was taken and never answered               |
| 5    | a wait ran out before its pane got there      |

They differ in whether the request happened, which is what decides whether to send it again.
A refusal will be refused again; no window may only mean Muster is not open yet, so 3 is the
one to retry on. 5 is `pane wait` giving up, and waiting changes nothing, so waiting again is
harmless.

**4 is the one not to.** The request reached a window, or the daemon behind it, and only the
answer went missing, so whatever was asked for may already have happened - a `pane send` retried on
a 4 is how a pane receives the same instruction twice. `muster pane read` says what a pane has on
it, and `pane send --confirm` asks the window itself rather than guessing out here. A
`--confirm` exits 4 as well when the pane changed without showing what was sent, which is how a
program that took the line and redrew looks: read the pane before sending it again.

`pane wait` exits 4 as well, when the daemon holding its pane stops answering: the window took the
wait and cannot say whether the pane got there. A wait changes nothing, so this 4 is safe to retry,
once `muster window` shows the daemon `connected` - before that, the wait ends the same way at
once.
