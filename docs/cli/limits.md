# What this cannot do

## With no window open, a pane has only its daemon

`$MUSTER_SOCKET` names the app that made a pane, and the pane outlives that app. When it has
quit and the same Muster is running again - relaunched - `muster` asks the new app instead, on
this machine and on an SSH machine alike, and the app answers from whichever window holds the
pane. With no app running at all, the pane's own daemon answers what it can in the window's
place: `muster window`, the canvas commands, and `pane new`, `rename`, `color`, `read`, `send`,
`wait`, `compact`, `compaction`, `hide`, `show`, `adopt`, `quiet` and `close` work on that machine's
own panes (`muster docs overview`, "With no window").

Plugin status, logs and management commands also work against the pane's own daemon. From an SSH
pane, the attached window relays plugin commands and `muster action run --daemon` to other daemons.
Those daemons need a window to receive the request.

On an SSH machine, a pane made by Muster 0.10.1 cannot tell one Muster's windows there from
another's, so with two installs forwarding to that machine its `muster` may reach the other's
window. A pane made since carries the install in the name it is told.

## What a canvas page can do

A canvas holds up to 4 MiB of Markdown, HTML, or image data. Under the default
`canvas_policy = "unrestricted"`, an HTML canvas is an ordinary web page: its scripts run and it
may load from and send to any host, so a document from a source you do not trust can send out
whatever it holds. It still cannot replace itself by navigating, open a pop-up window, or use the
camera or microphone.

A URL canvas shows a web page and navigates like one, with a strip of Back, Forward, Reload and
the address, and it keeps cookies between runs. It is not a browser: no bookmarks, history list,
password manager, extensions, tabs or downloads. Its page has no `window.muster`. On an SSH
machine, Muster forwards the page's own `localhost` port, and not a second port the page fetches
from. `open_urls = "deny"` refuses a URL given to `muster canvas open` and `write`, and does not
cover a URL canvas a program makes through the daemon's API. The pane's row in the agent list
shows the title the canvas was given, not the page's own. The strip, the forwarding line and a
person's clicks in a page were not run in a real window by the suite: its tests load pages in a
web view with no window, against a listener on 127.0.0.1.

That page also has `window.muster` (`muster docs canvas`), and so does every script it loads. A
script from anywhere can post a message to the opening pane's agent as the canvas and run any
plugin's action with arguments of its choosing. It cannot run one of Muster's own actions, post
as you, or post to a group the opening pane is not in. Its actions can target panes on the
canvas's or the opening pane's machine.

- Nothing limits how often a page posts or runs an action.
- A canvas can post to the pane that opened it over a daemon link. A named group must be kept
  on the opening pane's machine.
- Muster does not record that a page ran an action in its usage records.
- A canvas cannot be posted to. It is a member of no group, so a page learns of nothing unless
  its canvas is written again.

The rest of this section is about a canvas kept off the network: an HTML canvas under
`canvas_policy = "offline"` or `"no-scripts"`, and every Markdown and image canvas. The view blocks
remote resource loads, cancels navigation, and refuses frames and pop-up windows. An HTML canvas
under `"offline"` runs its document's scripts under WebKit's Lockdown Mode; under `"no-scripts"`,
and in a Markdown or image canvas, scripts never run. The load rules do not cover WebRTC, and
Lockdown Mode removes it, along with WebAssembly and WebGL. WebKit connects to a link's server
before it asks whether the navigation is allowed, so Muster turns that off with a WebKit switch
that is not public; on a macOS whose WebKit lacks the switch, these canvases show an error
instead of the page. DNS was not measured: a script can name a host, through a
`dns-prefetch` hint or a navigation the view refuses, and whether WebKit then looks that name up
is unknown. If it does, nothing Muster sets is known to stop it, and a page could put data into
the name it asks for. A person can select and copy a canvas's contents and open permitted links
through the system. The canvas has no editing controls or Find. Use `muster canvas write` to
replace its document and `muster canvas read` to get the original bytes. See the
[WebKit observations](../observations/webkit-21624.1.16.11.4.md) for the network behavior
measured on macOS 26.4.1.


## What `muster open` allows

`muster open <url>` (and `BROWSER=muster-open` in remote SSH panes) requires an attached Muster
window and accepts only `http://` and `https://` URLs with a canonical hostname, IPv4 address, or
IPv6 literal and no userinfo, whitespace, control, or invisible formatting characters. `file://`
URLs, bare local or remote file paths, `javascript:`, `ssh:`, `mailto:`, custom schemes, and
shorthand/non-canonical numeric hosts (such as `127.1` or `0x7f000001`) are refused.

From an SSH pane, Muster forwards HTTP(S) links to `localhost`, `127.0.0.1` or `[::1]` to
the Mac before opening them. The forward belongs to the calling pane, as for cmd-click.

Rapid opens are rate-limited (4 per 10 seconds per pane, 8 per 10 seconds globally) so a loop
cannot flood the browser. The Mac window shows a brief transient notice naming the URL origin and
capped source pane label, and logs only the scheme, host, and origin in the run log so query
tokens are not written to disk. Because `$MUSTER_PANE` is caller-supplied on the command socket,
treat the displayed URL origin as the primary cue rather than assuming pane attribution is
cryptographically authenticated. Set `open_urls = "deny"` in `config.toml` to refuse all `muster
open` requests (including those from attached SSH machines).

## What packages and attached SSH machines are trusted to do

**A package is code you run.** Once installed, a package's Lua plugins run inside your daemons and
can type into agents' prompts as Muster, its harness adapter helpers are executables, and its
harnesses and plugins are synced to every SSH machine the window attaches. With `auto_update = true`,
Muster updates and runs new commits at launch without you reading them first.

**An attached SSH machine is fully trusted.** `muster pane send` from a remote pane reaches shells
on the Mac, and `muster open` from any process on the SSH machine opens any `http://` or `https://`
URL in the Mac's browser unless `open_urls = "deny"` is set in `config.toml`. Attach only machines
whose users and processes you trust with local shells.

## A window that never answers costs two seconds a command

A socket can accept a connection with nothing behind it to answer. A devenv holds one for every
window forwarded from a laptop that has gone to sleep, since ssh on the devenv takes the
connection and waits for the laptop. So `muster` asks a window what it is showing before sending
it anything, and a window that has not answered within two seconds is passed over with nothing
sent to it: the daemon answers in its place and `muster` says so on stderr, or in the answer's
`note` with `--json`. While the laptop
sleeps, every command run on the devenv pays those two seconds. A verb only a window can carry
out - anything about tabs, a zoom, a pane put on another machine - has no daemon to fall back on,
so it gives a window ten seconds, which a window slowed by a loaded machine needs more than a
sleeping laptop does, and then exits 3 with nothing sent. A window that answers that first
question and then not the request itself is still exit 4, below.

## With the laptop gone, a group kept there is out of reach

Agents on a devenv keep working when the laptop holding the window is shut, asleep or off the
network, and so do groups kept on the devenv. A group kept on the laptop - every group made there -
is out of reach, and Muster does not move it to the devenv. What an agent on the devenv sees
depends on how the laptop went:

- **Gone**: Muster quit, or the ssh connection dropped. A post, join or leave in a group kept on
  the laptop is refused at once, exit 1, `unreachable`, naming the machine. A request the devenv
  carries to the human on the laptop is refused `human_elsewhere`.
- **Asleep**: the connection is still open and nothing answers. The same request waits before it
  is refused, exit 4, `unanswered`: 15 seconds for a post, 5 for a join or leave, a minute for
  what is carried to the human. It may have landed, so read `muster msg log` before posting
  again. Every such request pays the wait until ssh gives the connection up.

`read`, `log` and `wait` answer from the devenv's own copy meanwhile, and what was posted reaches
the devenv when the laptop is back (`muster docs msg`, "Without the link, nothing crosses").

## In an agent's sandbox, `muster` may reach no socket at all

Codex's workspace-write and read-only sandboxes refuse a command connecting to any Unix socket,
the window's and the daemon's alike. `muster` run there exits 3 and says the socket is there and
this process is not permitted to reach it, with the Codex setting that lets it through
(`muster docs harnesses`). It does not ask the daemon instead, since the same sandbox refuses that
socket too.

## An upgrade must be newer than the running daemon

Muster compares the three version numbers and ignores suffixes like `-dev`. If the app on disk
is older than the latest release but the running daemon is already at or ahead of it, the
installer refuses the swap. The new daemon could not take over those panes.

The installer keeps the previous app beside the replacement and prints its path. You can quit
Muster and move the previous bundle back. This restores the app only. The newer daemon keeps
running until it restarts, and restarting it ends its agents.

## A pane outlives the app that started it, and its permissions may not

macOS charges what a pane's programs ask for - an external drive, the Desktop, the camera - to the
app the pane's daemon was started from, and a pane keeps that app for as long as it runs. If the app
is later deleted, or moved where macOS cannot follow it, programs in the pane may be refused with
`Operation not permitted` and no prompt. On an external drive that looks like the drive failing.

An update that replaces Muster where it was does not cause this. Where it has happened, Muster starts
its daemon's successor as an app of its own, so panes made afterwards are not affected, and tells you
once which open panes still are. Nothing can change a running pane from outside. Either of these
helps:

- Put the app back where it was, if you moved it. This ends nothing.
- `muster pane close --pane otter`, then `muster pane reopen --pane otter`, which ends what the pane
  is running. `muster pane restart` is not enough: it keeps the pane's shell, and the shell keeps the
  app.

macOS can refuse to let the successor be its own app. Its log then says `daemon.own_app.refused`, and
new panes are affected too, reopened ones included. Put the app back where it was. If you cannot, end
that daemon with the command `muster daemons` prints, which ends what every pane is running, and open
Muster again.

`muster daemons` says when a daemon's own app is gone. Quitting the Muster that daemon belongs to and
opening it again asks the daemon to hand its panes to a new one, which ends none of them. A daemon can
refuse, and then keeps its panes. Muster does not ask a daemon newer than itself, which needs a newer
Muster, or one whose `socket` you named in the config.

## A pane restored after a daemon restart has to ask which window holds it

A daemon that restarts brings each pane back under its id, with a fresh shell, and gives it
`$MUSTER_PANE` but not `$MUSTER_SOCKET`: that names an app, and the app that asked for the pane
may be long gone. So `muster` run inside a restored pane knows which pane it is and not which app
to tell. It asks every app it finds - the ones in Muster's state directory, and on an SSH machine
the windows forwarded beside the pane's daemon - what each is showing, and goes to the one holding
the pane. The same goes for a pane whose `$MUSTER_SOCKET` some program cleared. With several
answering and none of them holding the pane, pass `--socket`.

## A pane is not told which tab it is in

`$MUSTER_PANE` says which pane a command is running in; there is no `$MUSTER_TAB`, because
nothing has to tell a tab which tab it is. So a script that means "the tab I am in" reads it
out of the window rather than out of its environment:

    muster tab rename --tab "$(muster window --json | jq -r \
      --arg me "$MUSTER_PANE" '.panes[] | select(.pane == $me) | .tab')" 'the build'

`muster tab rename` with no `--tab` is not that. It means the tab the window's keyboard is in,
which is what a chord means and is a different tab whenever the keyboard is somewhere else. A name
that starts with a tab's name, as in `muster tab rename t29vgmaqym notes`, is refused with no
`--tab`, since it is nearly always the tab that was meant; `pane rename` refuses a pane's id the
same way.

## A read stops at 4 MiB

`muster pane read` answers with everything a pane still holds, as far back as its scrollback goes,
up to 4 MiB of text: the most the daemon puts in one answer. A pane holding more comes back as its
newest 4 MiB, and `truncated` in the `--json` answer is the only thing that says the oldest rows
were left out. A caller that reads the text and not that flag will conclude it has seen the whole
pane. Rows the pane has already trimmed off the top of its history, at the scrollback limit
(`scrollback_bytes`, 50 MB by default), are gone for every read and do not set `truncated`.

`--rows N` is a count of rows the pane printed, counted back from the last row with anything on
it, so the blank space under a quiet pane is not rows to it. The daemon counts them and sends only
those, so a small count costs a small answer however much the pane holds. A daemon older than the
window sends the whole history instead, and the window takes the last N itself: the same answer,
at the cost of the history on the wire.

## `--turn` is placed by the screen, and says when rows have moved under it

`--turn` starts at the first row that no longer reads as the screen did when the agent went to
work. The daemon numbers a pane's rows from the start of its history, so a row keeps its number
as the history above it is trimmed at the scrollback limit, erased, or cleared, and a long turn
still starts where it did. Two things do move rows: a change of the pane's width rewraps them, and
a clear of the screen that keeps its history takes rows out from under it. Either can put the
read's start after the turn's real one. The daemon notices both - the pane's width, and the rows
above the screen no longer reading as they did - and the read then comes back with `truncated`
set, so a caller knows the top may be missing and can read `--rows` for more. So does a turn whose
first rows were trimmed along with the history, and a turn longer than 4 MiB, which comes back as
its newest 4 MiB.

The numbering is carried to a newer Muster's daemon that takes the pane over, and starts again
only where the pane's history does: after a daemon restart, or while a program holds the
alternate screen, which keeps no history. The daemon learns where a turn began as it sees the
agent go to work, and keeps it in memory: a pane taken over by a newer Muster has no turn to read
until its agent next goes to work, and a
daemon older than `--turn` refuses rather than answering with something else. So does a window
older than it, which says to read with `--no-window` until it is updated.

## Typing into a pane: a send that exits 0 was queued, not necessarily received

This is about the keyboard. To tell an agent something, post it a message
(`muster docs msg`): it arrives whole, and the post says whom it woke.

`muster pane send` exits 0 when the pane's daemon queues the text. A program may ignore queued
text or leave it sitting in its prompt.

A **dialog or a menu reads keys and ignores text.** The text goes to the pane as a paste, and the
select lists in Claude Code's and Codex's dialogs redraw unchanged when pasted at, digits and
letters included. `--key` presses keys, which they do read; Return, from `--enter`, was always
one.

For an immediate send, the receiving daemon checks the terminal's **canonical mode** setting
before queueing text. Programs such as `cat` and shell scripts using `read` often use this mode.
The daemon refuses the whole send if a line exceeds the kernel's input buffer. Including the
terminator, the limit is 1,024 bytes on macOS and 4,096 bytes on Linux. Ask the receiving program
to read a file for longer lines, or pass `--force` to bypass the check. With `--force`, macOS can
discard a line whole and Linux can truncate it even when the screen echoes the text. Programs
reading in raw mode keep the usual send limit.

The check covers lines in the supplied text. A partial line already waiting in the terminal
can still contribute to an overflow. If an older daemon cannot check canonical mode, or a pane
is holding input behind an image paste, a potentially oversized send needs `--force` or a retry
after the upgrade or image paste.

Each compaction focus and follow-up prompt accepts up to 64 KiB. A focus must fit on one line.
Multiline follow-ups require the agent to enable bracketed paste.

And a **harness that reads the text as a paste** may leave it unsubmitted. `--enter` presses
Return, and whether Return submits is the harness's to decide: Claude Code has been measured
taking 1583 bytes on one line as `[Pasted text #2]` and sitting there until a person pressed
Return. Muster cannot fix that from here and will not special-case one harness. A send with
`--when-idle`, and a first prompt from `pane new --prompt`, are typed by the daemon, which looks
at the prompt again afterwards: when it holds only a bracketed placeholder shorter than the text,
such as `[Pasted text #2]`, it presses Return again, at most as often as it does for a line left
unsent. The 30-minute and 10-minute limits on how long those wait are the daemon's, and are not
configurable.

`--confirm` is what to reach for when it matters. It reads the pane just before the send and again
after it, and exits non-zero unless the text shows more times than it did before, so a discarded
line, and a dialog that ignored a paste, become refusals rather than successes. Text the pane
already showed confirms only a send that changed the pane: a `p` sent to a Codex approval prompt
was confirmed by its own `(p)` before this compared. Short text such as a `y` shows many times in
the rows read, and an agent printing after it scrolls old copies away as fast as it adds new ones,
so for text that was already there a changed pane still showing it counts as arrived - which, as
for keys, says the pane changed rather than that the text changed it. A send of keys or Return alone has no text to find, and is confirmed
once the pane changes at all - which says the pane changed, not that the key changed it, since an
agent at work changes its pane on its own, and a dialog changes it while it is still drawing.
Claude Code's plan dialog has been measured ignoring a Return for up to about 100 ms after it
draws, so a key sent as it appears can pass and be ignored; `pane wait --until blocked` answers only once a dialog has read blocked for 300 ms,
which is past that. A send is taken before the pane can have drawn it, so the read is retried for
up to a second. A text-only send that is visible answers on its first read. A send with
`--key` also waits for the pane's visible text to settle, as it does without `--confirm`.
Confirmation proves that text reached the pane. A line waiting in the input box counts just as a
submitted line does.

**A send `--confirm` cannot see exits 1 or 4, by what the pane shows.** Exit 1 is a refusal the
pane proves: nothing on it changed, as when a dialog ignores a paste, or only the start of the
text arrived, as when a terminal in canonical mode discards a long line. Sending again, or as
keys, is safe. Exit 4 is a pane that changed without showing the text. A program that takes a
line and redraws looks like that - Codex exiting to its shell on `/quit`, a `/compact` leaving the
prompt empty, a prompt submitted with `--enter` - and so do a harness that folds a long paste into
a placeholder and a busy agent drawing over its input. The text may have been taken, so read the
pane with `muster pane read` before sending it again. A pane that cannot be read back exits 4 too.

Newlines are safe to send. Muster hands the text to the daemon on the verb it encodes against
the pane's live modes, so a multi-line message reaches a harness fenced as one paste rather
than as a submission per line.

`--file` and `-` drop every trailing newline, as command substitution does, and keep the ones
inside the text. A request carries at most 8 MiB, so a larger file is refused with exit 1 before
anything is sent; send a line pointing at the file instead. Only a hyphen standing alone reads
stdin, which leaves one way to send a lone hyphen: `printf - | muster pane send otter -`.

## A stuck pane drops pointer input, and keeps everything else

While a pane reads `stuck`, the clicks, wheel turns and pointer moves sent to it are dropped
rather than queued for its program, and so is pointer input already waiting in Muster's queue for
it when it went stuck. A wheel turn is stale within a second: replayed at a program that recovers
it scrolls whatever is drawn by then, and once the program exits, its shell reads the reports as
typed text. Keys, pastes and `pane send` text still wait for the program, since a person may mean
them. What already sits in the pane's terminal stays there too, pointer reports included, because
nothing can pick those out of it; `muster pane restart` throws all of it away before it ends the
program.

On Linux, about 4 KiB of pointer reports queued after unread keys can hide those keys from the
count Muster uses to detect a stuck pane. Muster can miss the hang until a fresh keystroke
leaves typed input at the end of the queue.

## A restart types its resume at the pane's shell

`muster pane restart` types the resume into the shell the agent leaves, so it needs that shell to
take a line. It waits for the shell to say it has drawn its prompt, which Ghostty's shell
integration does in bash, zsh and fish, or for 300 ms of quiet from a shell without it, at most
five seconds, then types anyway; a shell that is still starting reads the line once it is ready.
An agent that is the pane's own process, rather than a program its shell started, is refused,
since ending it would end the pane.

`--env` reaches the resumed agent, and its resume keeps the variables for a later daemon restart
or reopen. Nothing else the agent's environment holds is kept: an agent started by hand with a
variable comes back without it. To make one last, start the agent through a wrapper that sets it
and names its own resume in `MUSTER_RESUME` (`docs/configuration.md`), or set it where the daemon
starts.

Anything typed into the pane while a restart is under way is thrown away, and so is what waited
unread for the agent when it began. An agent comes back with the flags it was started with, less
what would start a session of its own. When a word in them could be a prompt, only the flags its
manifest keeps go along, its model among them, and its row's `resume` in `muster window --json`
says so before you restart it.

## A message wakes an agent in a pane only at an empty prompt Muster can read

`muster msg post` wakes an agent in a pane by typing one line and a Return into it, and the
daemon types only into a prompt it has just read as empty (`muster docs msg`). Three things
follow that a sender has to plan around.

**Only Claude Code, Codex, OpenCode and Antigravity are rung.** Reading an empty prompt needs a rule
in the harness's manifest, and only theirs have one (`muster docs harnesses`). An agent of another
harness in a pane is not woken: the post says `its prompt cannot be read`, and exits 6 if nobody
else heard it.
Tell that agent with `muster pane send`, or have it run `muster msg read` on its own.

**An agent at a dialog is not rung until somebody answers it.** A permission prompt, a trust
dialog or a menu is not the prompt, and the doorbell never presses Return there. The post says
`rung once idle`, and the ring waits as long as the dialog does. `muster pane wait --until
blocked` or `muster window` says that it is waiting on you, and `muster pane send --key` or
`--enter` answers it.
A draft left in the prompt holds the ring the same way, until it is sent or cleared.

**The check comes just before the write, not with it.** A dialog drawn, or a key pressed, in
between gets the line and its Return. And a screen that a harness's rule wrongly reads as its
prompt - a new dialog drawn above an unchanged prompt box - is rung as one. "woke" says the line
was typed, not that the agent read it; its reply is what says that.

## Claude Code's Heads up notice is rung through

A `Heads up` or `You should know` notice drawn above Claude Code's prompt does not stop Muster.
The prompt under it is still the agent's prompt, which a person can type into while the notice
shows, so message wakes and compactions are typed there as at any idle, empty prompt, and the
notice stays on screen for whoever looks. Nothing reads its text or dismisses it.

Whether the notice can swallow a ring's Return was never recorded. A ring whose text is still
alone in the prompt has Return pressed for it a few more times, without being typed again;
`muster docs msg` has the rule.

## A non-zero exit does not always mean nothing happened

Exit 4 is a request that was taken and never answered. Either the window never answered, or it did
and said its daemon never answered it - the window gives a daemon ten seconds, and a machine loaded
enough carries out the request and answers after that. Both ways the request is on the far side, so
whatever was asked for may already have happened and only the reply went missing - which is why it
is a code of its own rather than filed under 3, "there was no window to ask", or 1, a refusal.
Retrying a 4 is how a pane receives the same instruction twice, and it has: an agent driving other
agents got one timeout on a message that had arrived, resent, and left the receiving harness with
six copies of one instruction to reconcile.

A `pane new` or `tab new` that exits 4 may still have made its pane. The window mints a pane's id
in the request that makes it, so a pane that was made has its id from the start: the exit 4
message says that id, under `--json` as the error's `pane`, `muster window` lists the pane
under it, and the pane has the same one in its own `$MUSTER_PANE`. So a caller can look for the
pane, or end it with `muster pane close`, rather than make a second one.

What to do instead of making the request again: `muster window` shows whether it happened, and
`muster pane read --pane X` shows what is on a pane. What proves a request did *not* happen is
only exit 3, where the request was written to no window: none was there, or none answered when
asked what it is showing.

Whether or not a window answers, the pane's daemon types the send and answers, by the step the
API's `pane.send` types by. Exit 0 says the daemon queued the text for the pane's program, which
is not proof that the program took it. Exit 1 says nothing was typed, and the message says why:
the window is not connected to that daemon right now, the pane's agent is restarting, or its
program has stopped reading and the daemon already holds as much of its input as it will. So a
send that exited 1 is safe to send again once the reason has passed. Exit 4 says the send went to
the daemon or the window and the answer was lost, so the text may be on the pane: read it before
sending again. `--confirm` is what turns a 0 into proof, by reading the text back off the pane. A
daemon older than 0.27 answers no send, so against one a send exits 0 even when nothing was typed.

A window is slow to answer for reasons that have nothing to do with the request - a loaded
machine makes every one of them slower, and a devenv is a round trip away - so a 4 says more
about the moment than about the command.

## A directory for a pane on another machine has to be spelled out

`--cwd` takes a relative path and resolves it against the directory `muster` is running in,
which is a directory on this machine. So `--cwd ../other` beside `--daemon devenv` is refused
rather than resolved: the pane is going somewhere this command cannot see the filesystem of, and
often somewhere running another operating system. Give that machine's own absolute path.

When `pane new` will run on another machine, the window also requires that machine's absolute
path. When the pane will run on the caller's machine, a relative `--cwd` means a path from the
directory where the command ran.

A path is tidied lexically, so `..` steps are worked out without asking the filesystem. That
matches what a shell's own `cd ..` does, and differs from `realpath` where a symlink is in the
way.

## There is no search

`muster` cannot search a pane. The window can, from `cmd+f`, but that is Ghostty's own search
running in the pane's surface, which lives in the window and which nothing out here can reach.
What `muster` has instead is `muster pane read`, the pane's history as the daemon holds it, and a
caller can search that text itself.

## A pane's callsign is not completed

A pane's callsign or name (`muster docs overview`) is typed in full: the shell completion `muster
completions` writes knows the commands and their flags, and nothing about the panes open now. No
two callsigns begin alike, so that three letters will say which once completion does.

`$MUSTER_PANE_NAME` is what a pane was called as it was made. A program's environment cannot
follow a rename, so after one it is out of date; `muster window` says what the pane is called now.
A command given a name the pane had before is refused, saying what it is called now, rather than
reaching it: another pane may have taken the name since. `muster msg post --to` and `group add`
answer the same way, once no machine linked to this one has an agent by that name either.
`$MUSTER_PANE` holds the pane's id, which no rename changes, and its callsign answers through a
rename too.

## Closing with no --pane closes the pane you are in

`muster pane close` acts on the pane it is running in unless told otherwise, like every other
command here - which kills the shell that ran it. It is listed here because it is the one
command whose default destroys something. It does not ask first, which the window does for a
pane that runs an agent: an agent drives this verb, and nobody is there to answer.

It reaches a pane wherever it is, including one in a tab the window is not showing. That used to
be refused, and the rule stopped being usable when a window came to show one tab at a time: every
pane but the handful on screen is in a background tab, so refusing them would refuse nearly every
`--pane` a script could name. What it still refuses is a pane in a session this window is not
attached to.

`muster tab close` is the same verb one level up and follows the same rule. It ends every pane
in the tab in one request, and it reaches any tab the window holds. With no `--tab` it closes the
tab the keyboard is in, which is what the menu item means.

## A reopened pane keeps its conversation and its scrollback, not its screen

`muster pane reopen` starts a closed pane again in a new terminal, so what was on its screen is
gone and its screen starts blank. What comes back is what its daemon wrote down as it closed: its
id, callsign, name, directory and place, its scrollback unless `persist_scrollback` is off, and the
session its agent's harness reported, which the harness resumes with the conversation in it. A program without a harness resume can register an
OSC 7577 resume. It comes back if the owning daemon's current [`resume.toml`](../configuration.md)
allow the saved command and its directory is available. In other cases a pane starts a shell.

`muster pane restart` restarts an agent using its harness resume. Daemon restore and pane reopen
are the operations that use OSC 7577. A live daemon replacement keeps the existing program and
its resume registration on the same PTY.

A pane that closed out of a tab spanning machines comes back in the original tab when the window
still holds it and its machines answer. If a machine is unreachable, the pane opens in a tab of
its own and Muster names the machine in its notice. Reopening with no window also uses a tab of
its own when the pane's daemon cannot put it back into the shared tree. A parent
reopened takes back only its helpers on its own machine; a helper on another machine stays listed
as its parent's and goes on asking for you, as it did once its parent closed.

## Reattaching takes the pane from whatever is drawing it

`muster pane reattach` asks for a bridge, and a bridge asked for after the first one takes the
pane over rather than being refused. That is the whole point when the thing holding it is a
bridge whose connection died without the daemon noticing yet. But the daemon lets one bridge
draw a pane at a time and does not distinguish, so whatever else holds it loses it: a Muster
window that has not yet heard the pane's tab moved away from it, say. That one says so and stops
drawing the pane; nothing is lost.

What it cannot do is anything about the machine. It asks this window for a bridge and reaches no
daemon, so a pane on a devenv you cannot currently reach gets a bridge that fails the same way the
last one did. It also does not restart an agent: a pane whose program exited is showing an ended
process, not a dead bridge, and a fresh bridge draws exactly the same thing.

A pane no machine this window follows holds is refused rather than counted, because there is no
request on its way that could make the id right a moment later.

## A closed window comes back by name, as the latest, or through one of its tabs

`muster window reopen`, and Reopen Closed Window in the menu, bring back the most recent window
no live window is holding, and `muster window reopen window-2` brings back that one. A window
keeps its tabs while it is closed - its agents are still running - so whichever window comes
back, it comes back to its own tabs.

A window is closed only when somebody closes it: Close Window, `cmd+shift+w`, its close button, or
`muster window close`. Closing the last one quits instead - `muster window close` refuses it - and quitting closes nothing - every window open at a quit, or
a crash, opens again at the next launch.

A particular closed window also comes back when you go to one of its tabs. `muster window` lists
a closed window's tabs under its name, `window-2 (closed)`, and `muster tab focus <TAB>` naming
one of them reopens that window onto it; so does clicking a notification about an agent there. A blocked agent in a
closed window's tab is announced by the window that was in front most recently.

Arrangements are kept for the last twenty windows. A tab whose window's arrangement has gone joins
the window in front, because nothing could reopen onto it any more.

## Every tab is in exactly one window

A window lists the tabs it holds and no others, and no tab is in two windows. Only one bridge may
draw a pane, so a tab two windows both listed would be one whose panes the second window took
from the first at a click. A tab made from a window is that window's. A tab no window holds joins
the window that was in front most recently, of the ones attached to that tab's machine.

So the agent list, ⌘1 to ⌘9 and `next_tab` are about this window's tabs only. The rest are under
their own window in `muster window`, and every verb still reaches them: a request naming a tab
another window holds, or a pane in one, is answered by that window, and `muster tab focus` brings
that window forward. So does clicking a notification, whichever window macOS
hands the click to. Questions are answered by whichever window was asked.

`muster tab move --tab <TAB> --window <WINDOW>` hands a tab to another window with every pane in it
still running, and without `--window` it brings the tab here. Move Tab to Window in the Tab menu does
the same. Dragging a tab's caption in the agent list reorders tabs within the window or moves the tab
into another window at the dropped position, through the same path as `muster tab reorder`. Every tab
has a caption, including when the window holds only one. Pane rows can be dragged within their window.

So `muster window new` is not a way to look at the same agents twice: the window you ask for holds
nothing until it makes a tab of its own.

The daemon on this machine keeps the same account, and once it holds a window its account wins
over that window's arrangement file when Muster next attaches. Quitting waits up to a second for
the daemon to take the last changes. A Muster that is killed, or whose daemon was unreachable at
quit, can therefore come back showing the tab it showed a moment earlier.

A window moved within two seconds of a display being plugged in or unplugged is taken as macOS's
own rearranging: its position is kept for the next launch and is not recorded at the daemon until
you move the window again.

Which window holds each tab is written in `~/.muster/state/<install>/holding/tabs.toml`, for the
next launch. Deleting it while Muster runs costs nothing, because the app writes the whole of it
back at the next change. Deleting it while Muster is not running costs the closed windows their
tabs, which then join the window in front.

## Outside a pane, a change that names nothing reaches the window in front

Every window of an app answers on one socket, so a caller outside every pane reaches the app and
nothing says which of its windows is meant. A change that names no tab or pane - `pane new` with
no `--pane`, `focus`, `zoom` - goes to the window in front, which after `muster window new` from a
terminal may not be the new window: macOS does not always bring a window forward while another app
is active. Name the window with `--window window-3`.

## Two installs under one home are two apps

A development build beside the release is a second app, listening on a socket of its own. A
caller inside a pane reaches its own app because `$MUSTER_SOCKET` says which. A caller outside
every pane has nothing to go on, so with both running a change that names no tab or pane refuses
and names the sockets that answered. Pass `--socket` to pick one. A change that does name one goes
to the app holding that tab or pane, which each app says when asked what it is showing; when none
holds it, it goes to whichever answered first and is refused there.

Questions do not refuse. `muster window` answers for every app that is listening, because naming
none of them is what "what is everything doing" means. Its output grows a heading per app when
more than one answers, and `--json` becomes `{"windows": [...]}` with each app's ordinary answer
inside - so `.windows[].panes[]` reads across all of them. With one app running, it is exactly what
it was.

`muster pane read --pane P` answers from the app holding `P`. A `pane read` naming no pane, and
`muster daemons`, are asked of every app the same way, and cannot yet show what more than one of
them answered: each heading is followed by the words `a pane's text` or `a list of daemons`, and
`--json` puts them under `unreadable`. Pass `--socket` to read one app's answer. `muster window
--watch` refuses outright with two apps listening, and names the sockets;
`muster pane wait` goes to the app holding the first pane it names.

## On an older daemon, a zoom fills the tab only from the part with the keyboard

A zoom fills the whole tab, whatever machines its panes are on, and the pane the keyboard moves to
fills it next. A tab whose machines all run a muster-daemon older than this Muster is the
exception: each machine records the zoom on its own part, so moving the keyboard to another
machine's pane while one is zoomed - from the agent list, or with `muster pane focus` - brings
that part back beside the zoomed one, which then fills only its own part.

Zooming two or more panes together requires protocol 1.23 on every reachable daemon that can
write the layout. If a spanning tab includes an older daemon, Muster names it in the refusal.
When every daemon that can write the tab runs an older protocol, a foreground split still works
and the single-pane zoom follows the keyboard to the new pane.

## A zoom with nothing to zoom still succeeds

`muster zoom` in a tab holding one pane exits 0 and changes nothing you can see. A single pane
already fills the tab, so there was nothing to hide and nothing went wrong. A change a daemon
would not make does exit non-zero with what it said on stderr.

## The window's answer is a mirror

Everything `muster window` reports is Muster's picture of each daemon rather than the daemon's
own answer. `daemons[].state` says how much of that picture to trust.

## `since` is unknown when the daemon did not see the state begin

A pane's `since` is when its daemon saw the agent enter its state, so every window and `muster
window` with no window open give one pane the same time. A daemon that did not see the state
begin has no time to give: an agent a restart resumed was already in its state before the new
daemon started, and a daemon from a Muster older than this keeps no times at all. With no window
open, such a pane shows no time and its `since` is `null` until its state next changes. A window counts from
when it first saw the pane instead, so two windows can give such a pane two different `since`
values.

The times are by the clock of the machine the pane is on. A devenv whose clock runs ahead of this
machine's shows its panes as held for `0s` until the gap has passed.

## A watch hears nothing about a stale daemon's panes

`muster window --watch` and `muster pane wait` are told what the window is told. While a daemon is
`stale` - a dropped VPN, a devenv restarting - the window hears nothing about its panes, so neither
does a watch. A watch prints a line when the daemon goes stale, then each of its panes as
`unreachable`, and the same again when it is back; a wait on one of its panes exits 4, however
briefly the daemon was gone. When the daemon comes back,
a pane that changed during the gap is heard as one change, with the time its daemon saw it, and
anything it did in between - a finish followed by new work - is not heard at all. If the
window quits, a watch ends with exit 3.

`pane new` and `tab new` print a pane's callsign once the window has heard of the pane, so the
next command can name it. A wait on an id or name no pane has is refused at once.

A wait on `--context` is met only by what an agent's adapter reports. A harness with no adapter
never reports its context, and Muster cannot tell that apart from one that has not reported yet, so
such a wait is not refused: it says on stderr that the pane has not said its context, and goes on
waiting for whatever else it was asked, its `--until` states or its `--timeout`.

## A nested agent's reports and reads are refused only when it runs apart

Every process started in a pane inherits `$MUSTER_PANE`, so an agent that the pane's agent starts -
a `claude -p` from Claude Code's Bash tool, a `codex exec`, an agent in a tmux server started
there - has hooks that report into the pane. Muster refuses such a report when the process that
sent it sits below an agent running outside the process group the pane's own agent runs in, which
is where Claude Code's Bash tool and Codex's shell put what they run. A harness's own helper is not
an agent here: Codex on Linux runs each command under its sandbox, which is the codex binary under
another name in a group of its own, and its manifest's `helpers` lists that name, so the agent's
own report from its shell still counts as the pane's. A helper Muster has not been told about makes
that agent's own reports read as a nested agent's. It cannot tell a nested agent that stays in that
group from the pane's own, and takes its reports as before; nor can it tell anything about a
sender it cannot see, so it takes those too. `env -u MUSTER_DAEMON` in front of the nested command
keeps its hooks quiet whatever Muster can tell.

Muster tells a nested agent's `muster msg` apart the same way, once it has identified the pane's
own agent and the process group it runs in; until then a nested agent's msg requests are taken as
the pane's, as its reports are. Told apart, its posts are the pane's, since it speaks for the agent
that started it, and its `read` and `wait` are refused: taken, a read would hand the pane's
messages to the nested session and mark them read, and its wait would take the pane's agent's wake.
Its plugin hooks read nothing either, since they read only once their report is taken, and its
report is refused. What it is taken for gives the pane none of its own addresses: a nested
`claude -p` has a wake socket of its own, and a wake sent there would end with it. One that names
another participant, with `--as` or `join --name`, is a session of its own and leaves the pane where
it was. Once a nested session has joined under a name of its own, everything it runs is that
name's, its hooks' reads included, so it reads its own messages and none of the pane's.
`env -u MUSTER_PANE -u MUSTER_PANE_TOKEN` in front of the nested command makes it a session of its
own whatever it runs.

Codex's shared app-server is refused whatever it reports. With its default settings, Codex 0.160
runs the commands and hooks of every Codex session on the machine in one `codex app-server` process,
which the first session starts and later sessions join, so all of them carry the first session's
`$MUSTER_PANE`. The process tree cannot say which session a report came from: while the first
session runs, the app-server is its child. So Muster refuses every report that comes through an
app-server, even into a pane that has gone or runs no agent, and the refusal names the fix: `codex
features disable daemon_auto_start`, which `muster harness install codex` runs, turns the app-server
off for sessions started later, one already running still serves them until `codex app-server daemon
stop`, and `codex --no-daemon` keeps a single session out of it. `muster msg` run from under the
app-server is refused the same way, saying the same: taken, a post would be the first session's,
and a read would hand the first session's messages to whichever session asked.

A harness that splits into a thin terminal client inside the pane and a detached worker outside its
process group (such as OpenCode `serve`/`attach`, Codex app-server, or Pi RPC mode) can vouch for
its worker with a delegated attachment token. The terminal client runs `muster-daemon delegate mint`
(which requires positive attribution to the pane's foreground agent; an inconclusive walk does not
mint) and passes the returned bearer token to the worker, which sets `MUSTER_PANE_TOKEN` for the
hooks and shell commands it starts. The token is bound to the terminal client's process (pid and
start time) and attachment slot, never logged or persisted to disk, and dies when the client exits,
the pane closes, the attachment is revoked (`muster-daemon delegate revoke`), or the client mints a
replacement for the same attachment (as on a session switch). Process ancestry always comes first:
the daemon walks up from the calling process before checking `MUSTER_PANE_TOKEN`, and if the walk
finds a live pane, process identity wins and any token for a different pane is refused. A token
identifies a pane only when the walk finds no pane (a detached worker outside any pane) or agrees
with that pane, and only for detached-worker verbs (`muster-daemon report`, `muster-daemon delegate
revoke --token`, and `muster msg` caller attribution), where a valid token acts as its pane and
overrides `$MUSTER_PANE` when the two disagree. An invalid, empty, revoked, or expired token is
refused and never ignored. Because a token authenticates a detached worker without a process-group
match, a harness must scope `MUSTER_PANE_TOKEN` strictly to the attachment it was minted for -
never into a shared multi-session environment - and nested child agents spawned inside a worker's
shell should run under `env -u MUSTER_PANE -u MUSTER_PANE_TOKEN` when they should be sessions of
their own.

## A job an agent left running can be taken for you

A command an agent starts with `nohup`, or otherwise puts in the background, can go on after the
shell that started it exits. No agent is above it in the process tree then, so when it runs `muster
msg`, Muster knows whose it is by its `$MUSTER_PANE`, its terminal, or the wake socket Claude Code puts
in its environment. A job left by any other harness is taken for you, the human, when:

- its agent has left the pane, or
- it has neither `$MUSTER_PANE` nor the pane's terminal, which `setsid` takes away.

## A reopened parent brings back helpers on its own machine only

A helper closes with its parent wherever each of them is, but only a helper on the parent's own
machine comes back with it: the parent's daemon reopens the helpers it closed, and no daemon tells
another that a parent is back. A helper on another machine is reopened by name, with `muster pane
reopen --pane`, and then stays open until you close it, as a helper whose parent is still closed.
A helper still running there when the parent comes back is not taken back either, and closes once
it is idle.

A helper that closes with its parent counts toward the 64 closed panes a daemon remembers, so a
parent with more helpers than that cannot bring them all back, and may itself be pushed out.

While a helper runs on after its parent closed, it is listed under `hidden` in `muster window`,
which still says whose it is (`(helper of …)`, and `parent` in `--json`), and under Hidden in the
agent list, since there is no row to list it under.

## A helper and its parent on different machines need a window attached to both

A helper's daemon tells its parent on another machine over the link a window makes between the two
machines' daemons. With no window open the parent is not told, and a quiet helper says nothing to
anybody until a window opens; while that window cannot reach the parent's machine, the helper asks
for you instead. A daemon is linked only to the laptop's, so a helper on one devenv cannot reach a
parent on a second devenv at all; the window still tells it when that parent closes.

When a parent closes on a machine the window is attached to, the window tells the helper's machine
at once. A parent that closed out of the window's sight is taken for closed only once every machine in
the config has answered and brought back its panes, since the parent may be on any of them. So while
one machine is off, such a helper runs on.

A devenv holds the closed-parent notice for you in memory until the laptop is linked, so a devenv
daemon restarted meanwhile loses it. Its helpers are no longer quiet by then, so their next block
still reaches you. A machine taken out of the config is followed by no window: at once if it is
reached over SSH, otherwise after the next launch. A helper whose parent was there is then taken for
one whose parent closed, and closes once it is idle; `muster pane reopen` brings it back for the hour.

## A pane floating over a window on another machine is settled only while a window is attached

A pane floating over a window is kept as two facts: its own daemon keeps that it floats, and the
daemon on the machine the windows are on keeps where. When the pane is on that same machine, one
daemon holds both and keeps them agreeing with no window open.

When the pane is on an SSH machine, the app compares the two and sends the correction, because it
hears both daemons. With no window attached to both, a disagreement stays: a pane closed on the
SSH machine keeps its place in the window's record, and a pane whose window was closed elsewhere
keeps its mark. Nothing draws either meanwhile, and the next window to attach to both settles it.

The two daemons do not settle it between themselves. A link between two daemons exists only while
an app is attached to both, so a path from daemon to daemon would settle nothing in a case the
app misses.

While the pane's machine is unreachable the app changes nothing about the pane: it is neither
hidden nor dropped from the window.

`muster pane new --floating --scope window`, `muster pane float --scope window`, and
`muster pane move --floating --scope window` float a pane over a window alongside the Pane menu,
a pane's right-click menu, the omni bar, and a `[keymap]` chord for `float_pane_in_window`.

## With no window, helpers are handed over on this machine only

`muster pane adopt` with no window open asks only this machine's daemon, so `--helpers-of` hands
over the helpers it holds and leaves those on other machines with their old parent, and the new
parent has to be a pane this machine holds open: only a window can say whether a pane on another
machine is.
