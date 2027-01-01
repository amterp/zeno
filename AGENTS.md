# Zeno

Native workspace for AI coding agents: real splits, real keybindings, agent status at a glance,
local and SSH agents side by side in one window, on daemon-owned sessions that outlive the app.

This file is the project's own account of itself: what Zeno is for, how it is shaped, how it is built, and the
conventions a contributor works under. `README.md` is the front door for somebody deciding whether to install it,
and carries none of this. A `CLAUDE.md` symlink beside it points here; it is gitignored, so make your own
if your harness wants one.

**Early, and specific about which parts.** Built, and covered by the suite: splits and tabs, a rebindable keymap that
ships Ghostty's chords where Ghostty has one, an agent list carrying a state on every row with a chord to each of the
first nine and one to whichever is asking for you, a header across each pane saying which agent it is and what it is
doing, states an agent reports itself where the screen cannot say them -
`waiting` on its own build among them - an agent read as `stuck` once its program stops reading its input, a pane read as `crashed` with
the exit status and signal once its agent dies of a signal or exits nonzero, a shell
pane's running command shown as its state and its end as done or error once it ran long enough to tell you, a callsign
for every pane (`otter`) taken wherever its id is, messages included and through a rename, renaming, which names the
agent's session in its harness too and follows a session renamed there, trading two agents' places by dragging a row,
dragging a pane by its header onto another pane's edge on either machine and in any window, or outside
every window to open it in one of its own, a file dropped from the Finder typed into a pane as its path, copied there first when the pane is on an SSH machine, a file cmd-dragged by its `file://` link to another pane or the Finder from any machine, a copy between machines shown with its progress and a button that cancels it, a `localhost` link cmd-clicked in an SSH pane forwarded to the Mac and opened, right-click menus on a pane, a tab and an
agent row, including a split onto any attached machine, a pane floated over its window that stays on screen
through a tab switch, on either machine, keyboard copy mode (`cmd+shift+c`, `core.copy_mode`) that
moves a cursor across scrollback and copies character, line, or block selections without touching
the mouse, hiding a pane from every window with its agent running and
bringing it back from a list, a pane closed by mistake reopened by its callsign within the hour, in its place and with
its agent back in its session, an agent's helpers made hidden and quiet into one tab of their own, listed under it in the
agent list and by `zeno window`, brought forward and put away together, and telling it when one is blocked, stuck or
idle without reporting, on either machine, closed with it once idle and reopened with it, and handed to another agent
taking over its work, a pane made quiet so that nothing about it interrupts you, an omni bar on ⌘P that
finds any pane in any window and runs any action, a plugin's question asked and answered over the
window that ran its action, a focus history
the mouse's back and forward buttons walk across tabs, configuration that reloads when you save it, a CLI that drives
the window from inside a pane on either machine and presses keys at another agent's dialog, a notification when an agent
needs you that takes you to the pane that asked, a second daemon on an SSH machine in the same window - where one tab
can hold a laptop pane beside or above a devenv pane - several windows that each hold their own tabs and hand them to
each other, a newer Zeno taking over an older daemon's panes with their agents still running, a machine whose daemon
died shown as `unreachable` on every pane and its daemon started again, agents posting messages to each other and being
woken by them rather than polling, on one machine or across the laptop and a devenv while a window is attached to both,
a group held up on a member noticed and told why once, a message for you shown in Zeno's own banner with its Markdown
drawn and answered from it without leaving your pane, or raising a notification that brings Zeno forward while it is
behind, a question's answers, offered with `--option`, drawn as buttons under it in the banner and in the conversation,
where Tab reaches them and no digit picks one, a group's conversation drawn in its own pane with what was for you standing out, what each member is doing and why it has not read, and a message box that posts as you and is left with
Esc, a conversation with one agent on that agent's row, every group you are in opened, left or deleted from a
Conversations menu on an agent's right-click and in the Window menu, compacting an agent's context when asked or once it is full enough, and telling it to compact itself before that, at thresholds set by harness, directory or pane, restarting an agent in its session from its
notice, its menus or the CLI, upgrading Zeno to its newest stable or nightly GitHub release through its menu or `zeno upgrade`, installing a
harness's adapter through the harness's own plugin command, which also tells each agent its callsign and
Zeno's verbs as its session starts and gives it the `zeno` skill, with `zeno window` saying whose adapter is not reporting,
a pane's detection explained rule by rule, against a manifest not yet saved too, and its screen captured to a file a
manifest replays against with no Zeno running, a harness written as a variant of another that extends its manifest and is reported for by its hooks, packages of harnesses, plugins and themes fetched only from repositories a person names and pinned to a commit, and a canvas: a pane that draws a Markdown, HTML or image document an agent wrote, beside its terminal, replaced
whole with `zeno canvas write` and kept through a restart, a reopen and a daemon replacement, an HTML canvas's page
posting a message to the agent that opened it and running a plugin's action through `window.zeno`, an HTML canvas's
script errors shown above its page and printed by `zeno canvas read --json`, a canvas's page scrolled by `zeno canvas scroll` and saved as a PNG, all of it or the part in view, by `zeno canvas screenshot`
with no Screen Recording permission and a whole window, terminals included, by `zeno window screenshot`, a canvas that shows the web page at a URL, with a
strip to navigate it, cookies it keeps, and a `localhost` page on an SSH machine forwarded to it, a file browser and
viewer, other types of pane that a plugin defines in Lua or as a program in any language, which an agent reads and
drives from another pane, and commands a daemon
runs at a set time or on a cron schedule, kept on disk through a restart and a reboot, each with its last exit code
and stderr and a banner when one fails.

`docs/origin.md` is why this exists, `docs/architecture.md` is the shape, `docs/configuration.md` is every
setting, and `docs/cli/limits.md` is the same honest account for the CLI.

## Desiderata

- **Agent states are the point.** Every pane shows working / blocked / done / idle at a glance, for local and remote
  agents alike. Lose this and the tool has no reason to exist.
- **Attention routing.** Glanceable states are the floor, not the ceiling: when an agent needs you, the notification
  says why, and one keystroke lands you on the pane that asked.
- **Native feel.** Real GPU-rendered splits and the platform's own keybindings. No prefix key, no chord-scavenging
  around a host terminal, no virtual splits composed into one grid.
- **Fast is a feature.** Input-to-glyph latency indistinguishable from plain Ghostty. Work is budgeted by frequency
  times cardinality - per byte, per event, per render, across panes and daemons - and profiled at 1 and 15 panes.
- **Local and remote in one window.** Harnesses on this machine and on an SSH devenv, rendered and driven identically.
- **Sessions outlive the app, and their shape outlives the daemon.** Backend daemons own the PTYs, so quitting
  Zeno, dropping the VPN or closing the lid costs nothing: agents keep working and every pane comes back. Below
  that line the guarantee weakens honestly rather than silently - a daemon restart returns the pane tree and each
  pane's directory and scrollback but not the processes, an agent whose harness reported its session coming back in that session
  with the flags it ran with, and a reboot is the same case with the daemon to start first. A tab
  holding panes on two machines is written down on both daemons, each part carrying the tab's one name and its whole
  tree; only the order of its parts is Zeno's to keep. What can be written down is written down; a live process
  cannot be, and Zeno does not pretend otherwise
  (`docs/architecture.md`, durability).
- **View = f(daemon state).** The app owns no truth. Layout, agent state, and scrollback live in the backend; the app
  renders them and forwards intent.
- **Config reloads live.** Saving declarative settings, including included files and schedules, or changing
  plugins and themes should take effect without restarting the app or a daemon. A refused config edit keeps
  the last valid settings active and tells the person where to fix it.
- **Swappable organs, pragmatically.** The session backend (`zeno-daemon`, Zeno's own since it replaced
  [herdr](https://github.com/herdrdev/herdr) in MIP-3; Fencil: `own-daemon-replacing-herdr`) and the renderer
  ([libghostty](https://github.com/ghostty-org/ghostty) today) sit behind narrow seams we own: the core speaks
  Zeno's own vocabulary, each organ lives in one adapter (the daemon's is `zeno-daemon-client`), and the contract
  corpus is the executable definition of what a replacement - wholesale, or a fork - must provide. We embrace a
  dependency where it simplifies; we never let one own our contract - and the surface a person or an agent drives is
  part of that contract. Where Zeno acts on the answer, the way to ask is Zeno's, never the dependency's.
- **Green suite means it works.** Zeno is built largely by AI agents, so the suite carries the confidence an
  author's memory cannot. What makes that achievable here: a thin shell over a thick headless core, so no logic hides
  in the untestable layer; a real zeno-daemon built from the same commit behind the backend seam rather than a
  stand-in, because a stand-in is Zeno's own guess at a daemon and a wrong guess passes; oracles recorded from
  reality - terminal grids via libghostty-vt, intent on the wire - never pixels or internals; deterministic, and
  offline in the sense that nothing reaches the network.
- **Every run explains itself.** Zeno is several processes, often on several machines, and a symptom in one usually
  has its cause in another: a window that ignores the keyboard is a bridge that never started, or one that started and
  could not dial back. Each run leaves a single machine-readable timeline spanning all of them, so a bug report is a
  file an agent can read rather than a session someone has to re-stage. Terminals carry secrets, so what you typed is
  never in it unless you ask for it.
- **Cross-platform stays open.** macOS ships first. The shell layer is thin and per-OS; nothing outside it may assume
  an OS, and the core is portable by construction rather than by intention - it is a different language from the
  shell, so an OS type cannot leak into it by accident. Inside that layer the most native answer wins: portability
  constrains the core, and is never a reason to make Zeno feel less like the machine it is running on. libghostty
  already runs on Linux and Windows, and zeno-daemon on Linux; Windows is not yet a target for the daemon.
- **AI-native surface.** Configuration is files. Every action runs through one shared path exposed to GUI, CLI, and
  API alike - parity by construction, not by discipline - so an agent can drive Zeno as readily as a person can,
  through Zeno's own surface and in Zeno's own vocabulary. New user- and agent-facing verbs land on the daemon's
  shared-verb layer (`crates/zeno-verbs` and `crates/zeno-daemon/src/verbs/`) first, never as a CLI-only path to the
  app control socket, so the CLI, Daemon API (`proto/zeno_api.proto`), and Lua (`crates/zeno-lua`) stay in parity
  together; `crates/zeno-cli/src/parity.rs` enforces that every CLI subcommand and `zeno.api.Request` either maps to a
  verified Lua symbol in `crates/zeno-lua/src/reference.rs` or carries an explicit justification.
- **Minimal composable primitives, built-ins as plugins.** Zeno provides a small, carefully designed set of
  primitives across the daemon API, Lua API, and CLI rather than hardcoding opinionated workflows in core. When a
  feature request describes a specific workflow (a toggleable scratchpad, custom link rules, an agent automation),
  design the primitives that make it possible and ship opinionated defaults as built-in plugins on those same
  primitives, so users can disable, tweak, or replace them.
- **Harness-agnostic.** Strive to support many harnesses.

## Non-goals

Zeno imposes no workflow: it provides panes, states, sessions, and a scriptable surface, and has no opinion about
how you run your agents.

- Not a terminal emulator - libghostty is.
- Not a multiplexer. Zeno runs a session daemon of its own, which exists to serve Zeno; its one interface to other
  programs is the API (MIP-10, Fencil: `public-api-own-schema-and-version`).
- Not an agent framework - Zeno runs whatever agents you already run.

## Shape

    native shell (macOS first)        thin, per-OS, mostly dumb - Swift + AppKit today
      ├─ renderer seam → libghostty   real splits, GPU, VT fidelity, scrollback, find
      └─ core seam     → one symbol   protobuf over a C ABI; events, never bytes
           portable core (Rust)       mirror, keymap, dispatch, attention, config
             └─ daemon seam → zeno-daemon   protobuf over a Unix socket; owns the PTYs
                  ├─ messages → zeno-msg    agents posting to each other; needs no window
                  ├─ one bridge per pane      a pane's replay and output onto a surface's PTY
                  ├─ daemon on this machine   local agents
                  └─ daemon on devenv (SSH)   remote agents

## Configuring

`docs/configuration.md` is every key Zeno reads, what it means, and why it is spelled the way it is. What belongs
here instead is the rule that decides where the next setting goes: **a setting is Zeno's when Zeno acts on the
answer or hands it on**, including the ones it only translates onward - for libghostty, and for its daemon. It is the
daemon's when it is about the daemon's own interface, which Zeno never shows you. And within the file, a table when
a subject has several answers, a root key when it has one.

Settings live in `config.toml` (including `[plugins.<name>]` tuning tables, `[packages]`, and `theme`), with an
optional `init.lua` beside it for Lua plugin code (`docs/architecture.md`, Fencil: `config-toml-and-init-lua`,
`lua-agent-plugins`, `package-fetching-and-pinning`), and an optional `resume.toml` beside `config.toml` that each
daemon reads itself for OSC 7577 program-resume trust rules (`osc-7501-and-7577-adoption`).

On macOS, `[animation]` sets how panes open, close, resize from the keyboard, move, zoom and float.
The default `push` slides pane edges, `bloom` fades and scales the pane that changed, and `instant`
applies the layout immediately. Saving the file updates the settings, and macOS Reduce Motion makes
those actions immediate.

The app, each daemon and the `zeno` command record how Zeno is used, in files on their own machine, and the app
copies those of each SSH machine it is attached to, which `zeno telemetry` adds up. No event or copy's file name may
hold text a person typed, a path, or a name they gave to anything but a plugin or a harness
(`docs/architecture.md`, usage records; Fencil: `local-usage-telemetry`).

`crates/zeno-lua` is the runtime and `crates/zeno-daemon/src/plugins/` hosts it: each daemon loads the
built-in plugins in its data directory's `plugins/`, which `./dev` copies from the repo's `plugins/` (`compaction`
decides when an agent's context is compacted and when it is told to compact itself), and `zeno plugin list`, `status`, `logs`, `disable`, `enable` and
`forget` ask it about them, and `zeno lua` runs Lua on one, once or as a plugin kept until its pane closes. A plugin's intents are carried out by the daemon that owns their pane, on this
machine or another. The app pushes the user's `init.lua` and `panes/`, the `plugins/` beside `config.toml`, the installed packages'
plugins and the `[plugins]` settings to every daemon it attaches, which keeps the last push under
`<socket>.plugins/code/` (`docs/lua-plugins.md`, section 10.2). `zeno plugin check` and `zeno plugin test` run a
plugin with no daemon. `zeno docs plugins` includes the Lua API reference for the running build. A plugin's
`panes/` defines types of pane (`docs/pane-types.md`). The file browser and viewer are the built-in plugin `files`,
which uses only what any plugin may. Outside the list of built-in plugins, no code in the daemon or the app knows its
name.

## Driving Zeno

Everything a chord does, `zeno` does. `zeno window` says what a window is showing and what
every agent in it is doing, `zeno pane new` makes a pane, and `zeno pane send` types into one
by name - all of it the same requests the keyboard sends, because there is one path through the
core and this is the other door into it.

    zeno window
    zeno pane new --down --run claude
    zeno msg post --to otter --file brief.md
    zeno canvas open report.md --title "Test results"
    zeno pane new --type files.browser root=~/src
    zeno schedule add --in 20m -- zeno msg post --to otter 'Check the deploy now.'
    zeno open https://example.com
    zeno pane wait --pane otter --until idle,blocked
    zeno tab focus t1w3r07bsd
    zeno tab color t1w3r07bsd blue
    zeno pane color --pane otter '#a42e80'
    zeno window --json
    zeno window --layout

**Tabs are named too, and for a narrower reason than panes.** `t1w3r07bsd`, minted by Zeno and
unique across every machine a window shows, so `zeno tab focus` and `zeno tab rename` reach one
without saying which daemon holds it - or which window: a tab belongs to exactly one window, and a
request naming another window's tab is answered by that window. What a tab does not get is a name in any pane's environment:
nothing has to tell a tab which tab it is, so there is no `$ZENO_TAB`, and a script that means the
tab it is sitting in reads that out of `zeno window` - where every pane says which tab holds it.

The daemon keeps each tab's and pane's assigned color with its name. Each daemon holding part
of a tab keeps the tab's color, and `zeno window` reports both tab and pane colors.

`zeno daemons` is the one verb that is about the machine rather than about a window. `zeno
window` says which daemons this window is attached to; that says which are on this machine at
all, including the ones no window is attached to - which are the ones that accumulate, and the
ones somebody reaches for `pkill` over. Zeno writes down every daemon it starts, under
`~/.zeno/state/daemons/`, and the verb dials each socket rather than trusting the file.
Nothing there ends a daemon and nothing will: a process holding somebody's live agent is the
wrong thing to reap on a schedule. It also times each SSH machine, telling a slow connection from a
slow daemon, and `zeno daemons reconnect devenv` opens that machine's connection again.

`zeno msg` is for agents talking to each other rather than to a window: `zeno msg post` a message of any
length, `zeno msg read` it, and the daemon wakes whoever it is for, so nobody waits in a loop. It asks the daemon
rather than the window, so it works from a plain terminal and with no window open - starting the daemon if none is
running - and `zeno docs msg` is the rest.

`zeno schedule` has a daemon run a command later, once (`--in 20m`, `--at 17:15`) or at every time a cron
expression names. The daemon keeps its schedules on disk beside its state, so they survive the app quitting, a daemon
restart, an upgrade and a reboot, and runs each command itself, with or without a window. Waking an agent at a set
time is one use: schedule a `zeno msg post` to its pane. `zeno docs schedule` is the rest (Fencil:
`zeno-schedule`).

A program that is not an agent in a pane - a dashboard, a phone's server, a notifier - uses the daemon's API instead:
protobuf over the daemon's socket, with a schema and a version of its own, so that `--json` stays free to change for
agents. `zeno docs api` is where to start, and `zeno docs api --schema` prints the schema to generate a client from.

`zeno docs` is the reference and it ships inside the binary, so it describes the version you are
running. `zeno --help` has the grammar, `zeno completions zsh` writes a completion script.

Every pane Zeno makes on this machine can drive the window it is drawn in without being set up
first: the command is on its `PATH` from `~/.zeno/bin`, `$ZENO_PANE` says which pane it is, and
`$ZENO_SOCKET` says which app to tell - every window of an install is a window of one app, which
answers from the window holding that pane's tab. So `zeno pane new` inside a pane splits that pane,
and an agent told "split two panes below you and start an agent in each" can do it. Outside every
pane, `--window window-2` says which window a command is about.

**Zeno refreshes `~/.zeno/bin/zeno` on every launch.** The link points at the running
app's CLI. The one Homebrew makes points into `/Applications`. Both read `$ZENO_SOCKET` and
`$ZENO_PANE`, so either one drives the window holding the pane.

Front of the `PATH` is what Zeno asks for rather than what you necessarily get. A login shell
rebuilds `PATH` from your profile after the daemon has handed one over, and on the machine this
was measured on that leaves `~/.zeno/bin` in 49th place and `/opt/homebrew/bin` in 20th. A
profile that sets `PATH` outright, as Debian's `/etc/profile` does, drops it altogether, so the
daemon also has Ghostty's shell integration append the `bin/` of its data directory once the
profile has run, and a command a pane was made to run gets the same line. That directory holds a
`zeno` that runs `~/.zeno/bin/zeno`, so a pane finds one either way, on an SSH machine too.
Add `~/.zeno/bin` to your own `PATH` to reach the running app's CLI outside Zeno.

Zeno imposes no workflow. These are primitives, and `extras/skill/SKILL.md` is a Claude Code
skill that points an agent at them and nothing more.

## Building

`./dev` is the only supported way to build, test, and lint. With no flags it takes the full gate locally.
No hosted CI runs it: a push is checked by whoever pushes, and `./release` takes the gate again before it
publishes. `.github/workflows/gate.yml` can run the same checks on GitHub's runners, but only when started by
hand, with GitHub Actions turned on for the repository first. Flags narrow `./dev` and cluster: `./dev -t`
tests, `./dev -tl` tests and lints, `./dev -h` lists them all.

**A narrowed flag still takes what it cannot run without**, so `./dev -t` on a checkout nothing has been built in
fetches libghostty and generates the seam's types before running anything. Both are near-free once they are there -
a stamp read, seven path checks, and copying the daemon's data directory aside to compare it with the one in place -
and the alternative was worse than slow: the seam's Swift types are generated
during a build and committed nowhere, so a suite that skipped it ran the shell against whatever was generated last
and went green while the schema said something else.

**`./dev --changed` is the quick check while you work**: style, the build, lint, and the suites that the files changed
since `main` can break (`--since` names another commit). It says which suites it runs, which it skips and why, and it
refuses a change holding a file it cannot place, which is a file to add to the tables in `tools/changed-suites.py`. It
is not the gate: a release runs `./dev`.

**`./dev` installs a pre-commit hook** that refuses a commit whose staged Rust or Swift is not formatted
(`tools/pre-commit`). Every worktree of a clone shares it. `./dev -f` formats, and `git commit --no-verify` commits
anyway. A hook of your own is left alone, and `./dev` says how to run this one from it.

**Worktrees can share a build cache**, so that each does not build its own libghostty and fill the same disk. Make a
directory and name it once, in any worktree: `git config zeno.cache /path/to/it`. `./dev -d` then gets a fresh
worktree ready: `target/` and `.build/` become links to directories of its own in the cache, and `deps/ghostty` a link
to a libghostty that every worktree asking for the same one shares. One that nobody has built yet is built once, and
read-only after that. `./dev` leaves alone a `target/`, `.build/` or `deps/ghostty` that was there first, and says how
to move it. It stops if the cache is missing, as on an unmounted volume. It deletes nothing from the cache:
`./dev --doctor` lists what no worktree uses. A commit from before the cache tries to write through the
`deps/ghostty` link and fails, so run `tm deps/ghostty deps/.built` before building one.

**A command of your own can start the Swift builds.** SwiftPM ignores the jobserver that keeps cargo to its share of
the cores, so a machine that shares its cores out some other way can name the command that does:
`git config zeno.swift-runner 'nice -n 10'` puts those words before every `swift build` and `swift test` that `./dev`
runs. They are split on whitespace, and quotes are not read. Unset, they run as they are.

`./dev --bundle` assembles `.build/zeno.app` around a release build - a thing you can double-click, keep in the
Dock, or hand to somebody, with zeno-daemon and its data, libzeno, the icon and the licenses inside it.
Release, where the gate builds debug: until 0.9.0 every bundle shipped the unoptimized shell, core and bridge, which
nobody had chosen. Out of the gate because nothing in the gate needs one, and it is also the only way to meet the
descriptor ceiling launchd imposes on a GUI-launched process. The signature is ad-hoc, which is what macOS needs to
run a Mach-O at all and asserts nothing about who built it. It belongs to the checkout's own install, as every build
here does, so it runs a daemon of its own beside an installed Zeno's unless `ZENO_INSTALL` names that install;
the run's last line says which.

**`tools/run-checkout` runs this tree's debug build beside an installed Zeno**, for trying a change on a machine
that also uses the release. A checkout's build already gets its own daemon, but in the release's home its launch
would repoint `~/.zeno/bin/zeno` at the checkout's CLI for every release pane, so the script runs it under
`~/.zeno-dev` (`ZENO_DEV_HOME` moves it) with `config.toml` linked from `~/.zeno`, and with the environment a
Dock launch gets rather than the pane's. Build first with `./dev -b`.

**`zeno --headless` runs the whole app with windows nobody sees**, in a home and daemon of its own, for trying a
change on a Mac somebody is using. `zeno window screenshot` pictures its window and `zeno input` clicks and types in
it, which only a headless Zeno allows (`docs/cli/headless.md`).

**`tools/install-release` installs the newest GitHub release of a track**, and is what `zeno upgrade` and the app
menu run. They pass it the track `release_track` in `config.toml` names, `stable` or `nightly`. Run by hand without
`--track`, it asks the installed Zeno for that setting.
It downloads the ZIP with `curl`, checks that Zeno's own Developer ID signed the app, that Apple notarized it and
that it is the version asked for, then hands it to `tools/install-bundle`, which replaces the app. A bundle ships both.
They are bash and use only what macOS comes with, since a person's Mac has neither `gh` nor Rad. Use `--dry-run` to
check a release without installing it.

**`tools/install-main` makes a commit of main the everyday Zeno.** It builds in a scratch worktree for the
installed app's install and signs with the keychain's Developer ID when available. The version is one patch
past the workspace, installed app and running daemon so that the new daemon takes over the panes. The next
minor release can take them over again. Use `--dry-run` to preview the build. It installs through
`tools/install-bundle` too, which takes a bundle you already have with `--bundle`.

**`tools/install-from-source` is for somebody who only wants to build and run Zeno.** It names what the Mac lacks,
fetches the Rad in `deps/rad.pin` through `tools/rad`, and has `tools/install-main` build the commit checked out. It
works in a ZIP of the source too, where it makes the git repository the build reads. To hand somebody the source,
use `git archive -o zeno-source.zip HEAD`, which leaves out the history and the ignored files that zipping the folder
would include. libghostty is built without Ghostty's translations, because making them needs gettext, which macOS lacks.

These installers ask before replacing the app unless given `--yes`. An explicit menu or CLI upgrade supplies
that flag. The new app is copied beside the old one before Zeno quits, so a failed download or copy leaves the
old one running, and a failed swap puts it back. The swap saves the old app in
`~/Library/Application Support/Zeno/backups/`, prints a rollback command, and reopens a running app. Replacement
and rollback launches keep the `ZENO_HOME` it ran in and a basic login environment. They discard the installing
pane's identity, harness credentials and job-scheduler job tags.

**`ZENO_SIGN_IDENTITY` is what makes a bundle somebody else can run**, and `./dev --notarize` is the rest of it.
Set the variable to a Developer ID and the same `--bundle` signs with it instead, under the hardened runtime and with
`packaging/zeno-release.entitlements` rather than the debug entitlement SwiftPM signs a local build with - and the
run says which identity it used. `--notarize` then sends the result to Apple, waits, staples the ticket into the
bundle and asks `spctl` what a stranger's machine will conclude - which is the only answer worth having, since a
signature that verifies locally and a notarized one look identical until Gatekeeper is asked.

Credentials come from a `notarytool` keychain profile, so notarizing your own build needs no key file on disk:
`xcrun notarytool store-credentials zeno-notary` once, and `ZENO_NOTARY_PROFILE` names a profile stored under
another name. On a machine whose keychain is locked, `ZENO_NOTARY_KEY`, `ZENO_NOTARY_KEY_ID` and
`ZENO_NOTARY_ISSUER` hand `./dev` an App Store Connect key file instead.

A release is Apple Silicon only. Both `--notarize` and `tools/install-release` check the architecture.

**`./release minor` cuts a nightly release** (or `major`, or `patch`), all of it on this Mac; GitHub only hosts the
tag and the ZIP. Write `packaging/release-notes/<version>.md` first, and rename `## Unreleased` in
`docs/cli/migrate.md` to `## <version>` if it is there. Docker has to be running, and the keychain has to hold the
Developer ID and the `notarytool` profile, with `codesign` allowed to use the Developer ID's private key without
asking. The script checks all of that before the gate, with a trial signature for the last. It bumps the version,
updates protocol baselines, runs `./dev`, `./dev --linux` and `./dev --contract`, commits, builds and notarizes the
app, and checks the signature, notarization and version of what is in the ZIP. Only then does it push the commit it
built to main and as the tag, upload the ZIP to a draft release, download and check that, and publish it as a GitHub
prerelease. Last, it downloads the release again with no GitHub login, as a stranger would. Run it again after an
interruption and it picks up where it stopped: the cask in this repository says which release is under way, and
`.build/release-<version>/` holds the ZIP and says which commit was gated and built. Without that record the gate
runs again. Running the script authorizes the pushes.

`./release patch --prepare` stops before the first push, and the same command without the flag publishes what it
built. It refuses to if anything but the board has changed on main since.

**`./release promote 0.40.0` makes a published nightly the stable release** (Fencil: `release-tracks`), with the ZIP
people already ran. It runs `tools/upgrade-test` from the current stable release first and stops if that fails. Then it
makes the release GitHub's latest, with the notes of every version since the last stable one, checks the public
download, moves origin's `stable` branch to the tag, and pushes the cask to
[the Homebrew tap](https://github.com/amterp/homebrew-tap). Run it again after an interruption and it does what is left.
The owner confirms each promotion.

**`tools/stable-candidate` says which nightly to promote**, and what is in the way of the newer ones. It chooses the
newest nightly that has been used on enough days, which `packaging/stable-candidate.toml` sets, and has no known serious
bug that stable lacks. It reads the use from `zeno telemetry`, the bugs from the board and QA reports from
`~/.zeno-qa/`, and changes nothing. Its answer is as good as the board: judge the bugs it lists as unjudged first.

**`tools/upgrade-test` upgrades one Zeno to another and says what was lost.** By default it takes the published ZIPs
of the stable release and the newest nightly; name two versions, or two apps on disk with `--old-app` and `--new-app`.
Both run with `--headless` in a home of their own, away from the installed Zeno. It opens tabs, splits, shells, a canvas
and `tools/qa`'s stand-in agents, and checks that the panes, processes, layout, names and scrollback survive the upgrade.
Then it restarts the new daemon and checks what comes back from disk. Last, it puts the older app back beside the newer
daemon and a pane of a type that app may not know, and checks that its shells still answer. A failure names what differed
and keeps the logs. SSH machines are not covered.

`./dev --contract` is the exception that stays out of the gate. It launches the real app against a real
zeno-daemon and reads its run log to see what connected, so it needs a logged-in GUI session - which the default
suite is not allowed to require. The checks are `crates/zeno-contract`, ignored by the gate and run one at a time
here, and the Swift tests that need a real surface run beside them. The daemon is the one built from this commit,
like every other tier's. It assembles a bundle on the way past and launches that too, with launchd's own
`PATH=/usr/bin:/bin:/usr/sbin:/sbin`, because a bundle is a different layout from the one SwiftPM leaves behind -
the daemon moves into `Contents/Library/` - and 0.3.0 shipped a cask where no pane rendered while every check here
was green against the other layout.

`./dev --ssh` is the remote tier, and sits out of the gate for the same reason: it needs docker rather than a GUI
session. It recreates this checkout's devenv container - each checkout has its own container, port and key, so
two worktrees run the tier at once (`devenv/README.md`) - which holds no zeno-daemon, so the remote tests
install this build's there the way the app does and then run against it. It leaves that container running, deliberately: a devenv is a thing you keep, and recreating it per run is what `up` is
for. The tier says so on the way out, because the thing most likely to run next is `--perf`, and a container running
beside a benchmark is enough to move the numbers it judges - `./devenv/devenv down` when you are finished with it.

**The gate builds `zeno-daemon` and the `zeno` CLI for Linux too**, for `x86_64-unknown-linux-musl` and
`aarch64-unknown-linux-musl`, cross-compiled from the Mac: libghostty-vt from the same patched checkout into a prefix
per target, rust-lld against the musl rustup ships with each target, and zig for mimalloc's C - so no Linux toolchain
and nothing new to install. It also runs clippy over the Linux code of the daemon, detection, messaging and the CLI,
which no Mac build compiles otherwise. `./dev --linux` runs the daemon's, detection's and messaging's suites on
Linux, which the gate cannot: cargo's runner for the musl targets puts each test binary in a Debian container with
this checkout mounted at its own path, and with the test binary copied in where `target/` is a link to a build
cache. They run on the architecture docker runs natively, and a release runs them there. The container keeps
Debian's own `/bin/sh`, dash, because a real devenv does. `--ssh` runs it too.
`./dev --linux --on <ssh host>` runs them on another machine instead, for its processor alone, and needs no docker
here. That machine needs Linux, docker and python3. The tests are built here and copied there. It starts docker for
the run if docker is not running, and afterwards leaves only the container's image and an empty lock file, interrupted
or not.

`./dev -d` also assembles `deps/zeno-daemon-data`: Ghostty's terminfo entry and its shell integration,
copied unchanged from the pin, which the daemon gives every shell it starts. It is a directory that ships beside the
daemon rather than inside it, because the bash and zsh scripts are GPLv3 (`packaging/zeno-daemon-data/README.md`).

`./dev --claude-code` reaches a model, where `--notarize` reaches only Apple and `--ssh` only what Docker fetches: it
drives the Claude Code installed here for one turn, in a pane with `extras/harnesses/claude`'s hooks and one without, and
checks that both the hooks and the screen rules read it working and then idle - which is what says a Claude Code
update has broken neither - and that a pane's name and its session's follow each other. It compacts both sessions
through the daemon. It restarts a hooked one in its pane, checking it ends when asked rather than being killed, and
then restarts the daemon under it, checking each time that it comes back as `claude <its flags> --resume <id>` on the
same conversation. It also has two sessions message each other through the daemon, and holds how Claude Code treats
a message from outside the session to the newest recording in `corpus/claude-code-*/`. It checks that the prompt is
found in a 24-column pane and in shell mode. It needs `ANTHROPIC_API_KEY` or `claude`'s own login, and fails saying
which is missing when it has neither, since a tier that checked nothing has not passed.

`./dev --codex` is the same for the Codex installed here, and reaches OpenAI: a pane with `extras/harnesses/codex`'s
hooks and one without read working and then idle, the hooked one reporting its context, Esc mid-turn and the end of a
typed `/compact` read idle from Codex's own reports, a message posted to an idle Codex rings it in its pane and is
answered, a draft holds its wake until cleared, a post after `/new` reaches the new conversation without a stale wake
on resume, a post reaches it at work, and its plugin's hooks hand a sandboxed Codex what it was sent. Each harness
with an adapter gets a tier of its own (MIP-5), since each reaches a different vendor with a different login.

`./dev --agy` is the same for the Antigravity installed here, and reaches Google: a pane with
`extras/harnesses/agy`'s hooks and status line and one without read working and then idle, and both compact through
the daemon. A message posted to an idle Antigravity is rung and answered, and its session comes back after a restart
of its pane and one of the daemon. It runs on `gemini-4-hydrogen-low`, or on the model `ZENO_AGY_MODEL` names.

`./dev --opencode` is the same for OpenCode, on a free model, `opencode/big-pickle`, with each pane's data and
config in scratch and no credential in reach: a pane with `extras/harnesses/opencode`'s plugin and one without read
working and then idle, and a message posted to an idle OpenCode is rung and answered. OpenCode's free models refuse
anything before 1.18, so the tier says so on an older one, and `ZENO_OPENCODE_BINARY` names a newer one than the `PATH` holds.

**`tools/live-checks` runs those four tiers against the newest version of each harness**, each installed in a
directory of its own under `~/.local/state/zeno-live-checks`, so the copy a person uses is never touched. It is made
to run on a schedule: a tier that fails twice files a card, or comments on the one still open for that harness, and a
pass records the version it passed on in `results.json` (`docs/testing.md`).

`./dev --perf` and `./dev --latency` are out of the gate too: the first measures the per-unit budgets
against a checked-in baseline and fails on regression, the second times input-to-glyph with `crates/zeno-latency`:
a keystroke through zeno-daemon, read off the pane's stream directly and through the real bridge drawing from it,
beside the bare PTY measured in the same run - idle, in a full window of fifteen and beside a flood - and prints
each against MIP-3's targets. It also times pane reads and an echo beside a build it starts itself, nice-10 burners
two to a core, because an agent reads its panes hardest while a gate runs. A functional green is never a performance
claim, so neither tier runs by default.

`--perf` also refuses to run at all on a machine whose fast cores are already committed. Everywhere else a busy
machine only makes a run slow; here it makes the run lie against a file in the repository, and a tier that fails for
reasons unrelated to the code is one people learn to skip. The line is a one-minute load average at the machine's
performance-core count, which on Apple silicon is fewer than its cores - past that many runnable threads, work
starts landing on the slower ones. `./dev --perf --anyway` measures regardless, for when you want the numbers and
not the verdict.

`./dev --stress` looks for tests that depend on timing. It runs the Rust suite three times at background priority,
which keeps it to a Mac's efficiency cores, beside busy loops, two to each of those cores (`tools/stress.py`). It ends
with the tests that failed, each with the rounds it failed in, and the waits that came closest to timing out. That list
is work to do, so the tier passes whatever failed. It is worth running before a release.

`./dev --ui-sheet` draws 13 window states offscreen into `target/ui-sheet/contact-sheet.png`.
It compares a ring's edge with and without its light, and the start and end of a split, for a visible
change in luminance. It runs on request, outside the gate (`docs/testing.md`, the UI contact sheet).

`./dev --mock <name>` opens this checkout's Zeno on sample panes to choose between several looks for one piece of
the window. Each look is drawn by code that can ship, so the one chosen becomes the default rather than being drawn
again. A mock is deleted once its look is chosen, so there may be none open (`docs/mocks.md`).

`tools/ui-map/ui-map serve` shows a board of Zeno's UI states and strings that a person annotates in a browser. It
describes the commit in `tools/ui-map/as-of.json`, not the current one: leave its screens and strings alone when you
change the UI, and follow `tools/ui-map/UPDATING.md` when asked to bring it up to date.

`./dev --doctor` says what this repo's own tooling has left running on this machine: every zeno-daemon with the
socket it serves, any herdr daemon an older Zeno left behind, every checkout's devenv container, each checkout's
`target/debug/deps` file count, and whatever is currently eating the CPU. It answers the question the load average at
the top of every run raises and cannot itself answer, which is *what* is busy. What each daemon holds is
`zeno daemons`' to say, and that is what makes ending a stray one safe, since the process holding somebody's live
agent looks exactly like the nineteen that hold nothing.

`tools/qa/qa` starts throwaway Zenos in macOS sandboxes for agents to try and to break, with stand-in agents that need no
model. Each nightly gets a night of QA before it is released, and what it finds becomes cards. An agent asked to run
one follows `tools/qa/ORCHESTRATOR.md`.

Two toolchains, one door: the gate builds, tests and lints the Rust core and the Swift shell together, and a suite
that discovers zero tests fails in either language rather than reporting green.

Requires a Swift 6.2 toolchain and [Rad](https://github.com/amterp/rad) on your PATH; a missing `rad` shows up as
`env: rad: No such file or directory`. Rust installs itself - `rust-toolchain.toml` pins the version and rustup fetches
it on the first `cargo` call, the same way `deps/ghostty.pin` decides which libghostty gets built. So does Zig:
`deps/zig.pin` names one build and its checksums, and `tools/zig`, which every Zig call in the repo goes through, fetches
it once into `~/.cache/zeno-zig/<version>/`. A `zig` on your PATH is never used, so moving the pin changes one
checkout and leaves every other worktree on the machine building with its own. libclang, which the libghostty-vt
bindings are generated with, comes from the Xcode command line tools.

**The libghostty that gets built is the pin plus Zeno's patches.** `deps/ghostty-patches/` holds changes Zeno
carries on libghostty for good, not until upstream takes them: `./dev` applies them in name order on top of the pinned
commit, and they reach GhosttyKit as well as libghostty-vt because both build from that one checkout. Each patch adds
C API, changes no existing behavior, and stays small, so that a re-pin means rebasing it rather than rewriting it; the
VT additions live in a file of their own, `src/terminal/c/zeno.zig`, which upstream never touches. One exception:
0002 splits `Surface.deinit` in two, which changes nothing it does but can conflict on a re-pin. A re-pin also needs a
read of upstream's doc comments, not only its headers: 0002's last rebase would have compiled, passed every tier and
broken a threading rule stated only in `DisplayLink.zig` (`docs/observations/libghostty-0fa3d577.md`, section 15).
`deps/.built` records the build recipe, the pin, the Zig pin and a hash of every patch, so a recipe change, compiler
change or patch edit rebuilds exactly as a re-pin does. `gate.yml`'s cache key includes the recipe and hashes the pin, the Zig
pin and the patches. A patch that no longer
applies stops the build and names itself. Resolve a rebase in `deps/ghostty` and write it back into the patch before
running `./dev` again: every build resets that checkout to the pin, and a resolution left there is discarded.

`./dev` builds GhosttyKit, terminfo and the VT libraries with Ghostty.app disabled. It rejects app bundles left in
`deps/ghostty/macos/build/ReleaseLocal/` or `deps/ghostty/zig-out/`, naming each bundle to move out with `tm`.

`deps/rad.pin` names the Rad the gate is written against, and is the one pin `./dev` cannot act on - it is already
running under Rad by the time it could look. `gate.yml` installs exactly that build; your own `rad` is free to be any
version, and one too old to parse `./dev` says which line it could not read.

**The daemon is built here, not fetched.** `zeno-daemon` is a crate in this workspace, so every place that needs
a daemon gets the one built from the same commit: the tests spawn it, a build stages it beside the app with its data
directory, and `./dev --bundle` puts both inside `zeno.app` as a helper application of its own. Deliberately **not**
your PATH: a suite that passed did so against that daemon, and the app never meets another.
`ZENO_DAEMON_BINARY=/path/to/zeno-daemon` overrides it - not `ZENO_DAEMON`, which every pane's environment
already carries, naming the daemon that pane runs on. A bundle's daemon is started through Launch Services, as the
helper application `Contents/Library/ZenoDaemon.app`, so that a pane's permissions outlast a Zeno that quits
(`docs/observations/macos-26.4.1.md`). It then replaces itself with the same daemon at
`Contents/MacOS/zeno-daemon-main`, so that macOS judges the panes as Zeno (`docs/architecture.md`). Any other daemon,
a SwiftPM build's included, is spawned.

**A machine you attach over SSH gets this build's daemon.** The bundle carries a stripped release build for Linux on
x86_64 and on aarch64 under `Contents/Resources/daemons/`, and a remote Mac gets the app's own daemon; every one
links libghostty-vt statically. Zeno asks the machine what it is with `uname -sm`, and sends the matching one with the data
directory as one archive over the ssh connection, into `~/.zeno/daemon/<version>/`, with the `zeno` CLI built
for the same machine, linked at `~/.zeno/bin/zeno` so `zeno msg` works there. Nothing is downloaded, so there
is no pin to keep and a machine with no internet access can be installed to. The install leaves a SHA-256 of that
archive beside the daemon, and a machine holding any other build gets this one in its place: two development builds
share a version, and a version alone would start whichever was there first. A SwiftPM build stages the gate's debug
Linux daemons beside the app, in `daemons/`.

Nothing about herdr is built or fetched any more. What it was recorded doing stays in `corpus/herdr-0.8.0/`, with
a verdict per fact in `MIGRATION.json` that `crates/zeno-daemon/tests/daemon/migration.rs` keeps current, and its
license stays in `licenses/` because zeno-detect is a port of its agent detection.

The seam's types are generated from `proto/zeno.proto` on both sides and committed on neither, so a checkout
cannot hold a shell and a core that disagree. Neither generator is a thing you install: Rust compiles the schema
with a Rust library, and swift-protobuf vendors protoc's own source, so `./dev` builds it. `./dev --proto`
regenerates on demand; a normal build does it only when the schema's hash changes.

## Repo conventions

- `docs/`: `origin.md` is the founding story, frozen as history; `architecture.md`, `configuration.md`, `testing.md` and
  `glossary.md` are living doctrine; `docs/mip/` holds MIP-1 to MIP-10 as a closed historical record and full rationale
  (their active decisions live in Fencil, and no new MIPs are written); `docs/observations/` records what a dependency
  was measured doing, one file per version, each claim citing raw transcripts in `corpus/`. Routine rationale lives in
  commit messages; open questions live in the kan board's `ideas` column. `docs/cli/` is the reference
  `zeno docs` ships inside the CLI binary, so a file there is prose the gate checks is reachable.
- This project reads and records its decisions with Fencil, in `.fencil/` (`fencil search`, `fencil show`). Before
  changing what the system does or is built with, run `fencil search` for the decisions that cover it. A decision that
  outgrows a commit message is recorded there (the `fencil` skill), at the level the owner's words support. Cite a MIP
  only for its history or full rationale.
- `extras/` holds things that are Zeno-adjacent rather than Zeno: a Claude Code skill pointing an agent at
  `zeno docs`, each harness's wiring that reports a session's state and its context to the daemon that owns
  its pane - `extras/harnesses/`, the harnesses Zeno ships as directories in the format a person's
  `~/.zeno/harnesses/` uses, Claude Code, Codex, Antigravity and OpenCode among them (Fencil:
  `harness-catalog`) - `extras/api-client-go`, a client of the API generated from its published schema,
  which the gate neither builds nor runs, and `extras/pane-type-go`, a file browser whose code is a program in Go,
  which the daemon's tests build and run where Go is installed.
- `packaging/` is everything that exists only so that Zeno can leave this machine: the icon and its source, the
  signing entitlements, the Homebrew cask, which `./release promote` copies to the tap, and `release-notes/<version>.md`,
  which it puts above the install instructions.
- `licenses/` is what the bundle carries about software that is not ours. `THIRD-PARTY.md` is generated by
  `tools/licenses.py` from the dependency graph and the gate fails when it stops describing what the binaries
  contain; `NOTICE` covers what ships as a whole file rather than compiled in.
- `corpus/`: what the code is judged against, in no language. `conformance/` holds the cases that define the core's
  behavior, `snapshots/` the rendered oracles too broad to be cases, and the rest raw transcripts recorded from a
  real dependency. The gate fails if a file here is checked in and never run.
- `crates/` is the portable core (Rust), `Sources/` the macOS shell (Swift), and `proto/zeno.proto` plus
  `include/zeno.h` are the seam between them. Both languages are built, tested and linted by `./dev`.
- Work is tracked on the in-repo [kan](https://github.com/amterp/kan) board (`.kan/`, `kan list`). Agents keep it
  current: move cards as work starts and finishes, and add cards for work discovered along the way. If finishing work
  empties the `next` column, refill it from the backlog by priority and natural sequencing, so there is always a
  scoped next thing to pick up.
- A bug card says whether it keeps a nightly from becoming stable (`blocks_stable`, by the definition in
  `kan board describe`) and which versions have it: `seen_in`, `introduced_in` once somebody has worked it out, and
  `fixed_in` when the fix lands, which is the next version to be released. Set them when you file, triage or fix one.
- Every card carries a `provenance` value, and an agent may write production code only for `approved` and
  `agent-approved` cards (Fencil: `card-build-approval`). A card with no value, as cards made before 2026-11-14 are,
  counts as `ai-proposed`. An agent may promote a card to `agent-approved` when all four hold: it fixes a defect,
  finishes or follows from something the owner asked for, or is upkeep that changes nothing a user sees; it overturns
  no decision recorded at an owner level; it adds no public interface, persisted format or dependency; and it spends
  nothing and changes nothing outside this repo. Say in a comment which part of the first test applies. An agent may
  set `approved` when the owner asked in his own words for the work to be built and building it needs no answer only
  he can give. Every other promotion is the owner's. A card that fails a test stays `ai-proposed`, with a comment
  naming the failed test and what the agent recommends.

## Contributing

- Keep `docs/`, this file, and `README.md` up to date with changes. Don't inflate them needlessly, be judicious.
- Use Conventional Commits for commits.
- A breaking change is one that makes somebody change a script, plugin, setting or API client that worked in the last
  release. Its commit has `!` before the colon of its subject and a `BREAKING CHANGE:` footer saying who has to change
  what, and adds an entry to `docs/cli/migrate.md` under `## Unreleased`, making that section if a release has renamed
  the last one. `./release` stops when a commit is marked and the guide has no section for the release (Fencil:
  `migration-guide-per-release`).
