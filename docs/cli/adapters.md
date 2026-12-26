# Adapters: making Zeno understand a harness

This is for somebody adding a harness Zeno does not ship, outside Zeno's repository: what to
write, where to put it, and how to check it works. `zeno docs harnesses` is the other side, what
Zeno gets from each harness it ships and how to install those.

**The contract may change before Zeno 1.0.** A change to anything here is listed in the release
notes of the version that makes it, and `contract` in `adapter.toml` and `min_engine_version` in
`manifest.toml` say which version a directory was written for, so a Zeno that cannot read it
ignores it and says why rather than misreading it.

## Two words

A **harness directory** is what Zeno loads: a directory named for the harness's id, holding its
`manifest.toml` (how Zeno recognizes the harness and reads its screen), an optional
`adapter.toml` (how to install the adapter, run its helpers and reach its wake socket), and whatever
files the adapter needs. Zeno ships its own in `<extras>/harnesses/`, and yours go in
`~/.zeno/harnesses/`.

The **installed adapter** is what runs inside the harness: its hooks, plugin or statusline, as
the harness's own install put them where the harness reads them. Zeno never edits a harness's
files itself. `zeno harness install` runs the commands or helpers the harness directory names,
and the harness keeps its own copy from then on.

## A harness from nothing: Sprocket

Sprocket is a made-up harness: a Python 3 program that answers each line you type after a
second's thought, runs the hooks in `~/.sprocket/hooks/` as each session and turn starts and
ends, and listens on a socket of its own for messages. Everything below runs as written: Zeno's
tests run it, and compare what this Zeno prints with what is shown here. Only Python 3 is
needed.

The program, saved as `~/bin/sprocket`:

    #!/usr/bin/env python3
    """Sprocket: answers each line typed, running its hooks around each turn."""
    import atexit, json, os, socket, subprocess, threading, time

    home = os.environ.get("SPROCKET_HOME") or os.path.expanduser("~/.sprocket")
    session = f"sprocket-{os.getpid()}"


    def run_hooks(event, **fields):
        """Runs every hook with the event's name, handing it the session as JSON."""
        hooks = os.path.join(home, "hooks")
        for name in sorted(os.listdir(hooks)) if os.path.isdir(hooks) else []:
            payload = json.dumps({"session_id": session, **fields})
            subprocess.run([os.path.join(hooks, name), event], input=payload, text=True)


    def serve_wake_socket():
        """Prints each message written to the session's socket, one JSON line apiece."""
        path = f"/tmp/sprocket-{os.getpid()}.sock"
        if os.path.exists(path):
            os.remove(path)  # a killed Sprocket that had this process id left it
        server = socket.socket(socket.AF_UNIX)
        server.bind(path)
        atexit.register(os.remove, path)
        server.listen()
        os.environ["SPROCKET_WAKE_SOCKET"] = path  # every command Sprocket runs inherits it

        def answer():
            while True:
                connection, _ = server.accept()
                with connection, connection.makefile() as lines:
                    for line in lines:
                        text = json.loads(line)["text"]
                        print(f"\n[message] {text}\nsprocket> ", end="", flush=True)

        threading.Thread(target=answer, daemon=True).start()


    serve_wake_socket()
    run_hooks("session-start")
    while True:
        try:
            prompt = input("sprocket> ")
        except EOFError:
            break
        if prompt.strip():
            run_hooks("turn-start", prompt=prompt)
            print("sprocket is thinking...", flush=True)
            time.sleep(2)
            print(f"You said: {prompt}")
            run_hooks("turn-end")

Its harness directory is `~/.zeno/harnesses/sprocket/`. The manifest says a program called
`sprocket` is this harness, and that it is working while the last line on its screen says it is
thinking:

`~/.zeno/harnesses/sprocket/manifest.toml`:

    id = "sprocket"
    version = "1"
    min_engine_version = 21

    [[rows]]
    id = "last"
    regex = '\S'

    [regions.last_line]
    line = "last"

    [[rules]]
    id = "thinking"
    state = "working"
    region = "last_line"
    contains = ["sprocket is thinking"]

`~/.zeno/harnesses/sprocket/adapter.toml`:

    contract = 1
    name = "Sprocket"
    reports = true
    process_marker_environment = "SPROCKET_SESSION_ID"

    [install]
    then = ["Restart Sprocket to load the hook."]

    [helpers]
    install = "{dir}/helpers/install"
    differs = "{dir}/helpers/differs"
    refresh = "{dir}/helpers/refresh"

    [wake_socket]
    transport = "unix-line"
    environment = "SPROCKET_WAKE_SOCKET"
    wake = '{"type":"message","text":{text:json}}'

`reports = true` declares that the adapter has hooks that report agent state to Zeno (default
`false`); only an adapter declaring `reports = true` is flagged as `(adapter not reporting)` when
no report arrives, so an adapter that declares only `[wake_socket]` is not flagged. `[helpers]` names
the three programs below. `[wake_socket]` says each Sprocket session listens on the socket whose path it
puts in `SPROCKET_WAKE_SOCKET`, and that Zeno wakes it by writing the `wake` line there, which reaches
a session running outside any pane ("The harness directory", below).

`process_marker_environment` optionally names a variable the harness sets in its child processes.
If Zeno finds that variable in the process running `zeno msg` and cannot attribute the request to
a session, it can refuse to let a job the agent left running act implicitly as the person.
Explicit attribution still works, and a command started from a pane's own shell still belongs to
the person. Zeno checks only whether the variable exists.

The hook tells the daemon that owns the pane what Sprocket is doing. Sprocket runs it with the
event's name and hands it the session as JSON, as real harnesses hand their hooks a payload, and
`--from` reads the session's id out of that:

`~/.zeno/harnesses/sprocket/hooks/zeno`:

    #!/bin/sh
    # Outside a Zeno pane there is no daemon to tell.
    [ -n "$ZENO_DAEMON" ] || exit 0
    case "$1" in
      session-start | turn-end) state=idle ;;
      turn-start) state=working ;;
      *) exit 0 ;;
    esac
    exec "$ZENO_DAEMON" report --agent sprocket --state "$state" --from session-id=/session_id

Sprocket reads its hooks from its own directory, so the adapter is a copy of that file there, and
three helpers install it, say whether the copy differs from this one, and replace it:

`~/.zeno/harnesses/sprocket/helpers/install`:

    #!/bin/sh
    hooks="${SPROCKET_HOME:-$HOME/.sprocket}/hooks"
    if [ "$1" = --dry-run ]; then
      echo "mkdir -p $hooks"
      echo "cp $ZENO_HARNESS_DIR/hooks/zeno $hooks/zeno"
      exit 0
    fi
    mkdir -p "$hooks" && cp "$ZENO_HARNESS_DIR/hooks/zeno" "$hooks/zeno"

`~/.zeno/harnesses/sprocket/helpers/differs`:

    #!/bin/sh
    copy="${SPROCKET_HOME:-$HOME/.sprocket}/hooks/zeno"
    [ -e "$copy" ] || exit 3
    cmp -s "$copy" "$ZENO_HARNESS_DIR/hooks/zeno" || exit 10

`~/.zeno/harnesses/sprocket/helpers/refresh`:

    #!/bin/sh
    copy="${SPROCKET_HOME:-$HOME/.sprocket}/hooks/zeno"
    [ -e "$copy" ] || exit 3
    cp "$ZENO_HARNESS_DIR/hooks/zeno" "$copy"

Make the program, the hook and the helpers executable, and check the directory as the daemon will
read it:

    chmod +x ~/bin/sprocket ~/.zeno/harnesses/sprocket/hooks/zeno ~/.zeno/harnesses/sprocket/helpers/*
    zeno harness check ~/.zeno/harnesses/sprocket

It answers:

    ~/.zeno/harnesses/sprocket: the harness sprocket, version 1, needs engine 21, adapter Sprocket. Valid for detection engine 23 and adapter contract 1, this zeno's.
    In ~/.zeno/harnesses/ it would add sprocket, which Zeno has no harness for.

Install the adapter, which runs the `install` helper and then `differs`:

    zeno harness install sprocket

It answers:

    $ ~/.zeno/harnesses/sprocket/helpers/install
    Restart Sprocket to load the hook.

Run `sprocket` in a pane and type a line at its prompt. The pane reads `working` while it thinks
and `idle` once it answers, from its hook's reports. `zeno pane detect` says so:

    zeno pane detect --pane otter

It answers:

    pane otter
      agent      sprocket, found as process 11421 (sprocket) by its name
      manifest   the harness directory ~/.zeno/harnesses/sprocket
      published  sprocket idle, from the hook
      screen     idle, as a known agent matching no rule is
      prompt     not read: no rule finds it on this screen

      rules
        ✗ thinking  working  priority 0    last_line

      regions
        last_line
          │sprocket>

## The harness directory

A directory in `~/.zeno/harnesses/`, named for the harness's id, makes a harness Zeno has never
heard of as much a harness as one it ships, or replaces one it ships:

    ~/.zeno/harnesses/sprocket/
      manifest.toml     how it looks on screen: a detection manifest (below)
      adapter.toml      optional: how to install its adapter
      plugin.js         whatever else the adapter needs

`adapter.toml` is data. Loading it runs nothing; only `zeno harness install sprocket` runs its
commands, each written as the words of one command, with `{dir}` for the directory:

    contract = 1
    name = "Sprocket"

    [install]
    run = [["sprocket", "plugin", "add", "{dir}/plugin.js"]]
    then = ["Restart Sprocket to load the plugin."]

`then` is printed after the commands run, with `{dir}` as one shell word, for what no command of
the harness's can do. Inside a JSON snippet, such as a settings line to paste, write `{dir:json}`:
the same shell word escaped for a JSON string, so the line stays JSON whatever the directory is
called and the command in it still finds the directory:

    then = ["  \"statusLine\": {\"command\": \"{dir:json}/statusline.sh\"}"]

`on_failure`, also under `[install]`, is one line printed after the reason when a command fails:
what usually causes it and how to clear it. A harness with an adapter reads `silent` in `zeno
window` when it ends a turn without reporting, as Claude Code does without its hooks, and one
without reads `none`.

A harness whose sessions listen on a socket of their own, so that one outside any pane can still be
told about a message, declares that wake socket:

    [wake_socket]
    transport = "unix-line"
    environment = "SPROCKET_WAKE_SOCKET"
    wake = '{"type":"message","text":{text:json}}'

`environment` is the variable a session gives the commands it runs, holding its socket's path: a
`zeno msg` command run with it set is that session, and is woken there. `wake` is the one line
that wakes it, with `{text:json}` where the wake's text goes as a JSON string. The placeholder names
`{sender}`, `{sender:json}`, `{message_id}`, `{message_id:json}`, `{session_id}`, and
`{session_id:json}` are reserved for later contract versions and are refused in contract 1 so future
versions can add them without clashing with literal text an adapter already writes. `unix-line` is
the one transport there is: Zeno connects to the socket within a second, writes the line and a
line break within a second, and closes the connection. There is no acknowledgment on `unix-line`:
Zeno counts a wake as delivered once the line is written. It takes a session to be there while its
socket accepts a connection, and a socket to be the same one while its path and its inode are.
Claude Code's wake socket is declared this way.

A session is woken with the `wake` its adapter declared when the session first ran a `zeno msg`
command, for as long as its socket stays the same one, so editing `wake` changes nothing for a
session already running: sessions that start once the daemon has loaded the edit get the new line.

A session started inside another's has both sessions' variables set when the two harnesses each
declare a wake socket. `zeno msg` hands the daemon every variable holding an absolute path, without
looking at the files, and the daemon looks only at the ones an adapter in use declares. It takes
the wake socket of the harness `zeno msg --harness <id>` names, which a harness's hooks pass for that
reason; else the only declared socket; else the only one that accepts a connection, since a
session that has ended leaves its variable behind in what it started; else the wake socket of the agent
detected in the command's pane. That agent also decides between two harnesses that declare the
same variable with different wakes. When none of these says, the command has no wake socket, rather than
the outer session's, and the daemon's log says why under `msg.wake_socket.unchosen`.

The daemon reads the directory when it starts and looks at it every couple of seconds, as it does
`~/.zeno/agent-detection/`. It ignores a directory, saying why in `zeno harness list`, when:

- its `manifest.toml` is missing, does not parse, needs a newer detection engine, or has an id
  and aliases none of which is the directory's name;
- its `manifest.toml` is not a regular file once links are followed, such as a named pipe, which
  would otherwise hold the loader until something wrote to it, or is larger than 1 MiB.

When `manifest.toml` is valid and `adapter.toml` fails to load, the daemon keeps detection without
the adapter and reports the problem under "Loaded, with warnings" in `zeno harness list` (and as
a warning in `zeno harness check`). That happens when:

- `adapter.toml` is not a regular file once links are followed, or is larger than 1 MiB;
- `adapter.toml` is for a contract other than 1, or has a `[wake_socket]` missing a key, naming
  another transport, or with a `wake` that has no `{text:json}`, uses a reserved placeholder, or
  spans lines;
- a path written `{dir}/<path>` in `install.run` or `[helpers]` does not exist, or leads outside
  the directory once links are followed (printed lines in `then` and `on_failure` are not checked);
- a command in `install.run` has `{dir:json}`, which is for printed lines;
- a helper (below) is not written `{dir}/<path>`, is not a file, or cannot be executed;
- it has both `install.run` and `helpers.install`, or only one of `helpers.differs` and
  `helpers.refresh`.

One ignored directory leaves the others loading. A key in `adapter.toml` that this Zeno does not
read is listed and left, so a file can serve a newer Zeno too.

Where two places define one id, the manifest in use is, from the highest: a file in
`~/.zeno/agent-detection/`, then a directory in `~/.zeno/harnesses/`, then one synced from
another machine into `~/.zeno/synced/harnesses/`, then installed packages (local
`~/.zeno/packages/`, then synced `~/.zeno/synced/packages/`), then what the app sent when it
connected, then Zeno's own. The adapter is the one from the highest of those directories that has
an `adapter.toml`, else Zeno's. `zeno harness list` shows which manifest each one shadows.

### A variant of a harness Zeno knows

A fork or wrapper of a harness Zeno knows needs a manifest only for what it does differently.
`extends` names the harness it is a variant of, by id, and needs detection engine 23:

    id = "myclaude"
    extends = "claude"
    min_engine_version = 23
    aliases = ["my-claude"]

    [[rules]]
    id = "permission_prompt"
    state = "blocked"
    contains = ["Allow this?"]

The daemon lays it over the manifest in use for `claude`, whichever layer that came from:

- A key the variant sets replaces the base's. `[[rules]]` and `[[rows]]` are matched by `id`: a
  variant's rule takes the place of the base's rule with its id, and one with a new id goes after
  the base's, so where two rules tie on priority the base's comes first. `[regions]` is matched by
  name and `[session]` key by key; `[server]` is replaced whole.
- The variant's identity is its own: its `id`, `aliases`, `script_paths` and `version`. It never
  answers to the base's names, so it cannot take a pane running the stock harness, and it is
  found only by names its own manifest gives it.
- With no `adapter.toml` of its own, it has its base's adapter, since it runs that harness's
  hooks. Those hooks report under the base's name, and a report naming the base is taken for a
  pane running the variant. A report naming any other agent than the pane's, or a harness its
  manifest extends, is refused whole.
- A change to the base's manifest reaches the variant's panes when the daemon next reads its
  directories, as a change to its own does.
- Per-harness plugin settings under `[harness.<id>]` resolve in this order: the variant's own table
  (canonical id, then its aliases), then each harness it extends, nearest first (each by canonical
  id, then its aliases), then the root `[plugins.<name>]` table.

A variant may extend another variant, up to eight deep. The daemon ignores a variant, saying why,
whose base it has no manifest for, whose chain of bases leads back to it, or which does not make a
valid manifest once laid over its base; the manifest below it for that id, if any, stays in use. A
manifest cannot extend its own id. `zeno harness check` resolves a variant against the
manifests on this machine and says which harness it extends and whose adapter it has, and `zeno
pane detect --manifest` explains a screen with the variant laid over the base the pane's machine
has.

### Helpers, for what a list of commands cannot say

A harness that keeps its own copy of the adapter, as Antigravity copies its plugin when it is
installed, needs Zeno to ask whether that copy is still this Zeno's, and to replace it when it
is not. A list of commands cannot answer that, so `adapter.toml` may name executables in the
directory instead:

    [helpers]
    install = "{dir}/helpers/install"    # instead of install.run
    differs = "{dir}/helpers/differs"    # does the harness's copy differ from this directory's?
    refresh = "{dir}/helpers/refresh"    # replace a copy that differs

Zeno runs each with no arguments, except `--dry-run` for `install`, in the directory, with stdin
closed and the CLI's environment plus `ZENO_HARNESS` (the id), `ZENO_HARNESS_DIR` (the
directory's absolute path) and `ZENO_HOME`. Their exit statuses mean:

| Helper | 0 | 3 | 4 | 10 | Time limit |
|---|---|---|---|---|---|
| `install` | installed | | | | 5 minutes |
| `differs` | the copy matches | no copy is installed | | the copy differs | 10 seconds |
| `refresh` | refreshed | nothing is installed | left alone on purpose | | 1 minute |

Any other status, or a signal, is a failure, so a helper that crashes with 1 is not taken for an
answer, and the helper's stderr is the reason Zeno gives. A helper still running at its limit is
stopped with everything it started. `install --dry-run` changes nothing and runs no command of the
harness's: it prints the commands it would run, one a line, and a line starting `#` is a note
printed with the `then` lines.

`zeno harness refresh <id>` runs `differs`, then `refresh` only when the copy differs, then
`differs` again, and fails if the copy still differs. `zeno harness refresh --all` does that for
every harness that can refresh, and exits non-zero if any failed. `zeno harness refresh --auto` is
what the app runs at launch, which refreshes fewer. `zeno harness install` runs
`differs` after a real install. Each run writes down what `differs` said, in
`~/.zeno/state/adapter-copies/<id>.json`, with the revision of the harness directory it ran from:
a digest of every file in it, Markdown included, since a directory cannot say which of its files a
harness's install copies. `zeno window` compares that record with the revision this machine's
daemon published for the adapter it loaded, running no helper and reading no harness directory: it
says a copy differs, or that the adapter has changed since a check found the copy matching. The
daemon reads the revision each time it loads its detection manifests: when it starts, when the app
connects, and within two seconds of a file changing in a person's own harness directory. A daemon
older than protocol 1.21 publishes none, and the window then says nothing about copies.
`zeno harness list` says when a refresh last changed a copy, since sessions started before then
still run the old one until they restart.

A helper runs when a person runs `install` or `refresh` on that machine, from whichever harness
directory is in use, a synced or a package's included, with the trust `install.run` already has.
At the app's launch, when that machine's `config.toml` sets `refresh_adapters_at_launch = true`
(`docs/configuration.md`), only `differs` and `refresh` run, and only from a directory of Zeno's
or the person's own that their last `install` or `refresh` ran from; never a package's or a synced
one's. `zeno docs harnesses` has the whole table.

## The manifest

`manifest.toml` says which programs are the harness and reads its screen. Zeno's detection
engine has a version, and a manifest's `min_engine_version` is the oldest it needs: a daemon with
an older engine ignores the manifest and says why, rather than misreading it. Write the version of
the newest key you use, from this table:

| Key | Engine | What it does |
|---|---|---|
| `id` | 1 | The harness's id, and the directory's name: a pane running a program by this name runs the harness |
| `aliases` | 1 | Other program names that are the harness |
| `version` | 1 | The manifest's own version, shown by `harness list` and `harness check` |
| `min_engine_version` | 1 | The oldest detection engine that can read the manifest |
| `updated_at` | 1 | Read and ignored |
| `[[rules]]` | 1 | How the screen reads: each rule's `state` when it matches |
| `script_paths` | 4 | Path components that make a script run by `node`, `bun` or `python` this harness, for a program whose script is not named for it |
| `[session]` | 8 | What Zeno can do to a running session, below |
| `own_processes` | 13 | Names the harness runs its own binary under for work that is not a session, such as a sandbox: the agent's process, but not the agent |
| `own_arguments` | 26 | First arguments the harness starts its own binary with for work that is not a session, where the process keeps the harness's name, below |
| `[server]` | 14 | `subcommand` and `remedy`: the subcommand under which the binary serves other sessions than its own, whose reports Zeno refuses, and what to tell the person |
| `defer_idle_while_working` | 19 | Holds idle readings back behind a positive working signal |
| `[[rows]]`, `[regions.<name>]` | 21 | Screen regions of the manifest's own, below |
| `trust_osc_7501` | 22 | Lets the harness's own OSC 7501 report set the pane's displayed state, below a hook report or a screen rule |
| `extends` | 23 | Makes the manifest a variant of another harness's, below |

`own_arguments` is for a harness that runs its own binary again as a helper. Claude Code drives other
apps through `claude --computer-use-helper`, so its manifest holds:

    own_arguments = ["--computer-use-helper"]

A process named for the harness whose first argument is one of these is never the pane's agent. Zeno
resumes a session with the arguments its agent is running with, and without the key it could read the
helper's instead and start the helper in the agent's place. When a manifest gains the key, a resume
already recorded from a helper is put right: read again from the agent if it is running, and otherwise
without the helper's argument, in which case any flags the agent had are lost and the pane's
`resume.uncarried` says so.

A manifest that `extends` another keeps its base's `own_arguments` and adds its own to them, since it
runs the same binary.

A rule matches when every matcher it has matches the text of its `region` (the whole recent
screen unless it names one), and the matching rule with the highest `priority` decides, the first
of two equal ones winning. A known agent that no rule matches is idle.

| Rule key | Engine | What it does |
|---|---|---|
| `id` | 1 | Names the rule in `pane detect` and to a variant |
| `state` | 1 | `working`, `blocked`, `idle` or `unknown` |
| `priority` | 1 | Higher decides first; 0 unless given |
| `region` | 1 | Where the matchers look |
| `contains` | 1 | Each string appears, case folded |
| `regex` | 1 | Each regex matches the region's text |
| `line_regex` | 1 | Each regex matches one of its lines |
| `all`, `any`, `not` | 1 | Groups of matchers, each a table with the same keys as these three and the three above |
| `visible_idle`, `visible_blocker`, `visible_working` | 1 | The screen shows chrome drawn only in that state, so the state needs no confirming |
| `skip_state_update` | 1 | The screen is something to wait out, such as a transcript viewer; needs `state = "unknown"` |
| `prompt` | 5 | A regex for where the prompt's text starts on its line, read in the rule's region, which lets Zeno ring an idle agent with a message; from engine 6 a working rule may carry one too, where an urgent message is typed. Needs `state = "idle"` or `"working"` |
| `prompt_region` | 6 | Reads `prompt` in this region instead of the rule's; needs `prompt` |
| `prompt_margin`, `prompt_placeholder` | 9 | What the harness draws at the start of each prompt line after the first, and what an empty prompt holds |
| `compaction_queue` | 24 | A working rule with this flag set identifies a compaction screen that accepts a queued follow-up. Zeno reads the matching idle composer's prompt on that screen. |
| `shows` | 15 | What a screen this rule decides shows over the prompt, in words |
| `waiting` | 16 | What an agent this idle rule matches is waiting on, in words |

`[session]` says how to reach a running session by typing at its prompt or resuming it.
`zeno docs harnesses` says what Zeno does with each, for the harnesses it ships:

| `[session]` key | Engine | What it does |
|---|---|---|
| `rename` | 8 | Typed at the empty prompt to rename the session, `{name}` for the name |
| `compact` | 11 | Typed to compact the context, `{focus}` where the harness takes what to keep |
| `resume` | 12 | The command that starts the session again after a daemon restart, `{session}` and `{args}` |
| `resume_drops`, `resume_values` | 12 | Flags a resume leaves out, and flags that take a value |
| `resume_keeps` | 15 | The flags a resume carries when it cannot carry the rest |
| `wakes_when_jobs_end` | 17 | A job the agent started in the background starts its next turn when it ends |
| `image_paste` | 18 | Image paths may be pasted into its readable prompt |
| `clear` | 20 | Typed to empty the context |
| `resume_files` | 20 | Flags whose value may name a file a resume drops once it has gone |

Engine 25 also allows `{pasted_focus}` at the end of a `compact` template. When the terminal
supports bracketed paste, Zeno types the command prefix literally, pastes just the focus, and
presses Return. For example, `compact = "/compact {pasted_focus}"` keeps the slash command visible
when the harness folds the focus into a paste placeholder.

`zeno harness check` refuses a key the engine does not know, a key used below its engine, and a
rule a matcher cannot compile, with the reason; so does the daemon, in `zeno harness list`.

### Regions of the manifest's own

Detection engine 21 lets a manifest define screen regions with `[[rows]]` and `[regions.<name>]`.
A rule can name one in `region` or `prompt_region`. For example, if a prompt starts with `>` and
ends just above a status line, the region can include the composer and leave out the status line.

```toml
min_engine_version = 21

[[rows]]
id = "prompt"
regex = '^> '

[[rows]]
id = "status"
regex = '^Status:'
take = "first"
start = { row = "prompt", offset = 1 }

[regions.composer]
start = { row = "prompt" }
end = { row = "status", if_missing = "bottom" }
```

A row selector uses a regex against one drawn line at a time. By default it takes the last
match. Set `take = "first"` to search from the start, or use `nth` to take a later match in the
search order. With `take = "run_start"`, it takes the first row in the run of matching lines
that reaches the end of the search. `reject_after` discards the selected row if another regex
matches a later line in the search.

The search and region span the screen unless constrained. A selector can refer to rows declared
above it. A boundary names a row and can apply a signed `offset` to a match. The start is inclusive
and the end exclusive. If the row is missing, the boundary fails unless it specifies
`if_missing = "top"` or `"bottom"`. A region whose boundary fails returns empty text by default.
Set `otherwise = "whole_recent"` to use the whole screen. Use `line = "row_id"` in place of both
boundaries to read one line without its final newline, as Sprocket's `last_line` does.

Zeno locates these rows on the drawn screen and reads typed text from the same rows. Standard
region names from older engines still work in overrides.

### A wrapper's agent

**`ZENO_AGENT` names the agent a process is, whatever its executable is called.** Set it in
the environment a wrapper script starts its agent with - `ZENO_AGENT=claude` - and the daemon
reads it off that process and matches it against the manifests' names. macOS does not show the
environment of its own binaries (`/bin/sh`, `/bin/sleep`), so the variable has to be on the agent
process itself rather than on a system shell that runs it. A wrapper that runs as the pane's own
command, or is `exec`ed from its shell, must `exec` the agent: while a shell is the pane's own
process and holds the foreground, Zeno types nothing to the agent the variable names.
`ZENO_RESUME` names the command that resumes such a wrapper's agent (`docs/configuration.md`).

## Reporting: `zeno-daemon report`

A harness's hooks, plugin or statusline tell Zeno what its agent is doing by running
`"$ZENO_DAEMON" report`, the daemon's own executable, which every pane names in
`$ZENO_DAEMON`, so it is there on a machine with no `zeno` on its `PATH`. A report reaches the
daemon at `$ZENO_DAEMON_SOCKET` and is filed under the pane `$ZENO_PANE` names.
`"$ZENO_DAEMON" report --help` is the whole of it; what an adapter needs:

| Flags | Say | Need `--agent` |
|---|---|---|
| `--agent <id>` | Which harness is reporting, by its manifest's id; the report counts only while that agent is the pane's, or one whose manifest extends it | |
| `--state working\|blocked\|idle` | The agent's own word on its state, which outranks the screen while it is fresh | yes |
| `--session-id`, `--session-name`, `--session-transcript`, `--session-directory` | The harness's session, which a resume, a wake and a rename name it by | yes |
| `--session-started`, `--context-cleared`, `--context-compacted`, `--compacting`, `--context-change-id` | The context changed, or is changing | yes |
| `--submitted-prompt <text>`, `--submitted-prompt-id <id>` | A prompt submitted to the harness and the harness's id for it; the two come together. Submitted is not accepted, since another prompt hook may still block it | yes |
| `--accepted-prompt-id <id>` | The id of a submitted prompt the harness has acted on, reported by a hook later in its turn. A wake that prompt held counts as read | yes |
| `--context-used`, `--context-tokens`, `--context-window-tokens`, `--context-session`, `--model`, `--effort`, `--cost-usd` | What the statusline shows | no |
| `--subagent-started`, `--subagent-stopped` | One sub-agent more or fewer | no |
| `--waiting <what>`, `--until-exits <pid>`, `--until-message-from <sender>[,<sender>...]`, `--until-time <duration>` | The turn ended to wait on work of the agent's own, and how long that wait may last at most | no |
| `--fact KEY=VALUE`, `--clear` | A fact of the harness's own, and forgetting what was reported | no |
| `--from FLAG=/pointer`, `--from-sum FLAG=/a,/b` | Fills a flag from the JSON on stdin, which is how a hook passes on its harness's payload without parsing it | |
| `--unless /pointer` | Sends nothing at all when the JSON on stdin holds a value at that pointer: `--unless /agent_id` leaves out a sub-agent's event | |
| `--read-messages at-work\|all` | After the report, reads the agent's messages and prints them on stdout for the hook to hand its model: at a tool call only those posted to reach it at work, as a turn starts every one. While a pane's hooks read, Zeno types nothing into it as its agent works (`zeno docs msg`) | yes |
| `--print-as text\|context:EVENT` | How `--read-messages` prints: as text, or as the JSON a Codex or Claude Code hook prints to add context, `{"hookSpecificOutput": {"hookEventName": EVENT, "additionalContext": TEXT}}`. The report prints it itself, so a hook passes its stdout straight through and the messages count as read only once that print is done | yes |

An adapter that knows how many tokens the context holds and how many the model's whole window
holds sends both, `--context-tokens` and `--context-window-tokens`, and no `--context-used`: the
report computes the percent from them, so every harness's `context_used` measures the same thing.
One that knows only a percent sends `--context-used`, and it must be a percent of the whole
window, not of a smaller window the harness compacts at by itself.

A harness that runs no end-of-turn hook after a compaction the person asked for can still end that
work. Report `--compacting` as it starts, then `--context-compacted --fact compacting=false` with
`--context-change-id` as it ends, and the agent reads idle unless a prompt or a state was reported in
between. Leave out `--fact compacting=false` for a compaction in the middle of a turn, which would
read idle while the agent works.

`--pane` names another pane than `$ZENO_PANE`, and `--token` passes a delegated token
(below). A hook that cannot find its pane's daemon should do nothing: Sprocket's checks
`$ZENO_DAEMON` and exits 0 outside a pane.

It exits 0 once the daemon has the report, 1 when nothing was reported (reporting again is safe),
2 for flags it cannot read, and 4 when the daemon took the report and did not answer, so it may
have landed: read `zeno window` before sending one that counts, such as `--subagent-started`,
again. It waits 2 seconds for an answer, or 10 with `--waiting`, so a hook running it in the
foreground holds its harness that long at most.

A report naming an agent other than the pane's, and not a harness the pane's manifest extends, is
refused whole. So is one from a process Zeno can tell is a nested agent: see below.

### Telling the agent about Zeno: `zeno-daemon session-start`

`"$ZENO_DAEMON" session-start` prints Markdown an agent starting in a Zeno pane should have in its
context: the pane's callsign and id, and the `zeno` verbs worth reaching for, each with the
`zeno docs` topic that covers it. A session-start hook hands it to the model, as plain stdout in
Claude Code and Codex, or wrapped in `injectSteps` in Antigravity. It prints nothing and exits 0
outside a pane (`$ZENO_PANE` unset) and when `ZENO_SESSION_START` is `0`, `off`, `false` or `no`,
and dials no daemon. A daemon from before the subcommand refuses it on stderr, so run it as
`"$ZENO_DAEMON" session-start 2>/dev/null || true` to keep that from failing the hook. Run it
when a session starts, is cleared or is compacted, not when one resumes, since a resumed session
already holds what its start was told.

## What a pane gives its programs

Every program in a pane, and everything it starts, has these, set by the daemon and never
inherited from elsewhere:

| Variable | Holds |
|---|---|
| `ZENO_PANE` | The pane's id, which a report and `zeno msg` are filed under |
| `ZENO_PANE_NAME` | What the pane was called when it was made; not kept current |
| `ZENO_CALLSIGN` | The pane's callsign, which reaches it whatever it is renamed |
| `ZENO_DAEMON`, `ZENO_DAEMON_SOCKET` | The daemon's executable and socket, for `report` |
| `ZENO_SOCKET` | The window's app, for `zeno` commands that drive a window |
| `ZENO_PANE_COMMAND` | The command the pane was made to run, if any |

A process started in the pane inherits `$ZENO_PANE`, so an agent the pane's agent starts would
report into it too. Zeno refuses a report from a process below an agent running outside the
process group the pane's own agent runs in, and every report through a harness's `[server]`.
A harness that splits into a client in the pane and a worker outside its process group vouches
for the worker with a delegated token (`zeno-daemon delegate mint`), which the worker hands
its hooks as `ZENO_PANE_TOKEN`. `zeno docs limits` has the rules for both, and when Zeno
cannot tell.

A session whose harness declares a `[wake_socket]` gives the commands it runs that variable, as
Sprocket sets `SPROCKET_WAKE_SOCKET`, so a `zeno msg` command run there is that session, and a
session outside any pane can still be woken through its socket (`zeno docs msg`).

## Checking your work

`zeno harness list` asks the daemon the pane runs on which harnesses it detects, where each one's
manifest came from and what it shadows, which have an adapter, and which manifests and
directories it ignored and why.

`zeno harness check <path>` reads a harness directory, or a manifest file, the way the daemon
reads one and says whether it would use it, giving the daemon's own reason when it would not. It
asks no daemon, so it checks against this `zeno`'s detection engine and adapter contract, which
are the daemon's when both come from the same Zeno. It exits 1 for one the daemon would ignore.
For a directory it names the adapter the daemon would keep for that id with the directory put
among yours, and where that adapter is: a directory with no `adapter.toml` keeps the one a lower
layer holds for the same id, or for a variant its base's.

    zeno harness check ~/.zeno/harnesses/sprocket
    zeno harness check ~/.zeno/agent-detection/sprocket.toml

### Reading a screen as detection does

`zeno pane detect` says what detection makes of a pane's screen: which agent it found in the
pane's foreground and by what name, which manifest it read the screen with, the state each rule
reads, which rule decided, what the prompt holds, and the text of every region a rule reads. For
a live pane it also says what the pane publishes and where that state came from: the agent's hook
report, the screen, its process, or OSC 7501.

When the prompt holds a draft, `draft rows` in the text output lists the viewport rows that
contributed text to it, counting from 1 at the top of the screen.

Detection reads the screen without its title or progress first, and a rule with
`skip_state_update` that matches there decides alone. The answer says when that happened
(`titleRead` is false in `--json`), and each rule's match is then of the screen alone.

    zeno pane detect --pane otter
    zeno pane detect --pane otter --json

`--manifest <file>` reads the screen with a manifest you have not saved yet, as the override it
would become, so a file the daemon would ignore is refused with the daemon's reason. A harness
directory's own `manifest.toml` is read by the directory's name instead of the file's. A variant is
laid over the manifest for its base that the pane's machine has, which that machine's daemon sends
with the screen, so a draft for an SSH machine is judged against that machine's base; a pane whose
machine has no manifest for the base is refused, saying so. The answer names the base and where it
came from (`base` in `--json`). It says whether the manifest's names identify the pane's
foreground (`identifies`), judged from the foreground's processes alone rather than the agent the
pane publishes, so a new id is found by its own names; and it reads the manifest's rules either
way, since a new manifest often does not identify its program yet.

    zeno pane detect --pane otter --manifest tally.toml
    zeno pane detect --pane otter --manifest ~/.zeno/harnesses/tally/manifest.toml

`zeno pane capture` saves a pane's screen to a file, and `--screen` judges a saved one with no
window or daemon, so a folder of screens replays in a script:

    zeno pane capture --pane otter screens/counting.json
    zeno pane capture --pane otter screens/ready.json
    for screen in screens/*.json; do
      printf '%s ' "$screen"
      zeno pane detect --screen "$screen" --manifest tally.toml --json |
        jq -r '.state + " " + (.rule // "(no rule)")'
    done

Without `--manifest`, a saved screen is read with the built-in manifests, the harness directories
Zeno ships, those synced from another machine, those in `~/.zeno/harnesses/` and the overrides
in `~/.zeno/agent-detection/`, as a daemon on this machine would read it.

`--screen` with `--manifest` lays a variant over this machine's base, since a saved screen has no
pane to ask.

A capture is JSON holding what detection reads. Only `screen` is required, so a screen written by
hand works too, and the keys match the cases in Zeno's conformance corpus, so a capture can
become one:

| Key | Holds |
|---|---|
| `capture` | The format, 1; a reader refuses a later one, since it cannot know what that added. 1 when absent |
| `columns`, `rows` | The terminal's size |
| `screen` | The active screen's rows, each without trailing whitespace, trailing blank rows dropped |
| `typed` | The same rows with faint text blanked, which a prompt is read from; `screen` when absent |
| `title` | The terminal's title as the program set it |
| `progress` | The last OSC 9 payload, raw |
| `agent` | The agent the pane published, which a replay reads the screen as when a manifest knows it and no foreground identifies one |
| `foreground.shell`, `foreground.group` | The pane's shell, and the terminal's foreground process group |
| `foreground.processes[]` | Each process in that group: `pid`, `name`, `argv0`, `argv`, and `hint`, the `ZENO_AGENT` it was started with |

A screen holds whatever was printed or typed in the pane, and a command line can hold a secret.
Zeno captures only when you run `zeno pane capture` or `zeno pane detect`, never in the
background, and writes the file readable by you alone. `-` prints it instead of writing a file.
Read a capture before you share it.

## Before you call it done

Each step has the command that tests it.

1. **It is identified.** Run the harness in a pane: `zeno pane detect --pane <p>` names the
   agent and the process it was found as. A wrapper sets `ZENO_AGENT`; a script under an
   interpreter is found by its file's name or `script_paths`.
2. **Its screen reads right.** Capture each screen it shows, at work, at a dialog, idle and in a
   picker, with `zeno pane capture`, and replay the folder against your manifest with `zeno
   pane detect --screen <file> --manifest <file>` until each reads the state it should. Keep the
   captures: they are how the next version of the harness is checked.
3. **Its prompt is read**, if it can be: a rule with `prompt`, which `pane detect` shows under
   `prompt`. Without one a message cannot ring it.
4. **It reports**, if it has hooks: `zeno pane detect` says `published <id> <state>, from the
   hook` while it works and once it ends a turn, an interrupted turn included. A turn that ends
   without a report reads `silent` in `zeno window` once the harness has an adapter.
5. **Its session is reachable**, if it can be: `--session-id` in a report, and the
   `[session]` keys its harness supports, each tried once by hand (`zeno pane compact`, `zeno
   pane restart`, a rename).
6. **It installs from nothing**: on a machine without it, `zeno harness install <id>` and then
   `zeno harness refresh <id>`, and `zeno harness check` on the directory exits 0.
7. **It survives a newer version of the harness**: replay your captures against it after each
   update, and note what changed.
