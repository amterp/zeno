# Condition watches

`muster watch` waits for conditions on panes, processes, files, or commands. When they match, it
can wake a pane, show a banner, or run a command. The daemon that runs the calling pane owns the
watch. Processes, files, and commands are local to that daemon. It can watch panes on any linked
machine.

```sh
muster watch add --pane otter --pane heron@devenv --until idle,blocked
muster watch add --pid 48120 --file ./dist/build.done
muster watch add --pane otter --until done --notify
muster watch add --file ./dist/build.done --detached --forever -- make report
muster watch add --every 30s --cmd 'make check-ready' --timeout 10m
muster watch add --cmd 'tail -f build.log' --match 'PASS|FAIL' --once
muster watch add --cmd 'tail -f build.log' --on-line --throttle 10s
```

## Conditions

- `--pane REF --until STATES` wakes when every named pane is in one of the comma-separated
  states at the same time. Repeat `--pane` to add panes. The states are `idle`, `done`, `blocked`,
  `working`, `crashed`, `stuck`, and `error`. A pane that is `done` also satisfies `idle`.
  A temporarily closed pane can satisfy the watch after it reopens. Once the pane can no
  longer be reopened, the watch fails and wakes its target. Pass `--fail-on-close` to fail as
  soon as it closes. A lost link starts the failure timer set by `unreachable_fail_after`.
- `--pid PID` matches when the process exits or is already gone. The watch saves the process's
  start time. If that PID belongs to a different process after a restart, the watch fails with
  `pid_reused`.
- `--file PATH` matches when a missing path appears or an existing entry's modification time or
  size changes. Repeat `--file` to require a match for each path. Relative paths resolve against
  the directory where you ran `add`, with the pane's current directory and the daemon's home as
  fallbacks. The plugin normalizes and saves each absolute path. For a symlink at that path,
  `muster.fs.stat` reports the link's own size and modification time. All file watches on one
  daemon share a poll timer. A path the daemon can no longer stat fails the watch.
- `--every DURATION --cmd COMMAND` runs the first check before `add` answers and waits the interval
  after each check ends. The checks never overlap. An exit status of zero completes the
  watch. With `--match REGEX`, matching a stdout line completes it regardless of exit status.
  The shell can exit nonzero, including 127, and the watch keeps checking if its condition has
  yet to match.
- `--cmd COMMAND --on-line` streams stdout. Use `--match REGEX` to keep matching lines and
  `--once` to stop after the first matching batch. A continuous watch wakes on output and when
  the command exits. Between wakes it keeps a bounded buffer. The next wake reports how many earlier
  matching lines were dropped. The watch waits until its previous wake has been read and the
  minimum interval has passed. Use `--throttle DURATION` to set that interval for one watch.

Combine conditions on one watch to require all of them. A PID exit, file match, or successful
command check stays satisfied while the others are pending. At the moment the watch fires, all
watched panes must be in one of the requested states. To combine a command with another condition,
use `--every` or `--once`. `show` reports which conditions are satisfied and which are pending.

Both command forms use `sh -c` in the directory where you ran `add`, with the daemon's login-shell
environment. Include `2>&1` in the shell command to watch its stderr with stdout. Both forms use
Rust byte regexes. A bad regex or a shell the daemon cannot start makes `add` fail. If a later
polling check cannot start, the watch fails and wakes its target.

## Lifetime and delivery

A watch added inside a pane belongs to that pane and wakes it by default. The pane shows `Watch`
or `Watch N` while it owns active watches. Closing the pane for good cancels them. Watches have
no default timeout.

Choose one or more explicit delivery options to replace the implicit wake.

- `--wake REF` sends a message to the named pane.
- `--notify` raises a banner in Muster.
- `-- PROGRAM [ARG ...]` runs the program with the given arguments in the directory where you
  ran `add`, with the daemon's login-shell environment. The program receives `MUSTER_WATCH_ID`
  and `MUSTER_WATCH_EVENT`. The event is `matched` for a one-shot match or `output` for a
  delivered stream batch. If the program fails, the banner gives the watch ID and the exit
  status or failure. Actions use the plugin's exec slots and can run for up to five minutes.
  A full set of exec slots raises a launch failure. `list` and `show` say whether an action
  is configured.

Outside a pane, or with `--detached`, specify a delivery option and either `--timeout DURATION`
or `--forever`. A timeout or unsatisfiable condition sends a wake or banner. With a command as
the sole delivery option, a watch that ends without a one-shot match raises a banner. Commands
run on matches and delivered stream batches.

Pane, PID, file and polling conditions survive daemon replacement, along with the configured
delivery options. A stream with an open pipe ends at replacement and sends a notice through
its configured wake or banner. Muster records each trigger action before launching it, so a
replacement daemon treats an action that might have started as complete. Finished, timed-out
and failed watches stay listed for one hour after they queue their final notice. A stream awaiting
a read keeps its place until it can queue that notice.

## Managing watches

```sh
muster watch list
muster watch list --pane otter --json
muster watch show w_1 --json
muster watch cancel w_1
muster watch cancel --pane otter
muster watch cancel --all
```

These commands ask the daemon that owns the calling pane, or the local daemon outside a pane.
`--pane` on `list` and `cancel` selects watches owned by that pane. `--all` cancels all active
watches on the daemon, including detached watches.

Use `muster pane wait` when the command should block until a pane matches. Use
`muster watch add --pane` when the command should return and a later message should wake a pane.
See `[plugins.watch]` in [configuration](../configuration.md) for watch limits and defaults.
