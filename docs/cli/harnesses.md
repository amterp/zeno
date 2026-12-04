# Harnesses: what Muster gets from each

Muster runs whatever coding agent you already run. It calls the program an agent runs in a
harness - Claude Code, Codex, Gemini - and gets from each what that harness allows. Every pane
running one shows its state, read off its screen. Most of the rest needs the harness's adapter:
hooks or a plugin that Muster ships for Antigravity, Claude Code, Codex and OpenCode. Install the
adapter with the harness's own plugin command.

    muster harness install agy
    muster harness install claude-code
    muster harness install codex --dry-run    # print the commands instead

With an adapter, an agent can report its state, context, model, cost and session. Muster uses
reported context for `compact_at` and the reported session ID to resume after a restart. `muster
window` shows an adapter's status in `adapter` and adds `(adapter not reporting)` to rows whose
harness has an adapter that has stayed silent.

| Capability | Antigravity | Claude Code | Codex | OpenCode | Every other harness |
|---|---|---|---|---|---|
| Its state read off the screen | yes | yes | yes | yes | yes |
| Its own report of its state | yes | yes | yes | yes | no |
| Context used and model | yes | yes | yes | yes | no |
| Cost | no | yes | no | yes | no |
| Sub-agents counted | no | yes | yes | no | no |
| Rung at an empty prompt | yes | yes | yes | yes | no |
| Rung while it works, for an urgent post | no | yes | yes | no | no |
| Messages fetched by its hooks | no | yes | yes | no | no |
| A short message carried in its wake | no | yes | no | no | no |
| Woken by its own command, typing nothing | no | no | no | no | no |
| Its session named after the pane | yes | yes | yes | no | no |
| The pane named after its session | yes | yes | no | no | no |
| Compacted when asked | yes | yes | yes | no | no |
| Cleared when asked | yes | yes | yes | no | no |
| Says when its context was cleared | yes | yes | yes | no | no |
| Says when its context was compacted | no | yes | yes | no | no |
| Reports its session transcript path | yes | no | no | no | no |
| Resumed after a restart | yes | yes | yes | yes | no |
| Clipboard image pasted into a remote composer | no | yes | yes | no | no |

Every other harness: amp, cline, copilot, cursor, devin, droid, gemini, grok, hermes, kilo, kimi,
kiro, maki, pi, qodercli.

The Antigravity CLI (`agy`) uses the [native plugin and status-line wrapper](../../extras/harnesses/agy/README.md).
Its hooks report the conversation ID, turn state, and transcript path. Its status line supplies
the model, effort, context usage, and conversation title once a hook identifies the conversation.
After `/clear`, the next prompt starts a new conversation and its first hook confirms the clear.
Muster can submit `/compact`. Antigravity reports the same Stop reason for compaction and for a
hook that ends a turn, so Muster has no compaction receipt.

- **Its state read off the screen**: working, blocked or idle, from rules Muster keeps for each
  harness's screens.
- **Clipboard images**: Ctrl+V in a remote Claude Code or Codex composer uploads the Mac's image
  to that pane's machine and pastes its quoted path. The harness attaches it as an image. This
  needs no adapter; `[session] image_paste = true` opts a manifest in (detection engine 18).
  Dialogs, editors, other harnesses, custom Ctrl+V bindings, and local Ctrl+V keep their usual
  behavior. With both text and an image copied, Ctrl+V takes the image. Cmd+V takes text first,
  or an image when there is no text, in local and remote panes alike.

  PNG bytes are preserved; TIFF is converted to PNG at its original dimensions. PNGs larger
  than 15 MiB are refused. The pane shows `Pasting image…` and holds later typing until the
  upload finishes; other panes stay usable. Esc or Ctrl+C cancels the image. A failed upload
  reports its error and releases held typing, including Return.

  An upload stops after ten seconds without write progress. After the local socket takes the
  bytes, the pane can hold typing for up to 120 seconds while SSH finishes delivering them and
  the daemon answers. Esc or Ctrl+C cancels that wait immediately.

  Images are private files beside the pane's daemon socket, in `<socket stem>.images`, and
  survive closing or restarting a pane. A later upload removes files older than seven days.
  The cache holds at most 1 GiB and refuses new images rather than deleting younger files a
  draft might still reference. Image paste needs daemon protocol 1.11 or newer.
- **Its own report of its state**: the harness's hooks tell Muster, which outranks the screen, so
  a harness update that changes its screen does not change what Muster shows. Needs the
  adapter's hooks installed. Codex reports idle before its Stop hooks finish, while it still
  refuses commands. Its manifest sets `defer_idle_while_working = true` (detection engine 19),
  which keeps the idle report until the spinner or another explicit working indicator ends.
  Other harnesses keep their existing report precedence unless their manifest opts in.
- **Context used, model and cost**: shown on the pane's record. Claude Code reports all three
  through the statusline in its adapter, with the effort its model runs at. Codex has no
  statusline command, so its hooks report its context, read off its transcript, and its model,
  and once each turn ends the effort its model runs at, but not its cost. OpenCode's plugin
  reports all three after each assistant message, and no effort.
- **Sub-agents counted**: how many sub-agents the session runs, from its hooks. Codex's are wired
  and have not yet been seen firing.
- **Rung at an empty prompt**: `muster msg post` types a one-line wake into the agent's pane once
  it is idle at an empty prompt (`muster docs msg`). Muster can read the prompt from the screen
  alone, so this needs no adapter.
- **Rung while it works, for an urgent post**: `muster msg post --urgent` types the wake into the
  prompt of an agent at work, which takes it into the turn it is running: Claude Code once the
  tool call it is in returns, Codex as a message held for after its next tool call. OpenCode holds
  a line typed at work until the turn ends, so it is not rung at work. Its Return is
  pressed only once a second look sees the wake alone in the prompt, never at a dialog.
- **A short message carried in its wake**: a wake for one short message types the message itself,
  quoted, in place of the read, and the message counts as read once the adapter's prompt hook
  reports a prompt holding that wake (`muster docs msg`, "Being woken"). Needs the adapter, and
  only a pane whose prompt hook has reported a prompt since its agent started there.
- **Messages fetched by its hooks**: the session is handed what arrived after each tool call, with
  nothing typed into its pane. Needs the adapter's messaging hooks. Claude Code's are also woken
  when a turn ends, by a hook waiting in the background. Codex has no such hook, so between turns
  it is rung, and its hooks hand it what it was rung for as the ring's turn starts - which reaches
  a sandboxed Codex that cannot run `muster` itself.
- **Woken by its own command, typing nothing**: a post to an idle agent runs the harness's own
  command to start a turn in its session, rather than typing a wake into its pane, so it reaches
  an agent holding a draft and never mixes with what a person is typing. No bundled harness
  currently uses this route. An adapter adopting it must establish that its reported id still
  names the visible conversation and that its command cannot retain an undeliverable wake for
  later replay. Codex meets neither condition after `/new` or exit, so its wakes are typed.
  Commands run on the `PATH` a login shell sets (`.zprofile`, not `.zshrc`). A failed command, or
  a wake not taken within 20 seconds, falls back to typing. An agent at work or at a dialog is
  not woken by command.
- **Says when its context was cleared or compacted**: an adapter reports it, and the API gives it
  to a client on the pane, in `context_change` (`muster docs api` says when each harness does).
  Nothing is inferred from context used falling.
- **Its session named after the pane**: naming a pane - the chord, the menu, `muster pane rename`,
  or `pane new --name` once its agent starts - types `/rename <name>` into the agent's prompt once
  it is idle at an empty prompt, as a ring is typed, so the session goes by the pane's name in
  `/resume` and wherever else the harness shows it. Needs no adapter. `name_sessions = false` in
  the config file turns it off (`docs/configuration.md`).
- **The pane named after its session**: renaming the session in the harness renames the pane.
  Claude Code hands its statusline the session's name, so this needs the adapter's statusline,
  and its `refreshInterval` for the pane to follow within seconds rather than at the next message.
  Claude Code's own title for a session arrives the same way, so a pane nobody named takes it.
  Codex names every session itself after its first request, where a rename goes too, so Muster
  cannot tell a name you gave from one Codex chose, and takes neither.
- **Compacted when asked**: `muster pane compact`, or `compact_at` in the config file, types the
  harness's compact command at the agent's prompt once it is idle and the prompt is empty, as a
  ring is typed: `/compact <focus>` for Claude Code, and `/compact` for Codex, which takes no
  focus and sends words after it to the model as a message, so Muster refuses a focus for it.
  Needs no adapter, though `compact_at` acts on the context its adapter reports. Codex's adapter
  reports the context a compaction left as it finishes, since no turn ends after one. OpenCode's
  `/compact` runs only on a second Return, the first taking it from the list of commands, so
  Muster does not type it.
- **Cleared when asked**: `muster pane clear` types the harness's clear command at the agent's
  prompt once it is idle and the prompt is empty, as a compaction is: `/clear` for Claude Code and
  for Codex, whose `/new` would first ask which worktree the new conversation runs in. The agent
  begins a new session. Codex reports the new session only at its first prompt, so until then its
  row and a restart still name the old one. Needs no adapter.
- **Resumed after a restart**: a pane whose agent reported its session comes back after a daemon
  restart or a reboot running that session again, with the flags the agent was started with,
  less what would start a session of its own (`docs/configuration.md`, `resume_agents`). Claude
  Code's manifest spells it `claude --resume <id>`, Codex's `codex resume <flags> <id>` and
  OpenCode's `opencode <flags> --session <id>`, and each adapter reports the session. Codex and
  OpenCode run a resumed session with the flags they are given rather than the ones it started
  with, so carrying them is what brings back its model, sandbox or agent. A manifest says it in
  `[session]`: `resume`, the command with `{args}` where the
  flags go and `{session}` for the id, `resume_drops`, the flags never carried, and
  `resume_values`, the flags that take a value, which is the only way a word after a flag is told
  from a first prompt (detection engine 12); from engine 15 a `resume` may leave `{args}` out and
  carry nothing. When a word could be a prompt, only `resume_keeps` goes along, `--model` and
  `--effort` for Claude Code (detection engine 15). A wrapper that starts its agent names its own resume in the agent's
  environment, `MUSTER_RESUME='mywrapper --resume {session}'`, which is run instead, so whatever
  the wrapper sets up is set up again (`docs/configuration.md`, `MUSTER_RESUME`). Without one,
  `resume_files` names the flags whose value may be a file, `--settings` and `--mcp-config` for
  Claude Code (detection engine 20): one naming a file that has gone by the time the session is
  resumed is left out, since the agent would stop at once, and its row's `resume` says so.
- **Its own helpers not taken for a nested agent**: a manifest's `helpers` lists the names a
  harness runs its own binary under for work that is not a session (detection engine 13). Codex's
  lists its Linux sandbox, which every command the model runs goes through, so the model's own
  `report --waiting` from its shell counts as the pane's rather than a nested Codex's
  (`muster docs limits`).
- **Its server refused**: a manifest's `[server]` names the subcommand under which a harness's
  binary serves sessions other than its own, with what a person does about it (detection engine
  14). Codex's names `app-server`, which by default runs every Codex session's commands and hooks
  with the environment of the session that started it, so Muster refuses every report that comes
  through it and says how to turn it off (`muster docs limits`).
- **What hides its prompt, named**: a rule for a screen to wait out, or one the agent is blocked
  at, may say in `shows` what that screen is, and a message held up behind it says so (detection
  engine 15). Claude Code's names its menus, its transcript viewer and the box its feedback tool
  leaves over the prompt once it has drafted a bug report, which takes digits and holds every
  wake until a person answers it.
- **Program status**: set the top-level `trust_osc_7501 = true` with `min_engine_version = 22`
  or newer to let a harness's root OSC 7501 report set the pane's displayed state. An applicable
  hook report or screen rule takes precedence. Program status identifies the pane and leaves
  prompt safety and adapter health to agent detection.
- **What it waits on, read off its screen**: a rule about idle may say in `waiting` what an agent
  its other rules read idle is waiting on, and the pane reads `waiting` rather than idle, as if
  the agent had said so with `report --waiting` (detection engine 16). Such a rule never decides
  the state itself. Claude Code's reads the end of the line it prints as a turn ends, `· 2 shells
  still running`, since a background shell that ends starts its next turn; a monitor alone does
  not count. A wait read off the screen lasts 10 minutes at most, since that line stays for as
  long as a shell lives, and the agent then reads idle, its turn finished. Needs no adapter.
- **Woken by its own finished jobs**: a manifest's `[session]` `wakes_when_jobs_end = true` says
  that a job the agent started in the background starts its next turn when it ends, as Claude
  Code's background shells do (detection engine 17). A wait such an agent declared lasts until a
  turn ends without it. Anywhere else nothing ends it, so it lasts 10 minutes at most, and the
  agent then reads idle, its turn finished; a Codex waiting on a job of its own declares it with
  `report --waiting "<what>" --until-exits <pid>` instead, which ends when the process exits and
  wakes the agent with a message from `@muster`.

The first name a session reports is the one it started with, not a rename: a pane with a name
keeps it and gives it to the session, and a pane without one takes the session's. Neither
direction sets off the other.

A harness whose adapter declares an inbox, as Claude Code's does, can also be reached through
its session's own socket (`muster docs msg`, and "A harness of your own" below). A harness Muster cannot ring, and that has no hooks fetching, is not woken by
a post: the post says its prompt cannot be read, and exits 6 when nobody else heard it.

## Installing an adapter

`muster harness install <harness>` installs the adapter on the machine it runs on: from a pane on
an SSH machine, on that machine. It never edits a harness's configuration files: it runs the
harness's own commands against the adapters this Muster carries, and prints what no command of
the harness's can do. `--dry-run` prints the commands without invoking the harness at all, and the
hand steps as shell comments, so its answer pastes into a shell. It cannot check Codex's existing
marketplace registration; its comments explain how to remove a conflicting registration if needed.
Sessions already running take an adapter up when they restart.

The adapters are in `Muster.app/Contents/Resources/extras/`. An SSH machine Muster installed a
daemon on has them too, linked at `~/.muster/extras`, which keeps its path across an update. From
a source checkout, they are its `extras/`. Each is a harness directory in `<extras>/harnesses/`,
laid out as one of your own is (below), and so installs the way yours does.

**Claude Code**: a plugin for its hooks, then a statusline and optional messaging hooks by hand,
since Claude Code takes a statusline only from its settings.

    claude plugin marketplace add <extras>/harnesses/claude
    claude plugin install muster@muster

`extras/harnesses/claude/README.md` has the statusline and the messaging hooks. A `muster`
marketplace Claude Code already has from elsewhere, such as an earlier Muster's `<extras>`, makes
the first command fail; `claude plugin marketplace remove muster` makes room for this one.

**Codex**: a plugin for its hooks, optional messaging hooks, and its shared app-server turned off.

    codex plugin marketplace add <extras>/harnesses/codex
    codex plugin add muster-codex@muster
    codex features disable daemon_auto_start

Codex runs a hook only once you trust it, in `/hooks`. Left on, `daemon_auto_start` runs every Codex
session's commands and hooks in one app-server that carries the first session's pane, and Muster
refuses every report and `muster msg` request that comes through it (`muster docs limits`); `codex
features enable daemon_auto_start` turns it back on, at the cost of those. An app-server already
running still takes new sessions until `codex app-server daemon stop`, which install leaves to you
because it ends the sessions running there. Codex installs a copy of the plugin, recorded against
the resolved path of `<extras>/harnesses/codex`. With `refresh_adapters_at_launch = true` in
`config.toml`, the Muster app reads your login-shell environment at launch, checks its local copy in
the background and refreshes it when its content changes; without it, `muster harness refresh codex`
does the same when you run it. An unchanged copy, including one differing only in Markdown, is left
alone so it does not ask you to trust the same hooks again. Refresh only runs for an installed
plugin whose `muster` marketplace is still registered. It replaces a marketplace an earlier Muster
install left, and the `<extras>` a Muster registered before Codex's adapter was a harness directory,
and leaves one added from another source, such as another checkout, alone. A copy whose marketplace
is one an earlier Muster left counts as differing even when its files match, so a refresh
replaces it before that Muster's files are gone. When Codex cannot list its marketplaces, as after
updating in place a Muster that registered its own `<extras>`, a refresh with a copy to update
fails with Codex's reason, and `muster harness install codex` registers this directory over the
broken one. Adding the plugin again turns it on, so a refresh leaves a plugin you turned off as it
is, copy included, and says so; turn it on before refreshing, or install again. It never changes
`daemon_auto_start`. Codex's helpers need Python 3.

After a refresh, restart Codex and review the changed hooks in `/hooks` before trusting them.
Sessions already running keep their loaded adapter until they restart. Reading the login environment
and each Codex command a refresh runs have separate 10-second limits. A failure leaves a warning
with the repair command in Muster's run log. `muster window` still says when the copy differs.
`muster harness refresh codex --login` runs the same check by hand; without `--login` it uses the
current environment. `muster harness install codex` reinstalls it explicitly.

Its sandbox refuses a command connecting to Muster's daemon, so a sandboxed Codex cannot run `muster
msg read` or `post` itself unless its sandbox may use the network; the messaging hooks hand it what
it is sent regardless. `extras/harnesses/codex/README.md` has both, and the setting's cost.

**OpenCode**: a plugin for its state, context and cost. OpenCode's `plugin` command installs npm
modules rather than a file, so `muster harness install opencode` runs nothing and prints these:

    mkdir -p ~/.config/opencode/plugin
    ln -sf <extras>/harnesses/opencode/plugin/muster.js ~/.config/opencode/plugin/

`extras/harnesses/opencode/README.md` has what it reports, and what it does not yet.

**Antigravity** uses its native plugin for hooks and a status-line wrapper for model, effort
and context. `muster harness install agy` installs the plugin and prints a status-line command
to add through your settings or configuration manager. Both use Python 3. Once installed,
`muster harness refresh agy` updates the local plugin if its runtime files differ and preserves
whether it is enabled. Restart Antigravity to load changed hooks. Its directory is
`<extras>/harnesses/agy/`; see `extras/harnesses/agy/README.md` for status-line setup with an
existing command.

For other harnesses, Muster reads the screen for state.

## A harness of your own

A directory in `~/.muster/harnesses/`, named for the harness's id, makes a harness Muster has never
heard of as much a harness as one it ships, or replaces one it ships:

    ~/.muster/harnesses/sprocket/
      manifest.toml     how it looks on screen: a detection manifest (docs/configuration.md)
      adapter.toml      optional: how to install its adapter
      plugin.js         whatever else the adapter needs

`adapter.toml` is data. Loading it runs nothing; only `muster harness install sprocket` runs its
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
what usually causes it and how to clear it. A harness with an adapter reads `silent` in `muster
window` when it ends a turn without reporting, as Claude Code does without its hooks, and one
without reads `none`.

A harness whose sessions listen on a socket of their own, so that one outside any pane can still be
told about a message, declares that inbox:

    [inbox]
    transport = "unix-line"
    environment = "SPROCKET_INBOX"
    wake = '{"type":"message","text":{text:json}}'

`environment` is the variable a session gives the commands it runs, holding its socket's path: a
`muster msg` command run with it set is that session, and is woken there. `wake` is the one line
that wakes it, with `{text:json}` where the wake's text goes as a JSON string. `unix-line` is the one
transport there is: Muster connects to the socket within a second, writes the line and a line
break within a second, and closes the connection; it takes a session to be there while its socket
accepts a connection, and a socket to be the same one while its path and its inode are. Claude
Code's inbox is declared this way.

A session is woken with the `wake` its adapter declared when the session first ran a `muster msg`
command, for as long as its socket stays the same one, so editing `wake` changes nothing for a
session already running: sessions that start once the daemon has loaded the edit get the new line.

A session started inside another's has both sessions' variables set when the two harnesses each
declare an inbox. `muster msg` hands the daemon every variable holding an absolute path, without
looking at the files, and the daemon looks only at the ones an adapter in use declares. It takes
the inbox of the harness `muster msg --harness <id>` names, which a harness's hooks pass for that
reason; else the only declared socket; else the only one that accepts a connection, since a
session that has ended leaves its variable behind in what it started; else the inbox of the agent
detected in the command's pane. That agent also decides between two harnesses that declare the
same variable with different wakes. When none of these says, the command has no inbox, rather than
the outer session's, and the daemon's log says why under `msg.inbox.unchosen`.

The daemon reads the directory when it starts and looks at it every couple of seconds, as it does
`~/.muster/agent-detection/`. It ignores a directory, saying why in `muster harness list`, when:

- its `manifest.toml` is missing, does not parse, needs a newer detection engine, or has an id
  and aliases none of which is the directory's name;
- its `manifest.toml` or `adapter.toml` is not a regular file once links are followed, such as a
  named pipe, which would otherwise hold the loader until something wrote to it, or is larger
  than 1 MiB;
- its `adapter.toml` is for a contract other than 1, or has an `[inbox]` missing a key, naming
  another transport, or with a `wake` that has no `{text:json}` or spans lines;
- a path written `{dir}/<path>` does not exist, or leads outside the directory once links are
  followed;
- a command in `install.run` has `{dir:json}`, which is for printed lines;
- a helper (below) is not written `{dir}/<path>`, is not a file, or cannot be executed;
- it has both `install.run` and `helpers.install`, or only one of `helpers.differs` and
  `helpers.refresh`.

One ignored directory leaves the others loading. A key in `adapter.toml` that this Muster does not
read is listed and left, so a file can serve a newer Muster too.

Where two places define one id, the manifest in use is, from the highest: a file in
`~/.muster/agent-detection/`, then a directory in `~/.muster/harnesses/`, then one synced from
another machine into `~/.muster/synced/harnesses/`, then what the app sent when it connected, then
Muster's own. The adapter is the one from the highest of those directories that has an
`adapter.toml`, else Muster's. `muster harness list` shows which manifest each one shadows.

### A variant of a harness Muster knows

A fork or wrapper of a harness Muster knows needs a manifest only for what it does differently.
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

A variant may extend another variant, up to eight deep. The daemon ignores a variant, saying why,
whose base it has no manifest for, whose chain of bases leads back to it, or which does not make a
valid manifest once laid over its base; the manifest below it for that id, if any, stays in use. A
manifest cannot extend its own id. `muster harness check` resolves a variant against the
manifests on this machine and says which harness it extends and whose adapter it has, and `muster
pane detect --manifest` explains a screen with the variant as resolved.

### Helpers, for what a list of commands cannot say

A harness that keeps its own copy of the adapter, as Antigravity copies its plugin when it is
installed, needs Muster to ask whether that copy is still this Muster's, and to replace it when it
is not. A list of commands cannot answer that, so `adapter.toml` may name executables in the
directory instead:

    [helpers]
    install = "{dir}/helpers/install"    # instead of install.run
    differs = "{dir}/helpers/differs"    # does the harness's copy differ from this directory's?
    refresh = "{dir}/helpers/refresh"    # replace a copy that differs

Muster runs each with no arguments, except `--dry-run` for `install`, in the directory, with stdin
closed and the CLI's environment plus `MUSTER_HARNESS` (the id), `MUSTER_HARNESS_DIR` (the
directory's absolute path) and `MUSTER_HOME`. Their exit statuses mean:

| Helper | 0 | 3 | 4 | 10 | Time limit |
|---|---|---|---|---|---|
| `install` | installed | | | | 5 minutes |
| `differs` | the copy matches | no copy is installed | | the copy differs | 10 seconds |
| `refresh` | refreshed | nothing is installed | left alone on purpose | | 1 minute |

Any other status, or a signal, is a failure, so a helper that crashes with 1 is not taken for an
answer, and the helper's stderr is the reason Muster gives. A helper still running at its limit is
stopped with everything it started. `install --dry-run` changes nothing and runs no command of the
harness's: it prints the commands it would run, one a line, and a line starting `#` is a note
printed with the `then` lines.

`muster harness refresh <id>` runs `differs`, then `refresh` only when the copy differs, then
`differs` again, and fails if the copy still differs. `muster harness refresh --all` does that for
every harness that can refresh, and exits non-zero if any failed. `muster harness install` runs
`differs` after a real install. Each run writes down what `differs` said, in
`~/.muster/state/adapter-copies/<id>.json`, and that is all `muster window` reads: it says a copy
differs, or that the directory has changed since a check found the copy matching, without running
anything. `muster harness list` says when a refresh last changed a copy, since sessions started
before then still run the old one until they restart.

A helper runs only when a person runs `install` or `refresh` on that machine, or at the app's
launch when that machine's `config.toml` sets `refresh_adapters_at_launch = true`
(`docs/configuration.md`). That includes a helper synced from another machine (below): it runs
with the trust `install.run` already has, and a sync never sets that key.

## Your harness directories on an SSH machine

With `sync_harnesses = true` in `config.toml`, Muster copies `~/.muster/harnesses/` on the machine
the app runs on to `~/.muster/synced/harnesses/` on each SSH machine whose daemon it installs, so a
harness of yours is detected there, `muster harness install <id>` installs it there, and `muster
harness list` there says each one was synced. It copies when the link connects and whenever you
save `config.toml`, and the daemon there reads the copy within a couple of seconds. A directory you
remove is removed there at the next copy, and turning the key off removes the synced copy.

The copy is replaced in one step. `~/.muster/synced/harnesses` there is a link a sync makes, to a
directory beside it holding one sync's copy; a sync unpacks the next copy beside that one and then
renames a new link over the old, so the daemon there reads the whole of one copy or the whole of the
next, and a copy that fails to arrive leaves the last one in use. Replacing the link needs an `mv`
that renames a link without following it: `mv -h` on macOS, `mv -T` with GNU or BusyBox.

A sync never writes to that machine's own `~/.muster/harnesses/`, which may be kept by its
dotfiles. It refuses to copy when `~/.muster/synced/` there is a link, or when
`~/.muster/synced/harnesses` is anything but the link a sync made: a directory, even one an earlier
sync left, or a link to anywhere else. A directory under the same id in the machine's own
`~/.muster/harnesses/` stays in use, and the list shows the synced copy as what it shadows. Files
keep their permissions, and only you can read the synced copy. A directory is left out of the copy, with the reason in
the app's run log, when it holds a link leading outside it, a link to a directory, more than 256
files and directories, or more than 4 MiB; one copy sends at most 16 MiB.

## What a daemon loaded

A daemon detects each harness by its manifest: Muster's own, sent by the app when it connects,
from a harness directory of yours or one synced from another machine, or yours in `~/.muster/agent-detection/<id>.toml`
(`docs/configuration.md` has the format). `muster harness list` asks the daemon the pane runs on
which harnesses it detects, where each one's manifest came from and what it shadows, which have an
adapter, and which manifests and directories it ignored and why: a parse error, a file named for
another agent, or a detection engine newer than the daemon's.

    muster harness list
    muster harness list --json

`muster harness check <path>` reads a harness directory, or a manifest file, the way the daemon
reads one and says whether it would use it, giving the daemon's own reason when it would not. It
asks no daemon, so it checks against this `muster`'s detection engine and adapter contract, which
are the daemon's when both come from the same Muster. It exits 1 for one the daemon would ignore.
For a directory it names the adapter the daemon would keep for that id with the directory put
among yours, and where that adapter is: a directory with no `adapter.toml` keeps the one a lower
layer holds for the same id, or for a variant its base's.

    muster harness check ~/.muster/harnesses/sprocket
    muster harness check ~/.muster/agent-detection/sprocket.toml

## Writing a manifest for a program Muster does not know

`muster pane detect` says what detection makes of a pane's screen: which agent it found in the
pane's foreground and by what name, which manifest it read the screen with, the state each rule
reads, which rule decided, what the prompt holds, and the text of every region a rule reads. For
a live pane it also says what the pane publishes and where that state came from: the agent's hook
report, the screen, its process, or OSC 7501.

Detection reads the screen without its title or progress first, and a rule with
`skip_state_update` that matches there decides alone. The answer says when that happened
(`titleRead` is false in `--json`), and each rule's match is then of the screen alone.

    muster pane detect --pane otter
    muster pane detect --pane otter --json

`--manifest <file>` reads the screen with a manifest you have not saved yet, as the override it
would become, so a file the daemon would ignore is refused with the daemon's reason. The answer
says whether the manifest's names identify the pane's foreground (`identifies` in `--json`), and
reads its rules either way, since a new manifest often does not identify its program yet.

    muster pane detect --pane otter --manifest tally.toml

`muster pane capture` saves a pane's screen to a file, and `--screen` judges a saved one with no
window or daemon, so a folder of screens replays in a script:

    muster pane capture --pane otter screens/counting.json
    muster pane capture --pane otter screens/ready.json
    for screen in screens/*.json; do
      printf '%s ' "$screen"
      muster pane detect --screen "$screen" --manifest tally.toml --json |
        jq -r '.state + " " + (.rule // "(no rule)")'
    done

Without `--manifest`, a saved screen is read with the built-in manifests, the harness directories
Muster ships, those synced from another machine, those in `~/.muster/harnesses/` and the overrides
in `~/.muster/agent-detection/`, as a daemon on this machine would read it.

A capture is JSON holding what detection reads: `screen`, the active screen's rows; `typed`, the
same rows with faint text blanked, which is what a prompt is read from; `title`; `progress`, the
last OSC 9 payload; `agent`, the agent the pane published, which a replay reads the screen as
when a manifest knows it; and `foreground`, the processes in the pane's foreground with the
`MUSTER_AGENT` each was started with, which a replay finds the agent in otherwise. Only `screen` is
required, so a screen written by hand works too. The keys match the cases in Muster's conformance
corpus, so a capture can become one.

A screen holds whatever was printed or typed in the pane, and a command line can hold a secret.
Muster captures only when you run `muster pane capture` or `muster pane detect`, never in the
background, and writes the file readable by you alone. `-` prints it instead of writing a file.
Read a capture before you share it.
