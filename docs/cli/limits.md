# What this cannot do

## With no window open, a pane has only its daemon

`$ZENO_SOCKET` names the app that made a pane, and the pane outlives that app. When it has
quit and the same Zeno is running again - relaunched - `zeno` asks the new app instead, on
this machine and on an SSH machine alike, and the app answers from whichever window holds the
pane. With no app running at all, the pane's own daemon answers what it can in the window's
place: `zeno window` without `screenshot`, the canvas commands without `screenshot` and `scroll`,
and `pane new`, `rename`, `color`, `read`, `send`, `wait`, `compact`, `compaction`, `hide`, `show`,
`adopt`, `quiet` and `close` work on that machine's own panes (`zeno docs overview`, "With no window").

Plugin status, logs and management commands also work against the pane's own daemon. From an SSH
pane, the attached window relays plugin commands and `zeno action run --daemon` to other daemons.
Those daemons need a window to receive the request.

On an SSH machine, a pane made by Zeno 0.10.1 cannot tell one Zeno's windows there from
another's, so with two installs forwarding to that machine its `zeno` may reach the other's
window. A pane made since carries the install in the name it is told.

## What a canvas page can do

A canvas holds up to 12 MiB of Markdown, HTML, or image data. Under the default
`canvas_policy = "unrestricted"`, an HTML canvas is an ordinary web page: its scripts run and it
may load from and send to any host, so a document from a source you do not trust can send out
whatever it holds. It still cannot replace itself by navigating, open a pop-up window, or use the
camera or microphone.

A URL canvas shows a web page and navigates like one, with a strip of Back, Forward, Reload and
the address, and it keeps cookies between runs. It is not a browser: no bookmarks, history list,
password manager, extensions, tabs or downloads. Its page has no `window.zeno`. On an SSH
machine, Zeno forwards the page's own `localhost` port, and not a second port the page fetches
from. `open_urls = "deny"` refuses URLs given to `zeno canvas open` and `write`, and those from
plugins and the public API on daemons speaking protocol 1.25 or later. The pane's row in the agent
list shows the title the canvas was given, not the page's own. The strip, the forwarding line and a
person's clicks in a page were not run in a real window by the suite: its tests load pages in a
web view with no window, against a listener on 127.0.0.1.

That page also has `window.zeno` (`zeno docs canvas`), and so does every script it loads. A
script from anywhere can post a message to the opening pane's agent as the canvas and run any
plugin's action with arguments of its choosing. It cannot run one of Zeno's own actions, post
as you, or post to a group the opening pane is not in. Its actions can target panes on the
canvas's or the opening pane's machine.

- Nothing limits how often a page posts or runs an action.
- A canvas can post to the pane that opened it over a daemon link. A named group must be kept
  on the opening pane's machine.
- Zeno does not record that a page ran an action in its usage records.
- A canvas cannot be posted to. It is a member of no group, so a page learns of nothing unless
  its canvas is written again.

The rest of this section is about a canvas kept off the network: an HTML canvas under
`canvas_policy = "offline"` or `"no-scripts"`, and every Markdown and image canvas. The view blocks
remote resource loads, cancels navigation, and refuses frames and pop-up windows. An HTML canvas
under `"offline"` runs its document's scripts under WebKit's Lockdown Mode; under `"no-scripts"`,
and in a Markdown or image canvas, scripts never run. The load rules do not cover WebRTC, and
Lockdown Mode removes it, along with WebAssembly and WebGL. WebKit connects to a link's server
before it asks whether the navigation is allowed, so Zeno turns that off with a WebKit switch
that is not public; on a macOS whose WebKit lacks the switch, these canvases show an error
instead of the page. DNS was not measured: a script can name a host, through a
`dns-prefetch` hint or a navigation the view refuses, and whether WebKit then looks that name up
is unknown. If it does, nothing Zeno sets is known to stop it, and a page could put data into
the name it asks for. A person can select and copy a canvas's contents and open permitted links
through the system. The canvas has no editing controls. Use `zeno canvas write` to
replace its document and `zeno canvas read` to get the original bytes. See the
[WebKit observations](../observations/webkit-21624.1.16.11.4.md) for the network behavior
measured on macOS 26.4.1.


## What `zeno open` allows

`zeno open <url>` (and `BROWSER=zeno-open` in remote SSH panes) requires an attached Zeno
window and accepts only `http://` and `https://` URLs with a canonical hostname, IPv4 address, or
IPv6 literal and no userinfo, whitespace, control, or invisible formatting characters. `file://`
URLs, bare local or remote file paths, `javascript:`, `ssh:`, `mailto:`, custom schemes, and
shorthand/non-canonical numeric hosts (such as `127.1` or `0x7f000001`) are refused.

From an SSH pane, Zeno forwards HTTP(S) links to `localhost`, `127.0.0.1` or `[::1]` to
the Mac before opening them. The forward belongs to the calling pane, as for cmd-click.

Rapid opens are rate-limited (4 per 10 seconds per pane, 8 per 10 seconds globally) so a loop
cannot flood the browser. The Mac window shows a brief transient notice naming the URL origin and
capped source pane label, and logs only the scheme, host, and origin in the run log so query
tokens are not written to disk. Because `$ZENO_PANE` is caller-supplied on the command socket,
treat the displayed URL origin as the primary cue rather than assuming pane attribution is
cryptographically authenticated. Set `open_urls = "deny"` in `config.toml` to refuse all `zeno
open` requests (including those from attached SSH machines).

A plugin's `zeno.open_url` and an API client's `api.open_url` follow the same rules. The rate limit
counts each plugin or client name in place of a pane, and the notice shows that name. An API client
chooses its own name, so the notice does not prove who asked. From an SSH machine, every program
asking for a port shares one forward, which stays open until the machine detaches or somebody runs
`zeno forward remove`. These programs have no pane whose listeners Zeno could check, so `localhost`
reaches a server on 127.0.0.1; for one listening only on `::1`, write `[::1]`. A forward that takes
longer than 10 seconds to make is reported as `no_answer`, and the page may still open.

## What packages and attached SSH machines are trusted to do

**A package is code you run.** Once installed, a package's Lua plugins run inside your daemons and
can type into agents' prompts as Zeno, its harness adapter helpers are executables, and its
harnesses and plugins are synced to every SSH machine the window attaches. With `auto_update = true`,
Zeno updates and runs new commits at launch without you reading them first.

**An attached SSH machine is fully trusted.** `zeno pane send` from a remote pane reaches shells
on the Mac, and `zeno open` from any process on the SSH machine opens any `http://` or `https://`
URL in the Mac's browser unless `open_urls = "deny"` is set in `config.toml`. The machine's daemon can
also read and write files on the Mac and run programs there, as the Mac's daemon can on the machine.
Attach only machines whose users and processes you trust with local shells.

## A window that never answers costs two seconds a command

A socket can accept a connection with nothing behind it to answer. A devenv holds one for every
window forwarded from a laptop that has gone to sleep, since ssh on the devenv takes the
connection and waits for the laptop. So `zeno` asks a window what it is showing before sending
it anything, and a window that has not answered within two seconds is passed over with nothing
sent to it: the daemon answers in its place and `zeno` says so on stderr, or in the answer's
`note` with `--json`. While the laptop
sleeps, every command run on the devenv pays those two seconds. A verb only a window can carry
out - anything about tabs, a zoom, a pane put on another machine - has no daemon to fall back on,
so it gives a window ten seconds, which a window slowed by a loaded machine needs more than a
sleeping laptop does, and then exits 3 with nothing sent. A window that answers that first
question and then not the request itself is still exit 4, below.

## With the laptop gone, a group kept there is out of reach

Agents on a devenv keep working when the laptop holding the window is shut, asleep or off the
network, and so do groups kept on the devenv. A group kept on the laptop - every group made there -
is out of reach, and Zeno does not move it to the devenv. What an agent on the devenv sees
depends on how the laptop went:

- **Gone**: Zeno quit, or the ssh connection dropped. A post, join or leave in a group kept on
  the laptop is refused at once, exit 1, `unreachable`, naming the machine. A request the devenv
  carries to the human on the laptop is refused `human_elsewhere`.
- **Asleep**: the connection is still open and nothing answers. The same request waits before it
  is refused, exit 4, `unanswered`: 15 seconds for a post, 5 for a join or leave, a minute for
  what is carried to the human. It may have landed, so read `zeno msg log` before posting
  again. Every such request pays the wait until ssh gives the connection up.

`read`, `log` and `wait` answer from the devenv's own copy meanwhile, and what was posted reaches
the devenv when the laptop is back (`zeno docs msg`, "Without the link, nothing crosses").

## In an agent's sandbox, `zeno` may reach no socket at all

Codex's workspace-write and read-only sandboxes refuse a command connecting to any Unix socket,
the window's and the daemon's alike. `zeno` run there exits 3 and says the socket is there and
this process is not permitted to reach it, with the Codex setting that lets it through
(`zeno docs harnesses`). It does not ask the daemon instead, since the same sandbox refuses that
socket too.

## An upgrade must be newer than the running daemon

Zeno compares the three version numbers and ignores suffixes like `-dev`. If the app on disk
is older than the latest release but the running daemon is ahead of it, the installer refuses the
swap, since the new daemon could not take over those panes. Upgrade once a release newer than the
daemon is out. To install the latest one now, end the daemon first, which ends its agents: `zeno
daemons` prints the command.

After a rollback the daemon is still the newer version. Upgrading to that version again works, and
keeps the daemon and its panes.

The installer saves the previous app as `Zeno-<version>.app` under `~/Library/Application
Support/Zeno/backups/` and prints a command to restore it. Quit Zeno and move the current app
out of the way before running that command. The newer daemon keeps running until it restarts, and
restarting it ends its agents. It goes on starting panes, and macOS judges every one of them by the
app you moved away. So keep that app, under a name ending in `.app`, until `pgrep -a -x
zeno-daemon-main` prints nothing and the panes that daemon started are closed. Without `-a`, pgrep
leaves out the daemon of the pane it runs in. While it serves,
`zeno daemons` in 0.38 and earlier says that its app is gone and that macOS may refuse its panes some
folders. They look for that app only where it was.

## Panes from Zeno 0.38 and earlier need Zeno Daemon turned on for Accessibility

A program in a pane that takes a screenshot or controls another app, such as an agent's computer use,
needs both Screen Recording and Accessibility. In System Settings, under Privacy & Security, turn on
**Zeno** for each. The first screenshot may also raise a prompt of macOS's own about recording the
screen directly.

macOS judged the panes of Zeno 0.38 and earlier as **Zeno Daemon** for Accessibility and Input
Monitoring. A pane keeps that for as long as it runs, through every update. Leave Zeno Daemon turned
on until those panes are closed. After that you can remove it from the lists. What counts is the
daemon that starts a pane, so after going back to such a version you need Zeno Daemon again only once
the older daemon serves.

A daemon that could not become Zeno's own logs `daemon.own_app.refused`, and the record says what its
panes are judged as and what to check. Turn on Zeno Daemon only if its `app` is inside `ZenoDaemon.app`.
It may instead be an older copy of Zeno, or macOS may not say. And in an app built without a Developer ID, turning on
Zeno probably reaches no pane, because macOS ties the permission to one of the app's files and the
daemon is another.

## A pane outlives the app that started it, and its permissions may not

macOS charges what a pane's programs ask for - an external drive, the Desktop, the screen - to the
app the pane's daemon was started from, and a pane keeps that app for as long as it runs. An update
moves that app aside, and macOS follows it. Two things then cost the pane its permissions:

- The old copy gets a name that does not end in `.app`, as `Zeno.app.old` does not. Screen Recording
  granted to Zeno no longer reaches the pane. Give the copy a name that ends in `.app`, and macOS
  counts the pane as Zeno's again, with nothing restarted.
- The old copy is deleted, and nothing is at the path it was started from. Programs in the pane may
  be refused with `Operation not permitted` and no prompt. On an external drive that looks like the
  drive failing.

Zeno starts its daemon's successor as an app of its own, so panes made after an update are not
affected. If the old app is gone by then, it tells you once which open panes still are. It cannot tell
when the copy has only been renamed. Nothing can change a running pane from outside. Where the app is
gone, either of these helps:

- Put the app back where it was, if you moved it. This ends nothing.
- `zeno pane close --pane otter`, then `zeno pane reopen --pane otter`, which ends what the pane
  is running. `zeno pane restart` is not enough: it keeps the pane's shell, and the shell keeps the
  app.

macOS can refuse to let the successor be its own app. Its log then says `daemon.own_app.refused`, and
new panes are affected too, reopened ones included. Put the app back where it was. If you cannot, end
that daemon with the command `zeno daemons` prints, which ends what every pane is running, and open
Zeno again.

`zeno daemons` says when a daemon's own app is gone. Quitting the Zeno that daemon belongs to and
opening it again asks the daemon to hand its panes to a new one, which ends none of them. A daemon can
refuse, and then keeps its panes. Zeno does not ask a daemon newer than itself, which needs a newer
Zeno, or one whose `socket` you named in the config.

## A pane restored after a daemon restart has to ask which window holds it

A daemon that restarts brings each pane back under its id, with a fresh shell, and gives it
`$ZENO_PANE` but not `$ZENO_SOCKET`: that names an app, and the app that asked for the pane
may be long gone. So `zeno` run inside a restored pane knows which pane it is and not which app
to tell. It asks every app it finds - the ones in Zeno's state directory, and on an SSH machine
the windows forwarded beside the pane's daemon - what each is showing, and goes to the one holding
the pane. The same goes for a pane whose `$ZENO_SOCKET` some program cleared. With several
answering and none of them holding the pane, pass `--socket`.

## A pane is not told which tab it is in

`$ZENO_PANE` says which pane a command is running in; there is no `$ZENO_TAB`, because
nothing has to tell a tab which tab it is. So a script that means "the tab I am in" reads it
out of the window rather than out of its environment:

    zeno tab rename --tab "$(zeno window --json | jq -r \
      --arg me "$ZENO_PANE" '.panes[] | select(.pane == $me) | .tab')" 'the build'

`zeno tab rename` with no `--tab` is not that. It means the tab the window's keyboard is in,
which is what a chord means and is a different tab whenever the keyboard is somewhere else. A name
that starts with a tab's name, as in `zeno tab rename t29vgmaqym notes`, is refused with no
`--tab`, since it is nearly always the tab that was meant; `pane rename` refuses a pane's id the
same way.

## A read stops at 4 MiB

`zeno pane read` answers with everything a pane still holds, as far back as its scrollback goes,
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

The numbering is carried to a newer Zeno's daemon that takes the pane over, and starts again
only where the pane's history does: after a daemon restart, or while a program holds the
alternate screen, which keeps no history. The daemon learns where a turn began as it sees the
agent go to work, and keeps it in memory: a pane taken over by a newer Zeno has no turn to read
until its agent next goes to work, and a
daemon older than `--turn` refuses rather than answering with something else. So does a window
older than it, which says to read with `--no-window` until it is updated.

## Typing into a pane: a send that exits 0 was queued, not necessarily received

This is about the keyboard. To tell an agent something, post it a message
(`zeno docs msg`): it arrives whole, and the post says whom it woke.

`zeno pane send` exits 0 when the pane's daemon queues the text. A program may ignore queued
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
can still contribute to an overflow. A current daemon checks sends queued behind an image paste
when the paste releases them. An older daemon that cannot check canonical mode needs `--force`
or an upgrade for potentially oversized sends. An older daemon that checks only immediate sends
needs the paste to finish first, or `--force`.

Each compaction focus and follow-up prompt accepts up to 64 KiB. A focus must fit on one line.
Multiline follow-ups require the agent to enable bracketed paste.

And a **harness that reads the text as a paste** may leave it unsubmitted. `--enter` presses
Return, and whether Return submits is the harness's to decide: Claude Code has been measured
taking 1583 bytes on one line as `[Pasted text #2]` and sitting there until a person pressed
Return. Zeno cannot fix that from here and will not special-case one harness. A send with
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
When a send includes text and `--enter`, confirmation lets the pane settle and checks the agent's
prompt if Zeno can read it. If it still holds a draft, the send exits 4. Read the pane before
pressing Return again, since sending the text again can add to the draft. For programs whose prompt
Zeno cannot read, confirmation checks the pane's output. On Linux, `--force --confirm` can succeed
on the echo of a canonical line the receiving program got only in part.

**A send `--confirm` cannot see exits 1 or 4, by what the pane shows.** Exit 1 is a refusal the
pane proves: nothing on it changed, as when a dialog ignores a paste, or only the start of the
text arrived, as when a terminal in canonical mode discards a long line. Sending again, or as
keys, is safe. Exit 4 is a pane that changed without showing the text. A program that takes a
line and redraws looks like that - Codex exiting to its shell on `/quit`, a `/compact` leaving the
prompt empty, a prompt submitted with `--enter` - and so do a harness that folds a long paste into
a placeholder and a busy agent drawing over its input. The text may have been taken, so read the
pane with `zeno pane read` before sending it again. A pane that cannot be read back exits 4 too.

Newlines are safe to send. Zeno hands the text to the daemon on the verb it encodes against
the pane's live modes, so a multi-line message reaches a harness fenced as one paste rather
than as a submission per line.

`--file` and `-` drop every trailing newline, as command substitution does, and keep the ones
inside the text. A request carries at most 16 MiB, so a larger file is refused with exit 1 before
anything is sent; send a line pointing at the file instead. Only a hyphen standing alone reads
stdin, which leaves one way to send a lone hyphen: `printf - | zeno pane send otter -`.

## A stuck pane drops pointer input, and keeps everything else

While a pane reads `stuck`, the clicks, wheel turns and pointer moves sent to it are dropped
rather than queued for its program, and so is pointer input already waiting in Zeno's queue for
it when it went stuck. A wheel turn is stale within a second: replayed at a program that recovers
it scrolls whatever is drawn by then, and once the program exits, its shell reads the reports as
typed text. Keys, pastes and `pane send` text still wait for the program, since a person may mean
them. What already sits in the pane's terminal stays there too, pointer reports included, because
nothing can pick those out of it; `zeno pane restart` throws all of it away before it ends the
program.

On Linux, about 4 KiB of pointer reports queued after unread keys can hide those keys from the
count Zeno uses to detect a stuck pane. Zeno can miss the hang until a fresh keystroke
leaves typed input at the end of the queue.

## A key pressed as a pane type's plugin loads again can be lost

While a plugin loads again, the keys pressed in the panes of its types wait for the new code. A key
pressed just before that may still be waiting behind the old code's work, such as a slow handler, and
that code begins nothing more once its plugin loads again. Such a key does nothing, and the person
presses it again. Zeno cannot tell in every case whether the old code had begun with it, and a key
that runs twice could delete or send something twice.

## A restart types its resume at the pane's shell

`zeno pane restart` types the resume into the shell the agent leaves, so it needs that shell to
take a line. It waits for the shell to say it has drawn its prompt, which Ghostty's shell
integration does in bash, zsh and fish, or for 300 ms of quiet from a shell without it, at most
five seconds, then types anyway; a shell that is still starting reads the line once it is ready.
An agent that is the pane's own process, rather than a program its shell started, is refused,
since ending it would end the pane.

`--env` reaches the resumed agent, and its resume keeps the variables for a later daemon restart
or reopen. Nothing else the agent's environment holds is kept: an agent started by hand with a
variable comes back without it. To make one last, start the agent through a wrapper that sets it
and names its own resume in `ZENO_RESUME` (`docs/configuration.md`), or set it where the daemon
starts.

Anything typed into the pane while a restart is under way is thrown away, and so is what waited
unread for the agent when it began. An agent comes back with the flags it was started with, less
what would start a session of its own. When a word in them could be a prompt, only the flags its
manifest keeps go along, its model among them, and its row's `resume` in `zeno window --json`
says so before you restart it.

## A message wakes an agent in a pane only at an empty prompt Zeno can read

`zeno msg post` wakes an agent in a pane by typing one line and a Return into it, and the
daemon types only into a prompt it has just read as empty (`zeno docs msg`). Three things
follow that a sender has to plan around.

**Only Claude Code, Codex, OpenCode and Antigravity are rung.** Reading an empty prompt needs a rule
in the harness's manifest, and only theirs have one (`zeno docs harnesses`). An agent of another
harness in a pane is not woken: the post says `its prompt cannot be read`, and exits 6 if nobody
else heard it.
Tell that agent with `zeno pane send`, or have it run `zeno msg read` on its own.

**An agent at a dialog is not rung until somebody answers it.** A permission prompt, a trust
dialog or a menu is not the prompt, and the doorbell never presses Return there. The post says
`rung once idle`, and the ring waits as long as the dialog does. `zeno pane wait --until
blocked` or `zeno window` says that it is waiting on you, and `zeno pane send --key` or
`--enter` answers it.
A draft left in the prompt holds the ring the same way, until it is sent or cleared.

**The check comes just before the write, not with it.** A dialog drawn, or a key pressed, in
between gets the line and its Return. And a screen that a harness's rule wrongly reads as its
prompt - a new dialog drawn above an unchanged prompt box - is rung as one. "woke" says the line
was typed, not that the agent read it; its reply is what says that.

## Claude Code's Heads up notice is rung through

A `Heads up` or `You should know` notice drawn above Claude Code's prompt does not stop Zeno.
The prompt under it is still the agent's prompt, which a person can type into while the notice
shows, so message wakes and compactions are typed there as at any idle, empty prompt, and the
notice stays on screen for whoever looks. Nothing reads its text or dismisses it.

Whether the notice can swallow a ring's Return was never recorded. A ring whose text is still
alone in the prompt has Return pressed for it a few more times, without being typed again;
`zeno docs msg` has the rule.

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
message says that id, under `--json` as the error's `pane`, `zeno window` lists the pane
under it, and the pane has the same one in its own `$ZENO_PANE`. So a caller can look for the
pane, or end it with `zeno pane close`, rather than make a second one.

What to do instead of making the request again: `zeno window` shows whether it happened, and
`zeno pane read --pane X` shows what is on a pane. What proves a request did *not* happen is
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

`--cwd` takes a relative path and resolves it against the directory `zeno` is running in,
which is a directory on this machine. So `--cwd ../other` beside `--daemon devenv` is refused
rather than resolved: the pane is going somewhere this command cannot see the filesystem of, and
often somewhere running another operating system. Give that machine's own absolute path.

When `pane new` will run on another machine, the window also requires that machine's absolute
path. When the pane will run on the caller's machine, a relative `--cwd` means a path from the
directory where the command ran.

A path is tidied lexically, so `..` steps are worked out without asking the filesystem. That
matches what a shell's own `cd ..` does, and differs from `realpath` where a symlink is in the
way.

## Finding text does not move the window

`zeno pane read --find TEXT` prints the numbers of the rows where the text starts, in the pane's
screen and its history (`zeno docs agents`). It searches what the daemon holds, so it highlights
nothing and scrolls nothing. The matches `cmd+f` shows are Ghostty's own search, running in the
pane's surface. `zeno action run core.find` opens its bar, but no command can say what to look for
there or read the matches. The same goes for `cmd+f` in a canvas, whose document `zeno canvas
read` prints, and in a list, whose items `zeno pane items` prints.

## A pane's callsign is not completed

A pane's callsign or name (`zeno docs overview`) is typed in full: the shell completion `zeno
completions` writes knows the commands and their flags, and nothing about the panes open now. No
two callsigns begin alike, so that three letters will say which once completion does.

`$ZENO_PANE_NAME` is what a pane was called as it was made. A program's environment cannot
follow a rename, so after one it is out of date; `zeno window` says what the pane is called now.
A command given a name the pane had before is refused, saying what it is called now, rather than
reaching it: another pane may have taken the name since. `zeno msg post --to` and `group add`
answer the same way, once no machine linked to this one has an agent by that name either.
`$ZENO_PANE` holds the pane's id, which no rename changes, and its callsign answers through a
rename too.

## Closing with no --pane closes the pane you are in

Run `zeno pane close` inside a pane without `--pane` to close that pane, ending the shell that ran
the command. A pane with an active helper anywhere below it is refused, with the helpers named.
From the window, the confirmation names the active helpers and lets you close the parent while
those helpers continue running.

`zeno pane close --pane <pane>` reaches the daemon holding the named pane, including one in a
background tab or a tab belonging to a closed window. The window stays closed. Zeno refuses
targets that no attached daemon holds.

`zeno pane close --after-turn` queues the close on the daemon holding the pane. The command returns
once queued. The pane's row in the agent list then reads "Closes after this turn", and `zeno window`
says it too. The daemon waits for the agent to rest and for its helpers to finish. A prompt already
typed gets its turn first, as does one held by `zeno pane send --when-idle` or by the `--then` of
`zeno pane compact`. An agent that rests for 10 seconds without starting on what was typed is
closed. The queue belongs to the current agent and the current daemon process. A restart of either
clears it.

`zeno tab close --tab <tab>` follows the same rule and closes every pane in the tab. With no
`--tab`, it closes the tab the keyboard is in.

## A reopened pane keeps its conversation and its scrollback, not its screen

`zeno pane reopen` starts a closed pane again in a new terminal, so what was on its screen is
gone and its screen starts blank. What comes back is what its daemon wrote down as it closed: its
id, callsign, name, directory and place, its scrollback unless `persist_scrollback` is off, and the
session its agent's harness reported, which the harness resumes with the conversation in it. A program without a harness resume can register an
OSC 7577 resume. It comes back if the owning daemon's current [`resume.toml`](../configuration.md)
allow the saved command and its directory is available. In other cases a pane starts a shell.

`zeno pane restart` restarts an agent using its harness resume. Daemon restore and pane reopen
are the operations that use OSC 7577. A live daemon replacement keeps the existing program and
its resume registration on the same PTY.

A pane that closed out of a tab spanning machines comes back in the original tab when the window
still holds it and its machines answer. If a machine is unreachable, the pane opens in a tab of
its own and Zeno names the machine in its notice. Reopening with no window also uses a tab of
its own when the pane's daemon cannot put it back into the shared tree. A parent
reopened takes back only its helpers on its own machine; a helper on another machine stays listed
as its parent's and goes on asking for you, as it did once its parent closed.

## Reattaching takes the pane from whatever is drawing it

`zeno pane reattach` asks for a bridge, and a bridge asked for after the first one takes the
pane over rather than being refused. That is the whole point when the thing holding it is a
bridge whose connection died without the daemon noticing yet. But the daemon lets one bridge
draw a pane at a time and does not distinguish, so whatever else holds it loses it: a Zeno
window that has not yet heard the pane's tab moved away from it, say. That one says so and stops
drawing the pane; nothing is lost.

What it cannot do is anything about the machine. It asks this window for a bridge and reaches no
daemon, so a pane on a devenv you cannot currently reach gets a bridge that fails the same way the
last one did. It also does not restart an agent: a pane whose program exited is showing an ended
process, not a dead bridge, and a fresh bridge draws exactly the same thing.

A pane no machine this window follows holds is refused rather than counted, because there is no
request on its way that could make the id right a moment later.

## A closed window comes back by name, as the latest, or through one of its tabs

`zeno window reopen`, and Reopen Closed Window in the menu, bring back the most recent window
no live window is holding, and `zeno window reopen window-2` brings back that one. A window
keeps its tabs while it is closed - its agents are still running - so whichever window comes
back, it comes back to its own tabs.

A window is closed only when somebody closes it: Close Window, `cmd+shift+w`, its close button, or
`zeno window close`. Closing the last one quits instead - `zeno window close` refuses it - and quitting closes nothing - every window open at a quit, or
a crash, opens again at the next launch.

A particular closed window also comes back when you go to one of its tabs. `zeno window --layout`
draws a closed window's tabs under its name, `window-2 (closed)`, and `zeno tab focus <TAB>` naming
one of them reopens that window onto it; so does clicking a notification about an agent there. A
blocked agent in a closed window's tab is announced by the window that was in front most recently.

A closed window that holds no tabs any more is forgotten: once its last tab closes, or at the next
launch if that happened while Zeno was not running. Zeno first waits until every machine it is
set up to reach has connected and listed its tabs, so an SSH machine you cannot reach can keep an empty
closed window listed. A window that a plugin or an API client made, and that has never been open
here, is kept.

Arrangements are kept for the last twenty windows. A tab whose window's arrangement has gone joins
the window in front, because nothing could reopen onto it any more.

## Every tab is in exactly one window

A window lists the tabs it holds and no others, and no tab is in two windows. Only one bridge may
draw a pane, so a tab two windows both listed would be one whose panes the second window took
from the first at a click. A tab made from a window is that window's. A tab no window holds joins
the window that was in front most recently, of the ones attached to that tab's machine.

So the agent list, ⌘1 to ⌘9 and `next_tab` are about this window's tabs only. The rest are under
their own window in `zeno window`, and every verb still reaches them: a request naming a tab
another window holds, or a pane in one, is answered by that window, and `zeno tab focus` brings
that window forward. So does clicking a notification, whichever window macOS
hands the click to. Questions are answered by whichever window was asked.

`zeno tab move --tab <TAB> --window <WINDOW>` hands a tab to another window with every pane in it
still running, and without `--window` it brings the tab here. Move Tab to Window in the Tab menu does
the same. Dragging a tab's caption in the agent list reorders tabs within the window or moves the tab
into another window at the dropped position, through the same path as `zeno tab reorder`. Every tab
has a caption, including when the window holds only one. Drag a pane by its row or header onto
another pane's row or a tab caption in any Zeno window to move it there.

So `zeno window new` is not a way to look at the same agents twice: the window you ask for holds
nothing until it makes a tab of its own.

The daemon on this machine keeps the same account, and once it holds a window its account wins
over that window's arrangement file when Zeno next attaches. Quitting waits up to a second for
the daemon to take the last changes. A Zeno that is killed, or whose daemon was unreachable at
quit, can therefore come back showing the tab it showed a moment earlier.

A window moved within two seconds of a display being plugged in or unplugged is taken as macOS's
own rearranging: its position is kept for the next launch and is not recorded at the daemon until
you move the window again.

Which window holds each tab is written in `~/.zeno/state/<install>/holding/tabs.toml`, for the
next launch. Deleting it while Zeno runs costs nothing, because the app writes the whole of it
back at the next change. Deleting it while Zeno is not running costs the closed windows their
tabs, which then join the window in front.

## Outside a pane, a change that names nothing reaches the window in front

Every window of an app answers on one socket, so a caller outside every pane reaches the app and
nothing says which of its windows is meant. A change that names no tab or pane - `pane new` with
no `--pane`, `focus`, `zoom` - goes to the window in front, which after `zeno window new` from a
terminal may not be the new window: macOS does not always bring a window forward while another app
is active. Name the window with `--window window-3`.

## Two installs under one home are two apps

A development build beside the release is a second app, listening on a socket of its own. A
caller inside a pane reaches its own app because `$ZENO_SOCKET` says which. A caller outside
every pane has nothing to go on, so with both running a change that names no tab or pane refuses
and names the sockets that answered. Pass `--socket` to pick one. A change that does name one goes
to the app holding that tab or pane, which each app says when asked what it is showing; when none
holds it, it goes to whichever answered first and is refused there.

Questions do not refuse. `zeno window` answers for every app that is listening, because naming
none of them is what "what is everything doing" means. Its output grows a heading per app when
more than one answers, and `--json` becomes `{"windows": [...]}` with each app's ordinary answer
inside - so `.windows[].panes[]` reads across all of them. With one app running, it is exactly what
it was.

`zeno pane read --pane P` answers from the app holding `P`. A `pane read` naming no pane, and
`zeno daemons`, are asked of every app the same way, and cannot yet show what more than one of
them answered: each heading is followed by the words `a pane's text` or `a list of daemons`, and
`--json` puts them under `unreadable`. Pass `--socket` to read one app's answer. `zeno window
--watch` refuses outright with two apps listening, and names the sockets;
`zeno pane wait` goes to the app holding the first pane it names.

## On an older daemon, a zoom fills the tab only from the part with the keyboard

A zoom fills the whole tab, whatever machines its panes are on, and the pane the keyboard moves to
fills it next. A tab whose machines all run a zeno-daemon older than this Zeno is the
exception: each machine records the zoom on its own part, so moving the keyboard to another
machine's pane while one is zoomed - from the agent list, or with `zeno pane show --focus` - brings
that part back beside the zoomed one, which then fills only its own part.

Zooming two or more panes together requires protocol 1.23 on every reachable daemon that can
write the layout. If a spanning tab includes an older daemon, Zeno names it in the refusal.
When every daemon that can write the tab runs an older protocol, a foreground split still works
and the single-pane zoom follows the keyboard to the new pane.

## A zoom with nothing to zoom still succeeds

`zeno zoom` in a tab holding one pane exits 0 and changes nothing you can see. A single pane
already fills the tab, so there was nothing to hide and nothing went wrong. A change a daemon
would not make does exit non-zero with what it said on stderr.

## The window's answer is a mirror

Everything `zeno window` reports is Zeno's picture of each daemon rather than the daemon's
own answer. `daemons[].state` says how much of that picture to trust.

## `since` is unknown when the daemon did not see the state begin

A pane's `since` is when its daemon saw the agent enter its state, so every window and `zeno
window` with no window open give one pane the same time. A daemon that did not see the state
begin has no time to give: an agent a restart resumed was already in its state before the new
daemon started, and a daemon from a Zeno older than this keeps no times at all. With no window
open, such a pane shows no time and its `since` is `null` until its state next changes. A window counts from
when it first saw the pane instead, so two windows can give such a pane two different `since`
values.

The times are by the clock of the machine the pane is on. A devenv whose clock runs ahead of this
machine's shows its panes as held for `0s` until the gap has passed.

## A watch hears nothing about a stale daemon's panes

`zeno window --watch` and `zeno pane wait` are told what the window is told. While a daemon is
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
never reports its context, and Zeno cannot tell that apart from one that has not reported yet, so
such a wait is not refused: it says on stderr that the pane has not said its context, and goes on
waiting for whatever else it was asked, its `--until` states or its `--timeout`.

## A nested agent's reports and reads are refused only when it runs apart

Every process started in a pane inherits `$ZENO_PANE`, so an agent that the pane's agent starts -
a `claude -p` from Claude Code's Bash tool, a `codex exec`, an agent in a tmux server started
there - has hooks that report into the pane. Zeno refuses such a report when the process that
sent it sits below an agent running outside the process group the pane's own agent runs in, which
is where Claude Code's Bash tool and Codex's shell put what they run. A harness's own helper is not
an agent here: Codex on Linux runs each command under its sandbox, which is the codex binary under
another name in a group of its own, and its manifest's `helpers` lists that name, so the agent's
own report from its shell still counts as the pane's. A helper Zeno has not been told about makes
that agent's own reports read as a nested agent's. It cannot tell a nested agent that stays in that
group from the pane's own, and takes its reports as before; nor can it tell anything about a
sender it cannot see, so it takes those too. `env -u ZENO_DAEMON` in front of the nested command
keeps its hooks quiet whatever Zeno can tell.

Zeno tells a nested agent's `zeno msg` apart the same way, once it has identified the pane's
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
`env -u ZENO_PANE -u ZENO_PANE_TOKEN` in front of the nested command makes it a session of its
own whatever it runs.

Codex's shared app-server is refused whatever it reports. With its default settings, Codex 0.160
runs the commands and hooks of every Codex session on the machine in one `codex app-server` process,
which the first session starts and later sessions join, so all of them carry the first session's
`$ZENO_PANE`. The process tree cannot say which session a report came from: while the first
session runs, the app-server is its child. So Zeno refuses every report that comes through an
app-server, even into a pane that has gone or runs no agent, and the refusal names the fix: `codex
features disable daemon_auto_start`, which `zeno harness install codex` runs, turns the app-server
off for sessions started later, one already running still serves them until `codex app-server daemon
stop`, and `codex --no-daemon` keeps a single session out of it. `zeno msg` run from under the
app-server is refused the same way, saying the same: taken, a post would be the first session's,
and a read would hand the first session's messages to whichever session asked.

A harness that splits into a thin terminal client inside the pane and a detached worker outside its
process group (such as OpenCode `serve`/`attach`, Codex app-server, or Pi RPC mode) can vouch for
its worker with a delegated attachment token. The terminal client runs `zeno-daemon delegate mint`
(which requires positive attribution to the pane's foreground agent; an inconclusive walk does not
mint) and passes the returned bearer token to the worker, which sets `ZENO_PANE_TOKEN` for the
hooks and shell commands it starts. The token is bound to the terminal client's process (pid and
start time) and attachment slot, never logged or persisted to disk, and dies when the client exits,
the pane closes, the attachment is revoked (`zeno-daemon delegate revoke`), or the client mints a
replacement for the same attachment (as on a session switch). Process ancestry always comes first:
the daemon walks up from the calling process before checking `ZENO_PANE_TOKEN`, and if the walk
finds a live pane, process identity wins and any token for a different pane is refused. A token
identifies a pane only when the walk finds no pane (a detached worker outside any pane) or agrees
with that pane, and only for detached-worker verbs (`zeno-daemon report`, `zeno-daemon delegate
revoke --token`, and `zeno msg` caller attribution), where a valid token acts as its pane and
overrides `$ZENO_PANE` when the two disagree. An invalid, empty, revoked, or expired token is
refused and never ignored. Because a token authenticates a detached worker without a process-group
match, a harness must scope `ZENO_PANE_TOKEN` strictly to the attachment it was minted for -
never into a shared multi-session environment - and nested child agents spawned inside a worker's
shell should run under `env -u ZENO_PANE -u ZENO_PANE_TOKEN` when they should be sessions of
their own.

## A job an agent left running can be taken for you

A command an agent starts with `nohup`, or otherwise puts in the background, can go on after the
shell that started it exits. No agent is above it in the process tree then, so when it runs `zeno
msg`, Zeno knows whose it is by its `$ZENO_PANE`, its terminal, or the wake socket Claude Code puts
in its environment. A job left by any other harness is taken for you, the human, when:

- its agent has left the pane, or
- it has neither `$ZENO_PANE` nor the pane's terminal, which `setsid` takes away.

## A reopened parent brings back helpers on its own machine only

A helper closes with its parent wherever each of them is, but only a helper on the parent's own
machine comes back with it: the parent's daemon reopens the helpers it closed, and no daemon tells
another that a parent is back. A helper on another machine is reopened by name, with `zeno pane
reopen --pane`, and then stays open until you close it, as a helper whose parent is still closed.
A helper still running there when the parent comes back is not taken back either, and closes once
it is idle.

A helper that closes with its parent counts toward the 64 closed panes a daemon remembers, so a
parent with more helpers than that cannot bring them all back, and may itself be pushed out.

While a helper runs on after its parent closed, it is listed under `hidden` in `zeno window`,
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
one whose parent closed, and closes once it is idle; `zeno pane reopen` brings it back for the hour.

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

`zeno pane new --floating --scope window`, `zeno pane float --scope window`, and
`zeno pane move --floating --scope window` float a pane over a window alongside the Pane menu,
a pane's right-click menu, the omni bar, and a `[keymap]` chord for `float_pane_in_window`.

## With no window, helpers are handed over on this machine only

`zeno pane adopt` with no window open asks only this machine's daemon, so `--helpers-of` hands
over the helpers it holds and leaves those on other machines with their old parent, and the new
parent has to be a pane this machine holds open: only a window can say whether a pane on another
machine is.

## A pane type's list leaves out names that are not UTF-8

A file whose name is not valid UTF-8 is missing from the file browser and from every list that
`zeno.fs.open_list` gives, because no other call could name it. `ls` in a shell pane shows it.

## A list of another machine's files does not follow changes

A file browser, or another list, that shows files of a machine other than its pane's reads them again
when its pane gets the keyboard, and not when they change. A directory of the pane's own machine keeps
up while it is on screen. A browser opens on the machine its directory is on unless you name another.

## An older Zeno cannot bring back a pane whose type is not built in

The daemon refuses to hand over to one from before pane types while it holds or can reopen a pane such
as a file browser, and names the panes. Close them and wait until they can no longer be reopened, or
keep the newer daemon. If it is ended and an older one started, that one has no tabs, leaves the saved
file as it is and says so in its log. The newer Zeno still reads the file.

## A program on another machine takes 2 MiB of arguments and environment

A pane type that runs a program on another machine with more than that is refused `too_large`, and
nothing runs there. Write a long input to the program's stdin, which has a limit of its own.
