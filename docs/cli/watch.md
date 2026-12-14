# Condition watches

`muster watch` posts a message when a command or pane meets a condition. The daemon that runs the
calling pane owns the watch. A command runs there, and a pane condition can include panes on any
machine linked to that daemon.

```sh
muster watch add --pane otter --pane heron@devenv --until idle,blocked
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

Both command forms use `sh -c` in the directory where you ran `add`, with the daemon's login-shell
environment. Include `2>&1` in the shell command to watch its stderr with stdout. Both forms use
Rust byte regexes. A bad regex or a shell the daemon cannot start makes `add` fail. If a later
polling check cannot start, the watch fails and wakes its target.

## Lifetime and delivery

A watch added inside a pane belongs to that pane and wakes it by default. The pane shows
`Watch` or `Watch N` while it owns active watches. Closing the pane for good cancels them.
Use `--wake REF` to send wakes to a different pane. Watches have no default timeout.

Outside a pane, or with `--detached`, specify both a lifetime and a target. Use
`--timeout DURATION --wake REF` or `--forever --wake REF`. A watch with an explicit timeout wakes
its target when that time is up.

Pane conditions and polling checks survive daemon replacement. An active stream ends at daemon
replacement, and its target gets a wake explaining why it stopped. Finished, timed-out and failed
watches stay listed for an hour after they queue their final wake. A stream awaiting a read keeps
its place until it can queue that wake.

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
