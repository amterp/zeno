# Running agents from a pane

An agent in a Zeno pane can make panes, start agents in them, and tell them what to do. It
needs nothing but `$ZENO_PANE`, `$ZENO_SOCKET` and `$ZENO_DAEMON_SOCKET`, which Zeno
already set.

## Before you start or message an agent

Agents break these rules most often. The rest of this page covers waiting, reading, compacting,
restarting and helpers in full, and `zeno docs msg` covers messages.

- **Read `zeno window` before you act.** The person may have closed, renamed or moved a pane
  since you made it. If a machine reads `stale`, what the answer says of its panes is old.
- **Call a pane by its callsign**, such as `otter`: the word that starts its line in `zeno window`
  and that the person sees in the agent list. When the person names a pane with one unfamiliar
  word, it is almost always a callsign. Yours is `$ZENO_CALLSIGN`.
- **Tell an agent something with `zeno msg post --to otter`, not `zeno pane send`**, on this
  machine or another. `pane send` types at the keyboard, and is for a prompt or dialog the agent is
  blocked on.
- **Ask the person with `zeno msg post --to @human`.** It notifies them, on the laptop when you
  are on a devenv, and their answer wakes you.
- **After posting, end your turn.** An answer wakes you. Exit 6 means no live agent heard the post,
  so no answer is coming. Run the `zeno msg read` a wake names before you post to that group
  again. A wake that quotes the message and names no read is already read. `zeno msg who` says
  why an answer has not come.
- **Do not poll or sleep in a loop.** Wait on an agent with `zeno pane wait`, and for a helper's
  message with `report --waiting`. To come back to something later, schedule it (`zeno docs
  schedule`):

      zeno schedule add --in 20m --pane "$ZENO_PANE" -- \
        zeno msg post --to "$ZENO_PANE" 'Check the deploy now.'

- **Do not retry on exit 4.** What you asked for may already have happened, and sending it again
  can give an agent your instruction twice. Look first, with `zeno pane read` or `zeno canvas
  read`. Only exit 3 proves that nothing happened.
- **Make the agents you start for your own work with `--helper`, and `--name` each for its task**:
  `zeno pane new --helper --name "review the parser" --run claude`. A pane with no name takes the
  title its harness writes, which is often about the first message that woke it. Close a helper
  when its work is done.
- **Fix a layout with `zeno pane move`**, never by closing a working agent.
- **Pass `--tab` when you rename a tab.** Without it, `zeno tab rename` renames the tab the
  person's keyboard is in. Yours is the `tab` on your own row of `zeno window --json`.
- **Check that your own adapter reports** before relying on what it gives: your state, your context
  for compaction, and your session coming back after a restart.

      zeno window --json | jq -r '.panes[] | select(.pane == env.ZENO_PANE) | .adapter'

  For `silent`, ask the person to run `zeno harness install <harness>`, which takes effect when
  your session restarts. `null` is normal until your first turn has ended, and `none` means your
  harness has no adapter.
- **Show the person a plan, diff summary, diagram or table in a canvas**, and keep working while
  they read it (`zeno docs canvas`).
- **Several agents working one question together is a council.** The `council` skill, which ships
  beside Zeno's own, covers taking part in one, directing it and convening it.

## Making a pane

Make a pane below this one, running an agent:

    A=$(zeno pane new --down --run claude)

`pane new` prints the callsign of the pane it made - `otter` - once the window has heard of it,
which is what makes the next line possible, and what to tell another agent or the person to call
it. `--json` adds its id, `{"pane": "p1w3r0ab2n", "callsign": "otter"}`, which a script that
holds on to the pane after it closes should keep:

Pass `--type NAME` to make a pane of another type than a shell, followed by the arguments the type
declares, each as `NAME=VALUE`. The daemon refuses a type or an argument it does not know, and says
which there are. A type that draws rows runs no program, so it takes no `--run`, `--cwd` or
`--helper`.

Where a type or one of its methods declares a `file`, give a path. It is read from your directory,
and `~/notes.md` from your home. `devenv:/srv/app/notes.md` names a file on an attached machine, as
it does for `zeno cp`, so write `./devenv:/x` for a file here whose name looks like that:

    zeno pane new --type NAME file=devenv:/srv/app/notes.md

A pane given files opens on the machine they are all on, unless its type always opens on the
workstation, and `--daemon ID` names another. With no window open a pane is made only on the machine
the command runs on, so one that belongs on another is refused.

Pass `--no-sidebar` to leave the pane out of the sidebar and its Hidden section. Commands can
still address it by callsign.

    B=$(zeno pane new --down --run claude)
    zeno msg post --to "$A" --file parser-brief.md
    zeno msg post --to "$B" 'read AGENTS.md, then write the tests'

A message to a pane reaches the agent in it however long it is, and whenever the agent is ready:
it is rung once it is idle at an empty prompt, reads the message whole with `zeno msg read`,
and can answer with a message of its own that wakes you. Claude Code, Codex, OpenCode and
Antigravity are rung, and never while a dialog is open (`zeno docs limits`); `zeno docs
harnesses` says what Zeno gets from each harness. `zeno docs msg` is all of it. `pane send`, below, is the keyboard: for
answering a prompt, not for telling an agent something.

If a pane opens a startup dialog while Zeno still has a wake queued for it, Zeno tells the sender in the
conversation. A helper's parent gets the usual helper notice about the dialog. To watch a pane
start, wait for its first turn or a problem that needs your attention.

    zeno pane wait --pane "$A" --until working,blocked,error,crashed

`working` means the agent started a turn. `blocked` means it needs an answer. `error` is the
failure state displayed by a plain pane's command, and `crashed` means the daemon recorded an
agent crash. Use `zeno pane read --pane "$A"` to see what the pane displayed.

Neither split moved the keyboard. Making a pane is not the same act as looking at one, and an
agent opening three panes should not drag somebody's cursor through all three. `--focus` asks
for it.

`--run` hands the command to the daemon with the split, and the new pane's shell runs it as it
starts rather than having it typed in, so a program still starting up cannot miss it. That is why
the command travels with the split instead of arriving as a `pane send` afterwards. When the
command exits, the pane drops to a shell.

`--prompt` gives the agent a first prompt without anybody waiting for it to start:

    A=$(zeno pane new --down --run claude --prompt-file brief.md)

The pane's daemon holds the prompt and types it into the agent's prompt, then presses Return,
once the agent is idle at an empty prompt. That is after it has started, and after any dialog it
opened first, such as Claude Code's folder-trust question, has been answered. `pane new` still
prints the callsign at once. The text goes in verbatim, several lines included, as one paste.
`--prompt-file` reads the file, or stdin for `-`, on the machine the command runs on, less its
trailing newlines, so a brief that exists only on the Mac reaches an agent made on a devenv. Both
need `--run`, and only one of them may be given. A prompt not typed within 10 minutes is dropped,
as is one whose pane closes first or whose program is not an agent Zeno recognizes, and the
daemon's log says which with a `pane.prompt.dropped` record. Typing your own text into the agent
before Zeno queues its first prompt also drops the held prompt, and so does a command that exits
before any agent starts in the pane.

`--cwd` says where the new pane starts, and a relative path means what it means everywhere else:
relative to the directory `zeno` is running in. `zeno pane new --cwd ../other-worktree` from
one worktree opens a pane in its sibling. With no `--cwd` the pane starts where the pane being
split is, which is what the chord does, and `tab new` does the same with the pane it is made
beside. A directory taken that way that has since been removed starts the pane at home instead,
while a `--cwd` that cannot be entered is refused, since that directory is the one you asked
for.

## Watching what they do

    zeno window --json | jq -r '.panes[] | select(.state == "blocked") | "\(.pane) \(.label)"'

That is one look. To find out when an agent finishes, wait on it rather than looking again:

    zeno pane wait --pane p1w3r0ab2n --until idle,blocked --timeout 600

It blocks until the pane's agent is idle or blocked, prints the pane and its state -
`p1w3r0ab2n  done` - and exits 0. `idle` is also met by `done`, which is an idle nobody has looked
at, and not by `waiting`: an agent that ended its turn to wait on a gate it started has not
finished, so the wait goes on until it has. A Claude Code whose turn ended with background shells
still running is waiting on them, since a shell that ends starts its next turn, but for 10 minutes
at most: the line saying so stays for as long as a shell lives, so after that the pane reads idle,
its turn finished, which is what a dev server left running comes to. A wait the agent declared
outlasts a turn Zeno typed, a wake for a message or a compaction, since that turn is not its
work waking it. Where nothing is known to end it, from a harness whose own finished jobs do not
wake it or once carried through such a turn, it lasts 10 minutes at most, and the pane then
reads idle, its turn finished. One declared with `report --waiting "<what>" --until-exits <pid>`
ends when that process exits instead, whatever turns come meanwhile, and the agent is then told so
in a message from `@zeno`, which wakes it: what a harness nothing else wakes when its work ends,
Codex, declares. A process that has exited counts even while nobody has reaped it, and so does
one whose pid another process has taken since, told apart by when each started. When waiting on a reviewer or helper, declare the sender instead:

    "$ZENO_DAEMON" report --waiting "review from otter" --until-message-from otter

That wait ends when Zeno delivers a message from that pane, including one its hooks read, or
when that pane closes. If a helper's launch command exits before an agent starts, Zeno tells
the parent and removes the helper from waits on the same daemon. To wait on whichever of several
helpers answers first, name them all, separated by commas or by giving the flag again
(`--until-message-from otter,heron`). A message from any of them ends the wait. A helper that
closes or fails to launch only takes itself off the list. The wait ends once the list is empty.
A wait names at most 32 senders. Declared after that pane's message reached you in the same turn, and before
you posted to it again, it is not held, since the answer has come. Other senders and compactions
leave it active. A message queued behind a draft or dialog has not been delivered yet. The sender
is read as `msg post --to` reads a name: a pane id, callsign, or unique name, on this machine or a
linked one, or `@human` for the person. A message from the person ends the wait from any machine
or from the banner. The wait also ends when they start a new turn by replying in the pane.
An unknown or ambiguous name, your own pane, a closed pane, an empty wait, or combining
`--until-message-from` with `--until-exits` is refused. Declaring another wait or an empty wait replaces or clears either
condition.

Add `--until-time` to any wait to give it a deadline. Use a whole number and a unit, such as `30s`,
`45m`, `2h`, or `1d`. A day is 24 hours.

    "$ZENO_DAEMON" report --waiting "the two subagents" --until-time 45m

If you still hold the wait when that long has passed, Zeno ends it and tells you in a message
from `@zeno`, which wakes you, so work that hangs does not leave you waiting for good. The
message says what had not happened: the process still running, or no message arrived. A wait with
a deadline has no 10 minute limit. With `--until-exits` or `--until-message-from` the deadline
lasts as long as that wait does; alone, it ends with the wait at your next turn, and nothing wakes
you then. The deadline is a time of day once declared, so it holds through a restart of the
daemon.

Add `waiting` to the list to hear of a wait too. `--timeout` gives up with exit 5, and
leaving it off waits for as long as it takes. Give `--pane` more than once to wait for the first of
several agents. A pane that runs no program has no state, so waiting for one there is refused. Where
a plugin's type draws the pane, `zeno pane next-event` waits for what that type tells
(`zeno docs pane-types`).

On a pane running no recognized agent, `pane wait` follows the displayed state (`working`,
`blocked`, `idle`, `done`, or `error`), which comes from an OSC 7501 report or from the command
the shell is running (`zeno docs window`, Program status). So `cargo test` can be waited on with
`--until done,error` whether or not it reports anything, once it runs past `[shell]
command_done_after_seconds`. When neither says anything, `pane wait` sees `unknown`, as it does
after a quicker command. On a pane running a recognized agent, `pane wait` always follows
detector state (`hook > screen > process`), even when the harness manifest sets
`trust_osc_7501 = true`, so arbitrary program output on an agent's PTY cannot clear a wait. When an
agent pane's displayed OSC 7501 state differs from its detector state, `zeno window` prints
`(detector: <state>)` beside the row and `zeno window --json` carries both `display_state` and
`state`.

An agent that has just started reads `unknown` for about three seconds, until Zeno has read its
screen - and, when its manifest has an idle rule, until a rule first recognizes that screen, however
long the launch takes (`zeno docs window`) - so a wait started straight after `pane new --run`
answers with what the agent opened on: `blocked` at Claude Code's folder-trust dialog, which `zeno
pane send <pane> --key down --enter` answers, or `working` for an agent started with a first prompt, never
an `idle` from before its screen counted.

A wait also ends when the daemon holding its pane stops answering - a devenv over a dropped VPN -
because nothing the agent does reaches the window until the daemon is back. It exits 4 at once
rather than sitting out `--timeout`, since 5 would say the agent is still working and nobody can
tell. Waiting changes nothing, so run it again once `zeno window` shows that daemon `connected`.

A wait on a pane that is or goes `stuck` ends refused, with exit 1, saying which program stopped
reading its input and how much it left unread: it gets nowhere until the program reads again, and
nothing a wait does can make it. `zeno pane restart`, below, ends it and resumes its session. That is true of a wait started on a pane already stuck.
`--until reading` waits for it to read again instead: it is no state, and any state but `stuck`
meets it, so a pane that is not stuck answers it at once. `--until stuck` waits for a pane to get
stuck, and is answered by it.

`--until` is a condition rather than an event, so a pane already there answers at once. After
handing an idle agent work, wait for it to start before waiting for it to stop:

    zeno msg post --to p1w3r0ab2n --file brief.md
    zeno pane wait --pane p1w3r0ab2n --until working --timeout 60 &&
      zeno pane wait --pane p1w3r0ab2n --until idle,blocked

A Return or Esc sent to a blocked pane makes it read `working` at once, until its screen shows what
came of the key. A dialog that ignores the key reads `blocked` again five seconds later, as it is,
and a wait for `blocked` is answered by it. It keeps the time it first blocked at, so `zeno
window` counts from then, and neither its parent nor a window is told of it a second time.

A wait can also end on how full an agent's context is, which is when an orchestrator wants to
compact a worker rather than let it run out:

    zeno pane wait --pane p1w3r0ab2n --until idle --context 80

It ends once the agent says its context is at least 80% full, or once it is idle, whichever comes
first. A wait given `--context` prints the context the agent last said beside the state, whichever
ended it - `p1w3r0ab2n  working  83% context` - and `--json` adds it as `context_used`. Only a harness whose adapter reports its context can meet `--context` (`zeno docs
harnesses`), and a fresh session may not have said it yet, so a wait on a pane that has not says so
on stderr as it begins and goes on waiting for the rest of what it was asked.

To follow several agents at once, watch the window instead:

    $ zeno window --watch
    p1w3r07bsd  unknown  ~/src/zeno
    p1w3r0ab2n  working  🤖 A
    p1w3r0cd4x  working  🤖 B
    p1w3r0ab2n  blocked  🤖 A

A line for every pane as it stands, then a line each time any of them changes state or closes,
until you stop it. Each line is written when the change happens, so a `while read` loop or a
`grep --line-buffered` acts on it straight away, and nothing that happens between two looks is
missed. `--json` makes each line an object carrying `since`; `zeno docs window` has the shape.

A daemon that stops answering gets a line of its own, `devenv  stale`, and another,
`devenv  connected`, when it is back. Nothing about its panes arrives in between, so their last
lines are the last the window heard.

`blocked` is an agent waiting on somebody. Answer it by name:

    zeno pane send --pane p1w3r0ab2n 'yes, go ahead' --enter

The pane can also come first, as `pane read` and `pane wait` take it: `zeno pane send p1w3r0ab2n
'yes, go ahead' --enter` is the same send. With `--pane`, every word after the command is text. A
send that names no pane is refused, so a pane's name written where the text goes is never typed into
your own prompt instead; `--self` sends to the pane the command runs in, or outside a pane to the
one the keyboard is on.

`--enter` presses Return. Without it the text sits on the pane's prompt, which is what you want
when a person should read it before it runs. On its own, `zeno pane send --pane p1w3r0ab2n
--enter` presses Return and nothing else, which takes whatever a dialog has highlighted.

Text is refused when the agent's prompt already holds something, a person's draft or a line left
unsent, since the next Return would submit the two as one prompt: a `/clear` sent there runs as
words at the end of the draft. The refusal quotes what the prompt holds and nothing is typed.
Clear the prompt first, or send with `--append` to add to it. Keys, Return alone and a lone
space with `--enter`, which submits a Claude Code prompt where Return alone does not, are never
refused this way, and nor is a pane whose prompt the daemon cannot read: a dialog, a menu, a
shell.

`--when-idle` holds the text until the agent is idle at an empty prompt, and then types it there
and presses Return, the way `pane new --prompt` types a first prompt:

    zeno pane send --pane p1w3r0ab2n --when-idle --file next-step.md

It exits 0 as soon as the pane's daemon holds the text, so a script or a schedule that runs it
does not wait out the agent's turn. The text is typed verbatim, with no `[zeno]` line around it
and no conversation made for it; a message (`zeno docs msg`) is what to use when the agent
should be able to answer. The daemon gives the text up after 30 minutes and logs a
`pane.prompt.dropped` record saying why. A pane holds one such text at a time, so a second
`--when-idle` send is refused while the first waits, and for a moment after it is typed, until
the daemon has seen the agent take it. A pane running no agent Zeno recognizes is
refused at once. `--key`, `--append` and `--confirm` cannot be given with it, and `--enter`
changes nothing, since Return is always pressed.

A dialog or a menu - a folder-trust question, a plan to approve, an approval prompt - reads keys
and ignores text, so a `2` or an arrow sent as text changes nothing there. `--key` presses one:

    zeno pane send --pane p1w3r0ab2n --key down --enter
    zeno pane send --pane p1w3r0ab2n --key esc

A key is spelled as a keybinding in the config file is: `up`, `down`, `left`, `right`, `enter`,
`esc`, `tab`, `space`, `backspace`, `delete`, `home`, `end`, `pageup`, `pagedown`, `f1` to `f12`,
a letter or a digit, with `ctrl+`, `alt+`, `shift+` or `cmd+` in front (`ctrl+c`). Give `--key`
once per key. A send goes out in one order wherever its flags are written: the text, then each
key in the order given, then Return. Each key is pressed on its own, a moment after the last, so
the dialog has drawn what one key did before it reads the next. Anything else typed into the pane
waits for the send's last key, so one send presses at most 32 keys and refuses more without
sending any. Read the pane first: an option's place in the list, and which one starts highlighted,
are the harness's, and a list can wrap from its last option to its first.

A key reaches a program outside a dialog too, encoded as a terminal encodes it for that program's
modes. `--key shift+tab` is how one agent cycles another Claude Code's permission mode:

    zeno pane send --pane p1w3r0ab2n --key shift+tab

After a send with `--key`, Zeno allows time for the gaps between keys. It then waits for a
visible text change followed by 100 ms of quiet. If no change appears, it returns after 300 ms.
Continuous changes have a one-second limit after the key gaps. The wait watches the pane's
visible text and cannot tell which key a change answers: in a send of several keys, a late redraw
from an earlier key can end it before the last key has drawn. Send one key per command when each
must land before the next.
Read the pane after moving a selection to check where it landed.

In a pane whose type draws rows, such as a file browser, the type itself says what became of the
send, so nothing is read back. Its text goes to the input or the filter that has the keys. Where
nothing takes text, exit 1 says so, and neither the text nor a key or Return sent with it does
anything: press the keys of a list with `--key j`. Exit 4 says that the type is still busy with
earlier input and has yet to come to this.

Whether Return submits is the receiving harness's to decide, and exit 0 says the daemon took the
text and the keys rather than that the agent heard them. Where that matters, ask:

    zeno pane send --pane p1w3r0ab2n 'yes, go ahead' --enter --confirm

`--confirm` reads the pane just before the send and again after it, and exits non-zero unless
the text shows on the pane more times than it did before, or the pane changed and still shows
it - so text the pane already showed does not confirm a send to a pane that did not change. A
send of keys or Return alone has no text to find, and is confirmed once the pane changes at all. It costs a round trip and it proves arrival rather than submission;
`zeno docs limits` is what it does and does not catch. Exit 1 says the pane shows the text was
not taken. Exit 4 says the pane changed without showing it, as it does after an agent takes a slash
command, so read the pane before sending it again.

Multi-line text is one send. It reaches the harness as a single paste rather than as a
submission per line - though a harness may fold a long paste into a placeholder that waits for a
person, which is one reason a brief goes by `zeno msg post` instead.

Text with quotes in it does not have to be quoted at all. `--file` sends what a file holds, and
`-` sends what arrives on stdin:

    zeno pane send --pane p1w3r0ab2n --file brief.md --enter
    zeno pane send --pane p1w3r0ab2n - --enter <<'EOF'
    it's slot 3's turn: read brief.md and say "ready" when you have
    EOF

Both drop the text's trailing newlines, the way `"$(cat brief.md)"` does, so a file's final
newline is not sent as part of the message; `--enter` is how you ask for Return. `--file` is the
one that works when stdin already carries the command itself, as it does when a command is piped
to a shell on another machine.

## Reading what they printed

`zeno window` says what state an agent is in and what it says it is working on. Neither of those
is its output, and an agent that has stopped tells you it stopped rather than why:

    zeno pane read --pane p1w3r0ab2n

The pane's text, newest row last, as far back as the window will go. `--rows 40` asks for the last
forty rows it printed, which is what checking on somebody wants. It is a count and not a ceiling:
a quiet pane sitting at a prompt still answers with its last forty rows, not with the blank space
under them. `--json` adds `rows` and `truncated` beside the text; `truncated` is how you learn
there is history the read did not reach, whether because you asked for fewer rows or because the
pane holds more than a read can reach. History the pane has already trimmed at its scrollback
limit is gone for every read, and does not count.

Use `zeno pane read --pane p1w3r0ab2n --find FAIL` to search the active screen and its history
without fetching pages of text. Search treats the text literally and ignores ASCII case.
It prints one zero-based row number for each row where a match starts, oldest first. These are
the same numbers the daemon API reads, which stay stable as scrollback trims rows above them
and can change on reflow. `--json` returns `rows` and `alternate`, which says whether the numbers
refer to the alternate screen. Search requires daemon protocol 1.26.

To collect what an agent reported when its turn ended, read the turn instead of guessing a
count:

    zeno pane read --pane p1w3r0ab2n --turn

That is what the agent printed since it last went to work: from the first row that no longer reads
as the screen did at that moment, to the last row with anything on it. The turn before it is left
out, and so is the brief you sent, which the harness echoed before it started. A turn runs until
the agent is idle again, so a dialog it stopped at along the way does not start another, and nor
does a line Zeno types into the agent for its own sake, such as the pane's name for the
session: the read still finds the agent's last answer. A wake for a message does start one, since
what the agent does about the message is its answer. A pane whose agent has not gone to work
since its daemon began watching it has no turn to read, and the read is refused saying so;
`--rows` still answers. `--turn` and `--rows` are one or the other.

How far back the window goes is the daemon's limit rather than a promise made here; see
`zeno docs limits`.

To see why a pane reads the state it does, ask detection rather than its output:

    zeno pane detect --pane p1w3r0ab2n

That names the agent found in the pane and the manifest that read its screen, shows each rule
that matched and the one that decided, and says what the pane publishes and where that came from.
`zeno pane capture` saves the screen to a file to judge later. `zeno docs adapters` covers
both, and writing a manifest with them.

## Compacting an agent

An agent near the end of its context can be compacted before it runs out, with what its summary
should keep:

    zeno pane compact --pane p1w3r0ab2n keep the parser notes and the failing test

The daemon types the harness's own compact command at the agent's prompt - `/compact keep the
parser notes and the failing test` for Claude Code - once the agent is idle and its prompt is
empty, under the rules a message's ring is typed by, and never while it works. So an agent can
compact itself: `zeno pane compact` from inside its own pane, with no `--pane`, runs once its
turn ends. Exit 0 says the daemon will type it, not that it has. A second compaction asked for
before the first is typed replaces it.

From when the agent takes the compaction until it has run, the pane reads working, even under a
harness that reports nothing of a compaction typed at its prompt, as Claude Code does not. An
agent at rest with a compaction or its prompt waiting is about to work on it, so `pane wait
--until idle,done` started meanwhile waits for the compaction to run rather than ending at once.

Use `--then` to give the agent its next prompt after compaction. Zeno queues it in Antigravity's
composer while compaction runs. Other harnesses receive it at their next idle, empty prompt:

    zeno pane compact "keep the plan and the failing test" --then "carry on with step 3 of the plan"

The focus and the follow-up prompt each accept up to 64 KiB after trimming surrounding whitespace.
Keep the focus on one line. The follow-up can include line feeds, which Zeno sends as a single
bracketed paste followed by Return. The agent must enable bracketed paste to receive a multiline
prompt. Both fields refuse other control characters.

A later compaction replaces a prompt still waiting along with the compaction, and a
compaction the daemon gives up typing takes its prompt with it. This can happen if a dialog opens,
the line exceeds the terminal's canonical input limit, or Claude Code folds the whole command into
a paste placeholder. The daemon log gives the reason and says whether it dropped the prompt.
A restart or other departure of the agent also drops a queued compaction and its prompt, and a
prompt is dropped if the agent's context changes again before it is typed.

When a prompt given with `--then` is dropped, the daemon logs `daemon.compact.prompt_lost` with the
reason, and `@zeno` tells the pane's parent. A pane with no parent has nobody to tell, so only the
log says so. A plugin hears it from the ending of its own request.

A message for the agent waits for both. Once the compaction has been typed, and while one waits at
an agent at rest, a wake for a message - an urgent one included - is held until the prompt to
carry on with has been typed, so the agent reads its message after it has picked its work back up
rather than in place of it.

While a compaction or its prompt waits, `zeno window` says so on the agent's row and what it
waits for: `(compaction queued, waiting for its 1 sub-agent and its turn to end)`. `pane compact`
says the same when the agent is not at its prompt. Claude Code's "Waiting for 1 background agent
to finish" screen has a ready parent prompt at 2.1.318, so the child alone does not hold the
compaction. A parent still in its turn, a draft or a covering notice does.

What follows the command is a focus, one line, for a harness that takes one. A harness that gives
no way to compact it from its prompt, or takes no focus when given one, is refused with the reason
(`zeno docs harnesses` has which), and so is a pane running no agent.

The window asks the same, with no focus: Compact Agent in the Pane menu, in a pane's and an agent
row's right-click menu, and on the `compact_pane` action, which ships with no chord.

### Only if nothing has changed

A script deciding to compact an agent decides on what it read a moment ago, so a compaction can
say what must still hold:

    zeno pane compact --pane otter --expect-session s-1 --unless-pending --operation full

`--expect-session` names the session `zeno window --json` gave the pane, and `--expect-no-session`
asks for none. `--expect-context` names the pane's context generation, a number that rises each
time its agent starts a new context, which the API gives as `Pane.context` (`zeno docs api`).
`--unless-pending` refuses when a compaction, a clear or the prompt after one already waits. Each
is checked when the daemon takes the request and again just before it types it: a request
refused says which guard failed, as `guard session`, `guard context_generation` or
`guard pending`, and one whose pane moved on before it was typed is dropped. `--operation` names
the work, and the same command with `--cancel` takes it back if it has not been typed yet, leaving
whatever somebody else queued. A repeat under the name while the work is queued queues nothing,
and after it was typed says so and types nothing again.
Without `--operation`, `--cancel` takes back an unnamed compaction or clear of the command's
kind in the selected pane. It also takes back its follow-up prompt if that prompt is still queued.
`pane clear` takes the same flags. A request with any of them is refused, saying so, on a daemon
too old to check them, rather than typed regardless.

With `compact_at = 80` in the config file's `[plugins.compaction]`, Zeno also compacts an agent
once it reports its context 80% full, once each time it crosses that line. It is off unless the file
says so (`docs/configuration.md`). `pane wait --context`, above, is the way to choose the moment
yourself.

### Being told to compact, and setting it for one pane

With `nudge_at = 60` in `[plugins.compaction]`, Zeno posts the agent a message from `@zeno`
once its context is 60% full, once per crossing:

    Your context is 62% full, past the 60% this pane is set to be reminded at. If you have not
    compacted since this was sent, compact yourself at your next clean break: `zeno pane
    compact <what to keep> --then <prompt to carry on>`. Zeno compacts you itself at 85%.

A Codex agent is given `zeno pane compact --then <prompt to carry on>`, since its compaction
takes nothing to keep. It arrives as any message does, at the agent's next idle, empty prompt or
when it next reads, and its last sentence is there only when a `compact_at` applies to the pane.
The config file sets both thresholds for every agent, by harness and by directory
(`docs/configuration.md`). A pane's own setting beats all of those, and anybody can set it, for
their own pane or another:

    zeno pane compaction --nudge-at 55                 # this pane
    zeno pane compaction --pane otter --nudge-at 40 --compact-at 70
    zeno pane compaction --pane otter --compact-at-tokens 400000
    zeno pane compaction --pane otter --no-compact     # never compact otter unasked
    zeno pane compaction --pane otter --clear          # back to what the config says

So an agent that knows its task needs an early compaction sets its own line, and one that starts
helpers sets theirs. Each flag changes one key and leaves the others as they were;
`--compact-at-tokens` and `--nudge-at-tokens` set a threshold as a count of tokens, which fires
beside the percent on whichever the context reaches first. `--no-nudge` and `--no-compact` turn a
threshold off for the pane in both units whatever the config says, and `--clear` forgets all four
of the pane's own settings. They are the `compaction` plugin's settings for that pane, so `zeno
plugin set --pane otter compaction.nudge_at 40` does the same (`zeno docs plugins`). They last
as long as the pane does: through a daemon restart, a newer Zeno taking the pane over, and
Reopen Pane. An older Zeno taking the pane over drops them.

With no flag it changes nothing and says what applies to the pane and where each came from:

    $ zeno pane compaction --pane otter
    compact at 85%, from the config file's [plugins.compaction]
    nudge at 50%, from the config file's [[directory]] ~/src/zeno

`off` stands where a threshold is `"none"` or nothing sets it, and a line in tokens follows for
each `_tokens` key anything sets. A nudge that will never be sent says why: its thresholds are not
below the pane's compaction in the same unit, or the agent's harness gives Zeno no way to compact
it, which is OpenCode today. `--json` gives the same objects `zeno window --json` carries on each
pane, `compact_at`, `nudge_at`, `compact_at_tokens` and `nudge_at_tokens`. A pane
on a daemon from before Zeno 0.25 has neither, and setting a pane's own is refused on a daemon
from before Zeno 0.31, which runs no plugin.

## Clearing an agent

An agent whose context holds nothing worth keeping can be cleared instead, which begins a new
session in its harness:

    zeno pane clear otter --then "read brief-2.md and start"

The daemon types the harness's clear command, `/clear` for Claude Code and for Codex, the way it
types a compaction: once the agent is idle at an empty prompt, never while it works, and with
`--then` typed as its next prompt once the clear has run. The two share one place to wait, so a
clear asked for while a compaction waits replaces it, and the other way round, and `zeno window`
shows a waiting clear as `compaction queued`. A harness that gives no way to clear it from its
prompt is refused with the reason (`zeno docs harnesses`), and so is a pane running no agent.

The window asks the same, with no prompt to follow: Clear Context in a pane's and an agent row's
right-click menu and in the Pane menu, greyed where the pane's daemon says its agent cannot be
cleared, and on the `clear_pane` action, which ships with no chord since a clear throws the
context away. `zeno window --json` gives that answer as each agent's `clearable`.

Codex reports its new session only at the first prompt after a clear, so until that prompt the
pane's `resume` still names the conversation the clear left, and a restart or a daemon restart in
that window brings the old one back. `--then` closes the window at once.

## Marking an agent unread

An agent you glanced at when it finished reads `idle` from then on. To have it keep asking until
you come back to it, as an email marked unread does, mark it:

    zeno pane unread otter

It reads `done` again, in every window, and is among what the chord to the pane asking for you
goes to, with no banner raised. The first look at it clears that, as it clears any finish: on a
pane you are looking at when you mark it, the first look after it has been off screen or its
window has lost the keyboard. Only an agent that reads `idle` can be marked; a busy one asks for
you on its own when it next finishes or blocks. Choose Mark as Unread from the right-click menu
of a pane or its agent row. The omni bar and the optional `core.mark_unread` keybinding act on
the focused pane. In `zeno window --json`, `markable_unread` says whether the agent can be
marked.

`zeno pane seen otter` does what the first look does, without anybody looking: the agent reads
`idle` again in every window. On a pane with no finish to see it changes nothing.

## Restarting an agent

    zeno pane restart --pane p1w3r0ab2n
    zeno pane restart --pane p1w3r0ab2n --env HTTPS_PROXY=http://proxy:3128

This ends the agent in the pane and brings its session back in the same pane, by running what a
daemon restart would: the `resume` on its row of `zeno window --json`, which is its harness's
resume with the flags the agent was started with (`zeno docs harnesses`). It is the way out for
an agent that is `stuck`, and it works on any agent whose session can be resumed, so a dozen
agents can pick up a changed proxy without losing their conversations. `--env` sets a variable
for the resumed agent alone, and can be given more than once. The pane keeps the variables with
its resume while that agent runs, so a daemon restart or a reopen brings it back with them too;
the next restart replaces them with its own `--env`, or none. Their values are kept in the
daemon's state file, `~/.zeno/daemon/<install>.state.json`, which only you can read, and never
in `zeno window`, the API or the run log.

The daemon first throws away what waits for the agent to read, in its own queue and in the
terminal, since a stuck agent leaves kilobytes of it and its shell would run whatever is left as
a command. It refuses anything typed into the pane until it is done. Then it asks the agent's
processes to end, kills them if they have not after fifteen seconds, waits for the pane's shell to
draw its prompt, and types the resume there. It answers once the resume is typed, usually a few
seconds later, saying what it typed:

    p1w3r0ab2n  ended claude and typed: 'claude' '--model' 'opus' '--resume' 'b1c2d3'

Then wait for the agent as for any you have just started, with `zeno pane wait --until idle`.
A message waiting for the agent, or posted to it while it restarts, waits for the resumed one and
rings it once it is idle. A compaction queued for it does not: `pane compact` asks again.
The pane goes on showing the session and resume it was restarted with, so it can be restarted
again before the resumed agent has reported anything. They go when the agent reports another
session or leaves, or when no agent has started thirty seconds after the restart. Only the agent
the resume started keeps them: one started afresh in the pane after a resume that failed shows no
session until it reports its own. A pane closed meanwhile reopens in the session it showed.

A pane that reads `crashed` restarts too. Its agent is gone, so nothing is ended: the daemon
types the resume the agent left at the pane's shell prompt, and the pane stops reading `crashed`
as the restart is accepted. A crashed agent that had reported no session is refused, saying it
crashed and left no session. `zeno pane wait --until crashed` waits for a pane to crash.

A pane whose agent has reported no session is refused with nothing ended, because there is
nothing to resume; a harness's adapter is what reports the session. So is an agent whose harness
has no resume. A restart that stops short says where it left the pane, and the command that
resumes the session by hand.

Zeno 0.39 and earlier could save a Claude Code session so that it came back as one of Claude Code's
helper processes rather than the agent. Such a pane now gets its agent back when it restarts or
reopens. If you had already resumed that session in another pane, the other pane keeps it: restarting
or reopening the first is refused, naming the pane that has the session, and after a daemon restart
the first comes back as a shell that says the same. Once the other pane is closed, `zeno pane
restart` in the first brings the session back there.

The window asks first, naming the pane and showing the command, whenever the restart would cost
something: the agent is in any state but idle or done, its program has input it has not read, or its
prompt holds text or a pasted image that has not been sent. Otherwise an idle or finished agent
restarts at once, and so does a crashed pane, which has no agent to lose. Hold Option while picking
to be asked anyway. That holds for Restart Agent… in the Pane menu, in a pane's and an agent row's
right-click menu, on the `restart_agent` action, which ships with no chord, and for the Restart…
button on the notice a stuck agent raises. The CLI does not ask, since an agent running it has
already decided.

## Restarting a pane's type

    zeno pane restart-type --pane p1w3r0ab2n
    zeno pane restart-type --pane p1w3r0ab2n --start-over

This stops the code a pane's type runs and starts it again. It is the way out when that code has
failed, which the pane's header says, or no longer answers its keys. The pane keeps what it holds:
a shell's program, an agent included, goes on running and does not notice.

The type gets back the fields it had saved. With `--start-over` those are forgotten first, so it
starts from the arguments the pane was opened with.

A pane whose type runs no code, such as an ordinary terminal, is refused. So is one whose type no
plugin provides, and its saved fields are kept for when a plugin provides the type again.

The verb asks the daemon, so it works with no window open. In the window, Restart Pane Type and
Start Pane Type Over are in the Pane menu and in the right-click menus of the pane and its agent
row, for a pane whose type runs code.

## Rearranging what you made

Three `pane new --down` in a row give a column of four, which is rarely what somebody asking for a
grid meant. Moving fixes it without ending anything:

    zeno pane move --pane p1w3r0ab2n --onto p1w3r07bsd

One verb, two outcomes, and which one you get depends on where the two panes already are. In the
same tab they trade places. In different tabs the pane joins the other's tab, immediately after it.
The window works that out from the panes rather than asking you to say, so a script that knows
where it wants an agent does not also have to know how it got there.

To say exactly where, name a side of the other pane:

    zeno pane move --pane p1w3r0ab2n --onto p1w3r07bsd --down

`--left`, `--right`, `--up` and `--down` put the pane on that side of the `--onto` pane, the two
sharing the space it had, half each, in whichever tab it is in. That is how a side by side pair
becomes one above the other, and it is what dropping a pane on another pane's edge asks for.

The two panes may be on different machines. A pane is a PTY its daemon owns, so it never changes
machine; what a move changes is where it sits, and a tab is one tree over every machine it spans,
so a devenv pane can go below a laptop pane. A machine running a zeno-daemon older than this
Zeno cannot keep such a tree, and a move beside another machine's pane is refused there, saying
which.

`--pane` is the pane the command is running in when you leave it out, like everywhere else, so an
agent can ask to be put beside another one without looking up its own name.

The second destination is a tab, named rather than pointed at through one of its panes:

    zeno pane move --pane p1w3r0ab2n --tab t1w3r07bsd

The pane stays on its machine and changes which tab it is in. Where in the tab it lands is not
said: in a tab spanning machines, or one the pane's machine has no panes in yet, it goes in as a
column at the right of the tab's tree, and in a tab on its own machine alone it goes beside that
tab's last pane. `--onto` with a side is the flag that says exactly where.

The third is a tab of its own, which is what pulling one busy agent out of a four-way split means:

    zeno pane move --pane p1w3r0ab2n --new-tab --name "the build"

One request, and nothing is created and destroyed on the way. The three destinations exclude each
other, and `--name` only goes with `--new-tab`; the tab is unnamed without it and the window
numbers it. The keyboard stays where it is in all three, because putting a pane somewhere is
arranging the window rather than going somewhere.

Panes are not the only unit. A tab is the other way to make one, and the way to put work somewhere
that does not belong in this tab at all:

    C=$(zeno tab new --run claude)

It prints the pane it made, not the tab, because the pane is what the next line needs. The tab is
made behind the one on screen, listed in the agent list, and the keyboard stays
where it was; `--focus` brings it on screen with the keyboard in it, as `cmd+t` does.

To change how much room a pane gets:

    zeno pane resize --pane p1w3r07bsd --right --by 0.2

Saying nothing but the direction takes the same step a held-down chord takes. `--by` places the
divider outright, as a share of what it divides, which is what a script wants: it cannot look at
the result and press again.

To stop working shares out at all:

    zeno pane resize --pane p1w3r07bsd --equalize

Every pane in the tab comes out the same size, however deeply the splits are nested, in one
command. `--row` narrows it to the panes beside that one and `--column` to the panes above and
below it. None of the three takes a number, which is the point of them: the tab already says how
many panes hang off each divider, and turning that into ratios is the part an agent cannot do by
looking.

`zeno window --json` says whether it landed. Every pane on screen carries a `rect` with its
share of the window, and `tabs[].layout` says how the tab splits - `zeno docs window` has
both.

## Floating panes

Open a shell over the current tab with `zeno pane new --floating`. Add `--pane otter` to choose
its tab. `zeno pane float otter` lifts an existing terminal, canvas, or conversation out of the
splits while keeping its contents and callsign. `zeno pane tile otter` returns it to its former
split when the neighbors are still there, or adds a column at the right.

    zeno pane float otter --bounds 0.125 0.25 0.75 0.5
    zeno pane float otter --minimize
    zeno pane float otter --restore
    zeno pane float otter --raise
    zeno pane float otter --lower

Bounds are fractions of the tab's content area, in x, y, width, height order, from the top left.
A float given none takes 70 percent of the width and height. The first opens in the center, and each
one after it a little lower and to the right, going on from the top left once it reaches the bottom.

A pane can also float over its window, where it stays on screen whichever tab the window shows.
Create one directly with `zeno pane new --floating --scope window` (optionally with
`--rect X Y W H` and `--minimized`), or float an existing pane with
`zeno pane float otter --scope window` or `zeno pane move otter --floating --scope window`.
Each floats over the window of the pane you name, or of the pane you run it in, unless `--window`
says another.
`zeno pane float otter` refuses a pane that already floats over its window; add `--scope tab` to
float it over a tab instead.
Change its rectangle with `zeno pane set-rect otter --x X --y Y --width W --height H`, minimize
or restore it with `zeno pane move otter --minimized` / `--restore` (or `zeno pane float`), and
tile it back with `zeno pane tile otter` or `zeno pane move otter --tiled`. Bounds are
fractions of the window's content area, and `zeno window` lists window-scoped floats under
"floating over the window".
Moving or resizing a float leaves the splits and their zoom intact. A minimized float keeps its
tab and position in the stack. Focusing it restores it and brings it to the front. Use `pane hide`
to take the pane out of every window. With no window open, `pane new --floating`, `pane float`,
`pane tile`, `pane move`, and `pane set-rect` still run through the workstation daemon.

## Out of sight

An agent that runs helpers it talks to over `zeno msg` can keep them out of the window, and out
of the notifications:

    W=$(zeno pane new --hidden --quiet --run claude)

`--hidden` makes the pane in a tab of its own that no window shows, on the machine of the pane it
was split from. Nothing draws it, and its agent runs as any other does: `pane send`, `pane read`,
`pane wait`, `pane compact` and `zeno msg` reach it by name. `zeno window` lists it after the
window's own tabs, under `hidden`, and the agent list has it under a Hidden caption, folded to a
count and the most urgent state among its panes until a click opens it. With the sidebar closed,
Window > Hidden Panes lists the same panes with their states, and picking one brings it into the window
with the keyboard on it. A pane made beside a hidden one with `pane new` is in that hidden tab
too, so a hidden agent's own helpers are hidden with it.
`--hidden` takes no side and no `--focus`, since it is not a split and nothing shows it.

A pane already open is hidden and brought back by name:

    zeno pane hide --pane p1w3r0ab2n
    zeno pane show --pane p1w3r0ab2n --focus

`pane hide` with no `--pane` hides the pane it runs in. If that was the last pane of its tab the
tab closes, and its name with it; the pane keeps its own. `pane show` puts a pane you hid back where
it was, as `pane reopen` puts back a closed one: exactly there if its tab is arranged as it was,
else beside a pane it was beside, else at the end of that tab. With that tab closed, hidden, or
spanning machines, or with more panes in its hidden tab than the one you hid, it brings back the
hidden tab holding the pane, whole, into this window, as it does a helper's. `pane move` takes it
anywhere from there. Where it was is its daemon's to remember, so it survives the daemon
restarting. The keyboard goes to it only with `--focus`. Going to a hidden pane any other way - its row, a notification, the chord to
whatever is asking, `zeno focus` - brings it back first. Hiding a hidden pane changes nothing
and exits 0, and so does showing one that is not hidden, which with `--focus` goes to it.

A whole tab is hidden the same way, from its right-click menu or by name:

    zeno tab hide --tab t1w3r07bsd

`tab hide` with no `--tab` hides the tab the window's keyboard is in, as the menu item does, which
need not be the tab it runs in: an agent putting its own tab away reads that tab's name from
`zeno window` and passes `--tab`. The tab is not taken apart: each machine holding part of it
keeps that part hidden, splits and name included, and its panes are listed with the other hidden
ones. Showing any of them brings the whole tab back, after the window's
other tabs. Hiding a hidden tab changes nothing and exits 0.

Hidden is its daemon's fact, not a window's, so a hidden pane stays hidden across the app quitting,
another window opening and the daemon restarting, and a devenv's hidden pane is hidden in every
window attached to that devenv.

`--quiet`, or later

    zeno pane quiet --pane p1w3r0ab2n
    zeno pane quiet --pane p1w3r0ab2n --off

makes a pane raise nothing for you: no notification when it blocks or finishes or its program asks,
and nothing for the chord to whatever is asking to land on. Its state still shows on its border,
its row and in `zeno window`, which marks it `(quiet)`. A message its agent addresses to you
still notifies, because addressing you was the agent's choice. Quiet and hidden are independent: a
hidden pane that is not quiet still notifies, and going to it brings it back.

The window has both too: Hide Pane and Quiet Pane in a pane's right-click menu, an agent row's,
and the Pane menu, on the `hide_pane` and `quiet_pane` actions, which ship with no chord. A hidden
pane's row offers Show Pane.

## An agent's helpers

An agent that starts agents for its own work makes each one its helper:

    W=$(zeno pane new --helper --run claude)

`--helper` makes the new pane a helper of the pane the command runs in, its parent, and the pane's
daemon keeps that on its record beside hidden and quiet, until `pane adopt` hands the helper to
another pane. A helper is made hidden and quiet, in its parent's directory, and a parent's hidden
helpers share one hidden tab: made with the first of them, each next one added as a column as wide
as the rest, and named for the parent as it was called then, `🤖 integrator's helpers`. `zeno
window` lists each helper under its parent rather than under `hidden`, and `--json` gives every
pane a `parent`, so an agent finds its own helpers with

    zeno window --json | jq -r '.panes[] | select(.parent == env.ZENO_PANE) | .pane'

`--shown` splits a helper beside its parent instead, as `pane new` does any pane, and it is still a
helper. `--notify` lets it notify you as any pane does instead of making it quiet. A hidden helper
takes no side and no `--focus`, for the reason `--hidden` takes none. `--helper-of <pane>` names
another pane as the parent, by name or id, and splits from that pane unless `--pane` says otherwise.
Outside every pane `--helper` is refused, since there is no pane for it to mean.

A parent's helpers come forward together and go back together:

    zeno pane show --helpers-of integrator
    zeno pane hide --helpers-of integrator

`--helpers-of` takes the parent by name or id. `pane show` brings every hidden tab holding one of
its helpers into this window, just after the tab holding the parent, or after the others when the
parent's tab is not in this window, with the helpers arranged as they were, and the
keyboard goes to the first of them only with `--focus`; a helper made while they are on screen
joins them there. A helpers' tab that only Zeno has named is named again then, for the parent as
it is called now; a tab you renamed keeps your name. `pane hide` sends back every tab on screen
that holds nothing but the parent's helpers, so a helper you moved into a tab beside other panes
stays there, and `pane hide --pane` hides it alone. Showing
helpers already on screen and hiding helpers already hidden change nothing and exit 0; a pane with
no helpers is refused. Showing one helper with `pane show --pane`, or going to it from its row, a
notification or the chord, brings back the tab it shares with the others in the same way, and the
keyboard lands on the helper you asked for.

The agent list shows helpers as pills on their parent's row. Click the pills to open a flat list
of helper lines, including helpers of helpers. A hidden helper appears under its parent whenever
the parent has a row. When a helpers-only tab comes forward, the helpers stay under their parent
if the parent's tab is in this window. Their rows and the numbered shortcuts stay in place.

The helper's line highlights when it has the keyboard. Closing the helper list moves the
highlight to the parent's row. When the parent's tab is folded, its caption carries the highlight.
A helper split beside other panes in a regular tab keeps its row there.

A pill's height and fill show its helper's state. Hovering a pill shows the helper's name,
state, directory and parent. The parent's row and its pills offer Show Helpers and Hide Helpers in
their right-click menus. If a helper's parent is gone, the helper appears in its own tab when
shown and under Hidden when hidden.

A helper is quiet because its parent hears from it instead of you. When a helper becomes blocked or
stuck, or goes idle without having posted since it last went to work, and stays so
for 10 seconds, its daemon tells the parent once, in a message from `@zeno` that says why and
what answers it (`zeno docs msg`), whether or not the helper is quiet. While the parent is at
work it is told once its turn ends, and only if the helper still needs it: a parent approving its
helpers' plans one after another is not told about dialogs it has already answered. A helper
that posts its report and then goes idle is not reported. Nor is one waiting on its own work:
while its harness reports sub-agents running, its 10 seconds start when the last of them ends,
for at most 10 minutes after it went idle, and while its screen shows it waiting on background
tasks, as Antigravity's task panel does, it reads as waiting. A declared wait that lasts 10 minutes
is noticed once, naming what it waits on and how to inspect the helper. The wait stays active:
a long build may still be progressing. This includes waits on a process or another sender and
plain waits a harness's jobs are expected to end. A wake or compaction does not end the wait,
but a helper that works through a turn begun after it is not waiting while it works: its 10
minutes count from when it last stopped. Explicitly declaring a replacement wait restarts them
too. A limited wait can expire earlier and use the expiry notice below. A wait given a deadline
with `--until-time` is the helper saying when to worry: Zeno ends it and wakes the helper there,
so its parent hears of it only if it still stands 10 seconds past the deadline.

A helper whose agent crashed (`zeno docs window`) is told to its parent once, 10 seconds after
the crash. The notice gives the exit status and signal, the path to a macOS crash report or a systemd
core dump if Zeno found one, and `zeno pane restart --pane <callsign>` if the agent reported a
session to resume. Zeno restarts nothing itself. `notify_crash = false` under `[plugins.helpers]`
turns the notice off.

The helper's daemon checks whether a parent on another machine can hear it and holds the notice
while the parent is busy. A long-wait notice gives the observation time in UTC. The helper may
have finished by the time its parent reads the notice.

Zeno does not report a helper that goes idle after a compaction or a rename Zeno typed, or
after a compaction its harness started by itself while idle, as Claude Code does before its
prompt cache expires: none of these counts as going to work. A helper whose declared wait ran
out with nothing ending it is reported as that,
naming the wait. While its
parent's pane holds no agent, because the agent exited to its shell or the helper was made from a
plain shell, a quiet helper asks for you as if it were not quiet, since nothing there hears it.

A helper and its parent can be on different machines, made with `--daemon` or `--helper-of`. The
parent is told on its own machine, which needs a window attached to both, since that is what links
them. While the parent's machine is not answering, a quiet helper asks for you as if it were not
quiet, since nobody else can act.

The relation is to the parent's pane, so an agent resumed in the same pane keeps its helpers. When
the parent's pane closes, its helpers close with it: each one once it has spent 10 seconds with its
agent idle or done, or with no agent in it. A helper that is working, waiting, blocked or stuck
runs on until it is idle, and stops being quiet meanwhile, since nobody else is left to hear from
it. You are told once, in a message from `@zeno`, of the helpers
still running 10 seconds after their parent closed, and of none that closed with it. A helper's own
helpers follow it the same way. Each closes as `pane close` closes a pane, so `pane reopen` brings
it back in its session.

The built-in `helpers` plugin sends these notices and requests orphan closure. If the plugin
is disabled or fails to run, orphaned helpers stay open and can ask for you like other panes.
`zeno plugin status helpers` says what the plugin is doing.

Click **Show Helpers** on Zeno's banner or click the macOS notification to bring the helpers
forward and keep them open until you close them. If the helpers have already closed, the notice
opens the conversation. You can also run `pane show --helpers-of` with the closed parent's ID
from the notice. To take over a single helper, bring it forward with
`pane show --pane` or reopen it by itself while its parent is closed. The window tells the helpers'
daemon when their parent on another machine closes. If no window is open, the next window to
open tells the daemon when it finds the parent absent.

An agent that takes over another's work takes its helpers too, so that what they need reaches the
agent that can act on it:

    zeno pane adopt otter
    zeno pane adopt --helpers-of integrator --parent heron

`pane adopt` makes a helper, by name or id, a helper of the pane the command runs in, or of the pane
`--parent` names, and prints a line saying whose helper each one is now. `--helpers-of` hands over
every helper of a pane, on every machine, but the new parent itself, and takes a parent that has
closed by its id, as `pane show` does. A helper in the tab made for its old parent's helpers, or in
a hidden tab holding only them, moves among its new parent's helpers on its own machine; one you put
in a tab of your own stays there. A helper whose parent had closed is quiet again and no longer
closes once idle. From then on the new parent is told when the helper needs somebody, including a
need the old parent was already told of, and closing the new parent closes it as closing the old one
would have. Only a helper can be adopted, and its new parent cannot be the helper itself or one of
its own helpers at any depth; each of these is refused before any helper is handed over. A plugin
does the same with `zeno.pane.adopt`, and a program with the API's `pane.adopt`.

A helper is a pane started for its parent's own work. An agent you ask to start a peer, one that
takes part of the work at its own level and answers to you, starts it with plain `zeno pane
new`. Zeno never infers the relation, so a pane made from inside another pane is nobody's
helper unless `--helper` said so.

## Bringing back a closed pane

A pane closed by mistake can be brought back for an hour after it closed:

    zeno pane reopen --pane otter
    zeno pane reopen
    zeno pane reopen --list

`--pane` takes the callsign or id the pane had when it closed; with no `--pane`, the pane closed
most recently in this window comes back, or failing that the one closed most recently on any
machine it shows. A helper that closed with its parent is passed over then, while any other pane
can be reopened, so the parent comes back rather than a helper that closed just after it. It comes
back under its id, its callsign and its name, in the directory it was
in, and where it was in its tab: exactly there when the tab has not changed, else beside a pane it
was beside, else at the tab's end. A pane whose tab closed with it comes back in a new tab
with the old tab's name, and the other panes of that tab then go back into the new one the same
way. An agent whose harness reported its session (`zeno docs harnesses`) is
started again in that session with the flags it ran with, as a daemon restart brings it back, and
messages reach it again, since it is the same pane. What was on its screen is not kept. A pane that
ran no agent, or whose agent reported no session, comes back as a shell.

It prints the pane's callsign, as `pane new` does, and `--json` adds its id, whether its session
was resumed, and the callsign or name it could not have back. It gets both back unless an open pane
holds either now: no pane is drawn the callsign or the name of a closed pane that can still be
reopened, but a pane can be renamed to one. `--focus` puts the keyboard on it. `--list` lists what
can be reopened, newest first, with what each ran, where, and for how much longer. A helper that
closed with its parent says so, as Recently Closed does: `closed with otter`, or `closed with its
parent` once the parent can no longer be reopened, or with no window open when the parent was on
another machine. `--json` gives `closed_with_parent`, and the parent's callsign as `parent` for
any helper whose parent can be named, `null` otherwise.

A reopen starts the pane only once whatever ran in it has ended, so an agent closed a moment ago is
never resumed beside itself. That takes a few seconds at most: a closed pane's programs are killed
three seconds after they are asked to end.

Only a pane somebody closed is remembered, from the window, `pane close`, `tab close` or the API,
and not one whose program ended on its own. Its daemon remembers it for `reopen_closed_minutes` in
the config file, an hour unless that says otherwise, and through a restart of the daemon; at most
64 at a time, so a busy hour can push the oldest out sooner. A parent brought back brings back the
helpers on its own machine that closed with it, and theirs, each hidden among its helpers and quiet
again. It also takes back a helper there that is still running, or that you reopened first.

The window has it as Reopen Closed Pane in the Pane menu, on `cmd+shift+t`, with Recently Closed
beside it listing each pane that can be reopened. A program reopens a pane with the API's
`pane.reopen` (`zeno docs api`).

## A pane that has gone dark

A pane draws what a bridge feeds it, and a bridge dies with the connection carrying it. Zeno
starts another one, and starts another after that if nothing dials - but it stops after a run of
bridges that each die on sight, because at that point something outside Zeno is in the way and
spawning processes at it does not help. What is left is a pane that shows what it last painted
and has an agent running behind it perfectly happily. What you type still reaches that agent; you
just cannot see what it does with it:

    zeno pane reattach --pane p1w3r07bsd

That asks for a bridge, and it keeps the agent. `zeno pane close` also gets the pane a fresh
start, by ending what is running in it, which is rarely what somebody staring at a stuck agent
wants. Quitting Zeno ends no agent - Quit and Close Sessions is the one quit that does - and the
window that opens next gives every pane a bridge again, so quitting and reopening is a reattach of
every pane at once.

The usual thing in the way is the connection to the pane's machine: a devenv that is down, or an
ssh that has not come back. The window says so on the pane's row in the roster. Once the machine
answers again, reattach: the new bridge takes the pane over from whatever still held it.

`--pane` is the pane the command is running in when you leave it out, so this also works typed into
a pane whose neighbour has gone quiet. It is safe on a pane that is working: the window builds a
fresh surface and the pane repaints.

## Moving around without a name

    zeno focus --next
    zeno focus --next-in-roster
    zeno focus --left
    zeno focus --place 3
    zeno focus --asking
    zeno focus --back

`--next` and `--previous` walk every pane the window is showing and wrap, so between them they
reach all of it. `--next-in-roster` and `--previous-in-roster` walk the agent list instead, a row
at a time across tabs, as `cmd+ctrl+down` and `cmd+ctrl+up` do: a folded tab, hidden panes and
helpers shown as pills have no row there, and are stepped over. The four directions are geometric and do not wrap. `--place` takes the number
`zeno window` prints beside each pane and goes to that pane, bringing its tab on screen. It is
not a press of `cmd+1` to `cmd+9`, whose meaning depends on the press before it.

`--asking` goes to what most urgently asks for somebody, which is what `cmd+shift+a` does:
`blocked`, then `stuck`, messages for the human, program notifications, and `done`. Within each
kind it goes to what asked first. A blocked or stuck agent asks until it no longer is, and once
somebody has looked at it, it comes after everything nobody has. From one of those, or from a
conversation with messages still below the visible part, it goes to the next one instead. It prints
where it went, and nothing when nothing is asking, which still exits 0.
A recognized agent's own notifications are its state asking twice, so they do not count.

It reaches a pane in any window: one in another open window brings that window forward, and one
in a closed window's tab opens that window again onto it, as clicking the pane's notification
does. Going to a pane counts as looking at it only while Zeno is in front, so run it again for
the next one there; with another app in front, it goes back to the same pane.

`--back` goes to the pane the keyboard was on before and `--forward` goes again, through the same
history the mouse's back and forward buttons and `cmd+opt+[` and `cmd+opt+]` walk. Every pane the
keyboard lands on is in it, however it got there, so a step back can change tabs or machines, and
a pane that has closed is stepped over. Like `--asking`, it prints the pane it went to, and nothing
at either end of the history, which still exits 0.

Tabs step too, on their own axis - `zeno tab focus --next` reaches the tabs behind whatever is on
screen.

## Asking to be looked at

    zeno focus

With no argument this focuses the pane the command is running in: its tab comes on screen and
the keyboard lands there. It is the one thing in this vocabulary that reaches for a person's
attention rather than for a pane.

## No workflow is implied

The commands above are an example of what these primitives allow, not a way of working Zeno
expects. Zeno provides panes, states, names and this surface, and has no opinion about how you
run your agents.
