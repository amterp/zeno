---
name: muster
description: Drive a Muster window - make panes, start agents in them, read what every agent is doing, and message them. Use when running inside a Muster pane, or when a task involves several agents working side by side.
---

# Muster

Muster is a native macOS workspace for AI coding agents: real splits, agent status at a glance,
local and SSH agents in one window, on daemon-owned sessions that outlive the app.

Everything you need is in the reference that ships inside `muster`, so it describes the version
you are talking to:

```
muster docs            # the topics
muster docs agents     # making panes, running agents in them, waiting on them, reading them
muster docs msg        # messaging other agents, and being woken by them
muster docs schedule   # running a command later, once or by cron, and waking an agent at a time
muster docs telemetry  # what is used, by whom and what fails, from the records Muster keeps
muster docs window     # every field of muster window --json, and --layout for where panes sit
muster docs harnesses  # what Muster gets from each harness: Claude Code, Codex, the rest
muster docs adapters   # writing a harness of your own, and checking it
muster docs limits     # what this cannot do
muster docs api        # the daemon's API, for writing a program rather than driving agents
muster docs plugins    # the Lua API reference and offline plugin test commands
muster --help
```

Read `muster docs agents` and `muster docs msg` before you start other agents. What follows is
only what goes wrong when you skip them.

## Before you reach for it

Every pane Muster makes has `muster` on its `PATH` and `$MUSTER_SOCKET` naming the window it is
drawn in, on this machine and on an SSH devenv alike, so every verb works from either. With no
window to talk to - a terminal outside Muster, or a pane whose window has since quit - `muster
window`, `muster msg`, the canvas commands, and `pane new`, `rename`, `read`, `send`, `wait`, `compact`, `restart`,
`hide`, `show`, `quiet` and `close` still answer, from the machine's own daemon, and every other verb says
it needs a window. `muster docs overview`, under "With no window", has the rest.

**Do not retry on exit 4.** A window or daemon took the request and never answered, so what you
asked for may already have happened, and sending it again is how an agent gets your instruction
twice. Only 3 is safe to repeat. After a 4, inspect the destination with `muster pane read --pane X`
or `muster canvas read --pane X`.

Use a canvas to show a plan, diff summary, diagram, or table beside your pane while the person
reads it and you keep working. `muster canvas open FILE --title TITLE` shows the document and
prints its callsign. `muster canvas write FILE` replaces the one canvas your pane opened. Save
the callsign and pass `--pane CALLSIGN` when you have several. Use `muster canvas read --pane
CALLSIGN` for the original document, or `--output FILE` to save it. Unless `canvas_policy`
restricts it, an HTML canvas is an ordinary web page, and its scripts can message you with
`window.muster.post("...")`, so a page can hand you the person's choice. `muster canvas open
http://localhost:5173/` shows a live web page instead, such as a dev server's preview, and
`muster canvas reload` reloads it. See `muster docs canvas`.

## Rules the reference states once and agents still break

- **Read `muster window` before you act**, and check `daemons[].state` in the same answer:
  `stale` means the rest of it is an old picture. A pane you made may since have been closed,
  renamed or moved by the person at the keyboard.
- **Call a pane by its callsign**, the short word that starts its line in `muster window` and
  that the person sees in blue in the agent list (`otter`). When the person names a pane with
  one unfamiliar word, it is almost always a callsign. `--pane` and `msg post --to` take it
  whether or not the pane has been renamed, and yours is `$MUSTER_CALLSIGN`. Keep the pane's id
  only for a script that must hold on to the pane after it closes.
- **Ask the person with `muster msg post --to @human`.** It notifies them, and their answer
  wakes you; do not sit at your prompt hoping they notice. On a devenv this reaches the person
  on the laptop.
- **Tell an agent something with `muster msg post --to <pane>`, not with `muster pane send`**,
  on this machine or another the window is attached to. A message arrives whole and wakes the
  agent at once, at its next tool call if it is working; `pane send` types into the pane, and is
  for answering a prompt the agent is blocked on - with `--key` for a dialog, which ignores text.
  In a group whose policy waits for idle, `--now` reaches the agent while it works, for what
  should change what it is doing now; `--when-idle` waits in any group. `--no-reply` marks a message that wants nothing back ("stand by",
  "nothing further"), so a helper that reads it and stops is not reported to you as idle.
- **After posting, end your turn.** An answer wakes you. Exit 6 means nobody live heard the post
  and no answer is coming; a post that says `its prompt cannot be read` reached a harness the
  doorbell cannot ring. When you are woken, run the `muster msg read` the wake names before
  posting to that group again. A wake that quotes the message (`director wrote: "..."`) and
  names no read is the whole message, already counted read. To see why an answer has not come, `muster msg who` says what
  waits unread on each member and why: a draft or a menu in its prompt, a dialog, or work.
- **Several agents working one question together is a council**, and the `council` skill, which
  ships beside this one, covers taking part in one, directing it, and convening it.
- **Do not poll.** `muster pane wait --pane X --until idle,blocked` blocks until the agent gets
  there. A pane already idle answers at once, so after handing an idle agent work, wait
  `--until working` first. `waiting` is not `idle`: add it to hear of an agent waiting on its own
  build, and give `--timeout`. `--context 80` also ends the wait once the agent's context is that
  full. A wait on an agent that goes `stuck` exits 1: its program has stopped reading its input,
  and only somebody interrupting or restarting it frees it. `muster pane restart --pane X` ends
  it and resumes its session with its flags, asking nobody, so be sure it is the one you mean.
- **To come back to something later, schedule it** rather than sleeping in a loop:
  `muster schedule add --in 20m --pane "$MUSTER_PANE" -- muster msg post --to "$MUSTER_PANE"
  'Check the deploy now.'` wakes you in twenty minutes, and survives the daemon restarting.
- **Read a finished agent's report with `muster pane read --pane X --turn`**: what it printed
  since it last went to work, without the turn before or your brief. Do not guess `--rows`.
- **Give each helper a `--name` that says its task**: `muster pane new --helper --name "review
  the parser" --run claude`. A pane with no name takes the title its harness writes, which is often
  about the first message it was woken by, such as `Read galaxy+ocean message`.
- **Name the sender when waiting on a reviewer or helper**:
  `"$MUSTER_DAEMON" report --waiting "review from otter" --until-message-from otter`, then end
  your turn. Its message ends that wait; another sender's message leaves it standing. Name the
  person as `@human`, and several senders as `otter,heron` when any one of them may answer. For a
  background job, use `--until-exits <pid>` instead.
- **Give a wait that could hang a deadline**: add `--until-time 45m` to any `report --waiting`.
  If you still hold the wait then, Muster ends it and wakes you with a message saying so. Use it
  when you wait on subagents or jobs that nothing will report on if they stall.
- **Check that your own adapter reports** before relying on what it gives: your state, your
  context for `pane compact` and `compact_at`, your session coming back after a restart.
  The flat `.panes[]` list includes hidden helpers and panes in other windows. Run
  `muster window --json | jq -r '.panes[] | select(.pane == env.MUSTER_PANE) | .adapter'` to
  find your adapter's status. It says `reporting`, `silent` (your harness has an adapter that is not
  installed or not running), `none` (it has no adapter), or `null` before your first turn has ended.
  For `silent`, tell the person to run `muster harness install <harness>`. This changes what the
  harness loads, and the adapter takes effect when the session restarts.
- **Compact a worker before it runs out of context**, rather than letting it hit the limit
  mid-task. Run `muster pane compact --pane X` for Codex, or `muster pane compact X keep <what
  the summary must keep>` for Claude Code. To compact yourself in Codex and carry on, run
  `muster pane compact --then "<what to do next>"` and end your turn. In Claude Code, you can add
  a focus before `--then`. Muster compacts the agent when it is idle, then types the continuation.
- **Do not take the keyboard.** `pane new` leaves focus where it is, which is right: the person is
  reading something. `--focus` and `muster focus` are for an agent that needs them.
- **Make the agents you run for your own work with `--helper`.** They are hidden and quiet: the
  person does not see or hear from them, and you are told, in a message from `@muster`, when one is
  blocked, stuck, idle without having reported to you, or on a declared wait for ten minutes.
  A long-wait notice does not end the wait. It describes an observation at the time it names;
  read the helper to check whether it still needs help.
  When the person wants to watch them,
  say `muster pane show --helpers-of $MUSTER_PANE`, or Show Helpers on your row. Close them when
  their work is done. An agent the person asks you to start as a peer, to take part of
  the work at its own level, is not a helper: make it with plain `muster pane new`.
- **Taking over another agent's work, take its helpers**: `muster pane adopt --helpers-of
  <its pane>` makes them yours, so what they need reaches you rather than an agent that is gone
  or no longer doing that work.
- **`muster tab rename` without `--tab` renames the tab the person's keyboard is in**, not yours:
  name it from the `tab` on your own row of `muster window --json`.
- **Fix a layout with `muster pane move`, never by closing a working agent.**

Muster imposes no workflow. Panes, states, names and messages are primitives.
