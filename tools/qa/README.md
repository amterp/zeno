# QA runs

`qa` starts throwaway copies of this checkout's Zeno, each in a macOS sandbox, for agents to try and
to break. An agent running a night of it follows [ORCHESTRATOR.md](ORCHESTRATOR.md). `qa --help`
lists every verb.

    ./dev -b                                              # it runs the build of this checkout
    tools/qa/qa start b1 --owner $PPID --charter mouse    # b1 ends when the agent that ran this exits
    /private/tmp/zqa/b1/zeno window                       # the box's own command
    tools/qa/qa screenshot b1 shot.png
    tools/qa/qa get b1 zeno-home/logs run.jsonl           # its newest log; `put` copies a file in
    tools/qa/qa check b1                                  # is all of it sandboxed, and off the screen?
    tools/qa/qa list
    tools/qa/qa end b1

## What a box holds

A box is a directory in `/private/tmp/zqa/` with a copy of the build, a home directory, a small
project and Zeno's settings. Its environment is built from nothing, so none of your tokens or Zeno
variables are in it. `--daemon-only` starts Zeno's daemon without the app.

`--agents N` starts agents in it that have no model. `stand-in/stand-in` says which words in a
prompt make one ask a question, print 5000 lines, start a helper or crash.

## What the sandbox stops

`box.sb` is the sandbox's profile. macOS applies it to the box's first process, and every process
started in the box inherits it.

| | |
|---|---|
| **Refused by macOS** | Reading or writing your home directory, other volumes and temporary directories. Writing anywhere but the box, except one temporary file that WebKit needs to draw a Markdown canvas. Logs in `/private/var/log`, `/Library/Logs` and Homebrew's `var`. macOS's services for the keychain, the clipboard, sound, notifications, permissions, disks and Spotlight. Changing any preference, and reading those your apps keep. libc's account lookup, so a program in a box has a user number and no name. The sockets of any other Zeno. Terminals opened outside the box. The internet, and so `git push`. Signals to processes the box did not start, and reading their arguments, environment, open files and working directories. `open`, `osascript`, `say`, `ssh`, `launchctl`, `security`, `screencapture` and the commands that change this Mac's settings, disks and printers, and launching an app through macOS's own API. |
| **Ended after the fact** | More than 400 processes, 4 GiB of memory or 6 GiB of disk, or less than 5 GiB left free on the volume. The box is killed within a second or so of passing the first two. The disk limit is approximate: the files are added up over several seconds, and one deleted while a program has it open is missed. |
| **Allowed** | Reading macOS's own files, the preferences that all of its users share, and what is installed in `/Applications`, `/Library` and `/opt`. Listing the names and start times of the processes on this Mac. Connecting to servers on this Mac's own ports, which Zeno's web canvases need. A development server that you have running can be reached from a box. |
| **Only discouraged** | Everything a QA agent does in its own shell. It needs its model, so it runs outside the box, and `charters/rules.md` tells it to use the box's `./zeno` alone. |

If macOS does not apply the sandbox, the box starts nothing. `qa start` cannot run inside another
sandbox, because macOS refuses to start one there. Neither can a box's `./zeno`, which runs in the
box's sandbox even when an agent outside calls it. So a QA agent's own harness must have its sandbox
off, as Codex has with `danger-full-access`.

## How a box ends

A box ends when you say `qa end`, when the process named with `--owner` exits, when its time is up,
or when it passes a limit. Everything in it ends, detached processes too.

The box's first process, its keeper, does this from inside the sandbox, where macOS lets it signal
only what the box started. Before each round of signals it proves that the sandbox holds, by
checking that it may not signal at least two processes outside. Without that proof it ends nothing.
It says that a box has ended after three looks in a row find nothing left. If it may signal a
process but cannot tell that the process is the box's, it leaves it, and the box is `stuck`.

The keeper reads its plan and writes its status and log in `/private/tmp/zqa/.state/<box>/`, which
nothing in the box can open. When the status cannot be read, the box's state is `unknown`, and its
files are left where they are.

A box's files are deleted only when its keeper said that it ended, or never started anything. For
any other box, look for what it left, and then say `qa end --anyway NAME`.

If the keeper itself is killed, `qa list` names the processes it left, and nothing ends them for
you. A process started later cannot get into the same sandbox, so ending them takes somebody who has
looked at each.

## Findings

They are kept in `~/.zeno-qa/<run>/findings/`, outside the boxes and the repository. A run is a
night: what is found before noon belongs to the evening before.

    qa finding b1 --kind broken --area tabs --title "..."   # keeps the settings, logs, screenshot and build
    qa similar f003                                         # what it may duplicate, here and on the board
    qa reproduce f003 --owner $PPID                         # a fresh box, and a brief with the steps alone
    qa mark f003 reproduced
    qa findings
    qa looks                                                # one page of what works and looks wrong

## Adding a charter

A charter tells one agent who to be and what to go after. Copy `charters/_template.md` to a new name
in `charters/`. `qa start --charter NAME` takes it from there.

Between the lines of `+++` go the number of stand-in agents and the box's `config.toml`. Below them
goes what the agent reads. A charter earns its place when its person would do what none of the
others would. List situations rather than steps: an agent that follows a script finds what the
script's author already knew. What holds for every agent goes in `charters/rules.md`.
