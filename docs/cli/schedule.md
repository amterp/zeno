# Scheduled commands

`muster schedule` has a daemon run a command later: once, or at every time a cron expression
names. The daemon keeps its schedules on disk, so they survive quitting the app, a daemon restart,
an upgrade and a reboot. No window has to be open, when a schedule is added or when it runs.

```sh
muster schedule add --in 20m -- muster msg post --to otter 'Check the deploy now.'
muster schedule add --at 17:15 --id standup -- say 'standup'
muster schedule add --cron '0 3 * * *' --id nightly --catch-up 6h -- make -C ~/src/site backup
muster schedule list
muster schedule show nightly
muster schedule run nightly
muster schedule cancel nightly
```

## Adding one

`add` takes exactly one of `--in`, `--at` and `--cron`, then `--` and the command. It prints the
schedule's id on stdout and when it first runs on stderr.

The command is run as written, with no shell: each word after `--` is one argument, and nothing
expands `~`, `$VAR` or `*`. For a pipeline or a variable, schedule a shell: `-- sh -c 'a | b'`.

- `--in DURATION` runs once, that long from now: `90s`, `20m`, `3h`.
- `--at TIME` runs once. `17:15` is the next time the clock reads that. `2026-12-24T09:00` is that
  local time, and a time ending in `Z` or an offset such as `+01:00` is exact. A time already past
  is refused.
- `--cron EXPR` runs at every time five fields name: minute, hour, day of month, month and day of
  the week. A field takes `*`, a number, a range (`1-5`), a list (`0,30`), a step (`*/15`) and, for
  months and weekdays, names (`jan`, `mon`). Sunday is `0` or `7`. When both day fields are
  restricted, a day that matches either one counts. There is no seconds field and no `@daily`.

`--at` and `--cron` are read on the clock and in the time zone of the daemon that keeps the
schedule. A local time that a daylight-saving change skips does not run that day; one that the
change repeats runs once, at its first occurrence.

`--cwd DIR` is the directory the command runs in. It defaults to the directory `add` was run in.

`--id NAME` names the schedule; otherwise Muster makes an id such as `s_k3f9a2`. A name is up to
64 characters of `a-z`, `0-9`, `.`, `_` and `-`, starting with a letter or digit. `add` refuses a
name that a pending schedule already has, unless `--replace` is given, which puts the new schedule
in its place. A schedule that has ended does not hold its name.

## Late and missed runs

A daemon that was not running at a schedule's time, because the machine was asleep or off, finds
the time already past when it starts. `--catch-up DURATION` says how late a run may still start.
The default is `0s`: a run more than 30 seconds late does not happen.

A cron schedule that misses a time counts the miss, which `show` reports, and waits for its next
time. With a catch-up window it runs once for the latest time it missed, not once for each. A
one-time schedule that misses its time ends as `missed`, and Muster tells you in a banner.

A cron time that arrives while the schedule's previous run is still going is skipped and counted.

## A schedule that belongs to a pane

`--pane REF` ties a schedule to a pane. The pane shows a badge with the time of its next run
(`Sched 17:15`, or `Sched 17:15 +2` when it has more). The schedule is kept by the daemon that
owns the pane, on this machine or an SSH machine. It waits while the pane is closed and can still
be reopened, and is cancelled when the pane is gone for good.

This wakes the agent in a pane at a set time, and goes away with the pane:

```sh
muster schedule add --in 20m --pane otter -- muster msg post --to otter 'Check the deploy now.'
```

## What a run is given

A run starts in the schedule's directory with no terminal: stdin and stdout are `/dev/null`. Its
environment is the daemon's own, with these set:

- `PATH` starts with `~/.muster/bin` and the daemon's own `bin`, so `muster` is found.
- `MUSTER_DAEMON` and `MUSTER_DAEMON_SOCKET` name the daemon running it.
- `MUSTER_SOCKET` names the window `add` was run in, when it was run in a pane.
- `MUSTER_SCHEDULE_PANE` and `MUSTER_SCHEDULE_CALLSIGN` name the pane a schedule belongs to.

`MUSTER_PANE` is never set, because it says which pane a program is. A run is in no pane, so
`muster msg post` from one posts as you, and a command that acts on a pane names it:
`-- muster pane send --pane otter ...`.

## How a run ended

`show` gives a schedule's last run: when it started, how long it took, its exit code or the signal
that killed it, and the last 4096 bytes it wrote to stderr. A run that exits non-zero, is killed
or cannot be started raises a banner with the end of its stderr. A cron schedule that keeps
failing raises one banner, for the first failure, and another only after a run has succeeded.

A one-time schedule stays listed for 24 hours after it ends, as `done`, `failed` or `missed`, so
its result can be read. A run is recorded even when the daemon restarts or is replaced while the
command is running.

## Listing, running and cancelling

`list` prints every schedule on every daemon the window is attached to, or this machine's daemon
when no window answers: the id, when it next runs or how it ended, `once` or its cron expression,
its source, and the command, with its pane in brackets. `--pane REF` lists one pane's and
`--daemon ID` one daemon's. `list` and `show` print `runtime` for schedules added from the CLI
and `config` for schedules declared in `config.toml`.

`run ID` starts a schedule's command now. It leaves a cron schedule's next time as it was, and is
refused while the schedule is already running.

`cancel ID` removes a runtime schedule. A run of it that has already started is left to finish,
and its result is discarded. A config schedule is disabled or removed in `config.toml` or the
included file that supplies it.

`show`, `run` and `cancel` find the schedule on whichever attached daemon keeps it. When two
daemons keep schedules with the same id, name one with `--daemon ID`, using an id from
`muster window`. `add --daemon ID` keeps a new schedule on that daemon. Reaching a daemon on
another machine needs an open window; with none, only this machine's daemon is asked. A schedule
added to a daemon on another machine runs in that machine's home directory unless `--cwd` names a
directory there.

In a pane on an SSH machine, every verb asks that machine's own daemon and no other: `list` shows
its schedules alone, and `--pane` or `--daemon` naming another machine is refused.

`--json` prints a schedule as an object, `list` as `{"schedules": [...]}` and `cancel` as
`{"cancelled": "ID"}`. A schedule has a `source` field and, for config schedules, a
`source_install` identifier. Times are milliseconds since the Unix epoch in fields ending
`_at_ms`. `utc_offset_s` is the daemon's offset from UTC for reading them as local times.

## Recurring schedules from config

Declare a recurring job in `config.toml` or a file it includes.

```toml
[[schedule]]
id = "nightly"
cron = "0 3 * * *"
command = ["make", "backup"]
cwd = "~/src/site"
daemon = "devenv"
```

Use `daemon = "local"` or omit the target for the local daemon. Use `daemons = ["local", "devenv"]`
to run a copy on each. A config schedule runs directly with each element of `command` as an
argument. Its `cwd` defaults to the target daemon's home directory. A leading `~/` in `cwd`
expands on that machine. `catch_up` defaults to `"0s"` and `enabled` to true.

`muster schedule run` works on config schedules. If a runtime job with the same ID is pending
or running, Muster keeps it and warns that it skipped the declaration. A finished one-time job
keeps its history in the list, and the bare ID selects the config schedule. `add --replace`
also refuses an ID already held by a config schedule. If two installs declare the same ID on one
daemon, `list` shows each as `ID (source_install)`. Pass the displayed value in quotes to
`show` or `run` to select one.

Muster sends config schedules on connect and reload. A daemon keeps the declarations it received
and runs them even if Muster is closed. With no window, `muster reload` reads the local config
file and pushes to the local daemon. `muster reload --all` also pushes to reachable configured
SSH daemons.

## Limits

A daemon keeps at most 512 pending schedules, and a command of at most 64 KiB. Lua plugin
timers are described in `muster docs plugins`.

Runtime schedules require daemon protocol 1.22 or later. Config schedules require 1.23 or later.
