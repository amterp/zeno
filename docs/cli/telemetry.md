# Usage records

`zeno telemetry` adds up, exports and deletes the records Zeno keeps of how it is used: which
actions, commands and plugins are used, who runs the commands, and what fails. `[telemetry]` in
`config.toml` turns recording on or off and says how long records are kept, and `zeno docs
configuration` lists what they hold. They never hold what you typed, and they stay on your machines.

```sh
zeno telemetry summary
zeno telemetry summary --since 30d --by action
zeno telemetry summary --json
zeno telemetry export --since 7d | jq -c '.event'
zeno telemetry sync
zeno telemetry clear --before 90d
```

All but `sync` read and delete files, so they need no window and no daemon. Run in a pane, they use
the records of the daemon that pane runs on and of that daemon's app. The app's are found by the
daemon's socket: those for `<home>/daemon/<name>.sock` are in `<home>/state/<name>/telemetry/`. A
`socket` line in `config.toml` can put a daemon's socket elsewhere. A pane on such a daemon then
sees that daemon's records alone, so run these commands outside Zeno for the app's.

## Which machine

A record belongs to a machine. `local` is the one the command runs on. Any other is an id such as
`d1w3r07bsd`, which Zeno drew for that machine's daemon; the name you gave the machine in
`config.toml` is in no record. `--machine` takes `local` or one of those ids, and the first line of
a summary names every machine it counts.

## Records from other machines

Records are kept on the machine they were made on. The app copies those of each SSH machine it is
attached to, so that a command on the app's machine counts them all. It copies when a machine
connects and every 15 minutes after that, unless `[telemetry]` is off here. It skips months older
than this machine's `retain_days`, and it deletes nothing over there, so two laptops attached to one
machine both get every record.

`zeno telemetry sync` has the app copy what is new now, also when `[telemetry]` is off here. It
prints a line for each machine, with the name you gave it beside its id:

```
devenv (d1w3r07bsd): 12 records, 4 kB
gpu: Zeno is not connected to it.
```

It exits 1 if any machine could not be copied from in full, after printing the others. A machine
that needs longer than 50 seconds is reported as still being copied, which goes on without the
command. On an SSH machine, run `summary` for that machine's own records; the copies are with the
app.

## What is used

`summary` prints the most used rows of each part. `--by` prints one part in full, and `--json`
always holds every part in full.

| `--by` | What it counts |
|---|---|
| `action` | each action by how it was run (`chord`, `menu`, `omni_bar`, `api`, `plugin`), then every action of Zeno's own with no record |
| `cli` | each command, who ran it, and how often it exited with anything but 0 |
| `feature` | commands by their first word, each plugin's actions and commands together, what happened to panes, and the panes made with each type that Zeno ships, with all other types counted as `other` |
| `failure` | what Zeno failed to do, such as load a plugin, then the commands that failed, the highest rate first |
| `harness` | commands run by each harness's agents, and how many panes it was seen in |

With no `--by`, a summary ends with how the app and each daemon were last set up.

An action with no record may still be one you use. The mouse's back and forward buttons leave no
record, and neither do chords that a text box or a conversation handles. An action picked by chord,
menu or omni bar is recorded before it runs, so `refused` counts only actions that a program ran.

`--since` takes days as well as the other units: `30d`, `12h`, `90m`. Without it, every record held
is counted.

## Who ran a command

A command counts as an agent's when `$AI_AGENT` was set, or when a harness had been seen in its pane
by the time it ran. One in a pane where no harness had been seen counts as yours. One outside every
pane is counted apart, since it may be a script's. A plugin's command goes by its pane alone, because the
daemon that records it is not told about `$AI_AGENT`.

Nothing records an agent quitting. Commands you type in a pane's shell after its agent has quit
still count as that agent's.

## The records themselves

`export` prints one JSON object a line, with `machine` added to the record as it was written:

```json
{"machine":"local","v":1,"ts_ms":1797217590144,"event":{"kind":"cli_command","command":{"core":{"path":["docs"]}},"flag_names":[],"usage_error":false,"blocking":false,"in_pane":true,"pane_id":"p1w3r07bsd","caller":"unknown","exit_code":0,"duration_ms":1}}
```

`ts_ms` is milliseconds since 1970, in UTC. Records are in order within each file but not across
machines, so sort by `ts_ms` for one timeline. `caller` is what the command knew of itself; only a
summary works out from the pane whether an agent ran it.

A line that was cut short, or that a newer Zeno wrote, is left out and counted: in a summary as
`skipped_lines`, and after an export on stderr.

## Deleting records

`clear` takes `--before DURATION` or `--all`, and refuses without one of them. Records are kept in a
file for each month, and a file is deleted whole once its last day is older than `--before`.
Deleting does not turn recording off: the `clear` command itself is the next thing recorded.

`clear` deletes from this machine only. What it deletes of another machine's records is a copy, and
the app copies back what that machine still holds. Run `zeno telemetry clear` over there to delete
the records themselves, and first: a copy outlives the file it was made from.
