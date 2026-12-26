# Harnesses: what Zeno gets from each

Zeno runs whatever coding agent you already run. It calls the program an agent runs in a
harness, and supports four: Antigravity, Claude Code, Codex and OpenCode. Every pane running one
of them shows its state, read off its screen. Most of the rest needs the harness's adapter: hooks or
a plugin that Zeno ships. Install the adapter with the harness's own plugin command.

    zeno harness install agy
    zeno harness install claude-code
    zeno harness install codex --dry-run    # print the commands instead

With an adapter, an agent can report its state, context, model, cost and session. Zeno uses
reported context for `compact_at` and the reported session ID to resume after a restart. `zeno
window` shows an adapter's status in `adapter` and adds `(adapter not reporting)` to rows whose
harness has an adapter that has stayed silent.

Any other harness runs in a pane as any program does, and you can teach Zeno to recognize it
([below](#adding-a-harness-zeno-does-not-support)).

| Capability | Antigravity | Claude Code | Codex | OpenCode |
|---|---|---|---|---|
| Its state read off the screen | yes | yes | yes | yes |
| Its own report of its state | yes | yes | yes | yes |
| Context used and model | yes | yes | yes | yes |
| Cost | no | yes | no | yes |
| Sub-agents counted | no | yes | yes | no |
| Rung at an empty prompt | yes | yes | yes | yes |
| Rung while it works, for a post delivered at once | no | yes | yes | no |
| Messages fetched by its hooks | yes | yes | yes | yes |
| A short message carried in its wake | no | yes | yes | yes |
| Its session named after the pane | yes | yes | yes | no |
| The pane named after its session | yes | yes | no | no |
| Compacted when asked | yes | yes | yes | no |
| Cleared when asked | yes | yes | yes | no |
| Says when its context was cleared | yes | yes | yes | no |
| Says when its context was compacted | yes | yes | yes | no |
| Reports its session transcript path | yes | no | no | no |
| Resumed after a restart | yes | yes | yes | yes |
| Clipboard image pasted into a remote composer | yes | yes | yes | yes |

The Antigravity CLI (`agy`) uses the [native plugin and status-line wrapper](../../extras/harnesses/agy/README.md).
Its hooks report the conversation ID, turn state, and transcript path. Its status line supplies
the model, effort, context usage, and conversation title once a hook identifies the conversation.
After `/clear`, the next prompt starts a new conversation and its first hook confirms the clear.
A hook reports a compaction, typed or automatic, once Antigravity's transcript records it.

- **Its state read off the screen**: working, blocked or idle, from rules Zeno keeps for each
  harness's screens.
- **Clipboard images**: Ctrl+V in a remote Antigravity, Claude Code, Codex or OpenCode composer
  uploads the Mac's image to that pane's machine and pastes its quoted path. The harness attaches
  it as an image. This needs no adapter; `[session] image_paste = true` opts a manifest in (detection engine 18).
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
- **Its own report of its state**: the harness's hooks tell Zeno, which outranks the screen, so
  a harness update that changes its screen does not change what Zeno shows. Needs the
  adapter's hooks installed. Codex reports idle before its Stop hooks finish, while it still
  refuses commands. Its manifest sets `defer_idle_while_working = true` (detection engine 19),
  which keeps the idle report until the spinner or another explicit working indicator ends.
  With that option, a transition to an explicit idle screen also discards a working report.
  Codex uses this when a content filter ends its turn without running the Stop hook.
- **Context used, model and cost**: shown on the pane's record. Claude Code reports all three
  through the statusline in its adapter, with the effort its model runs at. Codex has no
  statusline command, so its hooks report its context, read off its transcript, and its model,
  and once each turn ends the effort its model runs at, but not its cost. OpenCode's plugin
  reports all three after each assistant message, and no effort.
- **Sub-agents counted**: how many sub-agents the session runs, from its hooks. Codex's are wired
  and have not yet been seen firing.
- **Rung at an empty prompt**: `zeno msg post` types a one-line wake into the agent's pane once
  it is idle at an empty prompt (`zeno docs msg`). Zeno can read the prompt from the screen
  alone, so this needs no adapter.
- **Rung while it works, for a post delivered at once**: a post that is not held for idle by its
  group's `delivery` or `--when-idle` types the wake into the prompt of an agent at work whose
  hooks are not handing it its messages, which takes it into the turn it is running: Claude Code once the
  tool call it is in returns, Codex as a message held for after its next tool call. OpenCode holds
  a line typed at work until the turn ends, so it is not rung at work. Its Return is
  pressed only once a second look sees the wake alone in the prompt, never at a dialog.
- **A short message carried in its wake**: a wake for one short message, typed at an idle prompt,
  types the message itself, quoted, in place of the read. The message counts as read once the
  adapter reports a prompt holding that wake as submitted and then the same prompt as accepted
  (`zeno docs msg`, "Being woken"). Needs the adapter, and only a pane whose adapter has reported
  an accepted prompt since its agent started there.
- **Messages fetched by its hooks**: at work, the session is handed what was delivered at once
  with nothing typed into its pane - after completed tool calls in Claude Code, Codex and OpenCode,
  and before each model call in Antigravity. Needs the adapter's plugin. Between turns it is rung,
  and Codex's hooks hand it what it was rung for as the ring's turn starts, which reaches a
  sandboxed Codex that cannot run `zeno` itself.
- **Says when its context was cleared or compacted**: an adapter reports it, and the API gives it
  to a client on the pane, in `context_change` (`zeno docs api` says when each harness does).
  Nothing is inferred from context used falling.
- **Its session named after the pane**: naming a pane - the chord, the menu, `zeno pane rename`,
  or `pane new --name` once its agent starts - types `/rename <name>` into the agent's prompt once
  it is idle at an empty prompt, as a ring is typed, so the session goes by the pane's name in
  `/resume` and wherever else the harness shows it. Needs no adapter. `name_sessions = false` in
  the config file turns it off (`docs/configuration.md`).
- **The pane named after its session**: renaming the session in the harness renames the pane.
  Claude Code hands its statusline the session's name, so this needs the adapter's statusline,
  and its `refreshInterval` for the pane to follow within seconds rather than at the next message.
  Claude Code's own title for a session arrives the same way, so a pane nobody named takes it.
  Codex names every session itself after its first request, where a rename goes too, so Zeno
  cannot tell a name you gave from one Codex chose, and takes neither.
- **Compacted when asked**: `zeno pane compact`, or `compact_at` in the config file, types the
  harness's compact command at the agent's prompt once it is idle and the prompt is empty, as a
  ring is typed. Claude Code and Antigravity accept an optional focus after `/compact`.
  Codex sends words after `/compact` to the model as a message, so Zeno refuses a focus for it.
  Needs no adapter, though `compact_at` acts on the context its adapter reports. Codex's adapter
  reports the context a compaction left as it finishes, since no turn ends after one. OpenCode's
  `/compact` runs only on a second Return, the first taking it from the list of commands, so
  Zeno does not type it.
- **Cleared when asked**: `zeno pane clear` types the harness's clear command at the agent's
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
  environment, `ZENO_RESUME='mywrapper --resume {session}'`, which is run instead, so whatever
  the wrapper sets up is set up again (`docs/configuration.md`, `ZENO_RESUME`). Without one,
  `resume_files` names the flags whose value may be a file, `--settings` and `--mcp-config` for
  Claude Code (detection engine 20): one naming a file that has gone by the time the session is
  resumed is left out, since the agent would stop at once, and its row's `resume` says so.
- **Its own processes not taken for a nested agent**: a manifest's `own_processes` lists the names
  a harness runs its own binary under for work that is not a session (detection engine 13). Codex's
  lists its Linux sandbox, which every command the model runs goes through, so the model's own
  `report --waiting` from its shell counts as the pane's rather than a nested Codex's
  (`zeno docs limits`). `own_arguments` lists the first arguments of a helper that keeps the harness's
  name, as Claude Code's `--computer-use-helper` does (detection engine 26).
- **Its server refused**: a manifest's `[server]` names the subcommand under which a harness's
  binary serves sessions other than its own, with what a person does about it (detection engine
  14). Codex's names `app-server`, which by default runs every Codex session's commands and hooks
  with the environment of the session that started it, so Zeno refuses every report that comes
  through it and says how to turn it off (`zeno docs limits`).
- **Delegated attachment tokens**: a harness split into a thin terminal client inside the pane and
  a detached worker outside its process group can mint a `ZENO_PANE_TOKEN` from the foreground
  agent so the worker's reports and `zeno msg` calls act as the pane ("Delegated attachment
  tokens" below).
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
  wakes the agent with a message from `@zeno`.

The first name a session reports is the one it started with, not a rename: a pane with a name
keeps it and gives it to the session, and a pane without one takes the session's. Neither
direction sets off the other.

A harness whose adapter declares a wake socket, as Claude Code's does, can also be reached through
its session's own socket (`zeno docs msg`, and `zeno docs adapters`). A harness Zeno cannot ring, and that has no hooks fetching, is not woken by
a post: the post says its prompt cannot be read, and exits 6 when nobody else heard it.

## Adding a harness Zeno does not support

A harness of your own is a directory in `~/.zeno/harnesses/`, named for the harness's id. Its
`manifest.toml` says how to recognize the harness and read its state off the screen, and an
`adapter.toml` beside it can add the rest of the table above. `zeno docs adapters` is how to write
both, and `zeno docs packages` is how to share them or use somebody else's.

**Zeno 0.39 and earlier recognized 15 more harnesses**: amp, cline, copilot, cursor, devin, droid,
gemini, grok, hermes, kilo, kimi, kiro, maki, pi and qodercli. Zeno only read their state off the
screen. A pane running one when Zeno is upgraded keeps running it, and shows it as a command its
shell runs rather than as an agent. To bring one back, save its manifest from 0.39.2 as a harness of
your own:

    id=gemini
    from=https://raw.githubusercontent.com/amterp/zeno/v0.39.2/crates/zeno-detect/manifests
    mkdir -p ~/.zeno/harnesses/$id
    curl -fsSL "$from/$id.toml" -o ~/.zeno/harnesses/$id/manifest.toml
    zeno harness check ~/.zeno/harnesses/$id

For Copilot, `id` is `copilot` and the file to download is `github-copilot.toml`. Running daemons
read the manifest within a few seconds, and the pane shows the harness's state again. The manifest
is yours from then on: Zeno no longer updates it when the harness changes its screen.

A harness of yours that `extends` one of the 15 does not load until you add the one it extends.

## Installing an adapter

`zeno harness install <harness>` installs the adapter on the machine it runs on: from a pane on
an SSH machine, on that machine. It never edits a harness's configuration files: it runs the
harness's own commands against the adapters this Zeno carries, and prints what no command of
the harness's can do. `--dry-run` prints the commands without invoking the harness at all, and the
hand steps as shell comments, so its answer pastes into a shell. It cannot check Codex's existing
marketplace registration; its comments explain how to remove a conflicting registration if needed.
Sessions already running take an adapter up when they restart.

The Claude Code, Codex and Antigravity adapters also give each agent two things about Zeno
itself. Their session-start hook runs `"$ZENO_DAEMON" session-start`, which adds the pane's
callsign and a short list of the verbs worth reaching for to the agent's context: in Claude Code
and Codex as a session starts, after `/clear` and after a compaction, and in Antigravity as a
conversation new to the pane starts. The daemon prints that text, so it describes the
Zeno running the pane even when the harness's copy of the plugin is older. Each plugin also
carries the `zeno` skill, which points the agent at `zeno docs`; the harness installs, refreshes
and removes it with the plugin, beside any skill of yours. Set `ZENO_SESSION_START=off` in the
agent's environment, or in a harness's own environment settings, to have the hook add nothing.

The adapters are in `Zeno.app/Contents/Resources/extras/`. An SSH machine Zeno installed a
daemon on has them too, linked at `~/.zeno/extras`, which keeps its path across an update. From
a source checkout, they are its `extras/`. Each is a harness directory in `<extras>/harnesses/`,
laid out as one of your own is (below), and so installs the way yours does.

**Claude Code**: a plugin for its hooks, then a statusline by hand, since Claude Code takes a
statusline only from its settings.

    claude plugin marketplace add <extras>/harnesses/claude
    claude plugin install zeno@zeno

`extras/harnesses/claude/README.md` has the statusline. A `zeno`
marketplace Claude Code already has from elsewhere, such as an earlier Zeno's `<extras>`, makes
the first command fail; `claude plugin marketplace remove zeno` makes room for this one.

A session keeps the plugin path it loaded, and Zeno 0.31 moved the plugin from
`<extras>/claude-code`, so a session left running across the upgrade from 0.30 or earlier prints
`Plugin directory does not exist` and its hooks stop. If `claude plugin marketplace list` still
shows `zeno` at the old path, run `claude plugin marketplace remove zeno`, then `zeno harness
install claude-code`. Either way, restart the session with `zeno pane restart`.

**Codex**: a plugin for its hooks, and its shared app-server turned off.

    codex plugin marketplace add <extras>/harnesses/codex
    codex plugin add zeno-codex@zeno
    codex features disable daemon_auto_start

Codex runs a hook only once you trust it, in `/hooks`. Left on, `daemon_auto_start` runs every Codex
session's commands and hooks in one app-server that carries the first session's pane, and Zeno
refuses every report and `zeno msg` request that comes through it (`zeno docs limits`); `codex
features enable daemon_auto_start` turns it back on, at the cost of those. An app-server already
running still takes new sessions until `codex app-server daemon stop`, which install leaves to you
because it ends the sessions running there. Codex installs a copy of the plugin, recorded against
the resolved path of `<extras>/harnesses/codex`. With `refresh_adapters_at_launch = true` in
`config.toml`, once you have installed or refreshed Codex's adapter yourself, the Zeno app reads
your login-shell environment at launch, checks its local copy in the background and refreshes it
when its content changes; without it, `zeno harness refresh codex` does the same when you run it. An unchanged copy, including one differing only in Markdown, is left
alone so it does not ask you to trust the same hooks again. Refresh only runs for an installed
plugin whose `zeno` marketplace is registered to this directory: it never removes a marketplace
registration unattended, and leaves a marketplace pointing at another source (such as another
checkout or an earlier versioned SSH directory) alone, pointing you to `zeno harness install
codex`. User-initiated `zeno harness install codex` replaces any conflicting `zeno` marketplace
registration before registering `~/.zeno/extras/harnesses/codex`. When Codex cannot list its
marketplaces, a refresh with a copy to update fails with Codex's reason, and `zeno harness install
codex` registers this directory over the broken one. Adding the plugin again turns it on, so a
refresh leaves a plugin you turned off as it is, copy included, and says so; turn it on before
refreshing, or install again. It never changes `daemon_auto_start`. Codex's helpers need Python 3.

After a refresh, restart Codex and review the changed hooks in `/hooks` before trusting them.
Sessions already running keep their loaded adapter until they restart. Reading the login environment
and each Codex command a refresh runs have separate 10-second limits. A failure leaves a warning
with the repair command in Zeno's run log. `zeno window` still says when the copy differs.
`zeno harness refresh codex --login` runs the same check by hand; without `--login` it uses the
current environment. `zeno harness install codex` reinstalls it explicitly.

Its sandbox refuses a command connecting to Zeno's daemon, so a sandboxed Codex cannot run `zeno
msg read` or `post` itself unless its sandbox may use the network; the plugin's hooks hand it what
it is sent regardless. `extras/harnesses/codex/README.md` has both, and the setting's cost.

**OpenCode**: a plugin for its state, context and cost. OpenCode's `plugin` command installs npm
modules rather than a file, so `zeno harness install opencode` runs nothing and prints these:

    mkdir -p ~/.config/opencode/plugin
    ln -sf <extras>/harnesses/opencode/plugin/zeno.js ~/.config/opencode/plugin/

`extras/harnesses/opencode/README.md` has what it reports, and what it does not yet.

**Antigravity** uses its native plugin for hooks and a status-line wrapper for model, effort
and context. `zeno harness install agy` installs the plugin and prints a status-line command
to add through your settings or configuration manager. Both use Python 3. Once installed,
`zeno harness refresh agy` updates the local plugin if its runtime files differ and preserves
whether it is enabled. Restart Antigravity to load changed hooks. Its directory is
`<extras>/harnesses/agy/`; see `extras/harnesses/agy/README.md` for status-line setup with an
existing command.

For other harnesses, Zeno reads the screen for state.

## What runs a helper

A harness directory's helpers (`zeno docs adapters`) are programs, so Zeno runs them only where
someone chose to:

| When | What runs |
|---|---|
| Loading: a daemon starting, `zeno harness list` and `check`, `zeno pkg add`, `update` and `fetch` checking a package | Nothing. A harness directory is read, never run. |
| `zeno harness install <harness> --dry-run` | The install helper, given `--dry-run` and trusted to change nothing. An adapter with `install.run` commands instead runs none of them. |
| `zeno harness install <harness>`, `refresh <harness>` or `refresh --all`, run by you | The helpers of the harness directory in use for that harness, whichever it is: Zeno's, yours, a package's or one synced from another machine. A run that finds the harness's copy installed lets launch refresh it from that directory. |
| Launch, with `refresh_adapters_at_launch = true` | `differs`, then `refresh` where the copy differs, only for an adapter in Zeno's directory or yours that your last install or refresh ran from that same directory, and only once any package update has finished. Never a package's helper or one synced from another machine. |

What launch leaves out is in the run log, one line per harness whose copy an earlier check found
installed, with the command that refreshes it; `zeno harness refresh --auto` runs the same
selection from a terminal. Permission belongs to one directory: when a directory of yours comes to
shadow Zeno's, or a synced one appears, launch runs none of its helpers until you run `install`
or `refresh` once. Links are followed: permission is for the directory a link led to when you ran
the helpers, and a directory of yours that links into a package or a synced directory counts as
one of those.
Checks an earlier Zeno wrote carry no such permission, so after upgrading, launch refreshes an
adapter only once you have run one of those for it.

`zeno pkg update` names each helper a package's new commit added or changed, so you can read it
before you run it (`zeno docs packages`).

## A harness of your own

A directory in `~/.zeno/harnesses/`, named for the harness's id, makes a harness Zeno has never
heard of as much a harness as one it ships, or replaces one it ships. `zeno docs adapters` is how
to write one: its manifest, its `adapter.toml`, its hooks and what they report, with a small
complete harness to start from, and how to check each part.

A package you added with `zeno pkg add` can hold harness directories too, in its
`harnesses/` (`zeno docs packages`). Each sits over Zeno's own and under yours, so a directory
in `~/.zeno/harnesses/` with the same id replaces the package's. A package's harness directories
reach every SSH machine whose daemon Zeno installs, into `~/.zeno/synced/packages/<name>/` there,
whether or not `sync_harnesses` is on, by the same one-step copy described below.

### Delegated attachment tokens

A harness that splits into a thin terminal client inside the pane and a detached worker outside its
process group (such as OpenCode `serve`/`attach`, Codex app-server, or Pi RPC mode) cannot rely on
Zeno's process-group walk. The walk refuses an identified worker in another process group as a
foreign agent, and cannot bind an unidentified worker to the pane after another client attaches.
Delegated attachment tokens let the pane's foreground agent vouch for that worker instead (daemon
protocol 1.20 or newer).

From inside the pane's foreground agent process, mint a token with:

    token=$("$ZENO_DAEMON" delegate mint)
    token=$("$ZENO_DAEMON" delegate mint --attachment sess-1)

`delegate mint` requires positive attribution to the pane's live foreground agent: the daemon
resolves the calling process's nearest identified agent ancestor, checks that it is the pane's live
foreground agent PID in its process group, and refuses whenever attribution is missing,
inconclusive, nested, or for another pane. It prints only the bearer token (`mdt_...`) to stdout
and never echoes tokens to stderr. Each pane holds at most 64 attachments; `--attachment` defaults
to empty, takes at most 128 bytes, and rejects control characters.

Hand the token to the worker and pass it through the `ZENO_PANE_TOKEN` environment variable on
`"$ZENO_DAEMON" report`, `zeno msg` (`post`, `read`, `wait`), and shell commands scoped to that
attachment. Never pass a token on a command line where `ps` can read it, and never export it into a
shared multi-session environment. A valid token skips the process-group walk, authorizes every
report field (including transcript provenance) and messaging verb for that pane, and overrides
`$ZENO_PANE` when the two disagree. An invalid, empty (`""`), revoked, or expired token is always
refused, never ignored.

Minting again for the same `(pane, attachment)` immediately replaces and revokes the earlier token,
which lets a client cut off an old worker when switching sessions without exiting. To revoke
without minting, run:

    ZENO_PANE_TOKEN="$token" "$ZENO_DAEMON" delegate revoke
    "$ZENO_DAEMON" delegate revoke --attachment sess-1
    "$ZENO_DAEMON" delegate revoke --all

The first form authenticates with `$ZENO_PANE_TOKEN` (when no `--pane`, `--attachment`, or
`--all` flag is given); the other two require positive attribution to the pane's foreground agent.
The daemon stores only SHA-256 hashes in memory, never writes tokens to disk or logs, carries the
hashes across live daemon handoffs, and expires a token automatically when its bound terminal
client process exits or the pane closes. Nested child agents spawned inside a worker's shell should
run under `env -u ZENO_PANE -u ZENO_PANE_TOKEN` when they should be sessions of their own.

OpenCode's plugin (`extras/harnesses/opencode/plugin/zeno.js`) uses this flow: it mints a token
with `"$ZENO_DAEMON" delegate mint`, passes `ZENO_PANE_TOKEN` to `report` and its `shell.env`
hook, and rotates the token on top-level session switches.

## Your harness directories on an SSH machine

With `sync_harnesses = true` in `config.toml`, Zeno copies `~/.zeno/harnesses/` on the machine
the app runs on to `~/.zeno/synced/harnesses/` on each SSH machine whose daemon it installs, so a
harness of yours is detected there, `zeno harness install <id>` installs it there, and `zeno
harness list` there says each one was synced. It copies when the link connects and whenever you
save `config.toml`, and the daemon there reads the copy within a couple of seconds. A directory you
remove is removed there at the next copy, and turning the key off removes the synced copy.

The copy is replaced in one step. `~/.zeno/synced/harnesses` there is a link a sync makes, to a
directory beside it holding one sync's copy; a sync unpacks the next copy beside that one and then
renames a new link over the old, so the daemon there reads the whole of one copy or the whole of the
next, and a copy that fails to arrive leaves the last one in use. Replacing the link needs an `mv`
that renames a link without following it: `mv -h` on macOS, `mv -T` with GNU or BusyBox.

A sync never writes to that machine's own `~/.zeno/harnesses/`, which may be kept by its
dotfiles. It refuses to copy when `~/.zeno/synced/` there is a link, or when
`~/.zeno/synced/harnesses` is anything but the link a sync made: a directory, even one an earlier
sync left, or a link to anywhere else. A directory under the same id in the machine's own
`~/.zeno/harnesses/` stays in use, and the list shows the synced copy as what it shadows. Files
keep their permissions, and only you can read the synced copy. A directory is left out of the copy, with the reason in
the app's run log, when it holds a link leading outside it, a link to a directory, more than 256
files and directories, or more than 4 MiB; one copy sends at most 16 MiB.

## What a daemon loaded

A daemon detects each harness by its manifest: Zeno's own, sent by the app when it connects,
from an installed package, from a harness directory of yours or one synced from another machine,
or yours in `~/.zeno/agent-detection/<id>.toml`
(`docs/configuration.md` has the format). `zeno harness list` asks the daemon the pane runs on
which harnesses it detects, where each one's manifest came from (a package's names the package and
its commit) and what it shadows, which have an
adapter, and which manifests and directories it ignored and why: a parse error, a file named for
another agent, or a detection engine newer than the daemon's.

    zeno harness list
    zeno harness list --json

`zeno harness check <path>` says whether the daemon would use a harness directory or manifest
file, and `zeno pane detect` and `zeno pane capture` say how detection reads a pane's screen
(`zeno docs adapters`).
